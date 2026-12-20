//! Data-model support for `core::range::Range`.

use core::range::Range;
use data_model::{DataError, DataObject, DataValue};

/// 将 `Range<usize>` 映射为 `{start, end}` 对象。
pub fn to_data(value: &Range<usize>) -> DataValue {
    let mut object = DataObject::with_capacity(2);
    object.insert("start", DataValue::Integer(value.start as i128));
    object.insert("end", DataValue::Integer(value.end as i128));
    DataValue::Object(object)
}

/// 从 `{start, end}` 对象还原 `Range<usize>`。
pub fn from_data(value: &DataValue) -> Result<Range<usize>, DataError> {
    let start = range_endpoint(value, "start")?;
    let end = range_endpoint(value, "end")?;
    Ok(Range { start, end })
}

fn range_endpoint(value: &DataValue, field: &str) -> Result<usize, DataError> {
    value
        .get(field)
        .and_then(DataValue::as_u128)
        .and_then(|number| usize::try_from(number).ok())
        .ok_or_else(|| DataError::new(format!("range `{field}` must be a non-negative integer")))
}

/// Data-model support for `Option<Range<usize>>`.
pub mod option {
    use super::*;

    /// 将 `Option<Range<usize>>` 映射为 `null` 或 `{start, end}` 对象。
    pub fn to_data(value: &Option<Range<usize>>) -> DataValue {
        match value {
            Some(range) => super::to_data(range),
            None => DataValue::Null,
        }
    }

    /// 从 `null` 或 `{start, end}` 对象还原 `Option<Range<usize>>`。
    pub fn from_data(value: &DataValue) -> Result<Option<Range<usize>>, DataError> {
        match value {
            DataValue::Null => Ok(None),
            other => super::from_data(other).map(Some),
        }
    }
}
