//! Shared data-model JSON helpers for the document IR contract tests.

use data_model::{DataValue, FromData, ToData};

pub fn to_json<T: ToData + ?Sized>(value: &T) -> String {
    data_text_json::data::to_json_string(&value.to_data()).expect("serialize")
}

pub fn to_data<T: ToData + ?Sized>(value: &T) -> DataValue {
    value.to_data()
}

pub fn from_json<T: FromData>(text: &str) -> T {
    let value = data_text_json::data::parse_data(text).expect("parse json");
    T::from_data(&value).expect("deserialize")
}

pub fn from_data<T: FromData>(value: &DataValue) -> T {
    T::from_data(value).expect("deserialize")
}
