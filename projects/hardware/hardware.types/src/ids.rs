#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, data_model::ToData, data_model::FromData)]
#[serde(transparent)]
pub struct ResourceId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, data_model::ToData, data_model::FromData)]
#[serde(transparent)]
pub struct TaskId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, data_model::ToData, data_model::FromData)]
#[serde(transparent)]
pub struct ShaderId(pub u64);
