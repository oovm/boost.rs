//! 格式无关的数据表示与 Rust 类型映射。
//!
//! 本 crate 只定义数据表示层与类型映射层，不依赖任何具体格式：
//!
//! - [`DataValue`]：空值、布尔、精确整数（覆盖 `u64` / `i64` 全域，`u128` 超出
//!   `i128` 时保留为无符号）、浮点、字符串、序列、有序对象。
//! - [`DataObject`]：保留字段插入顺序的对象；同名键原位覆盖，输出顺序确定。
//! - [`ToData`] / [`FromData`]：Rust 类型与数据表示之间的双向映射。
//!
//! JSON、JSON5 等格式的文本语法与字节编码由对应格式模块负责，不在本 crate。

#![warn(missing_docs)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;
use std::fmt;
use std::path::{Path, PathBuf};

pub use data_model_macro::{FromData, ToData};

/// 数据映射错误，携带出错位置路径（形如 `$.field[0]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataError {
    path: String,
    message: String,
}

impl DataError {
    /// 在根位置创建错误。
    pub fn new(message: impl Into<String>) -> Self {
        Self { path: "$".to_owned(), message: message.into() }
    }

    /// 在指定路径创建错误。
    pub fn at(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self { path: path.into(), message: message.into() }
    }

    /// 出错位置路径。
    pub fn path(&self) -> &str {
        &self.path
    }

    /// 错误说明。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 为错误前置对象字段段（由外层容器调用，路径保持根在前）。
    pub fn field(self, name: &str) -> Self {
        let rest = &self.path["$".len()..];
        Self { path: format!("$.{name}{rest}"), message: self.message }
    }

    /// 为错误前置序列下标段（由外层容器调用，路径保持根在前）。
    pub fn index(self, index: usize) -> Self {
        let rest = &self.path["$".len()..];
        Self { path: format!("$[{index}]{rest}"), message: self.message }
    }
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

impl std::error::Error for DataError {}

/// 数据值的种类标签，用于错误信息。
fn kind_of(value: &DataValue) -> &'static str {
    match value {
        DataValue::Null => "null",
        DataValue::Bool(_) => "bool",
        DataValue::Integer(_) => "integer",
        DataValue::Unsigned(_) => "unsigned",
        DataValue::Float(_) => "float",
        DataValue::String(_) => "string",
        DataValue::Array(_) => "array",
        DataValue::Object(_) => "object",
    }
}

/// 有序对象：保留字段插入顺序，同名键原位覆盖。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DataObject {
    fields: Vec<(String, DataValue)>,
}

impl DataObject {
    /// 创建空对象。
    pub fn new() -> Self {
        Self::default()
    }

    /// 以给定容量创建空对象。
    pub fn with_capacity(capacity: usize) -> Self {
        Self { fields: Vec::with_capacity(capacity) }
    }

    /// 插入字段；键已存在时原位覆盖旧值并返回旧值。
    pub fn insert(&mut self, key: impl Into<String>, value: DataValue) -> Option<DataValue> {
        let key = key.into();
        if let Some((_, existing)) = self.fields.iter_mut().find(|(name, _)| *name == key) {
            return Some(std::mem::replace(existing, value));
        }
        self.fields.push((key, value));
        None
    }

    /// 按插入顺序追加字段，不检查重复键（供解析器保留原始重复键语义）。
    pub fn push(&mut self, key: impl Into<String>, value: DataValue) {
        self.fields.push((key.into(), value));
    }

    /// 读取字段值。
    pub fn get(&self, key: &str) -> Option<&DataValue> {
        self.fields.iter().find(|(name, _)| name == key).map(|(_, value)| value)
    }

    /// 按可变引用读取字段值。
    pub fn get_mut(&mut self, key: &str) -> Option<&mut DataValue> {
        self.fields.iter_mut().find(|(name, _)| name == key).map(|(_, value)| value)
    }

    /// 字段是否存在。
    pub fn contains_key(&self, key: &str) -> bool {
        self.fields.iter().any(|(name, _)| name == key)
    }

    /// 移除字段并返回旧值。
    pub fn remove(&mut self, key: &str) -> Option<DataValue> {
        let index = self.fields.iter().position(|(name, _)| name == key)?;
        Some(self.fields.remove(index).1)
    }

    /// 字段数量。
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// 是否为空对象。
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// 按插入顺序迭代字段。
    pub fn iter(&self) -> impl Iterator<Item = (&str, &DataValue)> {
        self.fields.iter().map(|(name, value)| (name.as_str(), value))
    }

    /// 字段切片。
    pub fn fields(&self) -> &[(String, DataValue)] {
        &self.fields
    }

    /// 消费对象并取出字段。
    pub fn into_fields(self) -> Vec<(String, DataValue)> {
        self.fields
    }
}

impl FromIterator<(String, DataValue)> for DataObject {
    fn from_iter<T: IntoIterator<Item = (String, DataValue)>>(iter: T) -> Self {
        let mut object = Self::new();
        for (key, value) in iter {
            object.insert(key, value);
        }
        object
    }
}

