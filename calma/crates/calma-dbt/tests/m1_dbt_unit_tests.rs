//! Calma Spec 02 — Milestone M1 unit tests for `calma-dbt` (`AC-2`, `AC-6`, `EC-3`).

use std::io::{Cursor, Write};
use std::path::Path;

use calma_core::ErrorCode;
use calma_dbt::{
    parse_manifest_json, parse_run_results_json, stage_dbt_bundle, validate_local_project_dir,
    DbtError, ExtractedBundleInfo,
};
use calma_store::DbtResourceType;
use flate2::write::GzEncoder;
use flate2::Compression;
use tempfile::TempDir;

fn build_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let enc = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(enc);
    for (path, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, *path, *data).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (path, data) in entries {
            writer.start_file(*path, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buf.into_inner()
}

fn extract_dbt_bundle(
    bytes: &[u8],
    hint: Option<&str>,
    dest: &Path,
) -> Result<ExtractedBundleInfo, DbtError> {
    let staged = stage_dbt_bundle(bytes, hint, dest)?;
    staged.install(dest)?;
    Ok(staged.info.clone())
}

const DBT_PROJECT_YML: &[u8] = b"name: 'jaffle_shop'\nversion: '1.0.0'\nprofile: 'jaffle'\n";
const MODEL_SQL: &[u8] = b"select 1 as id\n";
const PROFILES_YML: &[u8] = b"jaffle:\n  outputs:\n    dev:\n      password: secret\n";

#[test]
fn valid_tar_gz_and_zip_extract_strip_profiles_and_match_bundle_hash() {
    let dest_tar = TempDir::new().unwrap();
    let dest_zip = TempDir::new().unwrap();

    // Order A in .tar.gz (with top-level wrapper folder and embedded profiles.yml)
    let tar_bytes = build_tar_gz(&[
        ("shop-main/dbt_project.yml", DBT_PROJECT_YML),
        ("shop-main/profiles.yml", PROFILES_YML),
        ("shop-main/models/stg_orders.sql", MODEL_SQL),
    ]);
    let info_tar = extract_dbt_bundle(&tar_bytes, Some("shop.tar.gz"), dest_tar.path()).unwrap();

    // Order B (reversed) in .zip (flat root, also with profiles.yml)
    let zip_bytes = build_zip(&[
        ("models/stg_orders.sql", MODEL_SQL),
        ("profiles.yml", PROFILES_YML),
        ("dbt_project.yml", DBT_PROJECT_YML),
    ]);
    let info_zip = extract_dbt_bundle(&zip_bytes, Some("shop.zip"), dest_zip.path()).unwrap();

    assert_eq!(info_tar.dbt_project_name, "jaffle_shop");
    assert_eq!(info_zip.dbt_project_name, "jaffle_shop");
    assert!(info_tar.stripped_profiles_yml);
    assert!(info_zip.stripped_profiles_yml);
    assert_eq!(info_tar.bundle_hash, info_zip.bundle_hash);
    assert!(!dest_tar.path().join("profiles.yml").exists());
    assert!(!dest_zip.path().join("profiles.yml").exists());
    assert!(dest_tar.path().join("models/stg_orders.sql").is_file());
    assert!(dest_zip.path().join("models/stg_orders.sql").is_file());
}

#[test]
fn malicious_archives_traversal_symlink_py_models_and_missing_yml_are_rejected() {
    let dest = TempDir::new().unwrap();

    // 1. Path traversal in zip
    let traversal = build_zip(&[
        ("dbt_project.yml", DBT_PROJECT_YML),
        ("../escape.sql", b"select 1"),
    ]);
    let err = extract_dbt_bundle(&traversal, Some("bad.zip"), dest.path()).unwrap_err();
    assert_eq!(err.into_api_error().code, ErrorCode::ValidationError);

    // 2. Python model under models/
    let py_model = build_zip(&[
        ("dbt_project.yml", DBT_PROJECT_YML),
        ("models/train.py", b"def model(dbt, session): pass\n"),
    ]);
    let err = extract_dbt_bundle(&py_model, Some("py.zip"), dest.path()).unwrap_err();
    assert_eq!(err.into_api_error().code, ErrorCode::ValidationError);

    // 3. Missing dbt_project.yml
    let no_yml = build_zip(&[("models/stg_orders.sql", MODEL_SQL)]);
    let err = extract_dbt_bundle(&no_yml, Some("empty.zip"), dest.path()).unwrap_err();
    assert_eq!(err.into_api_error().code, ErrorCode::ValidationError);

    // 4. Symlink entry in tar.gz
    let enc = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(enc);
    let mut h1 = tar::Header::new_gnu();
    h1.set_size(DBT_PROJECT_YML.len() as u64);
    h1.set_mode(0o644);
    h1.set_cksum();
    builder
        .append_data(&mut h1, "dbt_project.yml", DBT_PROJECT_YML)
        .unwrap();
    let mut link_hdr = tar::Header::new_gnu();
    link_hdr.set_entry_type(tar::EntryType::Symlink);
    link_hdr.set_size(0);
    link_hdr.set_mode(0o777);
    link_hdr.set_cksum();
    builder
        .append_link(&mut link_hdr, "models/leak.sql", "/etc/hostname")
        .unwrap();
    let symlink_tar = builder.into_inner().unwrap().finish().unwrap();

    let err = extract_dbt_bundle(&symlink_tar, Some("sym.tar.gz"), dest.path()).unwrap_err();
    assert_eq!(err.into_api_error().code, ErrorCode::ValidationError);
}

#[test]
fn zip_bomb_exceeding_uncompressed_limit_fails_413_and_cleans_staging() {
    let parent = TempDir::new().unwrap();
    let dest = parent.path().join("src");

    // 255 MiB of zeros compresses to ~260 KiB in deflate, exceeding the 250 MiB uncompressed cap.
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("dbt_project.yml", opts).unwrap();
        writer.write_all(DBT_PROJECT_YML).unwrap();
        writer.start_file("models/huge.sql", opts).unwrap();
        let chunk = vec![b'0'; 1024 * 1024];
        for _ in 0..255 {
            writer.write_all(&chunk).unwrap();
        }
        writer.finish().unwrap();
    }
    let bomb_zip = buf.into_inner();
    assert!(
        bomb_zip.len() < 2 * 1024 * 1024,
        "compressed bomb should be small"
    );

    let err = extract_dbt_bundle(&bomb_zip, Some("bomb.zip"), &dest).unwrap_err();
    let api_err = err.into_api_error();
    assert_eq!(api_err.status, 413);
    assert_eq!(api_err.code, ErrorCode::ByteLimitExceeded);
    assert!(!dest.exists(), "failed extraction must not create dest");
    let leftovers: Vec<_> = std::fs::read_dir(parent.path()).unwrap().collect();
    assert!(leftovers.is_empty(), "staging temp dir must be cleaned up");
}

