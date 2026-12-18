//! Layout identity and storage class shared by physical layout consumers.

/// 可执行指令与后端引用的稳定布局标识。
///
/// 本模块中仍为稠密 `u32` 表下标。语义消费者应优先与 [`crate::FieldId`] /
/// 类型 id 配对；不透明 `LayoutId` newtype 可在 RepresentationPlan 不再依赖
/// 裸下标时再落地。
pub type LayoutId = u32;

/// Physical storage class for aggregate values at lowering time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageKind {
    /// Inline value aggregate.
    Value,
    /// Heap or GC reference aggregate.
    Reference,
}

impl StorageKind {
    /// Returns `true` when this is an inline value aggregate.
    pub fn is_value(self) -> bool {
        matches!(self, Self::Value)
    }

    /// Returns `true` when this is a heap / GC reference aggregate.
    pub fn is_reference(self) -> bool {
        matches!(self, Self::Reference)
    }
}