impl ToData for DataObject {
    fn to_data(&self) -> DataValue {
        DataValue::Object(self.clone())
    }
}

impl FromData for DataObject {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        match value {
            DataValue::Object(object) => Ok(object.clone()),
            other => Err(DataError::new(format!("expected object, found {}", kind_of(other)))),
        }
    }
}

/// 格式无关的数据值。
#[derive(Debug, Clone, PartialEq)]
pub enum DataValue {
    /// 空值。
    Null,
    /// 布尔。
    Bool(bool),
    /// 精确有符号整数；同时覆盖所有不超过 `i128` 范围的无符号整数。
    Integer(i128),
    /// 超出 `i128` 范围的无符号整数（仅 `u128` 高位区间会出现）。
    Unsigned(u128),
    /// IEEE-754 双精度浮点。
    Float(f64),
    /// UTF-8 字符串。
    String(String),
    /// 有序序列。
    Array(Vec<DataValue>),
    /// 有序对象。
    Object(DataObject),
}

impl DataValue {
    /// 读取对象字段。
    pub fn get(&self, key: &str) -> Option<&DataValue> {
        match self {
            DataValue::Object(object) => object.get(key),
            _ => None,
        }
    }

    /// 是否为 `null`。
    pub fn is_null(&self) -> bool {
        matches!(self, DataValue::Null)
    }

    /// 是否为布尔值。
    pub fn is_boolean(&self) -> bool {
        matches!(self, DataValue::Bool(_))
    }

    /// 是否为数值（整数或浮点）。
    pub fn is_number(&self) -> bool {
        matches!(self, DataValue::Integer(_) | DataValue::Unsigned(_) | DataValue::Float(_))
    }

    /// 是否为字符串。
    pub fn is_string(&self) -> bool {
        matches!(self, DataValue::String(_))
    }

    /// 是否为序列。
    pub fn is_array(&self) -> bool {
        matches!(self, DataValue::Array(_))
    }

    /// 是否为对象。
    pub fn is_object(&self) -> bool {
        matches!(self, DataValue::Object(_))
    }

    /// 作为布尔读取。
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            DataValue::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// 作为精确有符号整数读取。
    pub fn as_i128(&self) -> Option<i128> {
        match self {
            DataValue::Integer(value) => Some(*value),
            DataValue::Unsigned(value) => i128::try_from(*value).ok(),
            _ => None,
        }
    }

    /// 作为精确无符号整数读取。
    pub fn as_u128(&self) -> Option<u128> {
        match self {
            DataValue::Integer(value) => u128::try_from(*value).ok(),
            DataValue::Unsigned(value) => Some(*value),
            _ => None,
        }
    }

    /// 作为浮点读取；整数会无损或按 `as` 规则转为 `f64`。
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            DataValue::Float(value) => Some(*value),
            DataValue::Integer(value) => Some(*value as f64),
            DataValue::Unsigned(value) => Some(*value as f64),
            _ => None,
        }
    }

    /// 作为 `i64` 读取；越界返回 `None`。
    pub fn as_i64(&self) -> Option<i64> {
        self.as_i128().and_then(|value| i64::try_from(value).ok())
    }

    /// 作为 `u64` 读取；越界或负数返回 `None`。
    pub fn as_u64(&self) -> Option<u64> {
        self.as_u128().and_then(|value| u64::try_from(value).ok())
    }

    /// 作为字符串读取。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            DataValue::String(value) => Some(value),
            _ => None,
        }
    }

    /// 作为序列读取。
    pub fn as_array(&self) -> Option<&[DataValue]> {
        match self {
            DataValue::Array(values) => Some(values),
            _ => None,
        }
    }

    /// 作为可变序列读取。
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<DataValue>> {
        match self {
            DataValue::Array(values) => Some(values),
            _ => None,
        }
    }

    /// 作为对象读取。
    pub fn as_object(&self) -> Option<&DataObject> {
        match self {
            DataValue::Object(object) => Some(object),
            _ => None,
        }
    }

    /// 作为可变对象读取。
    pub fn as_object_mut(&mut self) -> Option<&mut DataObject> {
        match self {
            DataValue::Object(object) => Some(object),
            _ => None,
        }
    }

    /// 按 JSON Pointer（RFC 6901，如 `/httpContract/digest`）读取嵌套值。
    pub fn pointer(&self, path: &str) -> Option<&DataValue> {
        if path.is_empty() {
            return Some(self);
        }
        if !path.starts_with('/') {
            return None;
        }
        let mut current = self;
        for raw in path.split('/').skip(1) {
            let segment = raw.replace("~1", "/").replace("~0", "~");
            current = match current {
                DataValue::Object(object) => object.get(&segment)?,
                DataValue::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    /// 按 JSON Pointer（RFC 6901）可变读取嵌套值。
    pub fn pointer_mut(&mut self, path: &str) -> Option<&mut DataValue> {
        if path.is_empty() {
            return Some(self);
        }
        if !path.starts_with('/') {
            return None;
        }
        let mut current = self;
        for raw in path.split('/').skip(1) {
            let segment = raw.replace("~1", "/").replace("~0", "~");
            current = match current {
                DataValue::Object(object) => object.get_mut(&segment)?,
                DataValue::Array(items) => items.get_mut(segment.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    /// 类型标签。
    pub fn kind(&self) -> &'static str {
        kind_of(self)
    }
}

fn write_json_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
}

fn write_compact(out: &mut String, value: &DataValue) {
    match value {
        DataValue::Null => out.push_str("null"),
        DataValue::Bool(true) => out.push_str("true"),
        DataValue::Bool(false) => out.push_str("false"),
        DataValue::Integer(integer) => out.push_str(&integer.to_string()),
        DataValue::Unsigned(unsigned) => out.push_str(&unsigned.to_string()),
        DataValue::Float(number) => {
            let text = number.to_string();
            if text.contains('.') || text.contains('e') || text.contains('E') {
                out.push_str(&text);
            } else {
                out.push_str(&text);
                out.push_str(".0");
            }
        }
        DataValue::String(text) => write_json_string(out, text),
        DataValue::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_compact(out, item);
            }
            out.push(']');
        }
        DataValue::Object(object) => {
            out.push('{');
            for (index, (key, item)) in object.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_string(out, key);
                out.push(':');
                write_compact(out, item);
            }
            out.push('}');
        }
    }
}

impl fmt::Display for DataValue {
    /// 以紧凑 JSON 文本输出（对象保持插入顺序；与格式层紧凑输出一致）。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = String::new();
        write_compact(&mut out, self);
        f.write_str(&out)
    }
}