#[test]
fn local_path_guard_enforces_root_containment_and_blocks_inner_symlink_escape() {
    let outer = TempDir::new().unwrap();
    let root = outer.path().join("dbt_root");
    let proj = root.join("shop");
    std::fs::create_dir_all(proj.join("models")).unwrap();
    std::fs::write(proj.join("dbt_project.yml"), DBT_PROJECT_YML).unwrap();
    std::fs::write(proj.join("models/stg_orders.sql"), MODEL_SQL).unwrap();

    // Unset root fails closed
    let err = validate_local_project_dir(None, proj.to_str().unwrap()).unwrap_err();
    assert_eq!(err.into_api_error().code, ErrorCode::ValidationError);

    // Valid project inside root succeeds
    let ok = validate_local_project_dir(Some(&root), proj.to_str().unwrap()).unwrap();
    assert_eq!(ok.dbt_project_name, "jaffle_shop");

    // Path outside root fails
    let outside = outer.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("dbt_project.yml"), DBT_PROJECT_YML).unwrap();
    let err = validate_local_project_dir(Some(&root), outside.to_str().unwrap()).unwrap_err();
    assert_eq!(err.into_api_error().code, ErrorCode::ValidationError);

    // Inner symlink pointing outside root fails (Review Focus #2)
    #[cfg(unix)]
    {
        let secret = outer.path().join("host_secret.txt");
        std::fs::write(&secret, b"top-secret").unwrap();
        std::os::unix::fs::symlink(&secret, proj.join("models/leak.sql")).unwrap();
        let err = validate_local_project_dir(Some(&root), proj.to_str().unwrap()).unwrap_err();
        assert_eq!(err.into_api_error().code, ErrorCode::ValidationError);
        std::fs::remove_file(proj.join("models/leak.sql")).unwrap();
    }

    // Python model inside local_path also fails
    std::fs::write(proj.join("models/bad.py"), b"print(1)").unwrap();
    let err = validate_local_project_dir(Some(&root), proj.to_str().unwrap()).unwrap_err();
    assert_eq!(err.into_api_error().code, ErrorCode::ValidationError);
    let _ = Path::new(&ok.canonical_dir);
}

