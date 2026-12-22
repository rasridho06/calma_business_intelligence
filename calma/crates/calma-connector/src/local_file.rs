//! Local file (`CSV` / `Parquet`) connector engine powered by Apache DataFusion
//! (`FR-8`, `FR-9`, `FR-10a.2`, `AC-6`, `EC-4`).
//!
//! Uploaded CSV/Parquet files are validated, schema-inferred, and materialized
//! as Parquet files under `CALMA_DATA_DIR/parquet/<connector_id>/<table_id>.parquet`.
//! When executing queries, a fresh DataFusion `SessionContext` registers **only**
//! the Parquet files belonging to that connector and disables DDL/DML statements
//! at the engine level as defense in depth.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use calma_core::QueryCaps;
use chrono::{Datelike, Utc};
use datafusion::common::ScalarValue;
use datafusion::prelude::{
    CsvReadOptions, ParquetReadOptions, SQLOptions, SessionConfig, SessionContext,
};
use futures_util::TryStreamExt;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;

use crate::arrow_util::{append_batch_rows, schema_to_columns};
use crate::engine::{
    ConnectorEngine, DiscoveredColumn, DiscoveredTable, EngineContext, QueryOutcome, QueryParam,
};
use crate::error::{EngineError, EngineResult};

/// Supported upload file formats (`FR-8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadFormat {
    Csv,
    Parquet,
}

impl UploadFormat {
    /// Canonical lowercase file extension including the leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            UploadFormat::Csv => ".csv",
            UploadFormat::Parquet => ".parquet",
        }
    }
}

/// Errors raised during file upload validation and Parquet materialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestError {
    /// Malformed file, invalid UTF-8, or bad CSV/Parquet syntax (`400`, `EC-4`).
    InvalidFile(String),
    /// Internal I/O or storage error (`500`).
    Storage(String),
}

/// Local file data-plane engine.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalFileEngine;

impl LocalFileEngine {
    /// Construct a new local-file engine instance.
    pub fn new() -> Self {
        Self
    }
}

/// Validate the client-supplied filename solely to pick an allowed format.
///
/// The client filename itself is NEVER used as a path component (`EC-4`).
pub fn detect_upload_format(filename: Option<&str>) -> Result<UploadFormat, String> {
    let name = filename.map(str::trim).unwrap_or("");
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".csv") {
        Ok(UploadFormat::Csv)
    } else if lower.ends_with(".parquet") {
        Ok(UploadFormat::Parquet)
    } else {
        Err("only .csv and .parquet files are supported".to_string())
    }
}

/// Validate a logical table name for an uploaded file.
pub fn validate_table_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err("tableName must be between 1 and 128 characters".to_string());
    }
    let mut chars = trimmed.chars();
    let first_ok = chars
        .next()
        .map(|c| c.is_ascii_alphabetic() || c == '_')
        .unwrap_or(false);
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !first_ok || !rest_ok {
        return Err(
            "tableName must start with an ASCII letter or '_' and contain only letters, digits, or '_'"
                .to_string(),
        );
    }
    Ok(trimmed.to_string())
}

/// Validate UTF-8 line-by-line for a CSV file so malformed UTF-8 reports the
/// exact 1-based line number (`EC-4`).
fn validate_csv_utf8(path: &Path) -> Result<(), IngestError> {
    use std::io::{BufRead, BufReader};

    let file = File::open(path)
        .map_err(|e| IngestError::Storage(format!("failed to open uploaded CSV: {e}")))?;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut line_no: usize = 0;

    loop {
        buf.clear();
        let read = reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| IngestError::Storage(format!("failed to read uploaded CSV: {e}")))?;
        if read == 0 {
            break;
        }
        line_no += 1;
        if std::str::from_utf8(&buf).is_err() {
            return Err(IngestError::InvalidFile(format!(
                "invalid UTF-8 encoding in CSV on line {line_no}"
            )));
        }
    }

    if line_no == 0 {
        return Err(IngestError::InvalidFile(
            "uploaded CSV file is empty".to_string(),
        ));
    }

    Ok(())
}