impl std::ops::Index<&str> for DataValue {
    type Output = DataValue;

    fn index(&self, key: &str) -> &Self::Output {
        static NULL: DataValue = DataValue::Null;
        match self {
            DataValue::Object(object) => object.get(key).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
}

impl std::ops::Index<String> for DataValue {
    type Output = DataValue;

    fn index(&self, key: String) -> &Self::Output {
        &self[key.as_str()]
    }
}

impl std::ops::Index<usize> for DataValue {
    type Output = DataValue;

    fn index(&self, index: usize) -> &Self::Output {
        static NULL: DataValue = DataValue::Null;
        match self {
            DataValue::Array(items) => items.get(index).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
}

impl std::ops::IndexMut<&str> for DataValue {
    fn index_mut(&mut self, key: &str) -> &mut Self::Output {
        match self {
            DataValue::Object(object) => {
                if !object.contains_key(key) {
                    object.insert(key, DataValue::Null);
                }
                object.get_mut(key).expect("data object key not found")
            }
            _ => panic!("data value is not an object"),
        }
    }
}

impl std::ops::IndexMut<String> for DataValue {
    fn index_mut(&mut self, key: String) -> &mut Self::Output {
        &mut self[key.as_str()]
    }
}

impl std::ops::IndexMut<usize> for DataValue {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        match self {
            DataValue::Array(items) => items.get_mut(index).expect("data array index out of bounds"),
            _ => panic!("data value is not an array"),
        }
    }
}

impl PartialEq<str> for DataValue {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == Some(other)
    }
}

impl PartialEq<&str> for DataValue {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(*other)
    }
}

impl PartialEq<String> for DataValue {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == Some(other.as_str())
    }
}

impl PartialEq<DataValue> for str {
    fn eq(&self, other: &DataValue) -> bool {
        other == self
    }
}

impl PartialEq<DataValue> for &str {
    fn eq(&self, other: &DataValue) -> bool {
        other == *self
    }
}

impl PartialEq<bool> for DataValue {
    fn eq(&self, other: &bool) -> bool {
        self.as_bool() == Some(*other)
    }
}

impl PartialEq<DataValue> for bool {
    fn eq(&self, other: &DataValue) -> bool {
        other == self
    }
}

impl PartialEq<f64> for DataValue {
    fn eq(&self, other: &f64) -> bool {
        self.as_f64() == Some(*other)
    }
}

impl PartialEq<f32> for DataValue {
    fn eq(&self, other: &f32) -> bool {
        self.as_f64() == Some(f64::from(*other))
    }
}

macro_rules! impl_partial_eq_integer {
    ($($ty:ty),* $(,)?) => {
        $(
            impl PartialEq<$ty> for DataValue {
                fn eq(&self, other: &$ty) -> bool {
                    self.as_i128() == Some(*other as i128)
                }
            }

            impl PartialEq<DataValue> for $ty {
                fn eq(&self, other: &DataValue) -> bool {
                    other == self
                }
            }
        )*
    };
}

impl_partial_eq_integer!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, usize);

impl From<bool> for DataValue {
    fn from(value: bool) -> Self {
        DataValue::Bool(value)
    }
}

impl From<String> for DataValue {
    fn from(value: String) -> Self {
        DataValue::String(value)
    }
}