#[test]
fn manifest_v12_and_run_results_v6_parse_generic_tests_constraints_and_reject_v99() {
    let manifest_v12 = serde_json::json!({
        "metadata": {
            "dbt_schema_version": "https://schemas.getdbt.com/dbt/manifest/v12.json",
            "dbt_version": "1.11.6"
        },
        "sources": {
            "source.shop.raw.orders": {
                "unique_id": "source.shop.raw.orders",
                "resource_type": "source",
                "package_name": "shop",
                "name": "orders",
                "database": "analytics",
                "schema": "raw",
                "identifier": "raw_orders",
                "description": "Synced orders",
                "tags": ["raw"],
                "columns": {
                    "id": { "name": "id", "data_type": "bigint" }
                }
            },
            "source.shop.raw.customers": {
                "unique_id": "source.shop.raw.customers",
                "resource_type": "source",
                "package_name": "shop",
                "name": "customers",
                "database": "analytics",
                "schema": "raw",
                "identifier": "raw_customers",
                "columns": {}
            }
        },
        "nodes": {
            "model.shop.stg_orders": {
                "unique_id": "model.shop.stg_orders",
                "resource_type": "model",
                "package_name": "shop",
                "name": "stg_orders",
                "database": "analytics",
                "schema": "staging",
                "alias": "stg_orders",
                "config": { "materialized": "view", "contract": { "enforced": false } },
                "raw_code": "select id, status from {{ source('raw', 'orders') }}",
                "compiled_code": "select id, status from raw.raw_orders",
                "depends_on": { "nodes": ["source.shop.raw.orders"] },
                "columns": {
                    "id": { "name": "id", "data_type": "bigint", "description": "Order ID" },
                    "status": { "name": "status", "data_type": "varchar" }
                }
            },
            "model.shop.fct_orders": {
                "unique_id": "model.shop.fct_orders",
                "resource_type": "model",
                "package_name": "shop",
                "name": "fct_orders",
                "database": "analytics",
                "schema": "marts",
                "alias": "fct_orders",
                "config": { "materialized": "table", "contract": { "enforced": true } },
                "raw_code": "select id, status, amount from {{ ref('stg_orders') }}",
                "compiled_code": "select id, status, amount from staging.stg_orders",
                "depends_on": { "nodes": ["model.shop.stg_orders"] },
                "columns": {
                    "id": {
                        "name": "id",
                        "data_type": "bigint",
                        "constraints": [{ "type": "not_null" }, { "type": "primary_key" }]
                    },
                    "amount": { "name": "amount", "data_type": "decimal(12,2)" },
                    "status": { "name": "status", "data_type": "string" }
                }
            },
            "test.shop.not_null_stg_orders_id": {
                "unique_id": "test.shop.not_null_stg_orders_id",
                "resource_type": "test",
                "package_name": "shop",
                "name": "not_null_stg_orders_id",
                "schema": "staging",
                "alias": "not_null_stg_orders_id",
                "attached_node": "model.shop.stg_orders",
                "column_name": "id",
                "test_metadata": { "name": "not_null", "kwargs": { "column_name": "id" } },
                "depends_on": { "nodes": ["model.shop.stg_orders"] }
            },
            "test.shop.unique_stg_orders_id": {
                "unique_id": "test.shop.unique_stg_orders_id",
                "resource_type": "test",
                "package_name": "shop",
                "name": "unique_stg_orders_id",
                "schema": "staging",
                "alias": "unique_stg_orders_id",
                "attached_node": "model.shop.stg_orders",
                "column_name": "id",
                "test_metadata": { "name": "unique", "kwargs": { "column_name": "id" } },
                "depends_on": { "nodes": ["model.shop.stg_orders"] }
            },
            "test.shop.accepted_values_stg_orders_status": {
                "unique_id": "test.shop.accepted_values_stg_orders_status",
                "resource_type": "test",
                "package_name": "shop",
                "name": "accepted_values_stg_orders_status",
                "schema": "staging",
                "alias": "accepted_values_stg_orders_status",
                "attached_node": "model.shop.stg_orders",
                "column_name": "status",
                "test_metadata": {
                    "name": "accepted_values",
                    "kwargs": { "column_name": "status", "values": ["paid", "refunded"] }
                },
                "depends_on": { "nodes": ["model.shop.stg_orders"] }
            }
        }
    });

    let parsed = parse_manifest_json(
        "proj-1",
        manifest_v12.to_string().as_bytes(),
        "2026-12-22T00:00:00.000Z",
    )
    .unwrap();
    assert_eq!(parsed.schema_version, "v12");
    assert_eq!(
        parsed
            .nodes
            .iter()
            .filter(|n| n.resource_type == DbtResourceType::Source)
            .count(),
        2
    );
    assert_eq!(
        parsed
            .nodes
            .iter()
            .filter(|n| n.resource_type == DbtResourceType::Model)
            .count(),
        2
    );

    // Review Focus #3: generic tests synthesized onto stg_orders columns
    let stg_id = parsed
        .columns
        .iter()
        .find(|c| c.unique_id == "model.shop.stg_orders" && c.column_name == "id")
        .unwrap();
    assert!(stg_id.not_null);
    assert!(stg_id.is_unique);

    let stg_status = parsed
        .columns
        .iter()
        .find(|c| c.unique_id == "model.shop.stg_orders" && c.column_name == "status")
        .unwrap();
    assert_eq!(
        stg_status.accepted_values.as_deref(),
        Some(&["paid".to_string(), "refunded".to_string()][..])
    );

    // Model contract constraints also synthesized onto fct_orders.id
    let fct_id = parsed
        .columns
        .iter()
        .find(|c| c.unique_id == "model.shop.fct_orders" && c.column_name == "id")
        .unwrap();
    assert!(fct_id.not_null);
    assert!(fct_id.is_unique);

    let run_results_v6 = serde_json::json!({
        "metadata": {
            "dbt_schema_version": "https://schemas.getdbt.com/dbt/run-results/v6.json"
        },
        "results": [
            {
                "unique_id": "model.shop.stg_orders",
                "status": "success",
                "execution_time": 0.425,
                "adapter_response": { "rows_affected": 100 },
                "failures": null,
                "message": "OK"
            },
            {
                "unique_id": "test.shop.not_null_stg_orders_id",
                "status": "fail",
                "execution_time": 0.12,
                "adapter_response": {},
                "failures": 3,
                "message": "Got 3 results using SuperSecretPass99"
            }
        ]
    });
    let results = parse_run_results_json(
        "run-1",
        run_results_v6.to_string().as_bytes(),
        &["SuperSecretPass99"],
    )
    .unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].execution_time_ms, 425);
    assert_eq!(results[0].rows_affected, Some(100));
    assert_eq!(results[1].failures, Some(3));
    assert!(!results[1]
        .message
        .as_deref()
        .unwrap()
        .contains("SuperSecretPass99"));
    assert!(results[1]
        .message
        .as_deref()
        .unwrap()
        .contains("[REDACTED]"));

    // Unsupported schema version v99 rejected
    let bad_manifest = serde_json::json!({
        "metadata": { "dbt_schema_version": "https://schemas.getdbt.com/dbt/manifest/v99.json" },
        "nodes": {},
        "sources": {}
    });
    let err = parse_manifest_json(
        "proj-1",
        bad_manifest.to_string().as_bytes(),
        "2026-12-22T00:00:00.000Z",
    )
    .unwrap_err();
    assert!(matches!(err, DbtError::UnsupportedArtifactVersion(_)));
    assert_eq!(
        err.into_api_error().code,
        ErrorCode::UnsupportedDbtArtifactVersion
    );
}