/// Infer the schema of a staged CSV or Parquet upload, materialize it as a
/// single Parquet file under `parquet_root/<connector_id>/<table_id>.parquet`,
/// and return the [`DiscoveredTable`] metadata (`FR-8`, `AC-6`, `EC-4`).
pub async fn materialize_uploaded_file(
    staged_path: &Path,
    format: UploadFormat,
    parquet_root: &Path,
    connector_id: &str,
    table_id: &str,
    table_name: &str,
) -> Result<DiscoveredTable, IngestError> {
    if format == UploadFormat::Csv {
        let path_clone = staged_path.to_path_buf();
        tokio::task::spawn_blocking(move || validate_csv_utf8(&path_clone))
            .await
            .map_err(|e| IngestError::Storage(format!("UTF-8 validation task failed: {e}")))??;
    }

    let connector_dir = parquet_root.join(connector_id);
    fs::create_dir_all(&connector_dir)
        .map_err(|e| IngestError::Storage(format!("failed to create parquet directory: {e}")))?;

    let target_path = connector_dir.join(format!("{table_id}.parquet"));

    let staged_str = staged_path
        .to_str()
        .ok_or_else(|| IngestError::Storage("staged upload path is not valid UTF-8".to_string()))?;

    let ctx = SessionContext::new_with_config(SessionConfig::new().with_information_schema(false));

    let df = match format {
        UploadFormat::Csv => ctx
            .read_csv(
                staged_str,
                CsvReadOptions::new()
                    .has_header(true)
                    .file_extension(".csv"),
            )
            .await
            .map_err(|e| IngestError::InvalidFile(format!("failed to parse CSV: {e}")))?,
        UploadFormat::Parquet => ctx
            .read_parquet(staged_str, ParquetReadOptions::default())
            .await
            .map_err(|e| IngestError::InvalidFile(format!("failed to parse Parquet: {e}")))?,
    };

    let arrow_schema = std::sync::Arc::new(df.schema().as_arrow().clone());
    let columns: Vec<DiscoveredColumn> = arrow_schema
        .fields()
        .iter()
        .map(|field| DiscoveredColumn {
            name: field.name().clone(),
            data_type: format!("{}", field.data_type()),
            nullable: field.is_nullable(),
            is_primary_key: false,
        })
        .collect();

    if columns.is_empty() {
        return Err(IngestError::InvalidFile(
            "uploaded file contains no columns".to_string(),
        ));
    }

    let mut stream = df
        .execute_stream()
        .await
        .map_err(|e| IngestError::InvalidFile(format!("failed to read uploaded file: {e}")))?;

    let out_file = File::create(&target_path)
        .map_err(|e| IngestError::Storage(format!("failed to create parquet output file: {e}")))?;
    let mut writer = ArrowWriter::try_new(out_file, arrow_schema, None)
        .map_err(|e| IngestError::Storage(format!("failed to initialize parquet writer: {e}")))?;

    let mut row_count: i64 = 0;
    let write_res: Result<(), IngestError> = async {
        while let Some(batch) = stream
            .try_next()
            .await
            .map_err(|e| IngestError::InvalidFile(format!("failed while parsing file: {e}")))?
        {
            row_count = row_count.saturating_add(batch.num_rows() as i64);
            writer
                .write(&batch)
                .map_err(|e| IngestError::Storage(format!("failed to write parquet batch: {e}")))?;
        }
        writer
            .close()
            .map_err(|e| IngestError::Storage(format!("failed to finalize parquet file: {e}")))?;
        Ok(())
    }
    .await;

    if let Err(err) = write_res {
        let _ = fs::remove_file(&target_path);
        return Err(err);
    }

    Ok(DiscoveredTable {
        id: table_id.to_string(),
        connector_id: connector_id.to_string(),
        schema_name: "public".to_string(),
        name: table_name.to_string(),
        table_type: "parquet".to_string(),
        file_path: Some(target_path.to_string_lossy().into_owned()),
        is_queryable: true,
        row_count: Some(row_count),
        columns,
        updated_at: Utc::now().to_rfc3339(),
    })
}

