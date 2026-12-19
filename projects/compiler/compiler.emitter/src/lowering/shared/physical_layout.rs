//! 目标物理布局解析。
//!
//! 语言层只提交目标无关的字段物理形态（标量宽度档、文本槽、引用槽、已登记布局
//! 或内联匿名聚合）与值/引用存储类；本模块按目标自己的 [`LayoutPolicy`] 计算
//! 字段偏移、字段宽度、对齐与对象 body 尺寸，并产出**独立**的
//! [`ResolvedLayoutPlan`]：物理解析结果与语义计划是两组类型，消费者无法再把
//! 语义形状当成已布局事实。
//!
//! 引用存储的聚合与引用形态的字段只占引用槽；只有值存储聚合才按 body 内联递归。

use std::collections::{BTreeMap, BTreeSet};

use compiler_types::{LayoutId, StorageKind};

/// 目标数据布局策略。
///
/// 只包含目标自己的物理事实：引用槽宽度、文本槽宽度与标量宽度规则。
/// 语言层不得选择这些值。
#[derive(Debug, Clone, Copy)]
pub struct LayoutPolicy {
    /// 引用/句柄槽的字节宽度与对齐。
    pub reference_extent: (u32, u32),
    /// 文本槽的字节宽度与对齐。
    pub text_extent: (u32, u32),
}

impl LayoutPolicy {
    /// Wasm32 线性内存策略。
    ///
    /// 引用与文本槽沿用现有 Wasm lane 的 8 字节槽宽；这是目标选择，
    /// 不是语言事实。
    pub const WASM32: Self = Self { reference_extent: (8, 8), text_extent: (4, 4) };

    /// Odin VM 策略。
    pub const OVM: Self = Self { reference_extent: (8, 8), text_extent: (4, 4) };

    /// 原生 x86-64 策略：引用/句柄与文本描述符都是 8 字节槽。
    pub const X64: Self = Self { reference_extent: (8, 8), text_extent: (8, 8) };
}

/// 字段的目标无关物理形态。
///
/// 由语言 × 目标适配器从自身语义类型分类后提交；公共布局算法不再持有任何源语言
/// 类型模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhysicalFieldShape {
    /// 4 字节标量槽（布尔、字符、8/16/32 位整数、32 位浮点、unit/bottom）。
    Scalar32,
    /// 8 字节标量槽（64 位整数、64 位浮点）。
    Scalar64,
    /// 文本槽，宽度由目标 `LayoutPolicy::text_extent` 决定。
    Text,
    /// 引用/句柄槽，宽度由目标 `LayoutPolicy::reference_extent` 决定。
    Reference,
    /// 引用一个已登记布局（名义类型或合成 tuple/fixedarray）。
    Layout(LayoutId),
    /// 未登记合成布局时的内联匿名聚合元素。
    Inline(Vec<PhysicalFieldShape>),
    /// 目标无法承载的字段形态；布局解析必须失败闭合并保留原因。
    Unsupported(String),
}

/// 语言适配器提交的字段物理计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalFieldPlan {
    /// 字段名（诊断与稳定顺序）。
    pub name: String,
    /// 字段物理形态。
    pub shape: PhysicalFieldShape,
}

/// 语言适配器提交的聚合物理计划条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalLayoutEntry {
    /// 布局身份。
    pub id: LayoutId,
    /// 类型简单名（诊断用）。
    pub name: String,
    /// 命名空间（诊断用）。
    pub namespace: String,
    /// 值/引用存储类。
    pub storage: StorageKind,
    /// 字段（声明序）。
    pub fields: Vec<PhysicalFieldPlan>,
}

/// 语言适配器提交的模块级物理布局请求。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PhysicalLayoutPlan {
    /// 待解析布局。
    pub layouts: Vec<PhysicalLayoutEntry>,
}

/// 已解析的字段物理布局。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFieldLayout {
    /// 字段身份（来自语义布局）。
    pub name: String,
    /// 相对对象 body 起点的字节偏移。
    pub offset: u32,
    /// 字段在对象 body 中占用的字节数。
    pub size: u32,
    /// 字段对齐。
    pub align: u32,
}

/// 已解析的聚合物理布局。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAggregateLayout {
    /// 布局身份（与语义计划一致）。
    pub id: LayoutId,
    /// 类型简单名（诊断用）。
    pub name: String,
    /// 命名空间（诊断用）。
    pub namespace: String,
    /// 值/引用存储类。
    pub storage: StorageKind,
    /// 对象 body 的总尺寸。
    pub size: u32,
    /// 聚合对齐。
    pub align: u32,
    /// 已解析字段。
    pub fields: Vec<ResolvedFieldLayout>,
}