#[test]
fn arrow_type_family_normalization_handles_clickhouse_and_postgres_wrappers() {
    use calma_bi::ContractColumnType;
    use calma_dbt::normalize_arrow_type_family;

    assert_eq!(
        normalize_arrow_type_family("Dictionary(Int32, Utf8)", None),
        Some(ContractColumnType::String)
    );
    assert_eq!(
        normalize_arrow_type_family("Decimal128(18, 2)", None),
        Some(ContractColumnType::Decimal)
    );
    assert_eq!(
        normalize_arrow_type_family("Timestamp(Microsecond, Some(\"UTC\"))", None),
        Some(ContractColumnType::Timestamp)
    );
    assert_eq!(
        normalize_arrow_type_family("Utf8", Some("uuid")),
        Some(ContractColumnType::Uuid)
    );
    assert_eq!(
        normalize_arrow_type_family("Utf8", Some("jsonb")),
        Some(ContractColumnType::Json)
    );
    assert_eq!(
        normalize_arrow_type_family("UInt64", None),
        Some(ContractColumnType::Int64)
    );
}

#[tokio::test]
async fn sql_contract_engine_detects_row_14999_violations_and_handles_nulls_and_empty_tables() {
    use calma_bi::{
        ColumnContractDef, ContractColumnType, DatasetContractDef, FreshnessContractDef,
    };
    use calma_connector::{
        materialize_uploaded_file, EngineContext, LocalFileEngine, SqlDialect, UploadFormat,
    };
    use calma_core::{QueryCaps, SecretString};
    use calma_dbt::evaluate_sql_contract;
    use calma_store::ConnectorRecord;

    let tmp = TempDir::new().unwrap();
    let parquet_root = tmp.path().join("parquet");
    let csv_path = tmp.path().join("orders_15k.csv");
    {
        let mut f = std::fs::File::create(&csv_path).unwrap();
        writeln!(f, "order_id,status,coupon_code,updated_at").unwrap();
        for i in 1..=15_000 {
            let order_id = if i == 14_999 { 42 } else { i };
            let status = if i == 14_999 { "chargeback" } else { "paid" };
            let coupon = if i <= 10 {
                format!("CODE{i}")
            } else {
                String::new()
            };
            writeln!(f, "{order_id},{status},{coupon},2026-12-22T00:00:00Z").unwrap();
        }
    }

    let table = materialize_uploaded_file(
        &csv_path,
        UploadFormat::Csv,
        &parquet_root,
        "conn-local",
        "tbl-orders",
        "orders",
    )
    .await
    .unwrap();

    let connector = ConnectorRecord {
        id: "conn-local".to_string(),
        name: "local".to_string(),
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
        created_by: "u1".to_string(),
        created_at: "2026-12-22T00:00:00.000Z".to_string(),
        updated_at: "2026-12-22T00:00:00.000Z".to_string(),
    };
    let tables = vec![table];
    let ctx = EngineContext::new(&connector, SecretString::new(""), None).with_tables(&tables);
    let engine = LocalFileEngine::new();
    let caps = QueryCaps::new(30_000, 50_000, 20_971_520);

    let contract = DatasetContractDef {
        columns: vec![
            ColumnContractDef {
                name: "order_id".into(),
                expected_type: ContractColumnType::Int64,
                nullable: false,
                unique: Some(true),
                accepted_values: None,
                description: None,
            },
            ColumnContractDef {
                name: "status".into(),
                expected_type: ContractColumnType::String,
                nullable: false,
                unique: None,
                accepted_values: Some(vec!["paid".into(), "refunded".into()]),
                description: None,
            },
            ColumnContractDef {
                name: "coupon_code".into(),
                expected_type: ContractColumnType::String,
                nullable: true,
                unique: Some(true),
                accepted_values: None,
                description: None,
            },
        ],
        freshness: None,
    };

    let (passed, row_count, violations, _elapsed) = evaluate_sql_contract(
        &engine,
        &ctx,
        SqlDialect::LocalFile,
        "SELECT order_id, status, coupon_code, updated_at FROM orders",
        &contract,
        &caps,
        false,
    )
    .await
    .unwrap();

    assert!(!passed);
    assert_eq!(row_count, 15_000);
    // coupon_code has 14,990 NULLs and 10 unique values -> MUST NOT trigger uniqueness_violation (Review Focus #5)
    assert!(
        !violations
            .iter()
            .any(|v| v.column.as_deref() == Some("coupon_code")),
        "nullable unique column with NULLs must pass uniqueness: {violations:?}"
    );
    let uniq_v = violations
        .iter()
        .find(|v| v.column.as_deref() == Some("order_id") && v.rule == "uniqueness_violation")
        .expect("order_id uniqueness violation");
    assert_eq!(uniq_v.violation_count, 1);

    let acc_v = violations
        .iter()
        .find(|v| v.column.as_deref() == Some("status") && v.rule == "accepted_values_violation")
        .expect("status accepted_values violation");
    assert_eq!(acc_v.violation_count, 1);

    // EC-11: 0-row relation passes nullable/unique/acceptedValues, flags freshness & missing_column
    let empty_contract = DatasetContractDef {
        columns: vec![
            ColumnContractDef {
                name: "order_id".into(),
                expected_type: ContractColumnType::Int64,
                nullable: false,
                unique: Some(true),
                accepted_values: None,
                description: None,
            },
            ColumnContractDef {
                name: "status".into(),
                expected_type: ContractColumnType::String,
                nullable: false,
                unique: None,
                accepted_values: Some(vec!["paid".into()]),
                description: None,
            },
            ColumnContractDef {
                name: "ghost_col".into(),
                expected_type: ContractColumnType::String,
                nullable: true,
                unique: None,
                accepted_values: None,
                description: None,
            },
        ],
        freshness: Some(FreshnessContractDef {
            timestamp_column: "updated_at".into(),
            max_age_seconds: 3600,
        }),
    };
    let (empty_passed, empty_rows, empty_violations, _) = evaluate_sql_contract(
        &engine,
        &ctx,
        SqlDialect::LocalFile,
        "SELECT order_id, status, updated_at FROM orders WHERE 1 = 0",
        &empty_contract,
        &caps,
        false,
    )
    .await
    .unwrap();
    assert!(!empty_passed);
    assert_eq!(empty_rows, 0);
    assert!(empty_violations
        .iter()
        .any(|v| v.column.as_deref() == Some("ghost_col") && v.rule == "missing_column"));
    assert!(empty_violations
        .iter()
        .any(|v| v.rule == "freshness_violation" && v.actual == "no_rows"));
    assert!(!empty_violations.iter().any(|v| matches!(
        v.rule.as_str(),
        "null_violation" | "uniqueness_violation" | "accepted_values_violation"
    )));
}

