//! ClickHouse HTTP(S) ArrowStream writer and staging/exchange lifecycle
//! (`FR-11`, `FR-12`, `EC-14`, `NFR-1`).

use std::fmt;
use std::time::Duration;

use arrow::ipc::writer::StreamWriter;
use arrow::record_batch::RecordBatch;
use calma_connector::clickhouse::{build_base_url, map_http_error};
use calma_connector::{ensure_host_allowed, sanitize_error_with_secret, EngineError};
use calma_core::{HostAllowlist, SecretString};
use calma_store::ConnectorRecord;
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use reqwest::redirect::Policy;

use crate::error::SyncError;
use crate::schema::{
    build_add_column_ddls, build_create_table_ddl, quote_ch_ident, validate_identifier,
};
use crate::types::MappedColumn;

/// Maximum time to establish a TCP/TLS connection to ClickHouse.
const CONNECT_TIMEOUT_SECS: u64 = 10;

/// Maximum time allowed for a single writer HTTP request (DDL or one batch).
const REQUEST_TIMEOUT_SECS: u64 = 120;

/// Cap for error bodies read from ClickHouse so oversized errors cannot OOM.
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

/// Cap for control/metadata HTTP responses read by the writer.
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// ClickHouse writer that streams Arrow `RecordBatch` payloads over HTTP(S)
/// without accumulating batches in memory.
#[derive(Clone)]
pub struct ClickHouseWriter {
    client: reqwest::Client,
    host: String,
    port: u16,
    base_url: String,
    username: Option<String>,
    secret: SecretString,
    allowlist: Option<HostAllowlist>,
}

impl fmt::Debug for ClickHouseWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClickHouseWriter")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("base_url", &self.base_url)
            .field("username", &self.username)
            .field("secret", &self.secret)
            .field("has_allowlist", &self.allowlist.is_some())
            .finish()
    }
}

/// Encode a single Arrow `RecordBatch` into ClickHouse `ArrowStream` IPC bytes.
pub fn encode_arrow_stream(batch: &RecordBatch) -> Result<Vec<u8>, SyncError> {
    let mut buf = Vec::new();
    {
        let mut writer =
            StreamWriter::try_new(&mut buf, batch.schema_ref().as_ref()).map_err(|e| {
                SyncError::Upstream(format!("failed to create ArrowStream writer: {e}"))
            })?;
        writer
            .write(batch)
            .map_err(|e| SyncError::Upstream(format!("failed to encode ArrowStream batch: {e}")))?;
        writer.finish().map_err(|e| {
            SyncError::Upstream(format!("failed to finalize ArrowStream batch: {e}"))
        })?;
    }
    Ok(buf)
}

/// Build a safely quoted `INSERT INTO <db>.<table> FORMAT ArrowStream` query.
pub fn build_insert_query(database: &str, table: &str) -> Result<String, SyncError> {
    let db = quote_ch_ident(database)?;
    let tbl = quote_ch_ident(table)?;
    Ok(format!("INSERT INTO {db}.{tbl} FORMAT ArrowStream"))
}

/// Build and validate `<target>__calma_staging_<run_seq>`.
pub fn staging_table_name(target: &str, run_seq: i64) -> Result<String, SyncError> {
    let valid_target = validate_identifier(target, "target table")?;
    if run_seq < 0 {
        return Err(SyncError::Validation(
            "run_seq must be non-negative".to_string(),
        ));
    }
    let candidate = format!("{valid_target}__calma_staging_{run_seq}");
    validate_identifier(&candidate, "staging table")?;
    Ok(candidate)
}