impl From<&str> for DataValue {
    fn from(value: &str) -> Self {
        DataValue::String(value.to_owned())
    }
}

impl From<i64> for DataValue {
    fn from(value: i64) -> Self {
        DataValue::Integer(i128::from(value))
    }
}

impl From<u64> for DataValue {
    fn from(value: u64) -> Self {
        DataValue::Integer(i128::from(value))
    }
}

impl From<f64> for DataValue {
    fn from(value: f64) -> Self {
        DataValue::Float(value)
    }
}

impl From<Vec<DataValue>> for DataValue {
    fn from(values: Vec<DataValue>) -> Self {
        DataValue::Array(values)
    }
}

impl From<DataObject> for DataValue {
    fn from(object: DataObject) -> Self {
        DataValue::Object(object)
    }
}

/// 将 Rust 值映射为格式无关的数据值。
pub trait ToData {
    /// 生成数据值。
    fn to_data(&self) -> DataValue;
}

/// 从格式无关的数据值恢复 Rust 值。
pub trait FromData: Sized {
    /// 按当前类型解析数据值；失败时返回带路径的错误。
    fn from_data(value: &DataValue) -> Result<Self, DataError>;
}

/// 将任意可映射类型转为数据值。
pub fn to_data<T: ToData + ?Sized>(value: &T) -> DataValue {
    value.to_data()
}

/// 以 JSON 风格字面量构造 [`DataValue`]。
///
/// 支持对象 `{ "k": v, }`、数组 `[a, b,]`、`null` / `true` / `false`、
/// 字符串与数字字面量，以及任意实现 [`ToData`] 的表达式；尾逗号可选。
/// 对象字段按书写顺序保留。
///
/// ```ignore
/// use data_model::{DataValue, data_json};
///
/// let value = data_json!({
///     "schema": "demo.v0",
///     "count": 2,
///     "tags": ["a", "b"],
///     "nested": { "ok": true },
/// });
/// ```
#[macro_export]
macro_rules! data_json {
    ({ $($tt:tt)* }) => {
        $crate::__data_json_object!(@acc [] $($tt)*)
    };
    ([ $($tt:tt)* ]) => {
        $crate::__data_json_array!(@acc [] $($tt)*)
    };
    (null) => { $crate::DataValue::Null };
    (true) => { $crate::DataValue::Bool(true) };
    (false) => { $crate::DataValue::Bool(false) };
    ($value:expr) => { $crate::ToData::to_data(&$value) };
}

/// `data_json!` 的对象内部规则。
#[doc(hidden)]
#[macro_export]
macro_rules! __data_json_object {
    (@acc []) => {
        $crate::DataValue::Object($crate::DataObject::new())
    };
    (@acc [] ,) => {
        $crate::DataValue::Object($crate::DataObject::new())
    };
    (@acc [$($acc:tt)*]) => {
        $crate::DataValue::Object(::core::iter::FromIterator::from_iter([$($acc)*]))
    };
    (@acc [$($acc:tt)*] ,) => {
        $crate::DataValue::Object(::core::iter::FromIterator::from_iter([$($acc)*]))
    };
    (@acc [$($acc:tt)*] $key:literal : { $($inner:tt)* } , $($rest:tt)*) => {
        $crate::__data_json_object!(@acc [
            $($acc)*
            (
                ::core::convert::Into::<::std::string::String>::into($key),
                $crate::data_json!({ $($inner)* }),
            ),
        ] $($rest)*)
    };
    (@acc [$($acc:tt)*] $key:literal : { $($inner:tt)* }) => {
        $crate::__data_json_object!(@acc [
            $($acc)*
            (
                ::core::convert::Into::<::std::string::String>::into($key),
                $crate::data_json!({ $($inner)* }),
            ),
        ])
    };
    (@acc [$($acc:tt)*] $key:literal : [ $($inner:tt)* ] , $($rest:tt)*) => {
        $crate::__data_json_object!(@acc [
            $($acc)*
            (
                ::core::convert::Into::<::std::string::String>::into($key),
                $crate::data_json!([ $($inner)* ]),
            ),
        ] $($rest)*)
    };
    (@acc [$($acc:tt)*] $key:literal : [ $($inner:tt)* ]) => {
        $crate::__data_json_object!(@acc [
            $($acc)*
            (
                ::core::convert::Into::<::std::string::String>::into($key),
                $crate::data_json!([ $($inner)* ]),
            ),
        ])
    };
    (@acc [$($acc:tt)*] $key:literal : null , $($rest:tt)*) => {
        $crate::__data_json_object!(@acc [
            $($acc)*
            (
                ::core::convert::Into::<::std::string::String>::into($key),
                $crate::DataValue::Null,
            ),
        ] $($rest)*)
    };
    (@acc [$($acc:tt)*] $key:literal : null) => {
        $crate::__data_json_object!(@acc [
            $($acc)*
            (
                ::core::convert::Into::<::std::string::String>::into($key),
                $crate::DataValue::Null,
            ),
        ])
    };
    (@acc [$($acc:tt)*] $key:literal : $value:expr , $($rest:tt)*) => {
        $crate::__data_json_object!(@acc [
            $($acc)*
            (
                ::core::convert::Into::<::std::string::String>::into($key),
                $crate::ToData::to_data(&$value),
            ),
        ] $($rest)*)
    };
    (@acc [$($acc:tt)*] $key:literal : $value:expr) => {
        $crate::__data_json_object!(@acc [
            $($acc)*
            (
                ::core::convert::Into::<::std::string::String>::into($key),
                $crate::ToData::to_data(&$value),
            ),
        ])
    };
}

