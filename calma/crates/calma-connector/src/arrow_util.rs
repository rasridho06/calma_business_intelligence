//! Shared Arrow `RecordBatch` to JSON conversion with streaming row/byte caps.
//!
//! Used by both the ClickHouse `ArrowStream` engine (`FR-7`, `FR-9`) and the
//! DataFusion `local_file` engine (`FR-8`, `FR-9`) so Arrow value decoding and
//! cap enforcement live in one place.

use arrow::array::{
    Array, BooleanArray, Float32Array, Float64Array, Int16Array, Int32Array, Int64Array, Int8Array,
    LargeStringArray, StringArray, StringViewArray, UInt16Array, UInt32Array, UInt64Array,
    UInt8Array,
};
use arrow::datatypes::{DataType, Schema};
use arrow::record_batch::RecordBatch;
use arrow::util::display::{ArrayFormatter, FormatOptions};
use calma_core::QueryCaps;
use serde_json::Value;

use crate::error::{EngineError, EngineResult};
use crate::postgres::serialized_row_bytes;

/// Extract `(column_name, arrow_type)` pairs from an Arrow [`Schema`].
pub fn schema_to_columns(schema: &Schema) -> Vec<(String, String)> {
    schema
        .fields()
        .iter()
        .map(|field| (field.name().clone(), format!("{}", field.data_type())))
        .collect()
}

/// Append rows from a [`RecordBatch`] into `rows`, enforcing `caps.max_rows`
/// and `caps.max_bytes` incrementally as each row is materialized (`NFR-4`,
/// `EC-5`).
pub fn append_batch_rows(
    batch: &RecordBatch,
    caps: &QueryCaps,
    rows: &mut Vec<Vec<Value>>,
    total_bytes: &mut u64,
    truncated: &mut bool,
) -> EngineResult<()> {
    let num_rows = batch.num_rows();
    let num_cols = batch.num_columns();
    if num_rows == 0 {
        return Ok(());
    }

    let format_options = FormatOptions::default();
    let mut formatters: Vec<Option<ArrayFormatter<'_>>> = Vec::with_capacity(num_cols);
    for col_idx in 0..num_cols {
        let array = batch.column(col_idx).as_ref();
        let needs_formatter = !matches!(
            array.data_type(),
            DataType::Boolean
                | DataType::Int8
                | DataType::Int16
                | DataType::Int32
                | DataType::Int64
                | DataType::UInt8
                | DataType::UInt16
                | DataType::UInt32
                | DataType::UInt64
                | DataType::Float32
                | DataType::Float64
                | DataType::Utf8
                | DataType::LargeUtf8
                | DataType::Utf8View
                | DataType::Null
        );
        if needs_formatter {
            let formatter = ArrayFormatter::try_new(array, &format_options).map_err(|e| {
                EngineError::Upstream(format!("failed to format Arrow column: {e}"))
            })?;
            formatters.push(Some(formatter));
        } else {
            formatters.push(None);
        }
    }

    for row_idx in 0..num_rows {
        if rows.len() as u64 >= caps.max_rows {
            *truncated = true;
            return Ok(());
        }

        let mut row = Vec::with_capacity(num_cols);
        for (col_idx, formatter) in formatters.iter().enumerate() {
            let array = batch.column(col_idx).as_ref();
            row.push(arrow_cell_to_json(array, formatter.as_ref(), row_idx));
        }

        *total_bytes = total_bytes.saturating_add(serialized_row_bytes(&row));
        if *total_bytes > caps.max_bytes {
            return Err(EngineError::ByteLimitExceeded);
        }

        rows.push(row);
    }

    Ok(())
}

