//! Explicit JSON conversion for import/export and host adapters.
//!
//! JSON is not the in-process query contract. These helpers are for a host
//! that deliberately chooses a JSON DTO. Conversion is lossless for the
//! engine's tagged scalar forms and preserves vectors, object references and
//! file descriptors instead of replacing them with an unsupported marker.

use std::collections::BTreeMap;

use data_model::{DataObject, DataValue};
use database_types::{Value, scalar};

use crate::{EmbedError, Result};

/// Converts named JSON parameters at an explicit adapter boundary.
pub fn params(values: &DataObject) -> Result<BTreeMap<String, Value>> {
    let mut named = BTreeMap::new();
    for (key, value) in values.iter() {
        named.insert(key.to_owned(), from_value(value)?);
    }
    Ok(named)
}

/// Converts one JSON value, including tagged exact scalars and containers.
pub fn from_value(json: &DataValue) -> Result<Value> {
    if let Some(tagged) = scalar::tagged_value_from_json(json) {
        return tagged.map_err(|error| EmbedError::UnsupportedValue(error.to_string()));
    }
    match json {
        DataValue::Null => Ok(Value::Null),
        DataValue::Bool(inner) => Ok(Value::Bool(*inner)),
        DataValue::Integer(inner) => {
            if let Ok(int) = i64::try_from(*inner) {
                return Ok(Value::I64(int));
            }
            if let Ok(uint) = u64::try_from(*inner) {
                return Ok(Value::U64(uint));
            }
            Ok(Value::F64(*inner as f64))
        }
        DataValue::Unsigned(inner) => u64::try_from(*inner).map(Value::U64).map_err(|_| EmbedError::UnsupportedValue(inner.to_string())),
        DataValue::Float(inner) => Ok(Value::F64(*inner)),
        DataValue::String(inner) => Ok(Value::Text(inner.clone())),
        DataValue::Object(inner) if inner.contains_key(scalar::TAGGED_JSON_KEY) => {
            Err(EmbedError::UnsupportedValue(format!("unknown tagged scalar: {inner:?}")))
        }
        DataValue::Object(inner) => {
            let mut row = BTreeMap::new();
            for (key, value) in inner.iter() {
                row.insert(key.to_owned(), from_value(value)?);
            }
            Ok(Value::Row(row))
        }
        DataValue::Array(items) => Ok(Value::List(items.iter().map(from_value).collect::<Result<Vec<_>>>()?)),
    }
}

/// Converts one native value to its explicit JSON representation.
pub fn to_value(value: &Value) -> DataValue {
    if let Some(tagged) = scalar::tagged_value_json(value) {
        return tagged;
    }
    match value {
        Value::Null => DataValue::Null,
        Value::Bool(inner) => DataValue::Bool(*inner),
        Value::I64(inner) => DataValue::from(*inner),
        Value::U64(inner) => DataValue::from(*inner),
        Value::F64(inner) => DataValue::from(*inner),
        Value::Text(inner) => DataValue::String(inner.clone()),
        Value::Row(inner) => DataValue::Object(inner.iter().map(|(key, value)| (key.clone(), to_value(value))).collect()),
        Value::List(items) => DataValue::Array(items.iter().map(to_value).collect()),
        // These variants already have tagged representations. The fallthrough
        // is defensive only: never emit a fake "unsupported" success object.
        other => unreachable!("tagged JSON conversion covers {}", other.kind()),
    }
}

/// Converts native rows to JSON row objects for an explicit host DTO.
pub fn rows(rows: &[BTreeMap<String, Value>]) -> Vec<DataValue> {
    rows.iter().map(row).collect()
}

/// Converts one native row to a JSON object.
pub fn row(row: &BTreeMap<String, Value>) -> DataValue {
    DataValue::Object(row.iter().map(|(key, value)| (key.clone(), to_value(value))).collect())
}
