//! Explicit JSON conversion for import/export and host adapters.
//!
//! JSON is not the in-process query contract. These helpers are for a host
//! that deliberately chooses a JSON DTO. Conversion is lossless for the
//! engine's tagged scalar forms and preserves vectors, object references and
//! file descriptors instead of replacing them with an unsupported marker.

use std::collections::BTreeMap;

use database_types::{Value, scalar};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::{EmbedError, Result};

/// Converts named JSON parameters at an explicit adapter boundary.
pub fn params(values: &JsonMap<String, JsonValue>) -> Result<BTreeMap<String, Value>> {
    let mut named = BTreeMap::new();
    for (key, value) in values {
        named.insert(key.clone(), from_value(value)?);
    }
    Ok(named)
}

/// Converts one JSON value, including tagged exact scalars and containers.
pub fn from_value(json: &JsonValue) -> Result<Value> {
    if let Some(tagged) = scalar::tagged_value_from_json(json) {
        return tagged.map_err(|error| EmbedError::UnsupportedValue(error.to_string()));
    }
    match json {
        JsonValue::Null => Ok(Value::Null),
        JsonValue::Bool(inner) => Ok(Value::Bool(*inner)),
        JsonValue::Number(inner) => {
            if let Some(int) = inner.as_i64() {
                return Ok(Value::I64(int));
            }
            if let Some(uint) = inner.as_u64() {
                return Ok(Value::U64(uint));
            }
            inner.as_f64().map(Value::F64).ok_or_else(|| EmbedError::UnsupportedValue(inner.to_string()))
        }
        JsonValue::String(inner) => Ok(Value::Text(inner.clone())),
        JsonValue::Object(inner) if inner.contains_key(scalar::TAGGED_JSON_KEY) => {
            Err(EmbedError::UnsupportedValue(format!("unknown tagged scalar: {inner:?}")))
        }
        JsonValue::Object(inner) => {
            let mut row = BTreeMap::new();
            for (key, value) in inner {
                row.insert(key.clone(), from_value(value)?);
            }
            Ok(Value::Row(row))
        }
        JsonValue::Array(items) => Ok(Value::List(items.iter().map(from_value).collect::<Result<Vec<_>>>()?)),
    }
}

/// Converts one native value to its explicit JSON representation.
pub fn to_value(value: &Value) -> JsonValue {
    if let Some(tagged) = scalar::tagged_value_json(value) {
        return tagged;
    }
    match value {
        Value::Null => JsonValue::Null,
        Value::Bool(inner) => JsonValue::Bool(*inner),
        Value::I64(inner) => json!(inner),
        Value::U64(inner) => json!(inner),
        Value::F64(inner) => json!(inner),
        Value::Text(inner) => JsonValue::String(inner.clone()),
        Value::Row(inner) => {
            let mut object = JsonMap::new();
            for (key, value) in inner {
                object.insert(key.clone(), to_value(value));
            }
            JsonValue::Object(object)
        }
        Value::List(items) => JsonValue::Array(items.iter().map(to_value).collect()),
        // These variants already have tagged representations. The fallthrough
        // is defensive only: never emit a fake "unsupported" success object.
        other => unreachable!("tagged JSON conversion covers {}", other.kind()),
    }
}

/// Converts native rows to JSON row objects for an explicit host DTO.
pub fn rows(rows: &[BTreeMap<String, Value>]) -> Vec<JsonValue> {
    rows.iter().map(row).collect()
}

/// Converts one native row to a JSON object.
pub fn row(row: &BTreeMap<String, Value>) -> JsonValue {
    let mut object = JsonMap::new();
    for (key, value) in row {
        object.insert(key.clone(), to_value(value));
    }
    JsonValue::Object(object)
}
