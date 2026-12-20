//! 基于 `data-model` 的 VON 读写适配。

use std::collections::BTreeMap;

use data_model::{DataError, DataObject, DataValue, FromData, ToData};

use crate::{VonParser, VonValue};

/// 解析 VON 文本为格式无关数据值。
pub fn parse_data(source: &str) -> Result<DataValue, DataError> {
    let value = VonParser::parse(source).map_err(|error| DataError::new(error.to_string()))?;
    Ok(von_value_to_data(&value))
}

/// 解析 VON 文本并映射为 Rust 类型。
pub fn from_str_data<T: FromData>(source: &str) -> Result<T, DataError> {
    let value = parse_data(source)?;
    T::from_data(&value)
}

/// 将 `VonValue` 转为数据值。
pub fn von_value_to_data(value: &VonValue) -> DataValue {
    match value {
        VonValue::Null => DataValue::Null,
        VonValue::Bool(flag) => DataValue::Bool(*flag),
        VonValue::Number(number) => DataValue::Integer(i128::from(*number)),
        VonValue::String(text) => DataValue::String(text.clone()),
        VonValue::Array(items) => DataValue::Array(items.iter().map(von_value_to_data).collect()),
        VonValue::Object(entries) => {
            let mut object = DataObject::with_capacity(entries.len());
            for (key, item) in entries {
                object.insert(key.clone(), von_value_to_data(item));
            }
            DataValue::Object(object)
        }
    }
}

/// 将数据值转为 `VonValue`；VON 只支持 `i64` 整数，拒绝浮点与越界整数。
pub fn von_value_from_data(value: &DataValue) -> Result<VonValue, DataError> {
    match value {
        DataValue::Null => Ok(VonValue::Null),
        DataValue::Bool(flag) => Ok(VonValue::Bool(*flag)),
        DataValue::Integer(number) => {
            let number = i64::try_from(*number).map_err(|_| DataError::new("VON 不支持超过 i64 范围的整数"))?;
            Ok(VonValue::Number(number))
        }
        DataValue::Unsigned(number) => {
            let number = i64::try_from(*number).map_err(|_| DataError::new("VON 不支持超过 i64 范围的整数"))?;
            Ok(VonValue::Number(number))
        }
        DataValue::Float(_) => Err(DataError::new("VON 不支持浮点数")),
        DataValue::String(text) => Ok(VonValue::String(text.clone())),
        DataValue::Array(items) => {
            let mut values = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                values.push(von_value_from_data(item).map_err(|error| error.index(index))?);
            }
            Ok(VonValue::Array(values))
        }
        DataValue::Object(object) => {
            let mut entries = BTreeMap::new();
            for (key, item) in object.iter() {
                entries.insert(key.to_owned(), von_value_from_data(item).map_err(|error| error.field(key))?);
            }
            Ok(VonValue::Object(entries))
        }
    }
}

/// 将数据值序列化为紧凑 VON 文本。
pub fn to_string_data<T: ToData + ?Sized>(value: &T) -> Result<String, DataError> {
    let value = von_value_from_data(&value.to_data())?;
    Ok(crate::format::format_value(&value, None, 0))
}

/// 将数据值序列化为两空格缩进的 VON 文本。
pub fn to_string_indented_data<T: ToData + ?Sized>(value: &T) -> Result<String, DataError> {
    let value = von_value_from_data(&value.to_data())?;
    Ok(crate::format::format_value(&value, Some(2), 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, ToData, FromData)]
    #[serde(deny_unknown_fields)]
    struct Sample {
        name: String,
        count: i64,
    }

    #[test]
    fn parses_and_serializes_through_data_model() {
        let value: Sample = from_str_data("{ name: \"demo\", count: 3 }").expect("parse sample");
        assert_eq!(value, Sample { name: "demo".into(), count: 3 });
        let text = to_string_indented_data(&value).expect("serialize sample");
        assert!(text.contains("name: \"demo\""));
        assert!(text.contains("count: 3"));
    }

    #[test]
    fn rejects_floats_and_large_unsigned() {
        assert!(von_value_from_data(&DataValue::Float(1.5)).is_err());
        assert!(von_value_from_data(&DataValue::Unsigned(u64::MAX as u128)).is_err());
    }
}