/// Read Arrow schema and exact row count from a materialized Parquet file.
fn inspect_parquet_file(path: &Path) -> EngineResult<(Vec<DiscoveredColumn>, i64)> {
    let file = File::open(path).map_err(|e| {
        EngineError::Connection(format!(
            "registered Parquet file '{}' could not be opened: {e}",
            path.display()
        ))
    })?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file).map_err(|e| {
        EngineError::Upstream(format!(
            "registered Parquet file '{}' is unreadable: {e}",
            path.display()
        ))
    })?;
    let row_count = builder.metadata().file_metadata().num_rows();
    let columns = builder
        .schema()
        .fields()
        .iter()
        .map(|field| DiscoveredColumn {
            name: field.name().clone(),
            data_type: format!("{}", field.data_type()),
            nullable: field.is_nullable(),
            is_primary_key: false,
        })
        .collect();
    Ok((columns, row_count))
}

/// Days from CE year 1 to the Unix epoch (1970-01-01).
const UNIX_EPOCH_CE_DAYS: i32 = 719_163;

/// Convert a [`QueryParam`] to a DataFusion [`ScalarValue`] for `$1..$N` binding.
fn param_to_scalar(param: &QueryParam) -> ScalarValue {
    match param {
        QueryParam::Text(v) => ScalarValue::Utf8(Some(v.clone())),
        QueryParam::Int64(v) => ScalarValue::Int64(Some(*v)),
        QueryParam::Float64(v) => ScalarValue::Float64(Some(*v)),
        QueryParam::Bool(v) => ScalarValue::Boolean(Some(*v)),
        QueryParam::Date(v) => ScalarValue::Date32(Some(v.num_days_from_ce() - UNIX_EPOCH_CE_DAYS)),
        QueryParam::Timestamp(v) => {
            ScalarValue::TimestampMicrosecond(Some(v.and_utc().timestamp_micros()), None)
        }
        QueryParam::Timestamptz(v) => {
            ScalarValue::TimestampMicrosecond(Some(v.timestamp_micros()), Some("UTC".into()))
        }
        QueryParam::Uuid(v) => ScalarValue::Utf8(Some(v.to_string())),
    }
}