/// Convert a single cell of an Arrow array into [`serde_json::Value`].
fn arrow_cell_to_json(
    array: &dyn Array,
    formatter: Option<&ArrayFormatter<'_>>,
    row_idx: usize,
) -> Value {
    if array.is_null(row_idx) {
        return Value::Null;
    }

    match array.data_type() {
        DataType::Null => Value::Null,
        DataType::Boolean => array
            .as_any()
            .downcast_ref::<BooleanArray>()
            .map(|a| Value::Bool(a.value(row_idx)))
            .unwrap_or(Value::Null),
        DataType::Int8 => array
            .as_any()
            .downcast_ref::<Int8Array>()
            .map(|a| Value::from(a.value(row_idx)))
            .unwrap_or(Value::Null),
        DataType::Int16 => array
            .as_any()
            .downcast_ref::<Int16Array>()
            .map(|a| Value::from(a.value(row_idx)))
            .unwrap_or(Value::Null),
        DataType::Int32 => array
            .as_any()
            .downcast_ref::<Int32Array>()
            .map(|a| Value::from(a.value(row_idx)))
            .unwrap_or(Value::Null),
        DataType::Int64 => array
            .as_any()
            .downcast_ref::<Int64Array>()
            .map(|a| Value::from(a.value(row_idx)))
            .unwrap_or(Value::Null),
        DataType::UInt8 => array
            .as_any()
            .downcast_ref::<UInt8Array>()
            .map(|a| Value::from(a.value(row_idx)))
            .unwrap_or(Value::Null),
        DataType::UInt16 => array
            .as_any()
            .downcast_ref::<UInt16Array>()
            .map(|a| Value::from(a.value(row_idx)))
            .unwrap_or(Value::Null),
        DataType::UInt32 => array
            .as_any()
            .downcast_ref::<UInt32Array>()
            .map(|a| Value::from(a.value(row_idx)))
            .unwrap_or(Value::Null),
        DataType::UInt64 => array
            .as_any()
            .downcast_ref::<UInt64Array>()
            .map(|a| Value::from(a.value(row_idx)))
            .unwrap_or(Value::Null),
        DataType::Float32 => array
            .as_any()
            .downcast_ref::<Float32Array>()
            .and_then(|a| serde_json::Number::from_f64(f64::from(a.value(row_idx))))
            .map(Value::Number)
            .unwrap_or(Value::Null),
        DataType::Float64 => array
            .as_any()
            .downcast_ref::<Float64Array>()
            .and_then(|a| serde_json::Number::from_f64(a.value(row_idx)))
            .map(Value::Number)
            .unwrap_or(Value::Null),
        DataType::Utf8 => array
            .as_any()
            .downcast_ref::<StringArray>()
            .map(|a| Value::String(a.value(row_idx).to_string()))
            .unwrap_or(Value::Null),
        DataType::LargeUtf8 => array
            .as_any()
            .downcast_ref::<LargeStringArray>()
            .map(|a| Value::String(a.value(row_idx).to_string()))
            .unwrap_or(Value::Null),
        DataType::Utf8View => array
            .as_any()
            .downcast_ref::<StringViewArray>()
            .map(|a| Value::String(a.value(row_idx).to_string()))
            .unwrap_or(Value::Null),
        _ => formatter
            .map(|f| Value::String(f.value(row_idx).to_string()))
            .unwrap_or(Value::Null),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow::datatypes::{DataType, Field, Schema};

    use super::*;

    #[test]
    fn append_batch_rows_enforces_max_rows_and_marks_truncated() {
        let schema = Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new("name", DataType::Utf8, true),
        ]));
        let batch = RecordBatch::try_new(
            schema,
            vec![
                Arc::new(Int64Array::from(vec![1, 2, 3])),
                Arc::new(StringArray::from(vec![Some("a"), None, Some("c")])),
            ],
        )
        .expect("batch");

        let caps = QueryCaps::new(5_000, 2, 1024 * 1024);
        let mut rows = Vec::new();
        let mut total_bytes = 0;
        let mut truncated = false;

        append_batch_rows(&batch, &caps, &mut rows, &mut total_bytes, &mut truncated)
            .expect("should truncate cleanly");

        assert!(truncated);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], vec![Value::from(1), Value::String("a".into())]);
        assert_eq!(rows[1], vec![Value::from(2), Value::Null]);
    }

    #[test]
    fn append_batch_rows_aborts_on_byte_limit() {
        let schema = Arc::new(Schema::new(vec![Field::new(
            "payload",
            DataType::Utf8,
            false,
        )]));
        let batch = RecordBatch::try_new(
            schema,
            vec![Arc::new(StringArray::from(vec!["x".repeat(200)]))],
        )
        .expect("batch");

        let caps = QueryCaps::new(5_000, 100, 50);
        let mut rows = Vec::new();
        let mut total_bytes = 0;
        let mut truncated = false;

        let err = append_batch_rows(&batch, &caps, &mut rows, &mut total_bytes, &mut truncated)
            .expect_err("must breach byte cap");
        assert_eq!(err, EngineError::ByteLimitExceeded);
    }
}