#[tokio::test]
async fn review_fixes_is_queryable_acl_trailing_comment_and_dir_entry_bomb() {
    use calma_bi::{ColumnContractDef, ContractColumnType, DatasetContractDef};
    use calma_connector::{
        materialize_uploaded_file, EngineContext, LocalFileEngine, SqlDialect, UploadFormat,
    };
    use calma_core::{QueryCaps, SecretString};
    use calma_dbt::{evaluate_sql_contract, stage_dbt_bundle_with_limits};
    use calma_store::ConnectorRecord;

    // 1. Important #7: Directory entries count toward MAX_BUNDLE_FILES (EC-3)
    let mut dir_zip_buf = Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut dir_zip_buf);
        let opts = zip::write::SimpleFileOptions::default();
        w.start_file("dbt_project.yml", opts).unwrap();
        w.write_all(DBT_PROJECT_YML).unwrap();
        for i in 0..12 {
            w.add_directory(format!("empty_dir_{i}/"), opts).unwrap();
        }
        w.finish().unwrap();
    }
    let dir_dest = TempDir::new().unwrap();
    let err = stage_dbt_bundle_with_limits(
        &dir_zip_buf.into_inner(),
        Some("dirs.zip"),
        &dir_dest.path().join("src"),
        1024 * 1024,
        10,
    )
    .unwrap_err();
    assert_eq!(err.into_api_error().code, ErrorCode::ByteLimitExceeded);

    // 2. Important #8 (Review Focus #1): Lying ZIP header (declared uncompressed_size = 64, actual > 100 KiB)
    let mut lying_zip = build_zip(&[
        ("dbt_project.yml", DBT_PROJECT_YML),
        ("models/big.sql", &vec![b'a'; 200 * 1024]),
    ]);
    // Tamper the uncompressed size field in both local file header (offset 22) and central dir
    // for models/big.sql (204800 = 0x00032000 LE -> 0x00000040 = 64).
    let needle = (200u32 * 1024).to_le_bytes();
    let forged = 64u32.to_le_bytes();
    let mut patched = 0usize;
    for i in 0..lying_zip.len().saturating_sub(4) {
        if lying_zip[i..i + 4] == needle {
            lying_zip[i..i + 4].copy_from_slice(&forged);
            patched += 1;
        }
    }
    assert!(
        patched >= 1,
        "expected to forge ZIP uncompressed size header"
    );
    let lying_dest = TempDir::new().unwrap();
    let err = stage_dbt_bundle_with_limits(
        &lying_zip,
        Some("lying.zip"),
        &lying_dest.path().join("src"),
        16 * 1024,
        100,
    )
    .unwrap_err();
    assert!(matches!(
        err.into_api_error().code,
        ErrorCode::ByteLimitExceeded | ErrorCode::ValidationError
    ));
    assert!(!lying_dest.path().join("src").exists());

    // 3. Critical #1 (is_queryable = false blocked for non-admin) & Important #6 (trailing SQL -- comment)
    let tmp = TempDir::new().unwrap();
    let csv_path = tmp.path().join("mini.csv");
    std::fs::write(&csv_path, "id,status\n1,paid\n").unwrap();
    let mut table = materialize_uploaded_file(
        &csv_path,
        UploadFormat::Csv,
        &tmp.path().join("parquet"),
        "c1",
        "t1",
        "mini",
    )
    .await
    .unwrap();

    let connector = ConnectorRecord {
        id: "c1".into(),
        name: "local".into(),
        connector_type: "local_file".into(),
        host: None,
        port: None,
        database_name: None,
        schema_name: None,
        username: None,
        password_ciphertext: None,
        password_nonce: None,
        key_id: None,
        tls: false,
        status: "connected".into(),
        last_error: None,
        last_tested_at: None,
        created_by: "u1".into(),
        created_at: "2026-12-22T00:00:00.000Z".into(),
        updated_at: "2026-12-22T00:00:00.000Z".into(),
    };
    let contract = DatasetContractDef {
        columns: vec![ColumnContractDef {
            name: "status".into(),
            expected_type: ContractColumnType::String,
            nullable: false,
            unique: None,
            accepted_values: Some(vec!["paid".into(), r"back\slash".into()]),
            description: None,
        }],
        freshness: None,
    };
    let engine = LocalFileEngine::new();
    let caps = QueryCaps::new(30_000, 50_000, 20_971_520);

    // Trailing -- comment must not swallow `) AS _calma_probe`
    let tables_ok = vec![table.clone()];
    let ctx_ok =
        EngineContext::new(&connector, SecretString::new(""), None).with_tables(&tables_ok);
    let (passed, rows, _, _) = evaluate_sql_contract(
        &engine,
        &ctx_ok,
        SqlDialect::LocalFile,
        "SELECT id, status FROM mini -- trailing comment",
        &contract,
        &caps,
        false,
    )
    .await
    .unwrap();
    assert!(passed);
    assert_eq!(rows, 1);

    // Non-queryable table must be rejected with 403 FORBIDDEN for non-admin (Critical #1)
    table.is_queryable = false;
    let tables_blocked = vec![table];
    let ctx_blocked =
        EngineContext::new(&connector, SecretString::new(""), None).with_tables(&tables_blocked);
    let err = evaluate_sql_contract(
        &engine,
        &ctx_blocked,
        SqlDialect::LocalFile,
        "SELECT id, status FROM mini",
        &contract,
        &caps,
        false,
    )
    .await
    .unwrap_err();
    let api_err = err.into_api_error();
    assert_eq!(api_err.status, 403);
    assert_eq!(api_err.code, ErrorCode::Forbidden);
}