fn map_engine_error(err: EngineError) -> SyncError {
    match err {
        EngineError::HostNotAllowed(msg) | EngineError::InvalidConfig(msg) => {
            SyncError::Validation(msg)
        }
        EngineError::Connection(msg) | EngineError::HostUnresolved(msg) => {
            SyncError::Connection(msg)
        }
        EngineError::Authentication(msg) => SyncError::Authentication(msg),
        EngineError::NotReadOnly(msg) => SyncError::Validation(msg),
        EngineError::TableNotQueryable(msg) => SyncError::Validation(msg),
        EngineError::Timeout => SyncError::Connection("ClickHouse request timed out".to_string()),
        EngineError::ByteLimitExceeded => {
            SyncError::Upstream("ClickHouse response exceeded byte limit".to_string())
        }
        EngineError::SecretDecryptionFailed => {
            SyncError::Upstream("stored ClickHouse secret could not be decrypted".to_string())
        }
        EngineError::Upstream(msg) => SyncError::Upstream(msg),
    }
}

fn build_auth_headers(username: Option<&str>, secret: &str) -> Result<HeaderMap, SyncError> {
    let mut headers = HeaderMap::new();
    if let Some(user) = username.filter(|u| !u.is_empty()) {
        let value = HeaderValue::from_str(user).map_err(|_| {
            SyncError::Validation("invalid characters in ClickHouse username".to_string())
        })?;
        headers.insert("X-ClickHouse-User", value);
    }
    if !secret.is_empty() {
        let value = HeaderValue::from_str(secret).map_err(|_| {
            SyncError::Validation("invalid characters in ClickHouse password".to_string())
        })?;
        headers.insert("X-ClickHouse-Key", value);
    }
    Ok(headers)
}

fn map_writer_http_error(status: reqwest::StatusCode, raw_body: &str, secret: &str) -> SyncError {
    map_engine_error(map_http_error(status, raw_body, secret))
}

