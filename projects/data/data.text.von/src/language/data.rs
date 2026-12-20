//! 基于 `data-model` 的 VON 读写适配。

use alloc::string::String;

use data_model::{DataObject, DataValue, FromData, ToData};
use data_text_core::TextError;

use crate::language::value::{VonArray, VonField, VonObject, VonValue, from_ast};

/// 解析 VON 文本为格式无关数据值。
pub fn parse_data(von: &str) -> Result<DataValue, TextError> {
    let ast_value = crate::parse(von).map_err(TextError::custom_error)?;
    let von_value = from_ast(&ast_value);
    Ok(von_value_to_data(&von_value))
}

/// 解析 VON 文本并映射为 Rust 类型。
pub fn from_str_data<T: FromData>(von: &str) -> Result<T, TextError> {
    let value = parse_data(von)?;
    T::from_data(&value).map_err(|error| TextError::custom_error(error.to_string()))
}

/// 将 `VonValue` 转为数据值。
pub fn von_value_to_data(value: &VonValue) -> DataValue {
    match value {
        VonValue::String(text) => DataValue::String(text.clone()),
        VonValue::Number(number) => {
            if number.is_finite() && number.fract() == 0.0 && *number >= i128::MIN as f64 && *number <= i128::MAX as f64 {
                DataValue::Integer(*number as i128)
            }
            else {
                DataValue::Float(*number)
            }
        }
        VonValue::Boolean(flag) => DataValue::Bool(*flag),
        VonValue::Null | VonValue::Undefined => DataValue::Null,
        VonValue::Inf => DataValue::Float(f64::INFINITY),
        VonValue::Nan => DataValue::Float(f64::NAN),
        VonValue::Array(array) => DataValue::Array(array.elements.iter().map(von_value_to_data).collect()),
        VonValue::Tuple(tuple) => DataValue::Array(tuple.elements.iter().map(von_value_to_data).collect()),
        VonValue::Object(object) => {
            let mut data = DataObject::with_capacity(object.fields.len());
            for field in &object.fields {
                data.insert(field.name.clone(), von_value_to_data(&field.value));
            }
            DataValue::Object(data)
        }
        VonValue::Enum(enumerated) => match &enumerated.payload {
            Some(payload) if enumerated.variant == "Some" => von_value_to_data(payload),
            Some(_) => DataValue::String(enumerated.variant.clone()),
            None if enumerated.variant == "None" => DataValue::Null,
            None => DataValue::String(enumerated.variant.clone()),
        },
    }
}

/// 将数据值转为 `VonValue`。
pub fn von_value_from_data(value: &DataValue) -> VonValue {
    match value {
        DataValue::Null => VonValue::Null,
        DataValue::Bool(flag) => VonValue::Boolean(*flag),
        DataValue::Integer(number) => VonValue::Number(*number as f64),
        DataValue::Unsigned(number) => VonValue::Number(*number as f64),
        DataValue::Float(number) if number.is_nan() => VonValue::Nan,
        DataValue::Float(number) if *number == f64::INFINITY => VonValue::Inf,
        DataValue::Float(number) => VonValue::Number(*number),
        DataValue::String(text) => VonValue::String(text.clone()),
        DataValue::Array(items) => {
            VonValue::Array(VonArray { elements: items.iter().map(von_value_from_data).collect() })
        }
        DataValue::Object(object) => VonValue::Object(VonObject {
            fields: object
                .iter()
                .map(|(name, item)| VonField { name: name.to_owned(), value: von_value_from_data(item) })
                .collect(),
        }),
    }
}

/// 将 Rust 值序列化为紧凑 VON 文本。
pub fn to_string_data<T: ToData + ?Sized>(value: &T) -> Result<String, TextError> {
    let von_value = von_value_from_data(&value.to_data());
    Ok(crate::printer::print_value(&von_value, &crate::printer::PrintOptions::compact()))
}

/// 将 Rust 值序列化为缩进 VON 文本。
pub fn to_string_indented_data<T: ToData + ?Sized>(value: &T, indent_width: usize) -> Result<String, TextError> {
    let von_value = von_value_from_data(&value.to_data());
    let mut options = crate::printer::PrintOptions::indented();
    options.indent_width = indent_width;
    Ok(crate::printer::print_value(&von_value, &options))
}
