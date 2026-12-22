//! RFC 8785 JSON Canonicalization Scheme (JCS) and SHA-256 content addressing (`FR-17`, `AC-12`).

use std::cmp::Ordering;

use calma_store::{AssetBlobRecord, AssetKind};
use serde_json::Value;

use crate::error::BiError;
use crate::models::AssetPayload;

/// Compares two strings by UTF-16 code unit order as required by RFC 8785 Section 3.2.3.
pub fn cmp_utf16(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Computes lowercase hex-encoded SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Formats a finite `f64` according to RFC 8785 Section 3.2.2.3 (ECMA-262 Number::toString).
fn format_jcs_f64(f: f64) -> Result<String, BiError> {
    if !f.is_finite() {
        return Err(BiError::Validation(
            "non-finite floating-point number is not allowed in canonical JSON".into(),
        ));
    }
    if f == 0.0 {
        return Ok("0".to_string());
    }

    let neg = f.is_sign_negative();
    let abs = f.abs();
    let sci = format!("{abs:e}");
    let (mantissa, exp_str) = sci
        .split_once('e')
        .ok_or_else(|| BiError::Validation(format!("unexpected float format: {sci}")))?;
    let exp: i32 = exp_str
        .parse()
        .map_err(|e| BiError::Validation(format!("invalid float exponent '{exp_str}': {e}")))?;

    let mut digits = String::with_capacity(mantissa.len());
    for ch in mantissa.chars() {
        if ch != '.' {
            digits.push(ch);
        }
    }
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }

    let k = digits.len() as i32;
    let n = exp + 1;

    let mut out = String::with_capacity(digits.len() + 8);
    if neg {
        out.push('-');
    }

    if k <= n && n <= 21 {
        out.push_str(&digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n <= 21 {
        let split = n as usize;
        out.push_str(&digits[..split]);
        out.push('.');
        out.push_str(&digits[split..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        let e = n - 1;
        if k == 1 {
            out.push_str(&digits);
        } else {
            out.push_str(&digits[..1]);
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if e >= 0 { '+' } else { '-' });
        out.push_str(&e.unsigned_abs().to_string());
    }

    Ok(out)
}

fn write_jcs_value(value: &Value, out: &mut String) -> Result<(), BiError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else if let Some(f) = n.as_f64() {
                out.push_str(&format_jcs_f64(f)?);
            } else {
                return Err(BiError::Validation(format!(
                    "unsupported numeric value in canonical JSON: {n}"
                )));
            }
        }
        Value::String(s) => {
            let escaped = serde_json::to_string(s)
                .map_err(|e| BiError::Validation(format!("failed to encode string: {e}")))?;
            out.push_str(&escaped);
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs_value(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|a, b| cmp_utf16(a.0, b.0));

            out.push('{');
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let key_json = serde_json::to_string(k)
                    .map_err(|e| BiError::Validation(format!("failed to encode key: {e}")))?;
                out.push_str(&key_json);
                out.push(':');
                write_jcs_value(v, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// Serializes a JSON value using RFC 8785 JCS rules:
/// - UTF-16 code-unit key ordering
/// - No insignificant whitespace
/// - Rejects non-finite floats
/// - Normalizes `-0.0` to `0` and formats numbers per ECMA-262
pub fn to_jcs_string(value: &Value) -> Result<String, BiError> {
    let mut out = String::new();
    write_jcs_value(value, &mut out)?;
    Ok(out)
}

/// Validates, normalizes (sorting `DashboardDef.layout` by `chartId` and `filters` by `id`),
/// canonicalizes with RFC 8785 JCS, and SHA-256 hashes a BI asset payload.
pub fn canonicalize_asset(
    asset_type: AssetKind,
    raw_payload: &Value,
) -> Result<(AssetPayload, AssetBlobRecord), BiError> {
    let parsed = AssetPayload::from_raw(asset_type, raw_payload)?;
    let normalized = parsed.validate_and_normalize()?;
    let canonical_json = to_jcs_string(&normalized.json_value)?;
    let hash = sha256_hex(canonical_json.as_bytes());
    Ok((
        normalized.payload,
        AssetBlobRecord {
            hash,
            asset_type,
            canonical_json,
        },
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn jcs_sorts_keys_by_utf16_code_units_not_utf8() {
        // U+1F600 (emoji) encodes as UTF-16 surrogate pair [0xD83D, 0xDE00].
        // U+FB33 (Hebrew letter dalet with dagesh) encodes as UTF-16 [0xFB33].
        // In UTF-8, U+FB33 (0xEF...) sorts BEFORE U+1F600 (0xF0...).
        // In UTF-16 (RFC 8785), 0xD83D < 0xFB33 so U+1F600 MUST sort BEFORE U+FB33.
        let value = json!({
            "\u{fb33}": "hebrew",
            "\u{1f600}": "emoji",
            "b": 2,
            "a": 1,
        });
        let out = to_jcs_string(&value).expect("jcs");
        assert_eq!(
            out,
            "{\"a\":1,\"b\":2,\"\u{1f600}\":\"emoji\",\"\u{fb33}\":\"hebrew\"}"
        );
    }

    #[test]
    fn jcs_normalizes_negative_zero_and_ecma_numbers() {
        let neg_zero = Value::from(-0.0_f64);
        assert_eq!(to_jcs_string(&neg_zero).expect("neg zero"), "0");

        let obj = json!({
            "intFloat": 1.0_f64,
            "tiny": 1e-7_f64,
            "small": 1e-6_f64,
            "huge": 1e21_f64,
            "twenty": 1e20_f64,
        });
        assert_eq!(
            to_jcs_string(&obj).expect("numbers"),
            r#"{"huge":1e+21,"intFloat":1,"small":0.000001,"tiny":1e-7,"twenty":100000000000000000000}"#
        );
    }

    #[test]
    fn dashboard_canonicalization_is_invariant_to_layout_and_filter_reorder() {
        let raw_ab = json!({
            "title": "Sales",
            "layout": [
                { "chartId": "chart-a", "x": 0, "y": 0, "w": 6, "h": 4 },
                { "chartId": "chart-b", "x": 6, "y": 0, "w": 6, "h": 4 }
            ],
            "filters": [
                { "id": "f-region", "column": "region", "operator": "eq", "defaultValue": "TH" },
                { "id": "f-date", "column": "order_date", "operator": "gte" }
            ]
        });
        let raw_ba = json!({
            "title": "Sales",
            "layout": [
                { "chartId": "chart-b", "x": 6, "y": 0, "w": 6, "h": 4 },
                { "chartId": "chart-a", "x": 0, "y": 0, "w": 6, "h": 4 }
            ],
            "filters": [
                { "id": "f-date", "column": "order_date", "operator": "gte" },
                { "id": "f-region", "column": "region", "operator": "eq", "defaultValue": "TH" }
            ]
        });

        let (_, blob_ab) = canonicalize_asset(AssetKind::Dashboard, &raw_ab).expect("ab");
        let (_, blob_ba) = canonicalize_asset(AssetKind::Dashboard, &raw_ba).expect("ba");

        assert_eq!(blob_ab.canonical_json, blob_ba.canonical_json);
        assert_eq!(blob_ab.hash, blob_ba.hash);
        assert_eq!(blob_ab.hash.len(), 64);
    }

    #[test]
    fn dashboard_canonicalization_rejects_duplicate_chart_id_and_filter_id() {
        let dup_chart = json!({
            "title": "Sales",
            "layout": [
                { "chartId": "chart-a", "x": 0, "y": 0, "w": 6, "h": 4 },
                { "chartId": "chart-a", "x": 6, "y": 0, "w": 6, "h": 4 }
            ],
            "filters": []
        });
        assert!(matches!(
            canonicalize_asset(AssetKind::Dashboard, &dup_chart),
            Err(BiError::Validation(_))
        ));

        let dup_filter = json!({
            "title": "Sales",
            "layout": [],
            "filters": [
                { "id": "f1", "column": "region", "operator": "eq" },
                { "id": "f1", "column": "country", "operator": "eq" }
            ]
        });
        assert!(matches!(
            canonicalize_asset(AssetKind::Dashboard, &dup_filter),
            Err(BiError::Validation(_))
        ));
    }
}