async fn read_body_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
    secret: &str,
) -> Result<Vec<u8>, SyncError> {
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| SyncError::Connection(sanitize_error_with_secret(&e.to_string(), secret)))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(SyncError::Upstream(
                "ClickHouse response exceeded byte limit".to_string(),
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn read_error_body(mut response: reqwest::Response) -> String {
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let remaining = MAX_ERROR_BODY_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn post_exchange_drop_outcome(
    database: &str,
    staging_table: &str,
    drop_result: Result<(), SyncError>,
    secret: &str,
) -> Option<String> {
    match drop_result {
        Ok(()) => None,
        Err(err) => {
            let sanitized = sanitize_error_with_secret(&err.to_string(), secret);
            Some(format!(
                "staging swap committed, but failed to drop displaced staging table '{database}.{staging_table}': {sanitized}"
            ))
        }
    }
}

impl ClickHouseWriter {
    /// Construct a new ClickHouse HTTP(S) writer with redirects disabled and
    /// credentials stored strictly for `X-ClickHouse-User`/`X-ClickHouse-Key`
    /// headers (`NFR-1`, `EC-13`).
    pub fn new(
        connector: &ConnectorRecord,
        secret: SecretString,
        allowlist: Option<&HostAllowlist>,
    ) -> Result<Self, SyncError> {
        let (host, port, base_url) = build_base_url(connector).map_err(map_engine_error)?;
        let username = connector
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        // Validate header encoding early without keeping raw secrets in a HeaderMap field.
        let _ = build_auth_headers(username.as_deref(), secret.expose())?;

        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .build()
            .map_err(|e| SyncError::Connection(format!("failed to build HTTP client: {e}")))?;

        Ok(Self {
            client,
            host,
            port,
            base_url,
            username,
            secret,
            allowlist: allowlist.cloned(),
        })
    }

    /// Return the base endpoint URL (`http(s)://host:port/`), which never
    /// contains credentials or query parameters.
    pub fn endpoint_url(&self) -> &str {
        &self.base_url
    }

    async fn send_post(
        &self,
        query_params: &[(String, String)],
        body: Vec<u8>,
        content_type: Option<&str>,
    ) -> Result<Vec<u8>, SyncError> {
        ensure_host_allowed(self.allowlist.as_ref(), &self.host, Some(self.port))
            .await
            .map_err(map_engine_error)?;

        let secret = self.secret.expose();
        let headers = build_auth_headers(self.username.as_deref(), secret)?;

        let mut req = self
            .client
            .post(&self.base_url)
            .query(query_params)
            .headers(headers);
        if let Some(ct) = content_type {
            req = req.header(CONTENT_TYPE, ct);
        }

        let response = req.body(body).send().await.map_err(|e| {
            SyncError::Connection(sanitize_error_with_secret(&e.to_string(), secret))
        })?;

        if !response.status().is_success() {
            let status = response.status();
            let raw_body = read_error_body(response).await;
            return Err(map_writer_http_error(status, &raw_body, secret));
        }

        read_body_capped(response, MAX_RESPONSE_BYTES, secret).await
    }

    async fn execute_sql(&self, sql: &str) -> Result<Vec<u8>, SyncError> {
        self.send_post(&[], sql.as_bytes().to_vec(), None).await
    }

    /// Look up the engine of `database` in `system.databases` (`EC-14`).
    pub async fn database_engine(&self, database: &str) -> Result<String, SyncError> {
        let valid_db = validate_identifier(database, "target database")?;
        let params = vec![("param_db".to_string(), valid_db.to_string())];
        let sql =
            "SELECT engine FROM system.databases WHERE name = {db:String} FORMAT TabSeparatedRaw";
        let bytes = self
            .send_post(&params, sql.as_bytes().to_vec(), None)
            .await?;
        let engine = String::from_utf8_lossy(&bytes).trim().to_string();
        if engine.is_empty() {
            return Err(SyncError::Validation(format!(
                "target ClickHouse database '{valid_db}' does not exist"
            )));
        }
        Ok(engine)
    }

    /// Reject target databases whose engine is not `Atomic` (`EC-14`).
    pub async fn ensure_atomic_database(&self, database: &str) -> Result<(), SyncError> {
        let engine = self.database_engine(database).await?;
        if engine != "Atomic" {
            return Err(SyncError::Validation(format!(
                "target ClickHouse database '{database}' uses engine '{engine}', expected 'Atomic' (required for EXCHANGE TABLES staging swaps)"
            )));
        }
        Ok(())
    }

    /// Check whether `database.table` exists in ClickHouse.
    pub async fn table_exists(&self, database: &str, table: &str) -> Result<bool, SyncError> {
        let db = quote_ch_ident(database)?;
        let tbl = quote_ch_ident(table)?;
        let bytes = self
            .execute_sql(&format!("EXISTS TABLE {db}.{tbl} FORMAT TabSeparatedRaw"))
            .await?;
        let text = String::from_utf8_lossy(&bytes);
        match text.trim() {
            "1" => Ok(true),
            "0" => Ok(false),
            other => Err(SyncError::Upstream(format!(
                "unexpected EXISTS TABLE response from ClickHouse: {other:?}"
            ))),
        }
    }

    /// Whether `table` already has `column`.
    pub async fn column_exists(
        &self,
        database: &str,
        table: &str,
        column: &str,
    ) -> Result<bool, SyncError> {
        let db = validate_identifier(database, "target database")?;
        let tbl = validate_identifier(table, "target table")?;
        let col = validate_identifier(column, "column")?;
        let bytes = self
            .execute_sql(&format!(
                "SELECT count() FROM system.columns \
                 WHERE database = '{db}' AND table = '{tbl}' AND name = '{col}' \
                 FORMAT TabSeparatedRaw"
            ))
            .await?;
        Ok(String::from_utf8_lossy(&bytes).trim() != "0")
    }

    /// Auto-create a `ReplacingMergeTree(_calma_version, _calma_is_deleted)`
    /// target or staging table if it does not already exist (`FR-11`).
    pub async fn create_table_if_not_exists(
        &self,
        database: &str,
        table: &str,
        cols: &[MappedColumn],
        pk: &[String],
    ) -> Result<(), SyncError> {
        let ddl = build_create_table_ddl(database, table, cols, pk)?;
        let rest = ddl.strip_prefix("CREATE TABLE ").ok_or_else(|| {
            SyncError::Upstream(
                "unexpected CREATE TABLE DDL prefix from schema builder".to_string(),
            )
        })?;
        let if_not_exists_ddl = format!("CREATE TABLE IF NOT EXISTS {rest}");
        self.execute_sql(&if_not_exists_ddl).await?;
        Ok(())
    }

    /// Apply `ALTER TABLE ... ADD COLUMN IF NOT EXISTS ...` statements (`FR-13`).
    pub async fn apply_add_columns(
        &self,
        database: &str,
        table: &str,
        added: &[MappedColumn],
    ) -> Result<(), SyncError> {
        let stmts = build_add_column_ddls(database, table, added)?;
        for stmt in stmts {
            self.execute_sql(&stmt).await?;
        }
        Ok(())
    }

    /// Stream a single Arrow `RecordBatch` to ClickHouse via `FORMAT ArrowStream`
    /// and return the serialized payload byte count.
    pub async fn insert_arrow_batch(
        &self,
        database: &str,
        table: &str,
        batch: &RecordBatch,
    ) -> Result<u64, SyncError> {
        let query = build_insert_query(database, table)?;
        if batch.num_rows() == 0 {
            return Ok(0);
        }
        let payload = encode_arrow_stream(batch)?;
        let byte_len = payload.len() as u64;
        let params = vec![("query".to_string(), query)];
        self.send_post(&params, payload, Some("application/octet-stream"))
            .await?;
        Ok(byte_len)
    }

    /// Promote a populated staging table into `target_table` (`FR-12`, `EC-14`).
    ///
    /// - If `target_table` already exists, swaps atomically with `EXCHANGE TABLES`
    ///   and then calls [`Self::drop_table_if_exists`] on `staging_table`.
    /// - Otherwise promotes with `RENAME TABLE`.
    ///
    /// Returns:
    /// - `Ok(None)` when the swap/rename committed and cleanup succeeded (or was
    ///   not needed).
    /// - `Ok(Some(warning))` when `EXCHANGE TABLES` **already committed** (the
    ///   live `target_table` now holds the new snapshot) and only dropping the
    ///   displaced `staging_table` failed; `warning` is sanitized for logging or
    ///   surfacing without marking a committed snapshot `failed`.
    /// - `Err(_)` when validation, `table_exists`, `EXCHANGE TABLES`, or
    ///   `RENAME TABLE` failed and the live `target_table` was **not** replaced.
    pub async fn swap_staging_table(
        &self,
        database: &str,
        target_table: &str,
        staging_table: &str,
    ) -> Result<Option<String>, SyncError> {
        let db = quote_ch_ident(database)?;
        let target = quote_ch_ident(target_table)?;
        let staging = quote_ch_ident(staging_table)?;
        if target_table == staging_table {
            return Err(SyncError::Validation(
                "target table and staging table must differ".to_string(),
            ));
        }

        if self.table_exists(database, target_table).await? {
            self.execute_sql(&format!("EXCHANGE TABLES {db}.{target} AND {db}.{staging}"))
                .await?;
            let drop_result = self.drop_table_if_exists(database, staging_table).await;
            Ok(post_exchange_drop_outcome(
                database,
                staging_table,
                drop_result,
                self.secret.expose(),
            ))
        } else {
            self.execute_sql(&format!("RENAME TABLE {db}.{staging} TO {db}.{target}"))
                .await?;
            Ok(None)
        }
    }

    /// Drop a staging or scratch table if it exists (used for failure cleanup).
    pub async fn drop_table_if_exists(&self, database: &str, table: &str) -> Result<(), SyncError> {
        let db = quote_ch_ident(database)?;
        let tbl = quote_ch_ident(table)?;
        self.execute_sql(&format!("DROP TABLE IF EXISTS {db}.{tbl}"))
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Arc;

    use arrow::array::{Int64Array, StringArray, UInt64Array, UInt8Array};
    use arrow::datatypes::{DataType, Field, Schema};
    use arrow::ipc::reader::StreamReader;

    use super::*;
    use crate::schema::{SYSTEM_IS_DELETED_COL, SYSTEM_VERSION_COL};

    fn sample_connector(tls: bool, port: Option<i64>) -> ConnectorRecord {
        ConnectorRecord {
            id: "conn-ch-1".to_string(),
            name: "Analytics CH".to_string(),
            connector_type: "clickhouse".to_string(),
            host: Some("ch.internal".to_string()),
            port,
            database_name: Some("analytics".to_string()),
            schema_name: None,
            username: Some("calma_writer".to_string()),
            password_ciphertext: None,
            password_nonce: None,
            key_id: None,
            tls,
            status: "connected".to_string(),
            last_error: None,
            last_tested_at: None,
            created_by: "user-1".to_string(),
            created_at: "2026-12-21T00:00:00Z".to_string(),
            updated_at: "2026-12-21T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn encode_arrow_stream_roundtrips_source_and_system_columns() {
        let schema = Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new("note", DataType::Utf8, true),
            Field::new(SYSTEM_VERSION_COL, DataType::UInt64, false),
            Field::new(SYSTEM_IS_DELETED_COL, DataType::UInt8, false),
        ]));
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(Int64Array::from(vec![101, 102, 103])),
                Arc::new(StringArray::from(vec![Some("alpha"), None, Some("gamma")])),
                Arc::new(UInt64Array::from(vec![7, 7, 7])),
                Arc::new(UInt8Array::from(vec![0, 0, 0])),
            ],
        )
        .expect("record batch");

        let bytes = encode_arrow_stream(&batch).expect("encode arrow stream");
        let mut reader = StreamReader::try_new(Cursor::new(bytes), None).expect("stream reader");
        assert_eq!(reader.schema(), schema);

        let decoded = reader.next().expect("single batch").expect("decode batch");
        assert!(reader.next().is_none());
        assert_eq!(decoded, batch);
    }

    #[test]
    fn build_insert_query_quotes_identifiers_and_rejects_injection() {
        assert_eq!(
            build_insert_query("analytics", "raw_orders").expect("valid query"),
            "INSERT INTO `analytics`.`raw_orders` FORMAT ArrowStream"
        );

        for (db, tbl) in [
            ("", "raw_orders"),
            ("analytics", ""),
            ("analytics; DROP TABLE x", "raw_orders"),
            ("analytics", "raw_orders` ; DROP TABLE x"),
            ("analytics", "public.orders"),
            ("1bad", "raw_orders"),
            ("analytics", "my table"),
        ] {
            let err = build_insert_query(db, tbl).expect_err("must reject invalid identifiers");
            assert!(
                matches!(err, SyncError::Validation(_)),
                "expected Validation for ({db:?}, {tbl:?}), got {err:?}"
            );
        }
    }

    #[test]
    fn staging_table_name_formats_and_validates_length_and_identifiers() {
        assert_eq!(
            staging_table_name("orders", 42).expect("valid staging name"),
            "orders__calma_staging_42"
        );
        assert_eq!(
            staging_table_name("orders", 0).expect("zero run_seq valid"),
            "orders__calma_staging_0"
        );

        // Exactly 128 chars passes; 129 chars fails.
        let suffix = "__calma_staging_42";
        let max_target = "a".repeat(128 - suffix.len());
        assert_eq!(
            staging_table_name(&max_target, 42)
                .expect("exact 128 char staging name")
                .len(),
            128
        );
        let too_long_target = "a".repeat(129 - suffix.len());
        assert!(matches!(
            staging_table_name(&too_long_target, 42),
            Err(SyncError::Validation(_))
        ));

        for bad in ["", "orders; DROP TABLE x", "orders`x", "1orders"] {
            assert!(
                matches!(staging_table_name(bad, 1), Err(SyncError::Validation(_))),
                "expected Validation for {bad:?}"
            );
        }
        assert!(matches!(
            staging_table_name("orders", -1),
            Err(SyncError::Validation(_))
        ));
    }

    #[test]
    fn writer_url_headers_debug_and_error_sanitization_protect_secrets() {
        let secret_val = "s3cr3t-pass-xyz";
        let http_conn = sample_connector(false, None);
        let writer = ClickHouseWriter::new(&http_conn, SecretString::new(secret_val), None)
            .expect("http writer");
        assert_eq!(writer.endpoint_url(), "http://ch.internal:8123/");
        assert!(!writer.endpoint_url().contains("calma_writer"));
        assert!(!writer.endpoint_url().contains(secret_val));
        assert!(!writer.endpoint_url().contains('?'));
        assert!(!format!("{writer:?}").contains(secret_val));

        let https_conn = sample_connector(true, Some(9440));
        let tls_writer = ClickHouseWriter::new(&https_conn, SecretString::new(secret_val), None)
            .expect("https writer");
        assert_eq!(tls_writer.endpoint_url(), "https://ch.internal:9440/");
        assert!(!tls_writer.endpoint_url().contains('?'));

        let headers = build_auth_headers(Some("calma_writer"), secret_val).expect("headers");
        assert_eq!(
            headers
                .get("X-ClickHouse-User")
                .and_then(|v| v.to_str().ok()),
            Some("calma_writer")
        );
        assert_eq!(
            headers
                .get("X-ClickHouse-Key")
                .and_then(|v| v.to_str().ok()),
            Some(secret_val)
        );
        let bad_header = build_auth_headers(Some("calma_writer"), "bad\nsecret")
            .expect_err("newline in header must fail");
        assert!(!bad_header.to_string().contains("bad\nsecret"));

        let auth_err = map_writer_http_error(
            reqwest::StatusCode::UNAUTHORIZED,
            &format!("Authentication failed for {secret_val}"),
            secret_val,
        );
        assert!(matches!(
            auth_err,
            SyncError::Authentication(ref msg) if !msg.contains(secret_val) && msg.contains("[REDACTED]")
        ));

        let ro_err = map_writer_http_error(
            reqwest::StatusCode::FORBIDDEN,
            &format!("Code: 164. READONLY mode with {secret_val}"),
            secret_val,
        );
        assert!(matches!(
            ro_err,
            SyncError::Upstream(ref msg) if !msg.contains(secret_val) && msg.contains("[REDACTED]")
        ));

        let url_err = map_writer_http_error(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            "failed calling http://u:p@ch.internal:8123/?password=hunter2",
            secret_val,
        );
        assert!(matches!(
            url_err,
            SyncError::Upstream(ref msg)
                if !msg.contains("hunter2") && !msg.contains("u:p@") && msg.contains("[REDACTED]")
        ));
    }

    #[test]
    fn post_exchange_drop_outcome_preserves_commit_and_sanitizes_warning() {
        assert_eq!(
            post_exchange_drop_outcome("analytics", "orders__calma_staging_9", Ok(()), "s3cr3t"),
            None
        );

        let warning = post_exchange_drop_outcome(
            "analytics",
            "orders__calma_staging_9",
            Err(SyncError::Upstream("drop failed for s3cr3t".to_string())),
            "s3cr3t",
        )
        .expect("drop error should produce warning");
        assert!(warning.contains("committed"), "{warning}");
        assert!(
            warning.contains("analytics.orders__calma_staging_9"),
            "{warning}"
        );
        assert!(!warning.contains("s3cr3t"), "{warning}");
        assert!(warning.contains("[REDACTED]"), "{warning}");
    }
}
