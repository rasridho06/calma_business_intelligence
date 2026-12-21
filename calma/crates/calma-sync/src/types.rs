//! PostgreSQL -> Apache Arrow -> ClickHouse type mapper (`FR-11`, `FR-13`).

use std::collections::HashSet;

use arrow::datatypes::{DataType, TimeUnit};

use crate::error::{SyncError, UnsupportedColumn};

/// Source column metadata introspected from PostgreSQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgSourceColumn {
    pub name: String,
    pub udt_name: String,
    pub format_type: String,
    pub precision: Option<i32>,
    pub scale: Option<i32>,
    pub nullable: bool,
    pub has_default: bool,
}

/// Mapped column representation across PostgreSQL, Arrow, and ClickHouse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedColumn {
    pub name: String,
    pub pg_type: String,
    pub arrow_type: DataType,
    pub clickhouse_type: String,
    pub nullable: bool,
    pub has_default: bool,
    pub is_unconstrained_numeric: bool,
}

/// Map PostgreSQL columns directly to Arrow and ClickHouse types, skipping any
/// column names listed in `exclude`.
///
/// Nullability is mapped verbatim (`Nullable(T)` when `nullable` is true);
/// primary-key non-null enforcement happens in `build_create_table_ddl`.
pub fn map_pg_columns(
    columns: &[PgSourceColumn],
    exclude: &[String],
) -> Result<Vec<MappedColumn>, SyncError> {
    let excluded: HashSet<&str> = exclude.iter().map(String::as_str).collect();
    let mut mapped = Vec::with_capacity(columns.len());
    let mut unsupported = Vec::new();

    for col in columns {
        if excluded.contains(col.name.as_str()) {
            continue;
        }

        let display_pg_type = if col.format_type.trim().is_empty() {
            col.udt_name.clone()
        } else {
            col.format_type.trim().to_string()
        };

        let udt = col.udt_name.to_ascii_lowercase();
        let (arrow_type, ch_base, is_unconstrained_numeric) = match udt.as_str() {
            "bool" => (DataType::Boolean, "Bool".to_string(), false),
            "int2" => (DataType::Int16, "Int16".to_string(), false),
            "int4" => (DataType::Int32, "Int32".to_string(), false),
            "int8" => (DataType::Int64, "Int64".to_string(), false),
            "float4" => (DataType::Float32, "Float32".to_string(), false),
            "float8" => (DataType::Float64, "Float64".to_string(), false),
            "numeric" => match col.precision {
                None => (DataType::Utf8, "String".to_string(), true),
                Some(p) => {
                    let s = col.scale.unwrap_or(0);
                    if (1..=38).contains(&p) && (0..=p).contains(&s) {
                        (
                            DataType::Decimal128(p as u8, s as i8),
                            format!("Decimal({p}, {s})"),
                            false,
                        )
                    } else if (39..=76).contains(&p) && (0..=p).contains(&s) {
                        (
                            DataType::Decimal256(p as u8, s as i8),
                            format!("Decimal({p}, {s})"),
                            false,
                        )
                    } else {
                        unsupported.push(UnsupportedColumn {
                            name: col.name.clone(),
                            pg_type: display_pg_type,
                        });
                        continue;
                    }
                }
            },
            "text" | "varchar" | "bpchar" | "uuid" | "json" | "jsonb" => {
                (DataType::Utf8, "String".to_string(), false)
            }
            "date" => (DataType::Date32, "Date32".to_string(), false),
            "timestamp" | "timestamptz" => (
                DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                "DateTime64(6, 'UTC')".to_string(),
                false,
            ),
            _ => {
                unsupported.push(UnsupportedColumn {
                    name: col.name.clone(),
                    pg_type: display_pg_type,
                });
                continue;
            }
        };

        let clickhouse_type = if col.nullable {
            format!("Nullable({ch_base})")
        } else {
            ch_base
        };

        mapped.push(MappedColumn {
            name: col.name.clone(),
            pg_type: display_pg_type,
            arrow_type,
            clickhouse_type,
            nullable: col.nullable,
            has_default: col.has_default,
            is_unconstrained_numeric,
        });
    }

    if !unsupported.is_empty() {
        return Err(SyncError::UnsupportedColumns(unsupported));
    }

    Ok(mapped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::datatypes::TimeUnit;
    use calma_core::{ApiError, ErrorCode};

    fn col(
        name: &str,
        udt_name: &str,
        format_type: &str,
        precision: Option<i32>,
        scale: Option<i32>,
        nullable: bool,
    ) -> PgSourceColumn {
        PgSourceColumn {
            name: name.to_string(),
            udt_name: udt_name.to_string(),
            format_type: format_type.to_string(),
            precision,
            scale,
            nullable,
            has_default: false,
        }
    }

    #[test]
    fn maps_all_core_pg_types_accurately() {
        let cols = vec![
            col("flag", "bool", "boolean", None, None, false),
            col("small_n", "int2", "smallint", None, None, false),
            col("int_n", "int4", "integer", None, None, false),
            col("big_n", "int8", "bigint", None, None, false),
            col("f32", "float4", "real", None, None, false),
            col("f64", "float8", "double precision", None, None, false),
            col(
                "price",
                "numeric",
                "numeric(10,2)",
                Some(10),
                Some(2),
                false,
            ),
            col(
                "huge_dec",
                "numeric",
                "numeric(50,4)",
                Some(50),
                Some(4),
                false,
            ),
            col(
                "prec_only",
                "numeric",
                "numeric(12,0)",
                Some(12),
                None,
                false,
            ),
            col("raw_num", "numeric", "numeric", None, None, false),
            col("txt", "text", "text", None, None, false),
            col("vc", "varchar", "character varying(64)", None, None, false),
            col("ch", "bpchar", "character(4)", None, None, false),
            col("uid", "uuid", "uuid", None, None, false),
            col("payload_j", "json", "json", None, None, false),
            col("payload_jb", "jsonb", "jsonb", None, None, false),
            col("d", "date", "date", None, None, false),
            col(
                "ts",
                "timestamp",
                "timestamp without time zone",
                None,
                None,
                false,
            ),
            col(
                "tstz",
                "timestamptz",
                "timestamp with time zone",
                None,
                None,
                false,
            ),
        ];

        let mapped = map_pg_columns(&cols, &[]).expect("core types should map");
        assert_eq!(mapped.len(), cols.len());

        assert_eq!(mapped[0].arrow_type, DataType::Boolean);
        assert!(
            mapped[0].clickhouse_type == "Bool" || mapped[0].clickhouse_type == "Boolean",
            "unexpected bool clickhouse type: {}",
            mapped[0].clickhouse_type
        );
        assert_eq!(
            (&mapped[1].arrow_type, mapped[1].clickhouse_type.as_str()),
            (&DataType::Int16, "Int16")
        );
        assert_eq!(
            (&mapped[2].arrow_type, mapped[2].clickhouse_type.as_str()),
            (&DataType::Int32, "Int32")
        );
        assert_eq!(
            (&mapped[3].arrow_type, mapped[3].clickhouse_type.as_str()),
            (&DataType::Int64, "Int64")
        );
        assert_eq!(
            (&mapped[4].arrow_type, mapped[4].clickhouse_type.as_str()),
            (&DataType::Float32, "Float32")
        );
        assert_eq!(
            (&mapped[5].arrow_type, mapped[5].clickhouse_type.as_str()),
            (&DataType::Float64, "Float64")
        );
        assert_eq!(
            (
                &mapped[6].arrow_type,
                mapped[6].clickhouse_type.as_str(),
                mapped[6].is_unconstrained_numeric
            ),
            (&DataType::Decimal128(10, 2), "Decimal(10, 2)", false)
        );
        assert_eq!(
            (
                &mapped[7].arrow_type,
                mapped[7].clickhouse_type.as_str(),
                mapped[7].is_unconstrained_numeric
            ),
            (&DataType::Decimal256(50, 4), "Decimal(50, 4)", false)
        );
        assert_eq!(
            (
                &mapped[8].arrow_type,
                mapped[8].clickhouse_type.as_str(),
                mapped[8].is_unconstrained_numeric
            ),
            (&DataType::Decimal128(12, 0), "Decimal(12, 0)", false)
        );
        assert_eq!(
            (
                &mapped[9].arrow_type,
                mapped[9].clickhouse_type.as_str(),
                mapped[9].is_unconstrained_numeric
            ),
            (&DataType::Utf8, "String", true)
        );
        for m in &mapped[10..16] {
            assert_eq!(m.arrow_type, DataType::Utf8);
            assert_eq!(m.clickhouse_type, "String");
        }
        assert_eq!(
            (&mapped[16].arrow_type, mapped[16].clickhouse_type.as_str()),
            (&DataType::Date32, "Date32")
        );
        for m in &mapped[17..19] {
            assert_eq!(
                m.arrow_type,
                DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
            );
            assert_eq!(m.clickhouse_type, "DateTime64(6, 'UTC')");
        }
    }

    #[test]
    fn nullable_columns_wrap_clickhouse_type_in_nullable() {
        let cols = vec![
            col("id", "int8", "bigint", None, None, false),
            col("note", "text", "text", None, None, true),
            col(
                "amount",
                "numeric",
                "numeric(10,2)",
                Some(10),
                Some(2),
                true,
            ),
            col("unconstrained", "numeric", "numeric", None, None, true),
            col(
                "updated_at",
                "timestamptz",
                "timestamp with time zone",
                None,
                None,
                true,
            ),
        ];

        let mapped = map_pg_columns(&cols, &[]).expect("should map");
        assert_eq!(mapped[0].clickhouse_type, "Int64");
        assert_eq!(mapped[1].clickhouse_type, "Nullable(String)");
        assert_eq!(mapped[2].clickhouse_type, "Nullable(Decimal(10, 2))");
        assert_eq!(mapped[3].clickhouse_type, "Nullable(String)");
        assert!(mapped[3].is_unconstrained_numeric);
        assert_eq!(mapped[4].clickhouse_type, "Nullable(DateTime64(6, 'UTC'))");
    }

    #[test]
    fn rejects_unsupported_types_and_lists_exact_column_names() {
        let cols = vec![
            col("id", "int8", "bigint", None, None, false),
            col("tags", "_int4", "integer[]", None, None, true),
            col("span", "int4range", "int4range", None, None, true),
            col("dur", "interval", "interval", None, None, true),
            col("blob", "bytea", "bytea", None, None, true),
            col("status", "order_status", "order_status", None, None, false),
            col(
                "too_wide",
                "numeric",
                "numeric(80,2)",
                Some(80),
                Some(2),
                false,
            ),
        ];

        let err = map_pg_columns(&cols, &[]).expect_err("unsupported types must fail");
        match &err {
            SyncError::UnsupportedColumns(bad) => {
                let names: Vec<&str> = bad.iter().map(|c| c.name.as_str()).collect();
                assert_eq!(
                    names,
                    vec!["tags", "span", "dur", "blob", "status", "too_wide"]
                );
            }
            other => panic!("expected UnsupportedColumns, got {other:?}"),
        }

        let api_err: ApiError = err.into();
        assert_eq!(api_err.status, 400);
        assert_eq!(api_err.code, ErrorCode::ValidationError);
        for name in ["tags", "span", "dur", "blob", "status", "too_wide"] {
            assert!(
                api_err.message.contains(name),
                "missing column name {name} in {}",
                api_err.message
            );
        }

        let exclude = vec![
            "tags".to_string(),
            "span".to_string(),
            "dur".to_string(),
            "blob".to_string(),
            "status".to_string(),
            "too_wide".to_string(),
        ];
        let mapped = map_pg_columns(&cols, &exclude).expect("excluded unsupported cols must pass");
        assert_eq!(mapped.len(), 1);
        assert_eq!(mapped[0].name, "id");
    }
}
