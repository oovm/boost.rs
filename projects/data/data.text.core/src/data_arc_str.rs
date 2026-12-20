//! Data-model support for `std::sync::Arc<str>`.

use data_model::{DataError, DataValue};
use std::sync::Arc;

/// 将 `Arc<str>` 映射为字符串值。
pub fn to_data(value: &Arc<str>) -> DataValue {
    DataValue::String(value.to_string())
}

/// 从字符串值还原 `Arc<str>`。
pub fn from_data(value: &DataValue) -> Result<Arc<str>, DataError> {
    value
        .as_str()
        .map(Arc::from)
        .ok_or_else(|| DataError::new(format!("expected string, found {}", value.kind())))
}