/// `data_json!` 的数组内部规则。
#[doc(hidden)]
#[macro_export]
macro_rules! __data_json_array {
    (@acc []) => {
        $crate::DataValue::Array(::std::vec![])
    };
    (@acc [] ,) => {
        $crate::DataValue::Array(::std::vec![])
    };
    (@acc [$($acc:tt)*]) => {
        $crate::DataValue::Array(::std::vec![$($acc)*])
    };
    (@acc [$($acc:tt)*] ,) => {
        $crate::DataValue::Array(::std::vec![$($acc)*])
    };
    (@acc [$($acc:tt)*] { $($inner:tt)* } , $($rest:tt)*) => {
        $crate::__data_json_array!(@acc [
            $($acc)*
            $crate::data_json!({ $($inner)* }),
        ] $($rest)*)
    };
    (@acc [$($acc:tt)*] { $($inner:tt)* }) => {
        $crate::__data_json_array!(@acc [
            $($acc)*
            $crate::data_json!({ $($inner)* }),
        ])
    };
    (@acc [$($acc:tt)*] [ $($inner:tt)* ] , $($rest:tt)*) => {
        $crate::__data_json_array!(@acc [
            $($acc)*
            $crate::data_json!([ $($inner)* ]),
        ] $($rest)*)
    };
    (@acc [$($acc:tt)*] [ $($inner:tt)* ]) => {
        $crate::__data_json_array!(@acc [
            $($acc)*
            $crate::data_json!([ $($inner)* ]),
        ])
    };
    (@acc [$($acc:tt)*] null , $($rest:tt)*) => {
        $crate::__data_json_array!(@acc [
            $($acc)*
            $crate::DataValue::Null,
        ] $($rest)*)
    };
    (@acc [$($acc:tt)*] null) => {
        $crate::__data_json_array!(@acc [
            $($acc)*
            $crate::DataValue::Null,
        ])
    };
    (@acc [$($acc:tt)*] $value:expr , $($rest:tt)*) => {
        $crate::__data_json_array!(@acc [
            $($acc)*
            $crate::ToData::to_data(&$value),
        ] $($rest)*)
    };
    (@acc [$($acc:tt)*] $value:expr) => {
        $crate::__data_json_array!(@acc [
            $($acc)*
            $crate::ToData::to_data(&$value),
        ])
    };
}

/// 从数据值解析任意可映射类型。
pub fn from_data<T: FromData>(value: &DataValue) -> Result<T, DataError> {
    T::from_data(value)
}

impl<T: ToData + ?Sized> ToData for &T {
    fn to_data(&self) -> DataValue {
        (**self).to_data()
    }
}

impl ToData for DataValue {
    fn to_data(&self) -> DataValue {
        self.clone()
    }
}

impl FromData for DataValue {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        Ok(value.clone())
    }
}

impl ToData for () {
    fn to_data(&self) -> DataValue {
        DataValue::Null
    }
}

impl FromData for () {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        match value {
            DataValue::Null => Ok(()),
            other => Err(DataError::new(format!("expected null for (), found {}", kind_of(other)))),
        }
    }
}

impl ToData for bool {
    fn to_data(&self) -> DataValue {
        DataValue::Bool(*self)
    }
}

impl FromData for bool {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        match value {
            DataValue::Bool(value) => Ok(*value),
            other => Err(DataError::new(format!("expected bool, found {}", kind_of(other)))),
        }
    }
}

impl ToData for str {
    fn to_data(&self) -> DataValue {
        DataValue::String(self.to_owned())
    }
}

impl ToData for String {
    fn to_data(&self) -> DataValue {
        DataValue::String(self.clone())
    }
}

impl FromData for String {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        match value {
            DataValue::String(value) => Ok(value.clone()),
            other => Err(DataError::new(format!("expected string, found {}", kind_of(other)))),
        }
    }
}

impl ToData for char {
    fn to_data(&self) -> DataValue {
        DataValue::String(self.to_string())
    }
}

impl FromData for char {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        match value {
            DataValue::String(text) => {
                let mut chars = text.chars();
                match (chars.next(), chars.next()) {
                    (Some(ch), None) => Ok(ch),
                    _ => Err(DataError::new(format!("expected single character, found string `{text}`"))),
                }
            }
            other => Err(DataError::new(format!("expected single character, found {}", kind_of(other)))),
        }
    }
}

