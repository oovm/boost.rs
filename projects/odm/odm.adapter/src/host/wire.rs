//! Row/value → JSON wire encoding shared by host bindings.
//!
//! JavaScript hosts cannot hold a 64-bit integer exactly in a JSON number, so
//! `i64` values outside `Number.MAX_SAFE_INTEGER` leave as decimal strings.
//! `bytes` / `vector` / `file` values leave as the canonical tagged carriers
//! (`$database`), so octets and float bits never round through text.

use data_model::{DataObject, DataValue as JsonValue};
use odm_types::{Row, Value};

/// `Number.MAX_SAFE_INTEGER`: the largest integer a JSON number can hold exactly.
const JS_MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Encode rows for a host JSON response, keeping `i64` exact.
pub fn rows_to_json(rows: Vec<Row>) -> Vec<JsonValue> {
    rows.into_iter()
        .map(|row| {
            let mut object = DataObject::with_capacity(row.len());
            for (key, value) in row {
                object.insert(key, value_to_json(&value));
            }
            JsonValue::Object(object)
        })
        .collect()
}

/// Encode one value: large `i64` becomes an exact decimal string, payload
/// variants (`bytes` / `vector` / `file`) keep their tagged-object carrier.
pub fn value_to_json(value: &Value) -> JsonValue {
    match value {
        Value::Null => JsonValue::Null,
        Value::Bool(b) => JsonValue::Bool(*b),
        Value::Int(i) => {
            if (-JS_MAX_SAFE_INTEGER..=JS_MAX_SAFE_INTEGER).contains(i) {
                JsonValue::Integer(i128::from(*i))
            }
            else {
                JsonValue::String(i.to_string())
            }
        }
        Value::UInt(u) => {
            if *u <= JS_MAX_SAFE_INTEGER as u64 {
                JsonValue::Integer(i128::from(*u))
            }
            else {
                JsonValue::String(u.to_string())
            }
        }
        Value::Float(f) => {
            // The value model only carries finite `f64`; a non-finite float has
            // no JSON number form and must have been rejected at ingress.
            debug_assert!(f.is_finite(), "VOS `f64` values must be finite");
            JsonValue::Float(*f)
        }
        Value::Str(s) | Value::Decimal(s) | Value::Date(s) | Value::Time(s) | Value::DateTime(s) => JsonValue::String(s.clone()),
        Value::Bytes(octets) => odm_types::tagged_bytes_json(octets),
        Value::Vector(vector) => odm_types::tagged_vector_json(vector),
        Value::File(file) => odm_types::tagged_file_json(file),
        Value::Object(fields) => {
            let mut object = DataObject::with_capacity(fields.len());
            for (key, value) in fields {
                object.insert(key.clone(), value_to_json(value));
            }
            JsonValue::Object(object)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_integers_leave_as_decimal_strings() {
        let row: Row = [("big".to_owned(), Value::Int(i64::MAX))].into_iter().collect();
        let encoded = rows_to_json(vec![row]);
        assert_eq!(encoded[0]["big"], JsonValue::String(i64::MAX.to_string()));
    }

    #[test]
    fn bytes_keep_the_tagged_carrier() {
        let encoded = value_to_json(&Value::Bytes(vec![0x00, 0xff]));
        let expected = data_text_json::data::parse_data(r#"{"$database":"bytes","hex":"00ff"}"#).expect("valid JSON");
        assert_eq!(encoded, expected);
    }
}