/// 目标已解析的模块级布局计划。
#[derive(Debug, Clone, Default)]
pub struct ResolvedLayoutPlan {
    /// 按布局身份升序的物理布局。
    pub layouts: Vec<ResolvedAggregateLayout>,
}

impl ResolvedLayoutPlan {
    /// 按布局身份查询物理布局。
    pub fn layout(&self, id: LayoutId) -> Option<&ResolvedAggregateLayout> {
        self.layouts.iter().find(|layout| layout.id == id)
    }
}

/// 按策略计算聚合的物理字段偏移、字段宽度、对齐与整体尺寸。
///
/// 递归解析值存储的名义字段；引用存储的聚合与引用形态字段只占引用槽，
/// 不展开 body。环检测、缺失布局与不支持形态都失败闭合，禁止回落到默认尺寸。
pub fn resolve_physical_layouts(plan: &PhysicalLayoutPlan, policy: LayoutPolicy) -> Result<ResolvedLayoutPlan, String> {
    let mut memo: BTreeMap<LayoutId, (u32, u32)> = BTreeMap::new();
    let mut layouts = Vec::with_capacity(plan.layouts.len());
    for layout in &plan.layouts {
        let mut fields = Vec::with_capacity(layout.fields.len());
        let mut offset = 0u32;
        let mut body_align = 1u32;
        for field in &layout.fields {
            let (size, align) = shape_extent(&field.shape, plan, policy, &mut memo, &mut BTreeSet::new())?;
            offset = align_up(offset, align);
            fields.push(ResolvedFieldLayout { name: field.name.clone(), offset, size, align });
            offset = offset.saturating_add(size);
            body_align = body_align.max(align);
        }
        layouts.push(ResolvedAggregateLayout {
            id: layout.id,
            name: layout.name.clone(),
            namespace: layout.namespace.clone(),
            storage: layout.storage,
            size: align_up(offset.max(1), body_align),
            align: body_align,
            fields,
        });
    }
    Ok(ResolvedLayoutPlan { layouts })
}

fn layout_extent(
    id: LayoutId,
    plan: &PhysicalLayoutPlan,
    policy: LayoutPolicy,
    memo: &mut BTreeMap<LayoutId, (u32, u32)>,
    visiting: &mut BTreeSet<LayoutId>,
) -> Result<(u32, u32), String> {
    if let Some(extent) = memo.get(&id) {
        return Ok(*extent);
    }
    let layout =
        plan.layouts.iter().find(|candidate| candidate.id == id).ok_or_else(|| format!("物理布局解析缺少布局身份 `{id:?}` 的计划记录"))?;
    // 引用存储的对象由目标用引用槽/句柄承载，不内联 body，也不参与值递归。
    if layout.storage == StorageKind::Reference {
        memo.insert(id, policy.reference_extent);
        return Ok(policy.reference_extent);
    }
    if !visiting.insert(id) {
        return Err(format!("聚合布局 `{id:?}` 的字段依赖形成环，无法计算目标物理尺寸"));
    }
    // 零字段值类型保留 1 字节最小载体；这是目标表示选择，不是语言层事实。
    if layout.fields.is_empty() {
        visiting.remove(&id);
        memo.insert(id, (1, 1));
        return Ok((1, 1));
    }
    let mut offset = 0u32;
    let mut max_align = 1u32;
    for field in &layout.fields {
        let (size, align) = shape_extent(&field.shape, plan, policy, memo, visiting)?;
        offset = align_up(offset, align);
        offset = offset.saturating_add(size);
        max_align = max_align.max(align);
    }
    visiting.remove(&id);
    let extent = (align_up(offset.max(1), max_align), max_align);
    memo.insert(id, extent);
    Ok(extent)
}

fn shape_extent(
    shape: &PhysicalFieldShape,
    plan: &PhysicalLayoutPlan,
    policy: LayoutPolicy,
    memo: &mut BTreeMap<LayoutId, (u32, u32)>,
    visiting: &mut BTreeSet<LayoutId>,
) -> Result<(u32, u32), String> {
    match shape {
        PhysicalFieldShape::Scalar32 => Ok((4, 4)),
        PhysicalFieldShape::Scalar64 => Ok((8, 8)),
        PhysicalFieldShape::Text => Ok(policy.text_extent),
        PhysicalFieldShape::Reference => Ok(policy.reference_extent),
        PhysicalFieldShape::Layout(id) => layout_extent(*id, plan, policy, memo, visiting),
        PhysicalFieldShape::Inline(shapes) => {
            let mut offset = 0u32;
            let mut max_align = 1u32;
            for element in shapes {
                let (size, align) = shape_extent(element, plan, policy, memo, visiting)?;
                offset = align_up(offset, align);
                offset = offset.saturating_add(size);
                max_align = max_align.max(align);
            }
            Ok((align_up(offset.max(1), max_align), max_align))
        }
        PhysicalFieldShape::Unsupported(reason) => Err(reason.clone()),
    }
}