impl ToData for Path {
    fn to_data(&self) -> DataValue {
        DataValue::String(self.to_string_lossy().into_owned())
    }
}

impl ToData for std::sync::Arc<str> {
    fn to_data(&self) -> DataValue {
        DataValue::String(self.to_string())
    }
}

impl FromData for std::sync::Arc<str> {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        value
            .as_str()
            .map(Self::from)
            .ok_or_else(|| DataError::new(format!("expected string for Arc<str>, found {}", kind_of(value))))
    }
}

impl<T: ToData> ToData for std::sync::Arc<T> {
    fn to_data(&self) -> DataValue {
        (**self).to_data()
    }
}

impl<T: FromData> FromData for std::sync::Arc<T> {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        T::from_data(value).map(Self::new)
    }
}

impl<T: ToData> ToData for std::sync::Arc<[T]> {
    fn to_data(&self) -> DataValue {
        DataValue::Array(self.iter().map(ToData::to_data).collect())
    }
}

impl<T: FromData> FromData for std::sync::Arc<[T]> {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let items = value
            .as_array()
            .ok_or_else(|| DataError::new(format!("expected array, found {}", kind_of(value))))?;
        let mut out = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            out.push(T::from_data(item).map_err(|error| error.index(index))?);
        }
        Ok(Self::from(out))
    }
}

impl ToData for std::time::Duration {
    fn to_data(&self) -> DataValue {
        let mut object = DataObject::with_capacity(2);
        object.insert("secs", DataValue::Integer(i128::from(self.as_secs())));
        object.insert("nanos", DataValue::Integer(i128::from(self.subsec_nanos())));
        DataValue::Object(object)
    }
}

impl FromData for std::time::Duration {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let object = value
            .as_object()
            .ok_or_else(|| DataError::new(format!("expected object for Duration, found {}", kind_of(value))))?;
        let secs = match object.get("secs") {
            Some(secs) => u64::from_data(secs).map_err(|error| error.field("secs"))?,
            None => 0,
        };
        let nanos = match object.get("nanos") {
            Some(nanos) => u32::from_data(nanos).map_err(|error| error.field("nanos"))?,
            None => 0,
        };
        if nanos >= 1_000_000_000 {
            return Err(DataError::new(format!("Duration nanos {nanos} out of range")));
        }
        Ok(Self::new(secs, nanos))
    }
}

impl ToData for PathBuf {
    fn to_data(&self) -> DataValue {
        DataValue::String(self.to_string_lossy().into_owned())
    }
}

impl FromData for PathBuf {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        match value {
            DataValue::String(value) => Ok(PathBuf::from(value)),
            other => Err(DataError::new(format!("expected string for path, found {}", kind_of(other)))),
        }
    }
}

macro_rules! impl_signed_integer {
    ($($ty:ty),* $(,)?) => {
        $(
            impl ToData for $ty {
                fn to_data(&self) -> DataValue {
                    DataValue::Integer(*self as i128)
                }
            }

            impl FromData for $ty {
                fn from_data(value: &DataValue) -> Result<Self, DataError> {
                    let integer = value.as_i128().ok_or_else(|| {
                        DataError::new(format!("expected integer for {}, found {}", stringify!($ty), kind_of(value)))
                    })?;
                    <$ty>::try_from(integer).map_err(|_| {
                        DataError::new(format!("integer {integer} out of range for {}", stringify!($ty)))
                    })
                }
            }
        )*
    };
}

macro_rules! impl_unsigned_integer {
    ($($ty:ty),* $(,)?) => {
        $(
            impl ToData for $ty {
                fn to_data(&self) -> DataValue {
                    DataValue::Integer(*self as i128)
                }
            }

            impl FromData for $ty {
                fn from_data(value: &DataValue) -> Result<Self, DataError> {
                    let integer = value.as_u128().ok_or_else(|| {
                        DataError::new(format!("expected unsigned integer for {}, found {}", stringify!($ty), kind_of(value)))
                    })?;
                    <$ty>::try_from(integer).map_err(|_| {
                        DataError::new(format!("unsigned integer {integer} out of range for {}", stringify!($ty)))
                    })
                }
            }
        )*
    };
}

impl_signed_integer!(i8, i16, i32, i64, i128, isize);
impl_unsigned_integer!(u8, u16, u32, u64, usize);

impl ToData for u128 {
    fn to_data(&self) -> DataValue {
        match i128::try_from(*self) {
            Ok(value) => DataValue::Integer(value),
            Err(_) => DataValue::Unsigned(*self),
        }
    }
}

impl FromData for u128 {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        value
            .as_u128()
            .ok_or_else(|| DataError::new(format!("expected unsigned integer for u128, found {}", kind_of(value))))
    }
}

impl ToData for f64 {
    fn to_data(&self) -> DataValue {
        DataValue::Float(*self)
    }
}

impl FromData for f64 {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        value
            .as_f64()
            .ok_or_else(|| DataError::new(format!("expected number for f64, found {}", kind_of(value))))
    }
}