#[tokio::test]
async fn medium_review_fixes_local_path_strict_child_and_unrecognized_dbt_type() {
    use calma_connector::{
        materialize_uploaded_file, EngineContext, LocalFileEngine, SqlDialect, UploadFormat,
    };
    use calma_core::{QueryCaps, SecretString};
    use calma_dbt::evaluate_dbt_model_contract;
    use calma_store::{ConnectorRecord, DbtNodeColumnRecord, DbtNodeRecord};

    // 1. Medium #2: localPath == CALMA_DBT_PROJECTS_ROOT must be rejected (must be strict child)
    let root = TempDir::new().unwrap();
    std::fs::write(root.path().join("dbt_project.yml"), DBT_PROJECT_YML).unwrap();
    let err_self = validate_local_project_dir(Some(root.path()), ".").unwrap_err();
    assert_eq!(err_self.into_api_error().code, ErrorCode::ValidationError);

    // 2. Medium #2: Symlink inside project_a pointing to sibling project_b under same root must be rejected
    let proj_a = root.path().join("proj_a");
    let proj_b = root.path().join("proj_b");
    std::fs::create_dir_all(proj_a.join("models")).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();
    std::fs::write(proj_a.join("dbt_project.yml"), DBT_PROJECT_YML).unwrap();
    std::fs::write(proj_b.join("secret.sql"), b"select 1").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(proj_b.join("secret.sql"), proj_a.join("models/leak.sql")).unwrap();
    #[cfg(unix)]
    {
        let err_cross = validate_local_project_dir(Some(root.path()), "proj_a").unwrap_err();
        assert_eq!(err_cross.into_api_error().code, ErrorCode::ValidationError);
    }

    // 3. Medium #3: Unrecognized dbt data_type (e.g. Array(String), bytea) must not trigger
    // false-positive incompatible_type, while still checking not_null.
    let tmp = TempDir::new().unwrap();
    let csv_path = tmp.path().join("complex.csv");
    std::fs::write(&csv_path, "id,tags\n1,a\n2,b\n").unwrap();
    let table = materialize_uploaded_file(
        &csv_path,
        UploadFormat::Csv,
        &tmp.path().join("parquet"),
        "c1",
        "t1",
        "complex_tbl",
    )
    .await
    .unwrap();
    let connector = ConnectorRecord {
        id: "c1".into(),
        name: "local".into(),
        connector_type: "local_file".into(),
        host: None,
        port: None,
        database_name: None,
        schema_name: None,
        username: None,
        password_ciphertext: None,
        password_nonce: None,
        key_id: None,
        tls: false,
        status: "connected".into(),
        last_error: None,
        last_tested_at: None,
        created_by: "u1".into(),
        created_at: "2026-12-22T00:00:00.000Z".into(),
        updated_at: "2026-12-22T00:00:00.000Z".into(),
    };
    let node = DbtNodeRecord {
        project_id: "p1".into(),
        unique_id: "model.shop.complex_tbl".into(),
        resource_type: DbtResourceType::Model,
        package_name: "shop".into(),
        name: "complex_tbl".into(),
        database_name: None,
        schema_name: String::new(),
        relation_name: "complex_tbl".into(),
        materialization: Some("table".into()),
        description: None,
        tags: vec![],
        contract_enforced: true,
        raw_sql: None,
        compiled_sql: None,
        depends_on: vec![],
        updated_at: "2026-12-22T00:00:00.000Z".into(),
    };
    let cols = vec![
        DbtNodeColumnRecord {
            project_id: "p1".into(),
            unique_id: "model.shop.complex_tbl".into(),
            column_name: "id".into(),
            ordinal: 0,
            data_type: Some("bigint".into()),
            description: None,
            not_null: true,
            is_unique: true,
            accepted_values: None,
        },
        DbtNodeColumnRecord {
            project_id: "p1".into(),
            unique_id: "model.shop.complex_tbl".into(),
            column_name: "tags".into(),
            ordinal: 1,
            // Unrecognized complex type on an integer/string column shouldn't fail type check;
            // here we use `id` with `bytea`? Let's put unrecognized `Array(Int64)` on `id`
            // or `bytea` on `id` -> wait: `tags` is Utf8, so if fallback were String it would
            // pass! Use `id` (Int64) with `data_type: Some("Map(String,Int64)")` so fallback to
            // String WOULD fail with incompatible_type on old code!
            data_type: Some("Array(String)".into()),
            description: None,
            not_null: true,
            is_unique: false,
            accepted_values: None,
        },
    ];
    // Put unrecognized type on `id` (which is Int64 in Parquet) so old fallback-to-String FAILS!
    let mut cols_with_unrecognized_on_int = cols;
    cols_with_unrecognized_on_int[0].data_type = Some("Map(String, Int64)".into());

    let tables = vec![table];
    let ctx = EngineContext::new(&connector, SecretString::new(""), None).with_tables(&tables);
    let engine = LocalFileEngine::new();
    let caps = QueryCaps::new(30_000, 50_000, 20_971_520);

    let (passed, rows, violations, _) = evaluate_dbt_model_contract(
        &engine,
        &ctx,
        SqlDialect::LocalFile,
        &node,
        &cols_with_unrecognized_on_int,
        &caps,
        false,
    )
    .await
    .unwrap();
    assert!(
        passed,
        "unrecognized dbt data_type should skip type check, got violations: {violations:?}"
    );
    assert_eq!(rows, 2);
}

