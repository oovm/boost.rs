use std::{cmp::Ordering, range::Range};

/// 源文件的稳定标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(data_model::ToData, data_model::FromData)]
pub struct SourceID {
    /// 源文件的版本化编号。
    pub version_id: u32,
}

/// 源代码中的一段区间。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(data_model::ToData, data_model::FromData)]
pub struct SourceSpan {
    /// 区间所属的源文件。
    pub source: SourceID,
    /// 在源文件中 byte offset 半开区间。
    #[serde(with = "range_u32")]
    pub span: Range<u32>,
}

/// 源码中的行列位置（1-based）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(data_model::ToData, data_model::FromData)]
pub struct Position {
    /// 行号（从 1 开始）。
    pub line: u32,
    /// 列号（从 1 开始）。
    pub column: u32,
}

impl PartialOrd for SourceSpan {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.source.partial_cmp(&other.source)
    }
}

impl Ord for SourceSpan {
    fn cmp(&self, other: &Self) -> Ordering {
        self.source.cmp(&other.source)
    }
}

impl SourceSpan {
    /// 使用起止偏移创建源码区间。
    pub fn new(source: SourceID, start: u32, end: u32) -> Self {
        Self { source, span: Range { start, end } }
    }

    /// 返回区间起始偏移。
    pub fn get_start(&self) -> u32 {
        self.span.start
    }

    /// 返回区间结束偏移。
    pub fn get_end(&self) -> u32 {
        self.span.end
    }
}

mod range_u32 {
    use std::range::Range;

    use data_model::{DataError, DataObject, DataValue};

    pub fn to_data(range: &Range<u32>) -> DataValue {
        let mut object = DataObject::with_capacity(2);
        object.insert("start", DataValue::Integer(i128::from(range.start)));
        object.insert("end", DataValue::Integer(i128::from(range.end)));
        DataValue::Object(object)
    }

    pub fn from_data(value: &DataValue) -> Result<Range<u32>, DataError> {
        let endpoint = |field: &str| {
            value
                .get(field)
                .and_then(DataValue::as_u128)
                .and_then(|number| u32::try_from(number).ok())
                .ok_or_else(|| DataError::new(format!("range `{field}` must be a u32")))
        };
        Ok(Range { start: endpoint("start")?, end: endpoint("end")? })
    }

    #[cfg(feature = "serde")]
    pub fn serialize<S: serde::Serializer>(range: &Range<u32>, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct RangeRepr {
            start: u32,
            end: u32,
        }
        <RangeRepr as serde::Serialize>::serialize(&RangeRepr { start: range.start, end: range.end }, serializer)
    }

    #[cfg(feature = "serde")]
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Range<u32>, D::Error> {
        #[derive(serde::Deserialize)]
        struct RangeRepr {
            start: u32,
            end: u32,
        }
        let range = <RangeRepr as serde::Deserialize>::deserialize(deserializer)?;
        Ok(Range { start: range.start, end: range.end })
    }
}