fn align_up(offset: u32, align: u32) -> u32 {
    let align = align.max(1);
    offset.div_ceil(align) * align
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: LayoutId, storage: StorageKind, fields: Vec<(&str, PhysicalFieldShape)>) -> PhysicalLayoutEntry {
        PhysicalLayoutEntry {
            id,
            name: format!("L{id}"),
            namespace: String::new(),
            storage,
            fields: fields.into_iter().map(|(name, shape)| PhysicalFieldPlan { name: name.to_string(), shape }).collect(),
        }
    }

    fn plan(layouts: Vec<PhysicalLayoutEntry>) -> PhysicalLayoutPlan {
        PhysicalLayoutPlan { layouts }
    }

    #[test]
    fn physical_shapes_become_target_layout() {
        let nested = entry(2, StorageKind::Value, vec![("a", PhysicalFieldShape::Scalar64)]);
        let outer = entry(
            1,
            StorageKind::Value,
            vec![("x", PhysicalFieldShape::Scalar32), ("nested", PhysicalFieldShape::Layout(2))],
        );
        let resolved = resolve_physical_layouts(&plan(vec![nested, outer]), LayoutPolicy::WASM32).expect("physical layout");
        let outer = resolved.layout(1).expect("outer");
        assert_eq!(outer.fields[0].offset, 0);
        assert_eq!(outer.fields[0].size, 4);
        // 嵌套值聚合按真实尺寸内联，不被固定引用槽宽度截断。
        assert_eq!(outer.fields[1].size, 8);
        assert_eq!(outer.size, 16);
    }

    /// 引用存储的名义字段只占引用槽，不展开对象 body；直接自引用必须可解析。
    #[test]
    fn reference_storage_field_is_a_slot_not_inlined_body() {
        let node = entry(
            1,
            StorageKind::Reference,
            vec![("next", PhysicalFieldShape::Layout(1)), ("value", PhysicalFieldShape::Scalar64)],
        );
        let resolved = resolve_physical_layouts(&plan(vec![node]), LayoutPolicy::WASM32).expect("自引用引用布局必须可解析");
        let node = resolved.layout(1).expect("node");
        assert_eq!(node.fields[0].size, 8, "引用字段占引用槽");
        assert_eq!(node.fields[1].offset, 8);
        assert_eq!(node.size, 16, "对象体包含引用槽和标量字段");
    }

    #[test]
    fn reference_fields_use_slot_extent_even_when_the_body_is_larger() {
        let object = entry(1, StorageKind::Reference, vec![("a", PhysicalFieldShape::Scalar64), ("b", PhysicalFieldShape::Scalar64)]);
        let holder = entry(2, StorageKind::Value, vec![("object", PhysicalFieldShape::Layout(1)), ("tag", PhysicalFieldShape::Scalar32)]);
        let resolved = resolve_physical_layouts(&plan(vec![holder, object]), LayoutPolicy::X64).expect("physical layout");
        assert_eq!(resolved.layout(1).unwrap().size, 16);
        let holder = resolved.layout(2).unwrap();
        assert_eq!(holder.fields[0].size, 8);
        assert_eq!(holder.fields[1].offset, 8);
    }

    #[test]
    fn unsupported_shape_fails_closed() {
        let layout = entry(1, StorageKind::Value, vec![("wide", PhysicalFieldShape::Unsupported("i128 无目标字段宽度".to_string()))]);
        assert!(resolve_physical_layouts(&plan(vec![layout]), LayoutPolicy::WASM32).is_err());
    }

    #[test]
    fn inline_shapes_are_layout_inline() {
        let layout = entry(
            1,
            StorageKind::Value,
            vec![(
                "tuple",
                PhysicalFieldShape::Inline(vec![PhysicalFieldShape::Scalar32, PhysicalFieldShape::Scalar64]),
            )],
        );
        let resolved = resolve_physical_layouts(&plan(vec![layout]), LayoutPolicy::WASM32).expect("physical layout");
        let layout = resolved.layout(1).expect("layout");
        assert_eq!(layout.fields[0].size, 16);
        assert_eq!(layout.fields[0].align, 8);
    }

    #[test]
    fn zero_field_value_identity_gets_minimal_target_carrier() {
        let layout = entry(1, StorageKind::Value, Vec::new());
        let resolved = resolve_physical_layouts(&plan(vec![layout]), LayoutPolicy::WASM32).expect("physical layout");
        assert_eq!(resolved.layout(1).expect("layout").size, 1);
    }
}