impl ToData for f32 {
    fn to_data(&self) -> DataValue {
        if !self.is_finite() {
            return DataValue::Float(f64::from(*self));
        }
        // 先走 f32 的最短十进制文本，避免 0.02f32 变成 0.019999999552965164。
        DataValue::Float(self.to_string().parse::<f64>().unwrap_or_else(|_| f64::from(*self)))
    }
}

impl FromData for f32 {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let number = value
            .as_f64()
            .ok_or_else(|| DataError::new(format!("expected number for f32, found {}", kind_of(value))))?;
        Ok(number as f32)
    }
}

impl<T: ToData> ToData for Option<T> {
    fn to_data(&self) -> DataValue {
        match self {
            Some(value) => value.to_data(),
            None => DataValue::Null,
        }
    }
}

impl<T: FromData> FromData for Option<T> {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        match value {
            DataValue::Null => Ok(None),
            other => T::from_data(other).map(Some),
        }
    }
}

impl<T: ToData> ToData for [T] {
    fn to_data(&self) -> DataValue {
        DataValue::Array(self.iter().map(ToData::to_data).collect())
    }
}

impl<T: ToData> ToData for Vec<T> {
    fn to_data(&self) -> DataValue {
        DataValue::Array(self.iter().map(ToData::to_data).collect())
    }
}

impl<T: FromData> FromData for Vec<T> {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let values = value
            .as_array()
            .ok_or_else(|| DataError::new(format!("expected array, found {}", kind_of(value))))?;
        let mut out = Vec::with_capacity(values.len());
        for (index, item) in values.iter().enumerate() {
            out.push(T::from_data(item).map_err(|error| error.index(index))?);
        }
        Ok(out)
    }
}

impl<T: ToData, const N: usize> ToData for [T; N] {
    fn to_data(&self) -> DataValue {
        DataValue::Array(self.iter().map(ToData::to_data).collect())
    }
}

impl<T: FromData, const N: usize> FromData for [T; N] {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let values = value
            .as_array()
            .ok_or_else(|| DataError::new(format!("expected array, found {}", kind_of(value))))?;
        if values.len() != N {
            return Err(DataError::new(format!("expected array of length {N}, found {}", values.len())));
        }
        let mut out = Vec::with_capacity(N);
        for (index, item) in values.iter().enumerate() {
            out.push(T::from_data(item).map_err(|error| error.index(index))?);
        }
        out.try_into().map_err(|_| DataError::new(format!("expected array of length {N}")))
    }
}

impl<T: ToData + Ord> ToData for BTreeSet<T> {
    fn to_data(&self) -> DataValue {
        DataValue::Array(self.iter().map(ToData::to_data).collect())
    }
}

impl<T: FromData + Ord> FromData for BTreeSet<T> {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let values = value
            .as_array()
            .ok_or_else(|| DataError::new(format!("expected array, found {}", kind_of(value))))?;
        let mut out = BTreeSet::new();
        for (index, item) in values.iter().enumerate() {
            out.insert(T::from_data(item).map_err(|error| error.index(index))?);
        }
        Ok(out)
    }
}

/// 可作为对象键的 Rust 类型：编码为字符串键并从字符串键还原。
pub trait DataKey: Sized {
    /// 编码为对象键字符串。
    fn encode_key(&self) -> String;
    /// 从对象键字符串还原。
    fn decode_key(key: &str) -> Result<Self, DataError>;
}

impl DataKey for String {
    fn encode_key(&self) -> String {
        self.clone()
    }

    fn decode_key(key: &str) -> Result<Self, DataError> {
        Ok(key.to_owned())
    }
}

macro_rules! impl_integer_data_key {
    ($($ty:ty),+) => {
        $(
            impl DataKey for $ty {
                fn encode_key(&self) -> String {
                    self.to_string()
                }

                fn decode_key(key: &str) -> Result<Self, DataError> {
                    key.parse::<$ty>()
                        .map_err(|_| DataError::new(format!("invalid {} map key `{key}`", stringify!($ty))))
                }
            }
        )+
    };
}

impl_integer_data_key!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize);

impl<K: DataKey + Ord, T: ToData> ToData for BTreeMap<K, T> {
    fn to_data(&self) -> DataValue {
        let mut object = DataObject::with_capacity(self.len());
        for (key, value) in self {
            object.insert(key.encode_key(), value.to_data());
        }
        DataValue::Object(object)
    }
}

impl<T: ToData> ToData for BTreeMap<&str, T> {
    fn to_data(&self) -> DataValue {
        let mut object = DataObject::with_capacity(self.len());
        for (key, value) in self {
            object.insert((*key).to_owned(), value.to_data());
        }
        DataValue::Object(object)
    }
}

impl<T: ToData> ToData for HashMap<&str, T> {
    fn to_data(&self) -> DataValue {
        let mut keys: Vec<&str> = self.keys().copied().collect();
        keys.sort_unstable();
        let mut object = DataObject::with_capacity(self.len());
        for key in keys {
            object.insert(key.to_owned(), self[key].to_data());
        }
        DataValue::Object(object)
    }
}