#[test]
fn git_archive_tarball_with_pax_global_header_extracts() {
    let enc = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(enc);
    let comment = b"52 comment=0123456789012345678901234567890123456789\n";
    let mut pax = tar::Header::new_ustar();
    pax.set_entry_type(tar::EntryType::XGlobalHeader);
    pax.set_size(comment.len() as u64);
    pax.set_mode(0o644);
    builder
        .append_data(&mut pax, "pax_global_header", &comment[..])
        .unwrap();
    let yml = b"name: 'shop'\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(yml.len() as u64);
    header.set_mode(0o644);
    builder
        .append_data(&mut header, "dbt_project.yml", &yml[..])
        .unwrap();
    let bytes = builder.into_inner().unwrap().finish().unwrap();

    let dir = TempDir::new().unwrap();
    let info = extract_dbt_bundle(&bytes, Some("p.tar.gz"), &dir.path().join("src")).unwrap();
    assert_eq!(info.file_count, 1);
}

#[test]
fn a_new_bundle_replaces_the_old_files_and_a_failed_move_keeps_them() {
    let parent = TempDir::new().unwrap();
    let dest = parent.path().join("src");
    let old = build_zip(&[
        ("dbt_project.yml", DBT_PROJECT_YML),
        ("models/old.sql", MODEL_SQL),
    ]);
    let new = build_zip(&[
        ("dbt_project.yml", DBT_PROJECT_YML),
        ("models/new.sql", MODEL_SQL),
    ]);
    extract_dbt_bundle(&old, None, &dest).unwrap();

    let staged = stage_dbt_bundle(&new, None, &dest).unwrap();
    assert!(
        dest.join("models/old.sql").is_file(),
        "unpacking changes nothing"
    );
    staged.install(&dest).unwrap();
    assert!(dest.join("models/new.sql").is_file());
    assert!(!dest.join("models/old.sql").exists());

    // The unpacked files are gone after the first move, so a second one fails.
    staged.install(&dest).unwrap_err();
    assert!(dest.join("models/new.sql").is_file());
    drop(staged);
    assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
}
