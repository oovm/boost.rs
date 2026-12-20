#[derive(Debug, Clone, Copy, PartialEq, Eq, data_model::ToData, data_model::FromData)]
pub enum DepKind {
    Data,
    Memory,
    Execution,
}