#[async_trait]
impl ConnectorEngine for LocalFileEngine {
    fn connector_type(&self) -> &'static str {
        "local_file"
    }

    async fn discover(&self, ctx: &EngineContext<'_>) -> EngineResult<Vec<DiscoveredTable>> {
        let mut discovered = Vec::new();
        let now = Utc::now().to_rfc3339();

        for table in ctx
            .tables
            .iter()
            .filter(|t| t.connector_id == ctx.connector.id)
        {
            let Some(path_str) = table.file_path.as_deref() else {
                continue;
            };
            let path = PathBuf::from(path_str);
            let (columns, row_count) =
                tokio::task::spawn_blocking(move || inspect_parquet_file(&path))
                    .await
                    .map_err(|e| EngineError::Upstream(format!("inspect task failed: {e}")))??;

            discovered.push(DiscoveredTable {
                id: table.id.clone(),
                connector_id: ctx.connector.id.clone(),
                schema_name: table.schema_name.clone(),
                name: table.name.clone(),
                table_type: "parquet".to_string(),
                file_path: table.file_path.clone(),
                is_queryable: table.is_queryable,
                row_count: Some(row_count),
                columns,
                updated_at: now.clone(),
            });
        }

        Ok(discovered)
    }

    async fn execute_parameterized(
        &self,
        ctx: &EngineContext<'_>,
        sql: &str,
        params: &[QueryParam],
        caps: &QueryCaps,
    ) -> EngineResult<QueryOutcome> {
        let started = Instant::now();
        let session =
            SessionContext::new_with_config(SessionConfig::new().with_information_schema(false));

        // Expose ONLY this connector's own registered Parquet files (`FR-10a.2`).
        for table in ctx
            .tables
            .iter()
            .filter(|t| t.connector_id == ctx.connector.id)
        {
            let Some(path_str) = table.file_path.as_deref() else {
                continue;
            };
            if !Path::new(path_str).is_file() {
                return Err(EngineError::Connection(format!(
                    "registered Parquet file for table '{}' is missing",
                    table.name
                )));
            }
            session
                .register_parquet(table.name.as_str(), path_str, ParquetReadOptions::default())
                .await
                .map_err(|e| {
                    EngineError::Upstream(format!("failed to register table '{}': {e}", table.name))
                })?;
        }

        let sql_options = SQLOptions::new()
            .with_allow_ddl(false)
            .with_allow_dml(false)
            .with_allow_statements(false);

        let timeout = Duration::from_millis(caps.timeout_ms.max(1));
        let exec_future = async {
            let mut df = session
                .sql_with_options(sql, sql_options)
                .await
                .map_err(|e| EngineError::Upstream(format!("DataFusion query error: {e}")))?;

            if !params.is_empty() {
                let scalars: Vec<ScalarValue> = params.iter().map(param_to_scalar).collect();
                df = df.with_param_values(scalars).map_err(|e| {
                    EngineError::Upstream(format!("DataFusion parameter binding error: {e}"))
                })?;
            }

            let mut stream = df
                .execute_stream()
                .await
                .map_err(|e| EngineError::Upstream(format!("DataFusion execution error: {e}")))?;

            let columns = schema_to_columns(stream.schema().as_ref());
            let mut rows = Vec::new();
            let mut total_bytes: u64 = 0;
            let mut truncated = false;

            while let Some(batch) = stream
                .try_next()
                .await
                .map_err(|e| EngineError::Upstream(format!("DataFusion stream error: {e}")))?
            {
                append_batch_rows(&batch, caps, &mut rows, &mut total_bytes, &mut truncated)?;
                if truncated {
                    break;
                }
            }

            let row_count = rows.len();
            Ok(QueryOutcome {
                columns,
                rows,
                row_count,
                truncated,
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
        };

        match tokio::time::timeout(timeout, exec_future).await {
            Ok(res) => res,
            Err(_) => Err(EngineError::Timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use calma_core::SecretString;
    use calma_store::ConnectorRecord;
    use serde_json::Value;

    use super::*;

    fn local_connector() -> ConnectorRecord {
        ConnectorRecord {
            id: "conn-local-1".to_string(),
            name: "Uploaded Files".to_string(),
            connector_type: "local_file".to_string(),
            host: None,
            port: None,
            database_name: None,
            schema_name: None,
            username: None,
            password_ciphertext: None,
            password_nonce: None,
            key_id: None,
            tls: false,
            status: "connected".to_string(),
            last_error: None,
            last_tested_at: None,
            created_by: "user-1".to_string(),
            created_at: "2026-12-21T00:00:00Z".to_string(),
            updated_at: "2026-12-21T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn detect_upload_format_and_validate_table_name_reject_bad_inputs() {
        assert_eq!(
            detect_upload_format(Some("orders.CSV")),
            Ok(UploadFormat::Csv)
        );
        assert_eq!(
            detect_upload_format(Some("../../evil.parquet")),
            Ok(UploadFormat::Parquet)
        );
        assert!(detect_upload_format(Some("script.sh")).is_err());
        assert!(detect_upload_format(None).is_err());

        assert_eq!(validate_table_name("orders_2026"), Ok("orders_2026".into()));
        assert!(validate_table_name("123bad").is_err());
        assert!(validate_table_name("a; DROP TABLE b").is_err());
    }

    #[tokio::test]
    async fn materialize_csv_and_query_through_datafusion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let csv_path = dir.path().join("staged.csv");
        {
            let mut f = File::create(&csv_path).expect("create csv");
            writeln!(f, "id,amount,region").unwrap();
            writeln!(f, "1,100,north").unwrap();
            writeln!(f, "2,250,south").unwrap();
            writeln!(f, "3,150,north").unwrap();
        }

        let parquet_root = dir.path().join("parquet");
        let table = materialize_uploaded_file(
            &csv_path,
            UploadFormat::Csv,
            &parquet_root,
            "conn-local-1",
            "tbl-1",
            "orders",
        )
        .await
        .expect("materialize");

        assert_eq!(table.row_count, Some(3));
        assert_eq!(table.table_type, "parquet");
        assert_eq!(table.columns.len(), 3);
        assert!(Path::new(table.file_path.as_deref().unwrap()).is_file());

        let connector = local_connector();
        let tables = vec![table];
        let ctx = EngineContext::new(&connector, SecretString::new(String::new()), None)
            .with_tables(&tables);
        let engine = LocalFileEngine::new();

        let discovered = engine.discover(&ctx).await.expect("discover");
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].row_count, Some(3));

        let caps = QueryCaps::new(10_000, 100, 1_048_576);
        let outcome = engine
            .execute(
                &ctx,
                "SELECT region, SUM(amount) AS total FROM orders GROUP BY region ORDER BY region",
                &caps,
            )
            .await
            .expect("query");
        assert_eq!(outcome.row_count, 2);
        assert_eq!(
            outcome.rows[0],
            vec![Value::from("north"), Value::from(250)]
        );
        assert_eq!(
            outcome.rows[1],
            vec![Value::from("south"), Value::from(250)]
        );
    }

    #[tokio::test]
    async fn invalid_utf8_csv_reports_line_number() {
        let dir = tempfile::tempdir().expect("tempdir");
        let csv_path = dir.path().join("bad.csv");
        {
            let mut f = File::create(&csv_path).expect("create csv");
            f.write_all(b"id,name\n1,ok\n2,\xff\xfe\n").unwrap();
        }
        let err = materialize_uploaded_file(
            &csv_path,
            UploadFormat::Csv,
            &dir.path().join("parquet"),
            "conn-1",
            "tbl-1",
            "bad",
        )
        .await
        .expect_err("must reject invalid UTF-8");
        assert!(
            matches!(err, IngestError::InvalidFile(ref msg) if msg.contains("line 3")),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn execute_parameterized_binds_text_int64_and_date_against_parquet() {
        use chrono::NaiveDate;

        use crate::engine::QueryParam;

        let dir = tempfile::tempdir().expect("tempdir");
        let csv_path = dir.path().join("orders.csv");
        {
            let mut f = File::create(&csv_path).expect("create csv");
            writeln!(f, "id,region,amount,order_date").unwrap();
            writeln!(f, "1,APAC,100,2026-11-15").unwrap();
            writeln!(f, "2,APAC,250,2026-12-01").unwrap();
            writeln!(f, "3,EMEA,400,2026-12-10").unwrap();
            writeln!(f, "4,APAC,50,2026-12-20").unwrap();
        }

        let table = materialize_uploaded_file(
            &csv_path,
            UploadFormat::Csv,
            &dir.path().join("parquet"),
            "conn-local-1",
            "tbl-param",
            "orders",
        )
        .await
        .expect("materialize");

        let connector = local_connector();
        let tables = vec![table];
        let ctx = EngineContext::new(&connector, SecretString::new(String::new()), None)
            .with_tables(&tables);
        let engine = LocalFileEngine::new();
        let caps = QueryCaps::new(10_000, 100, 1_048_576);

        let params = vec![
            QueryParam::Text("APAC".to_string()),
            QueryParam::Int64(100),
            QueryParam::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()),
        ];
        let outcome = engine
            .execute_parameterized(
                &ctx,
                "SELECT id, region, amount FROM orders \
                 WHERE region = $1 AND amount >= $2 AND order_date >= $3 \
                 ORDER BY id",
                &params,
                &caps,
            )
            .await
            .expect("parameterized query");

        assert_eq!(outcome.row_count, 1);
        assert_eq!(
            outcome.rows[0],
            vec![Value::from(2), Value::from("APAC"), Value::from(250)]
        );

        // Injection literal stays a bound text value and matches 0 rows.
        let injection = vec![QueryParam::Text("APAC' OR 1=1 --".to_string())];
        let forged = engine
            .execute_parameterized(
                &ctx,
                "SELECT id FROM orders WHERE region = $1",
                &injection,
                &caps,
            )
            .await
            .expect("injection literal stays bound");
        assert_eq!(forged.row_count, 0);
    }
}
