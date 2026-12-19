//! Valkyrie 语义布局 → 目标无关物理布局请求的适配器。
//!
//! 公共布局算法只消费字段物理形态（标量宽度档、文本槽、引用槽、已登记布局、
//! 内联匿名聚合），不持有 `SemanticType`。本模块是语义事实到物理事实的唯一
//! 分类点；`i128/u128` 等无目标载体的类型以显式失败形态提交，不在适配器里
//! 静默降级。

use compiler_emitter::emitter_backend_vm::{PhysicalFieldPlan, PhysicalFieldShape, PhysicalLayoutEntry, PhysicalLayoutPlan};
use compiler_types::LayoutId;
use crate::compiler::valkyrie_mir::layout::{AggregateLayoutPlan, LayoutKey};
use crate::compiler::valkyrie_mir::types::SemanticType;

/// 将 Valkyrie 语义聚合布局计划分类为目标无关的物理布局请求。
pub(crate) fn physical_layout_plan(plan: &AggregateLayoutPlan) -> PhysicalLayoutPlan {
    PhysicalLayoutPlan {
        layouts: plan
            .layouts
            .iter()
            .map(|layout| PhysicalLayoutEntry {
                id: layout.id,
                name: layout.name.clone(),
                namespace: layout.namespace.clone(),
                storage: layout.storage,
                fields: layout
                    .fields
                    .iter()
                    .map(|field| PhysicalFieldPlan { name: field.name.clone(), shape: field_shape(&field.ty, plan) })
                    .collect(),
            })
            .collect(),
    }
}

/// x86-64 机器 lane 的物理布局请求。
///
/// 机器 lane 的 SSA 槽统一为 8 字节，值存储聚合与引用存储聚合一样以堆对象指针
/// 作为槽载体；因此对象体内的名义/聚合字段一律按 8 字节引用槽存放，逐字段按值
/// 复制由 `AggregateCopy` 承担。其它目标仍使用 [`physical_layout_plan`] 的内联布局。
pub(crate) fn machine_physical_layout_plan(plan: &AggregateLayoutPlan) -> PhysicalLayoutPlan {
    PhysicalLayoutPlan {
        layouts: plan
            .layouts
            .iter()
            .map(|layout| PhysicalLayoutEntry {
                id: layout.id,
                name: layout.name.clone(),
                namespace: layout.namespace.clone(),
                storage: layout.storage,
                fields: layout
                    .fields
                    .iter()
                    .map(|field| PhysicalFieldPlan { name: field.name.clone(), shape: machine_field_shape(&field.ty, plan) })
                    .collect(),
            })
            .collect(),
    }
}

fn machine_field_shape(ty: &SemanticType, plan: &AggregateLayoutPlan) -> PhysicalFieldShape {
    match ty {
        SemanticType::Nominal { .. }
        | SemanticType::Tuple(_)
        | SemanticType::Apply(..)
        | SemanticType::Function(_)
        | SemanticType::Union(_)
        | SemanticType::TraitObject(_)
        | SemanticType::Array(_)
        | SemanticType::Nullable(_)
        | SemanticType::Named(_)
        | SemanticType::Any => PhysicalFieldShape::Reference,
        SemanticType::Utf8 | SemanticType::Utf16 => PhysicalFieldShape::Text,
        SemanticType::Boolean
        | SemanticType::Character
        | SemanticType::Integer8 { .. }
        | SemanticType::Integer16 { .. }
        | SemanticType::Integer32 { .. }
        | SemanticType::Float32
        | SemanticType::Bottom
        | SemanticType::Unit => PhysicalFieldShape::Scalar32,
        SemanticType::Integer64 { .. } | SemanticType::Float64 | SemanticType::RawPointer { .. } => PhysicalFieldShape::Scalar64,
        SemanticType::Integer128 { .. } => {
            PhysicalFieldShape::Unsupported("`i128/u128` 没有目标字段宽度，目标必须显式拆分".to_string())
        }
        SemanticType::FixedArray { .. } => field_shape(ty, plan),
    }
}

/// 按布局身份与字段槽取回语义字段类型（物理解析结果不再携带源类型）。
pub(crate) fn semantic_field_type<'a>(plan: &'a AggregateLayoutPlan, layout_id: LayoutId, slot: usize) -> Option<&'a SemanticType> {
    plan.layout(layout_id)?.fields.get(slot).map(|field| &field.ty)
}

fn field_shape(ty: &SemanticType, plan: &AggregateLayoutPlan) -> PhysicalFieldShape {
    match ty {
        SemanticType::Nominal { layout, .. } => PhysicalFieldShape::Layout(*layout),
        SemanticType::Tuple(types) => {
            let key = LayoutKey::Tuple(types.clone());
            if let Some(layout) = plan.synthetic_layouts.get(&key).copied() {
                PhysicalFieldShape::Layout(layout)
            }
            else {
                PhysicalFieldShape::Inline(types.iter().map(|ty| field_shape(ty, plan)).collect())
            }
        }
        SemanticType::FixedArray { element, length } => {
            let key = LayoutKey::FixedArray { element: Box::new((**element).clone()), length: *length };
            if let Some(layout) = plan.synthetic_layouts.get(&key).copied() {
                PhysicalFieldShape::Layout(layout)
            }
            else {
                PhysicalFieldShape::Inline(vec![field_shape(element, plan); *length])
            }
        }
        SemanticType::Boolean
        | SemanticType::Character
        | SemanticType::Integer8 { .. }
        | SemanticType::Integer16 { .. }
        | SemanticType::Integer32 { .. }
        | SemanticType::Float32
        | SemanticType::Bottom
        | SemanticType::Unit => PhysicalFieldShape::Scalar32,
        SemanticType::Integer64 { .. } | SemanticType::Float64 | SemanticType::RawPointer { .. } => PhysicalFieldShape::Scalar64,
        SemanticType::Utf8 | SemanticType::Utf16 => PhysicalFieldShape::Text,
        SemanticType::Array(_)
        | SemanticType::Nullable(_)
        | SemanticType::Named(_)
        | SemanticType::Apply(_, _)
        | SemanticType::Function(_)
        | SemanticType::Union(_)
        | SemanticType::TraitObject(_)
        | SemanticType::Any => PhysicalFieldShape::Reference,
        SemanticType::Integer128 { .. } => {
            PhysicalFieldShape::Unsupported("`i128/u128` 没有目标字段宽度，目标必须显式拆分".to_string())
        }
    }
}