impl<K: DataKey + Ord, T: FromData> FromData for BTreeMap<K, T> {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let object = value
            .as_object()
            .ok_or_else(|| DataError::new(format!("expected object, found {}", kind_of(value))))?;
        let mut out = BTreeMap::new();
        for (key, item) in object.iter() {
            let decoded = K::decode_key(key).map_err(|error| error.field(key))?;
            let parsed = T::from_data(item).map_err(|error| error.field(key))?;
            out.insert(decoded, parsed);
        }
        Ok(out)
    }
}

impl<K: DataKey + Eq + Hash, T: ToData> ToData for HashMap<K, T> {
    fn to_data(&self) -> DataValue {
        // 按编码后的键字典序输出，保证哈希表映射结果字节稳定。
        let mut entries: Vec<(String, &T)> = self.iter().map(|(key, value)| (key.encode_key(), value)).collect();
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        let mut object = DataObject::with_capacity(entries.len());
        for (key, value) in entries {
            object.insert(key, value.to_data());
        }
        DataValue::Object(object)
    }
}

impl<K: DataKey + Eq + Hash, T: FromData> FromData for HashMap<K, T> {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let object = value
            .as_object()
            .ok_or_else(|| DataError::new(format!("expected object, found {}", kind_of(value))))?;
        let mut out = HashMap::with_capacity(object.len());
        for (key, item) in object.iter() {
            let decoded = K::decode_key(key).map_err(|error| error.field(key))?;
            let parsed = T::from_data(item).map_err(|error| error.field(key))?;
            out.insert(decoded, parsed);
        }
        Ok(out)
    }
}

impl<T: ToData> ToData for Box<T> {
    fn to_data(&self) -> DataValue {
        (**self).to_data()
    }
}

impl<T: FromData> FromData for Box<T> {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        T::from_data(value).map(Box::new)
    }
}

impl<A: ToData, B: ToData> ToData for (A, B) {
    fn to_data(&self) -> DataValue {
        DataValue::Array(vec![self.0.to_data(), self.1.to_data()])
    }
}

impl<A: FromData, B: FromData> FromData for (A, B) {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let values = value
            .as_array()
            .ok_or_else(|| DataError::new(format!("expected array of length 2, found {}", kind_of(value))))?;
        if values.len() != 2 {
            return Err(DataError::new(format!("expected array of length 2, found {}", values.len())));
        }
        let first = A::from_data(&values[0]).map_err(|error| error.index(0))?;
        let second = B::from_data(&values[1]).map_err(|error| error.index(1))?;
        Ok((first, second))
    }
}

impl<A: ToData, B: ToData, C: ToData> ToData for (A, B, C) {
    fn to_data(&self) -> DataValue {
        DataValue::Array(vec![self.0.to_data(), self.1.to_data(), self.2.to_data()])
    }
}

impl<A: FromData, B: FromData, C: FromData> FromData for (A, B, C) {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let values = value
            .as_array()
            .ok_or_else(|| DataError::new(format!("expected array of length 3, found {}", kind_of(value))))?;
        if values.len() != 3 {
            return Err(DataError::new(format!("expected array of length 3, found {}", values.len())));
        }
        let first = A::from_data(&values[0]).map_err(|error| error.index(0))?;
        let second = B::from_data(&values[1]).map_err(|error| error.index(1))?;
        let third = C::from_data(&values[2]).map_err(|error| error.index(2))?;
        Ok((first, second, third))
    }
}

/// 为 4 元及以上元组生成 `ToData` / `FromData` 实现。
macro_rules! impl_tuple_data {
    ($($name:ident),+) => {
        impl<$($name: ToData),+> ToData for ($($name,)+) {
            fn to_data(&self) -> DataValue {
                let mut items = Vec::new();
                let ($($name,)+) = self;
                $(items.push($name.to_data());)+
                DataValue::Array(items)
            }
        }

        impl<$($name: FromData),+> FromData for ($($name,)+) {
            fn from_data(value: &DataValue) -> Result<Self, DataError> {
                let len = [$(stringify!($name)),+].len();
                let values = value.as_array().ok_or_else(|| {
                    DataError::new(format!("expected array of length {len}, found {}", kind_of(value)))
                })?;
                if values.len() != len {
                    return Err(DataError::new(format!("expected array of length {len}, found {}", values.len())));
                }
                let mut index = 0usize;
                let tuple = ($({
                    let item = $name::from_data(&values[index]).map_err(|error| error.index(index))?;
                    index += 1;
                    item
                },)+);
                Ok(tuple)
            }
        }
    };
}

impl_tuple_data!(A, B, C, D);
impl_tuple_data!(A, B, C, D, E);
impl_tuple_data!(A, B, C, D, E, F);
impl_tuple_data!(A, B, C, D, E, F, G);
impl_tuple_data!(A, B, C, D, E, F, G, H);
