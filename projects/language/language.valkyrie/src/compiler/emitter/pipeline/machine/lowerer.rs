//! x86-64 lowering：直接消费 Valkyrie MIR，产出文本 LIR（[`X64ProgramFunction`]）。
//!
//! 该降低器归语言 × 机器码适配器所有：它读取语言自己的 SSA MIR 与冻结表示合同，
//! 产出目标私有的文本 LIR 函数，不经过任何跨目标公共 IR。字节图元、调用约定与
//! 容器编码仍由 emitter 的 x86-64 ISA 服务唯一实现；这里只决定「指令序列」。
//!
//! 只消费计划已冻结的事实：整数/布尔常量、SSA 局部槽、冻结 x86-64 operator、
//! 块标签与条件分支、同片段内部调用以及 `Return`。局部值统一占 8 字节栈槽
//! （`[rbp - 8 * (slot + 1)]`）；块参数与实参周转使用局部槽之后的临时帧槽。
//! 未冻结或超出边界的形状一律结构化失败。

use crate::compiler::valkyrie_mir::linked::{CanonicalPrimitiveType, CanonicalTypeKind};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use compiler_emitter::{
    emitter_backend_machine::{
        ARRAY_ELEMENT_BYTES, ARRAY_ELEMENT_OFFSET, SUM_CARRIER_BYTES, SUM_PAYLOAD_OFFSET, ArrayAllocationSlots, ArrayAllocator, ArrayObjectLayout,
        ArrayObjectSlots, ResolvedLayoutPlan, X64ArgumentAllocator, X64ArgumentPlacement, X64ArrayOperation, X64ArrayOperatorPlan, X64CallConv,
        X64ConsoleOperation, X64FloatCast, X64Platform, X64ProgramFunction, X64TextInstruction, X86OperatorBinding, X86_64OperatorCode,
        array_allocate, array_bounds_check, array_object_allocate, PackedArrayElementWidth, array_failure_exit, array_free, narrow_normalize,
        object_allocate, pack_array_bytes, pack_array_elements, select_unique_target, unpack_array_elements,
    },
    target_operator::TargetOperatorRecipe,
};
use super::operator::{X64IntShape, float_int_target_bounds, freeze_x86_64_operator, heap_array_element_type, is_local_carrier_type, is_reference_carrier, x64_int_shape, x86_64_operator_target};
use compiler_types::{FieldId, ItemInstanceId, LayoutId, NominalInstanceId, StorageKind, VariantId, semantic_ids::MirValueId};
use crate::compiler::valkyrie_mir::types::SemanticType;

use crate::compiler::valkyrie_mir::{
    UTF8_TEXT_CARRIER_LAYOUT, ValkyrieMirArrayInitialization, ValkyrieMirBlock, ValkyrieMirBlockId, ValkyrieMirCallee, ValkyrieMirConstant,
    ValkyrieMirFunction, ValkyrieMirInstruction, ValkyrieMirOperation, ValkyrieMirOperand, ValkyrieMirTerminator, MirLivePoint, visit_live_values,
};
use super::super::lane::{FunctionView, LaneContext};
use compiler_emitter::emitter_backend_machine::{NativeRuntimeLink, object_runtime};

/// 函数值统一表示为堆上两槽闭包对象：`{i64 code_ptr, i64 env_ptr}`。
///
/// 无捕获函数/具名函数引用把 `env_ptr` 写为 0；捕获 lambda 把 MIR 物化的
/// 捕获环境聚合指针写入第二槽。对象由本函数在 `LoadFunctionRef` 处分配并归
/// 语言值图所有，native lane 没有回收通道。
pub(crate) const CLOSURE_OBJECT_BYTES: i64 = 16;
/// 闭包对象 code 字段（函数代码地址）的字节偏移。
pub(crate) const CLOSURE_CODE_OFFSET: i32 = 0;
/// 闭包对象 env 字段（捕获环境聚合指针或 0）的字节偏移。
pub(crate) const CLOSURE_ENV_OFFSET: i32 = 8;

/// MIR 函数的局部槽规划：与旧 `ExecutableSlotPlan::plan_semantic` 相同的分配顺序
/// （入口块形参 → 其余块形参按块号升序 → 指令结果按块序与指令序），保证帧布局
/// 与镜像字节和旧路径一致。
pub(crate) struct SlotPlan {
    local_types: Vec<SemanticType>,
    value_locals: BTreeMap<MirValueId, u16>,
    block_param_locals: BTreeMap<(ValkyrieMirBlockId, usize), u16>,
    literal_zeroes: BTreeSet<MirValueId>,
    direct_tuple_fields: BTreeMap<MirValueId, Vec<u16>>,
    direct_sum_fields: BTreeMap<MirValueId, [u16; 2]>,
}

impl SlotPlan {
    fn plan(function: &ValkyrieMirFunction, view: &FunctionView) -> Result<Self, String> {
        let mut local_types = Vec::new();
        let mut value_locals: BTreeMap<MirValueId, u16> = BTreeMap::new();
        let mut block_param_locals = BTreeMap::new();
        let mut literal_zeroes = BTreeSet::new();
        let mut visit_block = |block_id: ValkyrieMirBlockId, block: &ValkyrieMirBlock| -> Result<(), String> {
            for (index, (parameter, _)) in block.parameters.iter().enumerate() {
                let ty = view
                    .value_types
                    .get(parameter)
                    .cloned()
                    .ok_or_else(|| format!("x86_64 lowering：块参数 {parameter:?} 缺少冻结语义类型：function={}", view.symbol))?;
                let slot = u16::try_from(local_types.len()).map_err(|_| "x86_64 lowering：局部槽数量超出 `u16`".to_string())?;
                local_types.push(ty);
                if value_locals.insert(*parameter, slot).is_some() {
                    return Err(format!("x86_64 lowering：SSA 值 {parameter:?} 重复定义，拒绝双槽规划：function={}", view.symbol));
                }
                block_param_locals.insert((block_id, index), slot);
            }
            for instruction in &block.instructions {
                if let ValkyrieMirOperation::LoadConstant { constant: ValkyrieMirConstant::Int(0) } = instruction.operation
                    && let [output] = instruction.results.as_slice()
                {
                    literal_zeroes.insert(*output);
                }
                for output in &instruction.results {
                    let ty = view
                        .value_types
                        .get(output)
                        .cloned()
                        .ok_or_else(|| format!("x86_64 lowering：SSA 值 {output:?} 缺少冻结语义类型：function={}", view.symbol))?;
                    let slot = u16::try_from(local_types.len()).map_err(|_| "x86_64 lowering：局部槽数量超出 `u16`".to_string())?;
                    local_types.push(ty);
                    if value_locals.insert(*output, slot).is_some() {
                        return Err(format!("x86_64 lowering：SSA 值 {output:?} 重复定义，拒绝双槽规划：function={}", view.symbol));
                    }
                }
            }
            Ok(())
        };
        let entry = function
            .blocks
            .get(&function.entry)
            .ok_or_else(|| format!("x86_64 lowering：函数 `{}` 缺少入口块", view.symbol))?;
        visit_block(function.entry, entry)?;
        for (block_id, block) in &function.blocks {
            if *block_id == function.entry {
                continue;
            }
            visit_block(*block_id, block)?;
        }
        let mut plan = Self { local_types, value_locals, block_param_locals, literal_zeroes, direct_tuple_fields: BTreeMap::new(), direct_sum_fields: BTreeMap::new() };
        plan.plan_direct_projections(function);
        Ok(plan)
    }

    // A carrier is never observed if all uses project its SSA definition.
    // Sum projections can span dominated match arms. Passing the carrier on
    // an edge is different: it could let a previous iteration's value observe
    // slots overwritten by the next construction.
    fn plan_direct_projections(&mut self, function: &ValkyrieMirFunction) {
        use ValkyrieMirOperation as Op;
        #[derive(Clone, Copy)]
        enum Carrier {
            Tuple(ValkyrieMirBlockId, usize),
            Sum(ValkyrieMirBlockId),
        }
        let mut candidates = BTreeMap::new();
        let mut aliases = BTreeMap::new();
        for block in function.blocks.values() {
            for instruction in &block.instructions {
                if let [output] = instruction.results.as_slice() {
                    let carrier = match &instruction.operation {
                        Op::TupleNew { fields, .. } => Carrier::Tuple(block.id, fields.len()),
                        Op::SumNew { .. } => Carrier::Sum(block.id),
                        Op::Copy { source } | Op::StoreVar { value: source, .. } => {
                            let origin = aliases.get(source).copied().unwrap_or(*source);
                            if matches!(candidates.get(&origin), Some(Carrier::Sum(owner)) if *owner == block.id)
                                && function.value_types.get(source) == function.value_types.get(output)
                            {
                                aliases.insert(*output, origin);
                            }
                            continue;
                        }
                        _ => continue,
                    };
                    candidates.insert(*output, carrier);
                }
            }
        }
        if candidates.is_empty() {
            return;
        }
        let origin = |value: &MirValueId| aliases.get(value).copied().unwrap_or(*value);
        for block in function.blocks.values() {
            for instruction in &block.instructions {
                if matches!(instruction.results.as_slice(), [output] if aliases.contains_key(output)) {
                    continue;
                }
                if let Op::TupleGet { object, .. } = &instruction.operation {
                    if !matches!(candidates.get(object), Some(Carrier::Tuple(owner, _)) if *owner == block.id) {
                        candidates.remove(&origin(object));
                    }
                    continue;
                }
                if let Op::SumPayloadGet { object, .. } | Op::SumVariantIs { object, .. } = &instruction.operation {
                    let root = origin(object);
                    if !matches!(candidates.get(&root), Some(Carrier::Sum(_))) {
                        candidates.remove(&root);
                    }
                    continue;
                }
                if !matches!(instruction.operation, Op::StoreVar { .. } if instruction.results.is_empty()) {
                    instruction.operation.visit_inputs(|value| {
                        candidates.remove(&origin(&value));
                    });
                }
            }
            block.terminator.visit_inputs(|value| {
                candidates.remove(&origin(&value));
            });
        }
        // Bound additional frame space; larger functions keep the boxed ABI.
        let limit = (self.local_types.len() + 32).min(256);
        for (output, carrier) in candidates {
            let count = match carrier { Carrier::Tuple(_, count) => count, Carrier::Sum(_) => 2 };
            let first = self.local_types.len();
            if first + count <= limit {
                self.local_types.resize(first + count, SemanticType::Integer64 { signed: false });
                match carrier {
                    Carrier::Tuple(..) => {
                        self.direct_tuple_fields.insert(output, (first..first + count).map(|slot| slot as u16).collect());
                    }
                    Carrier::Sum(_) => {
                        self.direct_sum_fields.insert(output, [first as u16, first as u16 + 1]);
                    }
                }
            }
        }
        for (alias, root) in aliases {
            if let Some(slots) = self.direct_sum_fields.get(&root).copied() {
                self.direct_sum_fields.insert(alias, slots);
            }
        }
    }

    fn instruction_output(&self, instruction: &ValkyrieMirInstruction) -> Option<MirValueId> {
        instruction.results.first().copied()
    }
}

/// 函数帧内为 provider 桥预留的持久槽数量（出参地址等）。
///
/// 这些槽不参与临时槽复用，因此临时槽区从 `local_count + BRIDGE_PERSISTENT_SLOTS`
/// 开始，保证已发射的访存指令引用稳定。
const BRIDGE_PERSISTENT_SLOTS: u16 = 16;

/// 单个堆数组元素类的冻结物理事实：`Array<T>` / `Storage<T>` 布局与元素存储形状。
#[derive(Debug, Clone, Copy)]
struct ArrayRep {
    array_storage_offset: i32,
    storage_base_offset: i32,
    storage_capacity_offset: i32,
    storage_stride_offset: i32,
    storage_alignment_offset: i32,
    array_object_bytes: i64,
    storage_object_bytes: i64,
    element_stride: i64,
    element_alignment: i64,
    element_size: u64,
}

/// 宿主桥按需结算数组元素存储形状；当前只覆盖标量与引用载体。
pub(super) fn host_array_element_shape(ctx: &LaneContext<'_>, ty: &SemanticType) -> Result<(u64, u64), String> {
    Ok(match ty {
        SemanticType::Unit => (0, 1),
        SemanticType::Boolean | SemanticType::Integer8 { .. } => (1, 1),
        SemanticType::Integer16 { .. } => (2, 2),
        SemanticType::Integer32 { .. } | SemanticType::Character | SemanticType::Float32 => (4, 4),
        SemanticType::Integer64 { .. } | SemanticType::Float64 | SemanticType::RawPointer { .. } => (8, 8),
        SemanticType::Utf8 | SemanticType::Utf16 | SemanticType::Array(_) | SemanticType::Any | SemanticType::TraitObject(_) => (8, 8),
        SemanticType::Nominal { layout, .. } => {
            let def = ctx.linked().aggregate_layouts.layout(*layout).ok_or_else(|| format!("布局 `{layout:?}` 不存在"))?;
            if def.storage == StorageKind::Reference {
                (8, 8)
            } else {
                return Err(format!("宿主桥数组元素 `{ty}` 不是标量或引用载体"));
            }
        }
        other => return Err(format!("宿主桥数组元素 `{other}` 不是标量或引用载体")),
    })
}

impl ArrayRep {
    fn object_layout(&self) -> ArrayObjectLayout {
        ArrayObjectLayout {
            array_storage_offset: self.array_storage_offset,
            storage_base_offset: self.storage_base_offset,
            storage_capacity_offset: self.storage_capacity_offset,
            storage_stride_offset: self.storage_stride_offset,
            storage_alignment_offset: self.storage_alignment_offset,
            array_object_bytes: self.array_object_bytes,
            storage_object_bytes: self.storage_object_bytes,
            element_stride: self.element_stride,
            element_alignment: self.element_alignment,
        }
    }
}

/// 单函数降低器：把 MIR 事实转成文本 LIR，不产生任何字节。
struct FunctionLowerer<'a> {
    ctx: &'a LaneContext<'a>,
    function: &'a ValkyrieMirFunction,
    view: &'a FunctionView,
    slots: SlotPlan,
    reachable: &'a [ItemInstanceId],
    /// 实例 → 镜像符号名。
    names: &'a BTreeMap<ItemInstanceId, String>,
    /// 由规范目标 `os`/`abi` 冻结的调用约定。
    abi: X64CallConv,
    /// 由同一平台身份冻结的数组分配/释放实现。
    allocator: ArrayAllocator,
    /// 目标已解析的物理布局：对象尺寸与字段偏移只来自这里。
    layouts: &'a ResolvedLayoutPlan,
    /// 局部槽数量；临时槽从该编号起分配。
    local_count: u16,
    /// 本函数同时需要的最大临时槽数。
    temps_used: usize,
    instructions: Vec<X64TextInstruction>,
    /// 数组失败出口标签（块标签之后的一个保留编号）。
    failure_label: u32,
    /// 动态标签分配游标（失败出口之后起，供展开循环等按调用点取唯一标签）。
    next_label: u32,
    /// 是否已经发射过数组失败分支（决定是否需要失败出口）。
    uses_failure_exit: bool,
    /// 已分配的持久槽数量（从 `local_count` 起）。
    persistent_used: u16,
    managed: Option<ManagedFrame<'a>>,
    window_operations: &'a super::byte_window::VerifiedWindowOperations,
    plain_operations: &'a super::plain_storage::VerifiedOperations,
    typed_operations: &'a super::typed_storage::VerifiedOperations,
    plain_borrows: BTreeMap<(MirValueId, bool), (u16, u16, u16)>,
    input_window: Option<(u16, u16)>,
    text_constructor: Option<(ItemInstanceId, LayoutId)>,
}

struct ManagedFrame<'a> {
    runtime: NativeRuntimeLink<'a>,
    safepoints: BTreeMap<compiler_types::semantic_ids::InstructionId, Vec<u16>>,
    root_capacity: usize,
    needs_frame: bool,
    entry_failure_label: u32,
    corrupt_frame_label: u32,
}

/// This representation is valid only for an image using the same managed
/// allocation and call convention throughout. A typed raw pointer is not a
/// language object edge. Its use still needs a separate access contract.
fn managed_reference(ctx: &LaneContext<'_>, ty: &SemanticType) -> Result<bool, String> {
    match ty {
        SemanticType::Bottom | SemanticType::Unit | SemanticType::Boolean | SemanticType::Character
        | SemanticType::Integer8 { .. } | SemanticType::Integer16 { .. } | SemanticType::Integer32 { .. }
        | SemanticType::Integer64 { .. } | SemanticType::Float32 | SemanticType::Float64 | SemanticType::RawPointer { .. } => Ok(false),
        SemanticType::Function(_) | SemanticType::Tuple(_) => Ok(true),
        SemanticType::Apply(..) | SemanticType::Nominal { .. }
            if ctx.aggregate_layouts().frozen_layout(ty).is_some()
                || ctx.sum_layout_by_semantic_type().contains_key(ty)
                || ctx.sum_layout_by_semantic_type().contains_key(&ty.contract_key()) => Ok(true),
        _ => Err(format!("managed Win64 representation is not established for {ty}")),
    }
}

pub(super) fn managed_value_reference(ctx: &LaneContext<'_>, ty: compiler_types::TypeId, carrier: &SemanticType, text_layout: Option<LayoutId>) -> Result<bool, String> {
    // A value unite is a pointer to a box in this lane. The box traces its
    // active payload; the enclosing record traces the box by exact type.
    if ctx.has_closed_unite(ty) {
        return Ok(true);
    }
    // Field layout descriptions may retain an unsettled semantic carrier.
    // A closed object reference is already proven by its exact TypeId.
    if !matches!(carrier, SemanticType::Utf8) && ctx.has_object_reference(ty) {
        return Ok(true);
    }
    if matches!(carrier, SemanticType::Array(_))
        || matches!(ctx.linked().types.get(&ty).map(|row| &row.kind), Some(CanonicalTypeKind::Array { length: None, .. }))
    {
        let selected = ctx.linked().closed_host_representations.get(&ty);
        let layout = ctx.layout_for_type(ty);
        return Err(format!("managed Win64 object reference is not established for {carrier}: type={ty:?}, selected={selected:?}, layout={layout:?}"));
    }
    let encoding = match carrier {
        SemanticType::Utf8 => CanonicalPrimitiveType::Utf8,
        _ => return managed_reference(ctx, carrier),
    };
    if let Some(layout) = text_layout {
        return verify_managed_utf8_carrier(ctx, ty, layout).map(|()| true);
    }
    if ctx.linked().text_encoding_types.get(&ty) == Some(&encoding) && ctx.layout_for_type(ty)
        .and_then(|id| ctx.aggregate_layouts().layout(id)).is_some_and(|layout| layout.storage == StorageKind::Reference)
    {
        return Ok(true);
    }
    managed_reference(ctx, carrier)
}

fn verify_managed_utf8_carrier(ctx: &LaneContext<'_>, ty: compiler_types::TypeId, layout: LayoutId) -> Result<(), String> {
    use crate::compiler::valkyrie_mir::linked::CanonicalTypeKind;
    if matches!(ctx.linked().types.get(&ty).map(|record| &record.kind), Some(CanonicalTypeKind::Primitive(CanonicalPrimitiveType::Utf8)))
        || (ctx.linked().text_encoding_types.get(&ty) == Some(&CanonicalPrimitiveType::Utf8) && ctx.layout_for_type(ty) == Some(layout))
    {
        Ok(())
    } else {
        Err(format!("UTF-8 value {ty:?} does not use the selected constructor layout {layout:?}"))
    }
}

/// Same-image guest bodies that cannot reach a collector entry. This proves
/// nothing about purity, failure, or the validity of addresses they use.
#[derive(Default)]
pub(super) struct NonCollectingBodies(BTreeSet<ItemInstanceId>);

impl NonCollectingBodies {
    pub(super) fn prove(
        ctx: &LaneContext<'_>,
        window: &super::byte_window::VerifiedWindowOperations,
        plain: &super::plain_storage::VerifiedOperations,
        typed: &super::typed_storage::VerifiedOperations,
    ) -> Self {
        use ValkyrieMirOperation as Op;
        use ValkyrieMirTerminator as End;
        let mut proven = BTreeSet::new();
        let mut callers = BTreeMap::<_, Vec<_>>::new();
        let mut unknown = VecDeque::new();
        for &id in ctx.reachable() {
            let Some(body) = ctx.function(&id) else { continue };
            if ctx.imports().contains_key(&id) {
                continue;
            }
            proven.insert(id);
            let mut local_collection_possible = false;
            for block in collect_reachable_blocks(body).iter().filter_map(|id| body.blocks.get(id)) {
                local_collection_possible |= !matches!(block.terminator,
                    End::Return { .. } | End::Jump { .. } | End::Branch { .. }
                    | End::RaiseUncaught { .. } | End::Unreachable);
                for i in &block.instructions {
                    local_collection_possible |= match &i.operation {
                        Op::Invoke { callee: ValkyrieMirCallee::Item(callee), .. } => {
                            if let Some(import) = ctx.imports().get(callee) {
                                if let Some(operation) = window.get(callee) {
                                    operation.allocates()
                                } else if let Some(operation) = plain.get(callee) {
                                    operation.allocates()
                                } else if let Some(operation) = typed.get(callee) {
                                    operation.allocates()
                                } else {
                                    // Only inline machine operations are proven here. A foreign
                                    // or otherwise opaque target stays conservative.
                                    !match import.links.as_slice() {
                                        [link] => matches!(freeze_x86_64_operator(link, *callee, "",
                                            &import.parameter_types, &import.return_type), Ok(Some(X86OperatorBinding::Frozen(_)))),
                                        _ => false,
                                    }
                                }
                            } else if ctx.function(callee).is_some() {
                                callers.entry(*callee).or_default().push(id);
                                false
                            } else {
                                true
                            }
                        }
                        Op::LoadConstant { constant: ValkyrieMirConstant::Int(_) | ValkyrieMirConstant::Float64(_)
                            | ValkyrieMirConstant::Bool(_) | ValkyrieMirConstant::Unit | ValkyrieMirConstant::Null }
                        | Op::Copy { .. } | Op::Cast { .. } | Op::StoreVar { .. }
                        | Op::SumPayloadGet { .. } | Op::SumVariantIs { .. } | Op::FieldGet { .. }
                        | Op::FieldSet { .. } | Op::TupleGet { .. } | Op::ArrayGet { .. }
                        | Op::ArraySet { .. } | Op::ArrayLength { .. } | Op::NullIsNull { .. }
                        | Op::NullUnwrap { .. } | Op::PointerDeref { .. } | Op::PointerStore { .. } => false,
                        _ => true,
                    };
                }
            }
            if local_collection_possible { unknown.push_back(id); }
        }
        // Propagate uncertainty backwards, including through recursive cycles.
        // A cycle with no path to a collector entry needs no root publication.
        unknown.extend(callers.keys().filter(|callee| !proven.contains(callee)).copied());
        while let Some(id) = unknown.pop_front() {
            if let Some(dependents) = callers.remove(&id) {
                unknown.extend(dependents);
            }
            proven.remove(&id);
        }
        Self(proven)
    }
}

impl<'a> ManagedFrame<'a> {
    fn plan(
        ctx: &LaneContext<'_>, function: &ValkyrieMirFunction, view: &FunctionView, slots: &SlotPlan,
        runtime: NativeRuntimeLink<'a>, entry_failure_label: u32, corrupt_frame_label: u32,
        window_operations: &super::byte_window::VerifiedWindowOperations,
        plain_operations: &super::plain_storage::VerifiedOperations,
        typed_operations: &super::typed_storage::VerifiedOperations,
        text_layout: Option<LayoutId>,
        non_collecting: &NonCollectingBodies,
        instance: &ItemInstanceId,
    ) -> Result<Self, String> {
        use ValkyrieMirOperation as Op;
        let references = view.value_types.iter().map(|(&value, ty)| {
            managed_value_reference(ctx, function.value_types[&value], ty, text_layout).map(|reference| (value, reference)).map_err(|error| {
                format!("{error}: function={} value={value:?}", view.symbol)
            })
        })
            .collect::<Result<BTreeMap<_, _>, String>>()?;
        let mut projected = BTreeMap::new();
        let mut sum_payloads = BTreeMap::new();
        let mut points = BTreeSet::new();
        let mut literals = BTreeSet::new();
        for block in function.blocks.values() {
            for instruction in &block.instructions {
                let output = instruction.results.first();
                match &instruction.operation {
                    Op::TupleNew { fields, .. } => {
                        let output = output.ok_or("missing managed tuple result")?;
                        if let Some(fields_slots) = slots.direct_tuple_fields.get(output) {
                            projected.insert(*output, fields.iter().zip(fields_slots).filter(|(value, _)| references[value]).map(|(_, &slot)| slot).collect::<Vec<_>>());
                            continue;
                        }
                    }
                    Op::SumNew { payload, .. } => {
                        let output = output.ok_or("missing managed sum result")?;
                        if let Some(&[_, slot]) = slots.direct_sum_fields.get(output) {
                            // Projection-only sums keep this one SSA constructor's tag
                            // and payload together; aliases share its slots.
                            sum_payloads.insert(slot, payload.is_some_and(|value| references[&value]));
                            continue;
                        }
                    }
                    Op::Cast { source, .. } if references[source] || output.is_some_and(|value| references[value]) => {
                        return Err("managed Win64 cannot cast an object carrier".into());
                    }
                    Op::LoadConstant { constant: ValkyrieMirConstant::Utf8(_) } if let Some(layout) = text_layout => {
                        let ty = function.value_types[output.ok_or("missing managed UTF-8 literal result")?];
                        verify_managed_utf8_carrier(ctx, ty, layout)?;
                        literals.insert(instruction.id);
                    }
                    Op::LoadConstant { .. } if output.is_some_and(|value| references[value]) => {
                        return Err("managed Win64 does not have a managed constant representation for this value".into());
                    }
                    _ => {}
                }
                let can_collect = match &instruction.operation {
                    Op::Invoke { callee: ValkyrieMirCallee::Item(instance), .. } => {
                        (ctx.function(instance).is_some() && !non_collecting.0.contains(instance))
                            || window_operations.get(instance).is_some_and(|operation| operation.allocates())
                            || plain_operations.get(instance).is_some_and(|operation| operation.allocates())
                            || typed_operations.get(instance).is_some_and(|operation| operation.allocates())
                    }
                    Op::Invoke { .. } | Op::TupleNew { .. } | Op::SumNew { .. } | Op::StructNew { .. }
                    | Op::AggregateCopy { .. } | Op::LoadFunctionRef { .. } => true,
                    Op::ArrayFromElements { constructor: Some(_), .. } => true,
                    _ => literals.contains(&instruction.id),
                };
                if can_collect { points.insert(instruction.id); }
            }
        }
        for (&value, &[_, slot]) in &slots.direct_sum_fields {
            if *sum_payloads.get(&slot).ok_or("managed projected sum has no originating constructor")? {
                projected.insert(value, vec![slot]);
            } else {
                projected.insert(value, Vec::new());
            }
        }
        let mut safepoints = BTreeMap::new();
        let mut root_capacity = 0;
        visit_live_values(function,
            |_, p| matches!(p, MirLivePoint::Instruction(instruction) if points.contains(&instruction.id)),
            |_, point, live| {
                let MirLivePoint::Instruction(instruction) = point else { unreachable!() };
                let mut roots = BTreeSet::new();
                for value in live {
                    if let Some(fields) = projected.get(value) {
                        roots.extend(fields.iter().copied());
                    } else if references[value] {
                        roots.insert(slots.value_locals[value]);
                    }
                }
                root_capacity = root_capacity.max(roots.len() + usize::from(literals.contains(&instruction.id)));
                safepoints.insert(instruction.id, roots.into_iter().collect());
            },
        );
        // Keep the existing frame unless the entire invocation is proven
        // non-collecting. The check also conservatively retains a frame if
        // lowering introduced a local safepoint the proof did not eliminate.
        let needs_frame = !non_collecting.0.contains(instance) || !safepoints.is_empty();
        Ok(Self { runtime, safepoints, root_capacity, needs_frame, entry_failure_label, corrupt_frame_label })
    }
}

impl FunctionLowerer<'_> {
    fn push(&mut self, instruction: X64TextInstruction) {
        self.instructions.push(instruction);
    }

    /// 预留 `count` 个临时帧槽（局部槽之后起分配，独立的周转序列之间复用），
    /// 返回首临时槽编号。
    fn reserve_temps(&mut self, count: usize) -> u16 {
        self.temps_used = self.temps_used.max(count);
        self.local_count + BRIDGE_PERSISTENT_SLOTS
    }

    /// 分配一个跨指令存活的持久槽（出参地址载体）。
    fn alloc_persistent_slot(&mut self) -> Result<u16, String> {
        if self.persistent_used >= BRIDGE_PERSISTENT_SLOTS - 2 * u16::from(self.managed.is_some()) {
            return Err(format!(
                "x86_64 lowering：函数 `{}` 的 provider 持久槽数量超过 {BRIDGE_PERSISTENT_SLOTS}",
                self.view.symbol
            ));
        }
        let slot = self.local_count + self.persistent_used;
        self.persistent_used += 1;
        Ok(slot)
    }

    /// 第 `index` 个临时槽的帧槽编号。
    fn temp_slot(&self, base: u16, index: usize) -> Result<u16, String> {
        base.checked_add(u16::try_from(index).map_err(|_| "x86_64 lowering：临时槽序号溢出".to_string())?)
            .ok_or_else(|| "x86_64 lowering：临时槽溢出帧槽编号".to_string())
    }

    /// 分配一个函数内唯一标签（失败出口之后起，同函数多次展开调用互不冲突）。
    fn fresh_label(&mut self) -> u32 {
        let label = self.next_label;
        self.next_label += 1;
        label
    }

    fn heap_slot(&self) -> u16 { self.local_count + BRIDGE_PERSISTENT_SLOTS - 1 }

    fn context_slot(&self) -> u16 { self.heap_slot() - 1 }

    fn enter_managed_frame(&mut self) -> Result<(), String> {
        let Some(frame) = &self.managed else { return Ok(()) };
        if !frame.needs_frame { return Ok(()); }
        let (runtime, root_capacity, failure) = (frame.runtime, frame.root_capacity, frame.entry_failure_label);
        let scratch = self.reserve_temps(1);
        self.push(X64TextInstruction::LoadI64(root_capacity as i64));
        self.push(X64TextInstruction::StoreSlot(scratch));
        self.emit_integer_call_slots("native push frame", &[self.heap_slot(), scratch])?;
        self.push(runtime.call("nyar_gc_v0_push_frame"));
        let ready = self.fresh_label();
        self.push(X64TextInstruction::JumpIfZero(ready));
        self.push(X64TextInstruction::Jump(failure));
        self.push(X64TextInstruction::Label(ready));
        Ok(())
    }

    fn leave_managed_frame(&mut self) {
        let Some(frame) = &self.managed else { return };
        if !frame.needs_frame { return; }
        let (runtime, failure) = (frame.runtime, frame.corrupt_frame_label);
        let ready = self.fresh_label();
        self.instructions.extend([
            X64TextInstruction::LoadSlotToArg { slot: self.heap_slot(), index: 0 },
            runtime.call("nyar_gc_v0_pop_frame"),
            X64TextInstruction::JumpIfZero(ready), X64TextInstruction::Jump(failure), X64TextInstruction::Label(ready),
        ]);
    }

    // The hidden Win64 context contains the heap at byte 0 and a failure
    // word at byte 8. The host initializes it once per invocation. A callee
    // can report failure without overwriting argument or return conventions.
    fn check_managed_call(&mut self) {
        if self.managed.is_none() { return; }
        let result = self.reserve_temps(1);
        let success = self.fresh_label();
        self.instructions.extend([
            X64TextInstruction::StoreSlot(result),
            X64TextInstruction::LoadSlot(self.context_slot()),
            X64TextInstruction::LoadFromRaxDisplacement(8),
            X64TextInstruction::JumpIfZero(success),
            X64TextInstruction::Jump(self.failure_label),
            X64TextInstruction::Label(success),
            X64TextInstruction::LoadSlot(result),
        ]);
        self.uses_failure_exit = true;
    }

    fn return_managed_failure(&mut self) {
        let context = self.context_slot();
        let status = self.reserve_temps(1);
        self.instructions.extend([
            X64TextInstruction::LoadI64(1),
            X64TextInstruction::StoreSlot(status),
            X64TextInstruction::LoadSlotToRcx(status),
            X64TextInstruction::LoadSlot(context),
            X64TextInstruction::StoreRcxToRaxDisplacement(8),
            X64TextInstruction::LoadI64(0),
            X64TextInstruction::Return,
        ]);
    }

    fn publish_managed_roots(&mut self, instruction: &ValkyrieMirInstruction) -> Result<(), String> {
        let Some(frame) = &self.managed else { return Ok(()) };
        let Some(roots) = frame.safepoints.get(&instruction.id).cloned() else { return Ok(()) };
        let runtime = frame.runtime;
        let scratch = self.reserve_temps(roots.len() + 2);
        self.instructions.extend(compiler_emitter::emitter_backend_machine::publish_safepoint(runtime, self.heap_slot(), &roots, scratch)?);
        let ready = self.fresh_label();
        self.push(X64TextInstruction::JumpIfZero(ready));
        self.push(X64TextInstruction::Jump(self.failure_label));
        self.push(X64TextInstruction::Label(ready));
        self.uses_failure_exit = true;
        Ok(())
    }

    fn emit_object_allocation(
        &mut self, bytes: i64, trace: impl FnOnce(&Self) -> Result<Vec<u32>, String>,
        size_slot: u16, auxiliary: u16, condition: u16,
    ) -> Result<(), String> {
        self.uses_failure_exit = true;
        if let Some(frame) = &self.managed {
            let runtime = frame.runtime;
            let refs = trace(self)?;
            let scratch = self.reserve_temps(refs.len() + 16).checked_add(9).ok_or("managed allocation scratch overflow")?;
            let ready = self.fresh_label();
            let bytes = u32::try_from(bytes).map_err(|_| "managed allocation size exceeds fixed object layout")?;
            self.instructions.extend(compiler_emitter::emitter_backend_machine::allocate_traced_object_win64(
                runtime, self.heap_slot(), bytes, 8, &refs, scratch, ready, self.failure_label,
            )?);
        } else {
            self.push(X64TextInstruction::LoadI64(bytes));
            self.instructions.extend(object_allocate(self.allocator, size_slot, auxiliary, condition, self.failure_label));
        }
        Ok(())
    }

    fn managed_operand_reference(&self, value: MirValueId) -> Result<bool, String> {
        managed_value_reference(self.ctx, self.function.value_types[&value], &self.view.value_types[&value], self.text_constructor.map(|(_, layout)| layout))
    }

    fn traced_fields(&self, layout: LayoutId, layout_fields: &[(u32, u32, SemanticType)]) -> Result<Vec<u32>, String> {
        let mut offsets = Vec::new();
        for (slot, (offset, width, ty)) in layout_fields.iter().enumerate() {
            let trace = match self.ctx.field_type_for_layout_slot(layout, slot as u32) {
                Some(id) => managed_value_reference(self.ctx, id, ty, self.text_constructor.map(|(_, layout)| layout))
                    .map_err(|reason| format!("{reason}: field type={id:?}, layout={layout:?}, slot={slot}")),
                None if matches!(ty, SemanticType::Utf8 | SemanticType::Array(_)) => {
                    Err(format!("managed {ty} field has no frozen declaration identity"))
                }
                None => managed_reference(self.ctx, ty),
            };
            if trace.map_err(|error| {
                format!("{error}: function={} field byte offset={offset}", self.view.symbol)
            })? {
                if *width != 8 { return Err(format!("reference field {ty} is not a word at offset {offset}")); }
                offsets.push(*offset);
            }
        }
        Ok(offsets)
    }

    fn store_entry_parameters(&mut self) -> Result<(), String> {
        let entry_block = self
            .function
            .blocks
            .get(&self.function.entry)
            .ok_or_else(|| format!("x86_64 lowering：函数 `{}` 缺少入口块", self.view.symbol))?;
        if entry_block.parameters.len() != self.view.param_types.len() {
            return Err(format!(
                "x86_64 lowering：函数 `{}` 入口块形参 {} 个与冻结签名 {} 个不一致",
                self.view.symbol,
                entry_block.parameters.len(),
                self.view.param_types.len()
            ));
        }
        let mut arguments = X64ArgumentAllocator::new();
        let hidden = usize::from(self.managed.is_some());
        if hidden != 0 {
            arguments.place(self.abi, 0, false).ok_or("managed context has no parameter placement")?;
            self.push(X64TextInstruction::LoadParam { index: 0, slot: self.context_slot() });
            self.push(X64TextInstruction::LoadSlot(self.context_slot()));
            self.push(X64TextInstruction::LoadFromRax);
            self.push(X64TextInstruction::StoreSlot(self.heap_slot()));
        }
        for (index, (parameter, _)) in entry_block.parameters.iter().enumerate() {
            let local = self
                .slots
                .block_param_locals
                .get(&(self.function.entry, index))
                .copied()
                .ok_or_else(|| format!("x86_64 lowering：函数 `{}` 入口形参 {index} 缺少局部槽", self.view.symbol))?;
            let ty = self
                .view
                .value_types
                .get(parameter)
                .or_else(|| self.view.param_types.get(index))
                .cloned();
            if let Some(ty) = &ty
                && !self.is_local_carrier(ty)
            {
                return Err(format!("x86_64 lowering：函数 `{}` 的形参类型 `{ty}` 没有 x86_64 槽载体", self.view.symbol));
            }
            let is_float = matches!(ty, Some(SemanticType::Float32 | SemanticType::Float64));
            let single = matches!(ty, Some(SemanticType::Float32));
            let placement = arguments.place(self.abi, index + hidden, is_float).ok_or_else(|| {
                format!("x86_64 lowering：函数 `{}` 的形参超过 {} 寄存器传参上限", self.view.symbol, self.abi.name())
            })?;
            match placement {
                X64ArgumentPlacement::Stack(stack_index) if is_float => {
                    self.push(X64TextInstruction::LoadStackParamXmm { index: stack_index, slot: local, single });
                }
                X64ArgumentPlacement::Stack(stack_index) => {
                    self.push(X64TextInstruction::LoadStackParam { index: stack_index, slot: local });
                }
                X64ArgumentPlacement::FloatRegister(register_index) => {
                    self.push(X64TextInstruction::LoadParamXmm { index: register_index, slot: local, single });
                }
                X64ArgumentPlacement::IntegerRegister(register_index) => {
                    self.push(X64TextInstruction::LoadParam { index: register_index, slot: local });
                }
            }
        }
        Ok(())
    }

    fn lower_block(&mut self, block: &ValkyrieMirBlock) -> Result<(), String> {
        self.push(X64TextInstruction::Label(block.id.0));
        for instruction in &block.instructions {
            self.publish_managed_roots(instruction)?;
            self.lower_instruction(instruction)?;
        }
        self.lower_terminator(&block.terminator)
    }

    fn lower_instruction(&mut self, instruction: &ValkyrieMirInstruction) -> Result<(), String> {
        if instruction.results.len() > 1 {
            return Err(format!(
                "x86_64 lowering 不支持多结果指令（results={}）: function={}",
                instruction.results.len(),
                self.view.symbol
            ));
        }
        match &instruction.operation {
            ValkyrieMirOperation::LoadConstant { constant } => {
                let local = self.require_output_local(instruction)?;
                if let ValkyrieMirConstant::Utf8(value) = constant
                    && let Some((constructor, _)) = self.text_constructor
                {
                    return self.emit_managed_text_literal(instruction, constructor, value, local);
                }
                // 浮点常量按结果槽的冻结宽度落位：`f64` 常量进 `f32` 槽时按目标精度
                // 舍入，避免把 64 位位模式原样塞进 32 位语义的槽。
                if let ValkyrieMirConstant::Float64(bits) = constant {
                    let single = matches!(self.slots.local_types.get(local as usize), Some(SemanticType::Float32));
                    let bits = if single { u64::from((f64::from_bits(*bits) as f32).to_bits()) } else { *bits };
                    self.push(X64TextInstruction::LoadI64(bits as i64));
                    self.push(X64TextInstruction::StoreSlot(local));
                    return Ok(());
                }
                self.emit_constant_to_rax(constant)?;
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            ValkyrieMirOperation::Copy { source } => {
                if instruction.results.first().is_some_and(|output| self.slots.direct_sum_fields.contains_key(output)) {
                    return Ok(());
                }
                let local = self.require_output_local(instruction)?;
                self.emit_operand_to_rax(*source)?;
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            ValkyrieMirOperation::StoreVar { value, .. } => {
                if instruction.results.first().is_some_and(|output| self.slots.direct_sum_fields.contains_key(output)) {
                    return Ok(());
                }
                if self.output_local(instruction)?.is_none() {
                    // 具名局部不在 native 后端物化；操作数本身是纯值，丢弃不产生副作用。
                    return Ok(());
                }
                let local = self.require_output_local(instruction)?;
                self.emit_operand_to_rax(*value)?;
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            ValkyrieMirOperation::Cast { source, ty } => {
                // 语言层 `as` 是表示转换：转换语义只由计划冻结的两端 `SemanticType`
                // 决定（槽位宽与符号性无法从 64 位帧槽反推），不得退化为 Copy。
                let local = self.require_output_local(instruction)?;
                let source_ty = self.operand_semantic_type(*source)?;
                let target = self
                    .ctx
                    .lower_type(*ty)
                    .map_err(|reason| format!("x86_64 lowering：`Cast` 目标类型投影失败：{reason}：function={}", self.view.symbol))?;
                if self.managed.is_some() {
                    self.verify_raw_pointer_cast(*source, &source_ty, &target)?;
                }
                self.emit_operand_to_rax(*source)?;
                self.emit_cast_conversion(&source_ty, &target)?;
                if matches!(target, SemanticType::Float32 | SemanticType::Float64) {
                    // 浮点目标的结果在 `xmm0`（整数目标在 `rax`）。
                    self.push(X64TextInstruction::StoreXmm0ToSlot { slot: local, single: matches!(target, SemanticType::Float32) });
                } else {
                    self.push(X64TextInstruction::StoreSlot(local));
                }
                Ok(())
            }
            ValkyrieMirOperation::Invoke { callee, arguments } => self.emit_call(instruction, callee, arguments),
            ValkyrieMirOperation::ArrayNew { array_type, length, initialization } => {
                let array_id = *array_type;
                let array_type = self
                    .ctx
                    .lower_type(*array_type)
                    .map_err(|reason| format!("x86_64 lowering：`ArrayNew` 类型投影失败：{reason}：function={}", self.view.symbol))?;
                let element = heap_array_element_type(&array_type).ok_or_else(|| {
                    format!("x86_64 lowering：`ArrayNew` 的类型 `{array_type}` 不是堆数组 `[T]`：function={}", self.view.symbol)
                })?;
                if !self.is_local_carrier(element) {
                    return Err(format!(
                        "x86_64 lowering：数组元素类型 `{element}` 没有 8 字节槽载体：function={}",
                        self.view.symbol
                    ));
                }
                match initialization {
                    ValkyrieMirArrayInitialization::Default => {
                        // `HeapAlloc(HEAP_ZERO_MEMORY)` 已把元素缓冲置零；标量元素的
                        // 语言默认值就是零，无需第二遍填充。
                    }
                    ValkyrieMirArrayInitialization::Fill(_) => {
                        return Err(format!(
                            "x86_64 lowering 尚不支持 `ArrayNew` 的 `Fill` 初始化：function={}",
                            self.view.symbol
                        ));
                    }
                }
                let rep = self.array_rep_for_type(array_id, element)?;
                let local = self.require_output_local(instruction)?;
                self.emit_operand_to_rax(*length)?;
                self.emit_array_object_allocation(&rep)?;
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            ValkyrieMirOperation::ArrayFromElements { array_type, elements, constructor } => {
                let array_id = *array_type;
                if let Some(constructor) = constructor {
                    return self.emit_bound_array_construction(instruction, array_id, elements, *constructor);
                }
                if self.ctx.linked().closed_host_representations.contains_key(&array_id) {
                    return Err(format!("no selected array construction binding for {array_id:?}: function={}", self.view.symbol));
                }
                let array_type = self
                    .ctx
                    .lower_type(*array_type)
                    .map_err(|reason| format!("x86_64 lowering：`ArrayFromElements` 类型投影失败：{reason}：function={}", self.view.symbol))?;
                let element_type = heap_array_element_type(&array_type).ok_or_else(|| {
                    format!(
                        "x86_64 lowering：`ArrayFromElements` 的类型 `{array_type}` 不是堆数组 `[T]`：function={}",
                        self.view.symbol
                    )
                })?;
                let rep = self.array_rep_for_type(array_id, element_type)?;
                let (width, _) = self.element_memory_shape(element_type, &rep)?;
                let count = i64::try_from(elements.len())
                    .map_err(|_| format!("x86_64 lowering：数组字面量长度超出 `i64`：function={}", self.view.symbol))?;
                let local = self.require_output_local(instruction)?;
                self.emit_array_allocation_constant(count, &rep)?;
                self.push(X64TextInstruction::StoreSlot(local));
                // 逐元素写入元素缓冲：值先落临时槽，地址由基址 + index*stride 求得。
                let base = self.reserve_temps(4);
                let base_slot = self.temp_slot(base, 0)?;
                let value_slot = self.temp_slot(base, 1)?;
                self.push(X64TextInstruction::LoadSlot(local));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_base_offset));
                self.push(X64TextInstruction::StoreSlot(base_slot));
                for (index, element) in elements.iter().enumerate() {
                    self.emit_operand_to_rax(*element)?;
                    self.push(X64TextInstruction::StoreSlot(value_slot));
                    self.push(X64TextInstruction::LoadSlot(base_slot));
                    let offset = i64::try_from(index)
                        .ok()
                        .and_then(|index| index.checked_mul(rep.element_stride))
                        .and_then(|offset| i32::try_from(offset).ok());
                    match offset {
                        Some(0) => {}
                        Some(offset) => self.push(X64TextInstruction::AddRaxImmediate(offset)),
                        None => {
                            let offset_slot = self.temp_slot(base, 2)?;
                            let offset = i64::try_from(index)
                                .ok()
                                .and_then(|index| index.checked_mul(rep.element_stride))
                                .ok_or_else(|| format!("数组字面量元素 {index} 的字节偏移溢出 i64：function={}", self.view.symbol))?;
                            self.push(X64TextInstruction::LoadSlot(base_slot));
                            self.push(X64TextInstruction::LoadI64(offset));
                            self.push(X64TextInstruction::StoreSlot(offset_slot));
                            self.push(X64TextInstruction::LoadSlotToRcx(offset_slot));
                            self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64Add));
                        }
                    }
                    self.push(X64TextInstruction::LoadSlotToRdx(value_slot));
                    self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width });
                }
                Ok(())
            }
            ValkyrieMirOperation::ArrayLength { array } => {
                let local = self.require_output_local(instruction)?;
                self.require_heap_array_operand(*array)?;
                let array_type = self.operand_semantic_type(*array)?;
                let element = heap_array_element_type(&array_type)
                    .ok_or_else(|| format!("x86_64 lowering：数组长度操作数 `{array_type}` 不是堆数组：function={}", self.view.symbol))?;
                let rep = self.array_rep_for_type(self.function.value_types[array], element)?;
                self.emit_operand_to_rax(*array)?;
                self.emit_array_length_from_rax(&rep);
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            ValkyrieMirOperation::ArrayGet { array, index } => {
                let local = self.require_output_local(instruction)?;
                self.require_heap_array_operand(*array)?;
                let array_type = self.operand_semantic_type(*array)?;
                let element = heap_array_element_type(&array_type)
                    .ok_or_else(|| format!("x86_64 lowering：数组读取操作数 `{array_type}` 不是堆数组：function={}", self.view.symbol))?;
                let rep = self.array_rep_for_type(self.function.value_types[array], element)?;
                let (width, signed) = self.element_memory_shape(&element, &rep)?;
                self.emit_array_bounds_check_rep(*array, *index, &rep)?;
                let base = self.reserve_temps(4);
                let array_slot = self.temp_slot(base, 0)?;
                let index_slot = self.temp_slot(base, 1)?;
                self.emit_operand_to_rax(*array)?;
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.emit_operand_to_rax(*index)?;
                self.push(X64TextInstruction::StoreSlot(index_slot));
                self.emit_array_element_address(array_slot, index_slot, &rep, self.temp_slot(base, 2)?)?;
                self.push(X64TextInstruction::LoadMemoryAtRax { width, signed });
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            ValkyrieMirOperation::ArraySet { array, index, value } => {
                if self.output_local(instruction)?.is_some() {
                    return Err(format!("x86_64 lowering：`ArraySet` 不得绑定结果槽：function={}", self.view.symbol));
                }
                self.require_heap_array_operand(*array)?;
                let array_type = self.operand_semantic_type(*array)?;
                let element = heap_array_element_type(&array_type)
                    .ok_or_else(|| format!("x86_64 lowering：数组写入操作数 `{array_type}` 不是堆数组：function={}", self.view.symbol))?;
                let rep = self.array_rep_for_type(self.function.value_types[array], element)?;
                let (width, _) = self.element_memory_shape(&element, &rep)?;
                self.emit_array_bounds_check_rep(*array, *index, &rep)?;
                let base = self.reserve_temps(5);
                let array_slot = self.temp_slot(base, 0)?;
                let index_slot = self.temp_slot(base, 1)?;
                let value_slot = self.temp_slot(base, 2)?;
                self.emit_operand_to_rax(*array)?;
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.emit_operand_to_rax(*index)?;
                self.push(X64TextInstruction::StoreSlot(index_slot));
                self.emit_operand_to_rax(*value)?;
                self.push(X64TextInstruction::StoreSlot(value_slot));
                self.emit_array_element_address(array_slot, index_slot, &rep, self.temp_slot(base, 3)?)?;
                self.push(X64TextInstruction::LoadSlotToRdx(value_slot));
                self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width });
                Ok(())
            }
            ValkyrieMirOperation::StructNew { nominal, fields } => self.emit_struct_new(instruction, *nominal, fields),
            ValkyrieMirOperation::TupleNew { fields, .. } => {
                let result = instruction
                    .results
                    .first()
                    .copied()
                    .ok_or_else(|| format!("x86_64 lowering：TupleNew 缺少结果值：function={}", self.view.symbol))?;
                let result_type = self
                    .function
                    .value_types
                    .get(&result)
                    .copied()
                    .ok_or_else(|| format!("x86_64 lowering：聚合值 `{result:?}` 缺少 Semantic MIR 类型事实：function={}", self.view.symbol))?;
                if !matches!(
                    self.ctx.linked().types.get(&result_type).map(|row| &row.kind),
                    Some(CanonicalTypeKind::Tuple(_)) | Some(CanonicalTypeKind::LabeledTuple { .. })
                ) {
                    return Err(format!(
                        "x86_64 lowering：TupleNew 结果不是 tuple 类型: {result_type:?}: function={}",
                        self.view.symbol
                    ));
                }
                let layout_id = self
                    .ctx
                    .layout_for_type(result_type)
                    .ok_or_else(|| format!("x86_64 lowering：TupleNew 缺少编译器绑定的布局身份: {result_type:?}: function={}", self.view.symbol))?;
                self.emit_tuple_new(instruction, layout_id, fields)
            }
            ValkyrieMirOperation::TupleGet { object, tuple_type, index } => {
                let layout_id = self
                    .ctx
                    .layout_for_type(*tuple_type)
                    .ok_or_else(|| format!("x86_64 lowering：TupleGet 缺少编译器绑定的布局身份: {tuple_type:?}: function={}", self.view.symbol))?;
                self.emit_tuple_get(instruction, *object, layout_id, *index)
            }
            ValkyrieMirOperation::AggregateCopy { source, destination } => {
                let source_type = self
                    .function
                    .value_types
                    .get(source)
                    .copied()
                    .ok_or_else(|| format!("x86_64 lowering：聚合值 `{source:?}` 缺少 Semantic MIR 类型事实：function={}", self.view.symbol))?;
                let destination_type = self
                    .function
                    .value_types
                    .get(destination)
                    .copied()
                    .ok_or_else(|| format!("x86_64 lowering：聚合值 `{destination:?}` 缺少 Semantic MIR 类型事实：function={}", self.view.symbol))?;
                if source_type != destination_type {
                    return Err(format!(
                        "x86_64 lowering：AggregateCopy 源与目标类型不一致: {source_type:?} != {destination_type:?}: function={}",
                        self.view.symbol
                    ));
                }
                let layout_id = self
                    .ctx
                    .layout_for_type(source_type)
                    .ok_or_else(|| format!("x86_64 lowering：AggregateCopy 缺少编译器绑定的布局身份: {source_type:?}: function={}", self.view.symbol))?;
                self.emit_aggregate_copy(instruction, layout_id, *source, *destination)
            }
            ValkyrieMirOperation::PointerDeref { pointer } => {
                let local = self.require_output_local(instruction)?;
                let pointer_ty = self
                    .function
                    .value_types
                    .get(pointer)
                    .copied()
                    .ok_or_else(|| format!("x86_64 lowering：PointerDeref 指针 `{pointer:?}` 缺少类型事实：function={}", self.view.symbol))?;
                let Some(CanonicalTypeKind::RawPointer { pointee, .. }) =
                    self.ctx.linked().types.get(&pointer_ty).map(|row| &row.kind)
                else {
                    return Err(format!(
                        "x86_64 lowering：PointerDeref 的操作数 `{pointer_ty:?}` 不是原始指针：function={}",
                        self.view.symbol
                    ));
                };
                let pointee_ty = self
                    .ctx
                    .lower_type(*pointee)
                    .map_err(|reason| format!("x86_64 lowering：PointerDeref 被指类型投影失败：{reason}：function={}", self.view.symbol))?;
                let (width, signed) = pointer_memory_shape(
                    &pointee_ty,
                    &self.ctx.linked().aggregate_layouts,
                    self.ctx.sum_layout_by_semantic_type(),
                    self.managed.is_some(),
                )
                    .map_err(|reason| format!("x86_64 lowering：PointerDeref {reason}：function={}", self.view.symbol))?;
                self.emit_operand_to_rax(*pointer)?;
                self.push(X64TextInstruction::LoadMemoryAtRax { width, signed });
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            ValkyrieMirOperation::PointerStore { pointer, value } => {
                if self.output_local(instruction)?.is_some() {
                    return Err(format!("x86_64 lowering：`PointerStore` 不得绑定结果槽：function={}", self.view.symbol));
                }
                let pointer_ty = self
                    .function
                    .value_types
                    .get(pointer)
                    .copied()
                    .ok_or_else(|| format!("x86_64 lowering：PointerStore 指针 `{pointer:?}` 缺少类型事实：function={}", self.view.symbol))?;
                let Some(CanonicalTypeKind::RawPointer { mutable: true, pointee }) =
                    self.ctx.linked().types.get(&pointer_ty).map(|row| &row.kind)
                else {
                    return Err(format!(
                        "x86_64 lowering：PointerStore 需要可变原始指针 ◆T 操作数：function={}",
                        self.view.symbol
                    ));
                };
                let pointee_ty = self
                    .ctx
                    .lower_type(*pointee)
                    .map_err(|reason| format!("x86_64 lowering：PointerStore 被指类型投影失败：{reason}：function={}", self.view.symbol))?;
                let (width, _) = pointer_memory_shape(
                    &pointee_ty,
                    &self.ctx.linked().aggregate_layouts,
                    self.ctx.sum_layout_by_semantic_type(),
                    self.managed.is_some(),
                )
                    .map_err(|reason| format!("x86_64 lowering：PointerStore {reason}：function={}", self.view.symbol))?;
                self.emit_operand_to_rdx(*value)?;
                self.emit_operand_to_rax(*pointer)?;
                self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width });
                Ok(())
            }
            ValkyrieMirOperation::FieldGet { object, field } => self.emit_field_get(instruction, *object, *field),
            ValkyrieMirOperation::FieldSet { object, field, value } => self.emit_field_set(instruction, *object, *field, *value),
            ValkyrieMirOperation::SumNew { nominal, variant, payload } => self.emit_sum_new(instruction, *nominal, *variant, payload.as_ref()),
            ValkyrieMirOperation::SumVariantIs { nominal, variant, object } => {
                self.emit_sum_variant_is(instruction, *nominal, *variant, *object)
            }
            ValkyrieMirOperation::SumPayloadGet { nominal, variant, object } => {
                self.emit_sum_payload_get(instruction, *nominal, *variant, *object)
            }
            ValkyrieMirOperation::NullIsNull { value } => {
                let local = self.require_output_local(instruction)?;
                let base = self.reserve_temps(2);
                let value_slot = self.temp_slot(base, 0)?;
                let zero_slot = self.temp_slot(base, 1)?;
                self.emit_operand_to_rax(*value)?;
                self.push(X64TextInstruction::StoreSlot(value_slot));
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(zero_slot));
                self.push(X64TextInstruction::LoadSlot(value_slot));
                self.push(X64TextInstruction::LoadSlotToRcx(zero_slot));
                self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64CompareEqual));
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            ValkyrieMirOperation::NullUnwrap { value } => {
                let local = self.require_output_local(instruction)?;
                let ty = self.operand_semantic_type(*value)?;
                match &ty {
                    SemanticType::Nullable(inner)
                        if matches!(
                            **inner,
                            SemanticType::Nominal { .. } | SemanticType::Apply(..) | SemanticType::Array(_) | SemanticType::Union(_)
                                | SemanticType::Utf8
                                | SemanticType::Utf16
                        ) => {}
                    _ => {
                        return Err(format!(
                            "x86_64 lowering：`NullUnwrap` 首期只开放引用可空（值可空需要装箱合同）：type={ty} function={}",
                            self.view.symbol
                        ));
                    }
                }
                // 引用可空：非空值就是同一个指针，语言已保证非空。
                self.emit_operand_to_rax(*value)?;
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            ValkyrieMirOperation::LoadFunctionRef { instance, environment, captured } => {
                let local = self.require_output_local(instruction)?;
                if self.ctx.imports().contains_key(instance) {
                    return Err(format!(
                        "x86_64 lowering：`LoadFunctionRef` 不能引用宿主导入 `{instance:?}`：function={}",
                        self.view.symbol
                    ));
                }
                if !self.reachable.contains(instance) {
                    return Err(format!(
                        "x86_64 lowering：`LoadFunctionRef` 目标 `{instance:?}` 不在可达函数集中：function={}",
                        self.view.symbol
                    ));
                }
                let name = self.names.get(instance).cloned().ok_or_else(|| {
                    format!("x86_64 lowering：`LoadFunctionRef` 目标 `{instance:?}` 缺少镜像符号名：function={}", self.view.symbol)
                })?;
                // 捕获环境只接受已定义的 SSA 值；常量环境没有语言侧的物化合同，
                // 到达目标层即合同破口，必须结构化失败而不是静默落零。
                let environment_value = match environment {
                    None => None,
                    Some(ValkyrieMirOperand::Value(value)) => Some(*value),
                    Some(ValkyrieMirOperand::Constant(_)) => {
                        return Err(format!(
                            "x86_64 lowering：`LoadFunctionRef` 的捕获环境必须是 SSA 值（常量环境未物化，捕获 [{}]）：function={}",
                            captured.join(", "),
                            self.view.symbol
                        ));
                    }
                };
                let base = self.reserve_temps(5);
                let pointer_slot = self.temp_slot(base, 0)?;
                let size_slot = self.temp_slot(base, 1)?;
                let auxiliary = self.temp_slot(base, 2)?;
                let condition = self.temp_slot(base, 3)?;
                let env_slot = self.temp_slot(base, 4)?;
                self.emit_object_allocation(CLOSURE_OBJECT_BYTES, |this| {
                    if let Some(value) = environment_value {
                        if !this.managed_operand_reference(value)? {
                            return Err("managed closure environment is not an object base".into());
                        }
                        return Ok(vec![CLOSURE_ENV_OFFSET as u32]);
                    }
                    Ok(Vec::new())
                }, size_slot, auxiliary, condition)?;
                self.push(X64TextInstruction::StoreSlot(pointer_slot));
                // 槽 0：函数代码地址（`LoadFunctionAddress` 由程序编码器回填 rel32）。
                self.push(X64TextInstruction::LoadFunctionAddress(name));
                self.push(X64TextInstruction::LoadSlotToRcx(pointer_slot));
                self.push(X64TextInstruction::StoreRaxToRcx);
                // 槽 1：捕获环境聚合指针；无捕获时显式写 0（不依赖分配器清零行为）。
                match environment_value {
                    Some(value) => {
                        self.emit_operand_to_rax(value)?;
                        self.push(X64TextInstruction::StoreSlot(env_slot));
                    }
                    None => {
                        self.push(X64TextInstruction::LoadI64(0));
                        self.push(X64TextInstruction::StoreSlot(env_slot));
                    }
                }
                self.push(X64TextInstruction::LoadSlot(pointer_slot));
                self.push(X64TextInstruction::LoadSlotToRcx(env_slot));
                self.push(X64TextInstruction::StoreRcxToRaxDisplacement(CLOSURE_ENV_OFFSET));
                self.push(X64TextInstruction::LoadSlot(pointer_slot));
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
        }
    }

    fn lower_terminator(&mut self, terminator: &ValkyrieMirTerminator) -> Result<(), String> {
        match terminator {
            ValkyrieMirTerminator::Return { value } => self.emit_return(value.as_ref()),
            ValkyrieMirTerminator::Jump { target, arguments } => self.emit_jump(*target, arguments),
            ValkyrieMirTerminator::Branch { condition, then_target, else_target } => {
                let targets_have_parameters = [then_target, else_target]
                    .into_iter()
                    .filter_map(|target| self.function.blocks.get(target))
                    .any(|block| !block.parameters.is_empty());
                if targets_have_parameters {
                    return Err(format!("x86_64 lowering 只支持无块参数的条件分支：function={}", self.view.symbol));
                }
                self.emit_operand_to_rax(*condition)?;
                self.push(X64TextInstruction::JumpIfZero(else_target.0));
                self.push(X64TextInstruction::Jump(then_target.0));
                Ok(())
            }
            // An uncaught payload has no boundary ABI yet. Report the existing
            // guest invocation failure without attempting to decode its carrier.
            ValkyrieMirTerminator::RaiseUncaught { .. } => {
                if self.managed.is_some() {
                    self.uses_failure_exit = true;
                    self.push(X64TextInstruction::Jump(self.failure_label));
                } else {
                    self.push(X64TextInstruction::Trap);
                }
                Ok(())
            }
            ValkyrieMirTerminator::Unreachable => {
                // `ud2`：到达即故障，不伪造返回。
                self.leave_managed_frame();
                self.push(X64TextInstruction::Trap);
                Ok(())
            }
            other => Err(format!("x86_64 lowering 尚不支持终结符 `{other:?}`: function={}", self.view.symbol)),
        }
    }

    fn emit_return(&mut self, value: Option<&MirValueId>) -> Result<(), String> {
        self.leave_managed_frame();
        let returns_unit = matches!(self.view.return_type, SemanticType::Unit | SemanticType::Bottom);
        match (value, returns_unit) {
            (None, true) => self.push(X64TextInstruction::LoadI64(0)),
            (None, false) => {
                return Err(format!("x86_64 lowering：非 void 函数 `{}` 缺少返回值", self.view.symbol));
            }
            (Some(value), false) => {
                if matches!(self.view.return_type, SemanticType::Float32 | SemanticType::Float64) {
                    let single = matches!(self.view.return_type, SemanticType::Float32);
                    let slot = self.emit_float_return_value(*value, single)?;
                    self.push(X64TextInstruction::LoadSlotToXmm0 { slot, single });
                } else {
                    self.emit_operand_to_rax(*value)?;
                }
            }
            (Some(_), true) => {
                return Err(format!("x86_64 lowering：函数 `{}` 返回了值但签名是 unit", self.view.symbol));
            }
        }
        // 尾声由程序装配器按 LIR `Return` 统一产生。
        self.push(X64TextInstruction::Return);
        Ok(())
    }

    fn emit_jump(&mut self, target: ValkyrieMirBlockId, arguments: &[MirValueId]) -> Result<(), String> {
        let target_block = self
            .function
            .blocks
            .get(&target)
            .ok_or_else(|| format!("x86_64 lowering：函数 `{}` 跳转目标块 {target:?} 不存在", self.view.symbol))?;
        if arguments.len() != target_block.parameters.len() {
            return Err(format!(
                "x86_64 lowering：跳转目标块 {target:?} 形参数量与实参不符: function={} expected={} actual={}",
                self.view.symbol,
                target_block.parameters.len(),
                arguments.len()
            ));
        }
        // 块参数走内部局部槽而不是调用 ABI 寄存器，因此不受平台整数实参上限约束；
        // 任意数量的跳转实参都由临时帧槽按序中转。
        // 先按序落到临时帧槽，再从临时槽装入目标块形参槽：
        // 这样源与目标槽重叠时也不会互相覆盖。
        let base = self.reserve_temps(arguments.len());
        for (index, argument) in arguments.iter().enumerate() {
            self.emit_operand_to_rax(*argument)?;
            let slot = self.temp_slot(base, index)?;
            self.push(X64TextInstruction::StoreSlot(slot));
        }
        for index in 0..arguments.len() {
            let local = self
                .slots
                .block_param_locals
                .get(&(target, index))
                .copied()
                .ok_or_else(|| format!("x86_64 lowering：跳转目标块 {target:?} 形参 {index} 缺少局部槽"))?;
            let slot = self.temp_slot(base, index)?;
            self.push(X64TextInstruction::LoadSlot(slot));
            self.push(X64TextInstruction::StoreSlot(local));
        }
        self.push(X64TextInstruction::Jump(target.0));
        Ok(())
    }

    fn emit_call(&mut self, instruction: &ValkyrieMirInstruction, callee: &ValkyrieMirCallee, arguments: &[MirValueId]) -> Result<(), String> {
        let instance = match callee {
            ValkyrieMirCallee::Item(instance) => *instance,
            ValkyrieMirCallee::Value(callee_value) => {
                return self.emit_indirect_call(instruction, *callee_value, arguments);
            }
            ValkyrieMirCallee::Witness(witness) => {
                // witness 必须在实例化固定点消去为 Item；到达目标层即合同破口。
                return Err(format!(
                    "canonical 未消去的 trait witness 分派到达目标层：trait={:?} method={:?} self_type={:?}；具体 witness 必须在实例化固定点冻结 `ItemInstanceId`",
                    witness.trait_declaration, witness.method_declaration, witness.self_type
                ));
            }
        };
        if let Some(import) = self.ctx.imports().get(&instance) {
            if let Some(&operation) = self.window_operations.get(&instance) {
                return self.emit_window_operation(instruction, operation, arguments);
            }
            if let Some(&operation) = self.plain_operations.get(&instance) {
                return self.emit_plain_storage_operation(instruction, operation, arguments);
            }
            if let Some(&operation) = self.typed_operations.get(&instance) {
                return self.emit_typed_storage_operation(instruction, operation, arguments);
            }
            // The runtime linker admits only the stable-reference identity leaf
            // here: it reads two borrowed bases, does not retain them or collect,
            // and uses the physical ABI without a hidden invocation argument.
            if let Some(name) = self.names.get(&instance) {
                if self.managed.is_some() && !import.links.iter().any(|link|
                    link.matches_host_platform("runtime") && matches!(link.locator_segments(), [abi, symbol]
                        if abi == object_runtime::ABI && symbol == object_runtime::SAME_OBJECT))
                {
                    return Err(format!("managed Win64 local import lacks a leaf contract: {instance:?}"));
                }
                let signature = &self.ctx.linked().imports[&import.index];
                if arguments.len() != signature.parameter_types.len()
                    || arguments.iter().zip(&signature.parameter_types).any(|(value, ty)| self.function.value_types.get(value) != Some(ty))
                    || instruction.results.len() != 1 || self.function.value_types.get(&instruction.results[0]) != Some(&signature.return_type)
                {
                    return Err(format!("inconsistent runtime call signature for {instance:?}"));
                }
                self.emit_call_arguments(name, &import.parameter_types, arguments)?;
                self.push(X64TextInstruction::Call(name.clone()));
                return self.store_call_result(instruction, name, &import.return_type);
            }
            if self.managed.is_some() {
                if let Some(link) = import.links.iter().find(|link|
                    x86_64_operator_target(link).is_some_and(is_typed_bridge_operator))
                {
                    return Err(format!("managed Win64 import lacks a heap-domain contract: {link} ({instance:?}) in {}", self.view.symbol));
                }
            }
            return self.emit_import_call(instruction, instance, arguments);
        }
        if !self.reachable.contains(&instance) {
            return Err(format!(
                "x86_64 lowering：同片段调用目标 `{instance:?}` 不在可达函数集中: function={}",
                self.view.symbol
            ));
        }
        let callee_view = self
            .ctx
            .view(&instance)
            .ok_or_else(|| format!("x86_64 lowering：调用目标 `{instance:?}` 缺少函数体: function={}", self.view.symbol))?;
        let name = self
            .names
            .get(&instance)
            .cloned()
            .ok_or_else(|| format!("x86_64 lowering：调用目标 `{instance:?}` 缺少镜像符号名: function={}", self.view.symbol))?;
        self.emit_guest_call_arguments(&callee_view.symbol, &callee_view.param_types, arguments)?;
        self.push(X64TextInstruction::Call(name));
        self.check_managed_call();
        self.store_call_result(instruction, &callee_view.symbol, &callee_view.return_type)
    }

    /// 经函数值 SSA 槽的间接调用：槽保存两槽闭包对象指针 `{code_ptr, env_ptr}`。
    ///
    /// 调用约定按「可见实参 + 尾环境形参」装载：捕获 lambda 的合成函数把环境
    /// 作为最后一个形参接收，因此调用点总是把闭包槽 1 的环境指针追加在可见实参
    /// 之后。无捕获函数没有尾形参，但按 Win64/SysV 调用约定会忽略多传的实参。
    fn emit_indirect_call(&mut self, instruction: &ValkyrieMirInstruction, callee_value: MirValueId, arguments: &[MirValueId]) -> Result<(), String> {
        let callee_type = self
            .function
            .value_types
            .get(&callee_value)
            .copied()
            .ok_or_else(|| format!("x86_64 lowering：间接调用 callee `{callee_value:?}` 缺少类型事实：function={}", self.view.symbol))?;
        let Some(CanonicalTypeKind::Function { parameters, return_type }) =
            self.ctx.linked().types.get(&callee_type).map(|row| &row.kind)
        else {
            return Err(format!(
                "x86_64 lowering：间接调用 callee `{callee_value:?}` 的类型不是函数类型：function={}",
                self.view.symbol
            ));
        };
        let param_types = parameters
            .iter()
            .map(|ty| self.ctx.lower_type(*ty).map_err(|reason| format!("x86_64 lowering：间接调用参数类型投影失败：{reason}：function={}", self.view.symbol)))
            .collect::<Result<Vec<_>, _>>()?;
        let return_type = self
            .ctx
            .lower_type(*return_type)
            .map_err(|reason| format!("x86_64 lowering：间接调用返回类型投影失败：{reason}：function={}", self.view.symbol))?;
        let symbol = format!("function-value#{callee_value:?}");
        if param_types.len() != arguments.len() {
            return Err(format!(
                "x86_64 lowering：调用 `{symbol}` 实参数量与冻结签名不符: function={} expected={} actual={}",
                self.view.symbol,
                param_types.len(),
                arguments.len()
            ));
        }
        let callee_local = self.value_local(callee_value)?;
        // 临时槽布局：0 = code_ptr、1 = env_ptr、2.. = 可见实参周转槽。
        let base = self.reserve_temps(arguments.len() + 2);
        let code_slot = self.temp_slot(base, 0)?;
        let env_slot = self.temp_slot(base, 1)?;
        // 先从闭包对象读出 code 与 env 并落入独立临时槽：实参周转会复用
        // `rax`/`rcx`/`rdx`，且 callee 槽可能与实参槽重叠。
        self.push(X64TextInstruction::LoadSlot(callee_local));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(CLOSURE_CODE_OFFSET));
        self.push(X64TextInstruction::StoreSlot(code_slot));
        self.push(X64TextInstruction::LoadSlot(callee_local));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(CLOSURE_ENV_OFFSET));
        self.push(X64TextInstruction::StoreSlot(env_slot));
        let mut slots = Vec::with_capacity(arguments.len() + 1);
        for (index, (argument, ty)) in arguments.iter().zip(&param_types).enumerate() {
            let slot = self.temp_slot(base, 2 + index)?;
            self.emit_operand_to_rax(*argument)?;
            self.push(X64TextInstruction::StoreSlot(slot));
            let float_width = match ty {
                SemanticType::Float32 => Some(true),
                SemanticType::Float64 => Some(false),
                _ => None,
            };
            slots.push((slot, float_width));
        }
        // 尾环境形参恒为整数/指针载体，位于全部可见实参之后。
        slots.push((env_slot, None));
        self.emit_guest_call_slots(&symbol, slots)?;
        self.push(X64TextInstruction::CallSlot { slot: code_slot });
        self.check_managed_call();
        self.store_call_result(instruction, &symbol, &return_type)
    }

    fn emit_call_arguments(&mut self, symbol: &str, parameter_types: &[SemanticType], arguments: &[MirValueId]) -> Result<(), String> {
        let slots = self.stage_call_arguments(symbol, parameter_types, arguments)?;
        self.emit_call_slots(symbol, slots)
    }

    // The host wrapper keeps the sealed holder rooted throughout the call.
    // Only a verifier-approved grant parameter can enter here. The address
    // never enters guest SSA and cannot escape or become a collection root.
    fn borrow_input_window(&mut self, grant: MirValueId) -> Result<(), String> {
        let runtime = self.managed.as_ref().ok_or("a rooted byte window requires a managed frame")?.runtime;
        let holder = self.value_local(grant)?;
        let base = self.alloc_persistent_slot()?;
        let len = self.alloc_persistent_slot()?;
        let scratch = self.reserve_temps(2);
        self.push(X64TextInstruction::LoadSlotAddress(base));
        self.push(X64TextInstruction::StoreSlot(scratch));
        self.push(X64TextInstruction::LoadSlotAddress(len));
        self.push(X64TextInstruction::StoreSlot(scratch + 1));
        let symbol = "nyar_gc_v0_borrow_byte_window";
        self.emit_integer_call_slots(symbol, &[self.heap_slot(), holder, scratch, scratch + 1])?;
        self.push(runtime.call(symbol));
        self.push(X64TextInstruction::ZeroExtend32);
        let ready = self.fresh_label();
        self.push(X64TextInstruction::JumpIfZero(ready));
        self.push(X64TextInstruction::Jump(self.failure_label));
        self.push(X64TextInstruction::Label(ready));
        self.uses_failure_exit = true;
        self.input_window = Some((base, len));
        Ok(())
    }

    fn emit_window_operation(
        &mut self, instruction: &ValkyrieMirInstruction, operation: super::byte_window::WindowOperation, arguments: &[MirValueId],
    ) -> Result<(), String> {
        use super::byte_window::WindowOperation;
        use X64TextInstruction as Lir;
        let output = self.require_output_local(instruction)?;
        match operation {
            WindowOperation::Length => {
                let (_, len) = self.input_window.ok_or("missing direct input window borrow")?;
                self.push(Lir::LoadSlot(len));
            }
            WindowOperation::ReadByte => {
                let (base, len) = self.input_window.ok_or("missing direct input window borrow")?;
                let index = self.value_local(arguments[1])?;
                self.instructions.extend([
                    Lir::LoadSlot(index), Lir::LoadSlotToRcx(len),
                    Lir::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned), Lir::JumpIfZero(self.failure_label),
                    Lir::LoadSlot(base), Lir::LoadSlotToRcx(index), Lir::Operator(X86_64OperatorCode::I64Add),
                    Lir::LoadMemoryAtRax { width: 1, signed: false },
                ]);
            }
            WindowOperation::CopyToFreshStorage(layout) | WindowOperation::TransferToFreshStorage(layout) => {
                let holder = self.layouts.layout(layout).ok_or("missing physical layout for fresh storage holder")?;
                let (size, alignment) = (holder.size, holder.align);
                let runtime = self.managed.as_ref().ok_or("owning a host window requires the selected tracing heap")?.runtime;
                let scratch = self.reserve_temps(7);
                let ready = self.fresh_label();
                // The frame publishes roots and allows collection before this operation.
                // Neither of the following ABI calls can collect. The source has a
                // root and the result becomes visible only after the backing is attached.
                self.instructions.extend(compiler_emitter::emitter_backend_machine::allocate_traced_object_win64(
                    runtime, self.heap_slot(), size, alignment, &[], scratch, ready, self.failure_label,
                )?);
                self.push(Lir::StoreSlot(output));
                let symbol = if matches!(operation, WindowOperation::TransferToFreshStorage(_)) {
                    "nyar_gc_v0_transfer_byte_window_to_storage"
                } else {
                    "nyar_gc_v0_copy_byte_window_to_storage"
                };
                self.emit_integer_call_slots(symbol, &[
                    self.heap_slot(), output, self.value_local(arguments[0])?, self.value_local(arguments[1])?, self.value_local(arguments[2])?,
                ])?;
                let attached = self.fresh_label();
                self.instructions.extend([
                    runtime.call(symbol), Lir::ZeroExtend32, Lir::JumpIfZero(attached), Lir::Jump(self.failure_label),
                    Lir::Label(attached), Lir::LoadSlot(output),
                ]);
                self.uses_failure_exit = true;
            }
        }
        self.push(Lir::StoreSlot(output));
        Ok(())
    }

    fn emit_managed_text_literal(
        &mut self, instruction: &ValkyrieMirInstruction, constructor: ItemInstanceId, value: &str, output: u16,
    ) -> Result<(), String> {
        use compiler_emitter::emitter_backend_machine::{Win64GuardedAllocation, Win64TraceRegion, allocate_windowed_win64, replace_root_snapshot};
        use X64TextInstruction as Lir;
        let frame = self.managed.as_ref().ok_or("UTF-8 literal requires the selected heap")?;
        let runtime = frame.runtime;
        let mut roots = frame.safepoints.get(&instruction.id).ok_or("missing UTF-8 literal safepoint")?.clone();
        let symbol = self.names.get(&constructor).ok_or("missing UTF-8 constructor symbol")?.clone();
        let base = self.reserve_temps(3);
        let length = self.temp_slot(base, 0)?;
        let window = self.temp_slot(base, 1)?;
        let zero = self.temp_slot(base, 2)?;
        let scratch = self.temp_slot(base, 3)?;
        self.instructions.extend([Lir::LoadStringLen(value.into()), Lir::StoreSlot(length)]);
        let ready = self.fresh_label();
        let shape = Win64GuardedAllocation {
            alignment: 1,
            prefix: Win64TraceRegion { bytes: 0, references: &[], conditional: &[] },
            tail: Some((Win64TraceRegion { bytes: 1, references: &[], conditional: &[] }, length)),
        };
        let (allocate, end) = allocate_windowed_win64(runtime, self.heap_slot(), shape, scratch, ready, self.failure_label)?;
        self.reserve_temps(usize::from(end - base).max(roots.len() + 6));
        self.instructions.extend(allocate);
        self.instructions.extend([
            Lir::StoreSlot(window), Lir::LoadStringPtr(value.into()), Lir::StoreSlot(zero),
            Lir::LoadSlotToRcx(zero), Lir::LoadSlotToRdx(length), Lir::LoadSlot(window), Lir::CopyBytes,
            Lir::LoadI64(0), Lir::StoreSlot(zero),
        ]);
        // The allocation is initialized and sealed before any guest code sees it.
        self.emit_integer_call_slots("seal literal window", &[self.heap_slot(), window, zero, length])?;
        let sealed = self.fresh_label();
        self.instructions.extend([
            runtime.call("nyar_gc_v0_seal_byte_window"), Lir::ZeroExtend32,
            Lir::JumpIfZero(sealed), Lir::Jump(self.failure_label), Lir::Label(sealed),
        ]);
        // A constructor safepoint may run even after its last use of the window.
        roots.push(window);
        self.instructions.extend(replace_root_snapshot(runtime, self.heap_slot(), &roots, scratch)?);
        let rooted = self.fresh_label();
        self.instructions.extend([Lir::JumpIfZero(rooted), Lir::Jump(self.failure_label), Lir::Label(rooted)]);
        self.emit_guest_call_slots(&symbol, vec![(window, None)])?;
        self.push(Lir::Call(symbol));
        self.check_managed_call();
        self.push(Lir::StoreSlot(output));
        Ok(())
    }

    fn plan_plain_storage_borrows(&mut self) -> Result<(), String> {
        if self.plain_operations.is_empty() { return Ok(()); }
        let mut views = BTreeSet::new();
        for block in self.function.blocks.values() {
            for instruction in &block.instructions {
                if let ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(instance), arguments } = &instruction.operation
                    && let Some(operation) = self.plain_operations.get(instance)
                {
                    views.extend(operation.access.borrows().iter().map(|&(index, writable)| (arguments[index], writable)));
                }
            }
        }
        for view in views {
            let slots = (self.alloc_persistent_slot()?, self.alloc_persistent_slot()?, self.alloc_persistent_slot()?);
            self.push(X64TextInstruction::LoadI64(0));
            self.push(X64TextInstruction::StoreSlot(slots.2));
            self.plain_borrows.insert(view, slots);
        }
        Ok(())
    }

    fn emit_plain_storage_operation(
        &mut self, instruction: &ValkyrieMirInstruction, operation: super::plain_storage::Operation, arguments: &[MirValueId],
    ) -> Result<(), String> {
        use super::{plain_storage::Access, storage_element::Element};
        use X64TextInstruction as Lir;
        let runtime = self.managed.as_ref().ok_or("fixed storage view requires the selected tracing heap")?.runtime;
        let (stride, align) = operation.element.physical_extent(self.layouts)?;
        if let Access::AllocateZeroed(layout) | Access::AllocateFilled(layout) = operation.access {
            let output = self.require_output_local(instruction)?;
            let count = self.value_local(arguments[0])?;
            let layout = self.layouts.layout(layout).ok_or("fixed storage lacks a physical holder layout")?;
            let (holder_size, holder_align) = (layout.size, layout.align);
            let scratch = self.reserve_temps(7);
            let allocated = self.fresh_label();
            // There is a safepoint before the two allocations; neither can
            // collect. A failed attach never publishes the fresh holder.
            self.instructions.extend(compiler_emitter::emitter_backend_machine::allocate_traced_object_win64(
                runtime, self.heap_slot(), holder_size, holder_align, &[], scratch, allocated, self.failure_label,
            )?);
            let alignment = self.temp_slot(scratch, 1)?;
            self.instructions.extend([
                Lir::StoreSlot(output), Lir::LoadI64(i64::from(stride)), Lir::StoreSlot(scratch),
                Lir::LoadI64(i64::from(align)), Lir::StoreSlot(alignment),
            ]);
            let symbol = "nyar_gc_v0_storage_allocate_plain_zeroed";
            self.emit_integer_call_slots(symbol, &[self.heap_slot(), output, scratch, alignment, count])?;
            let ready = self.fresh_label();
            self.instructions.extend([runtime.call(symbol), Lir::ZeroExtend32, Lir::JumpIfZero(ready), Lir::Jump(self.failure_label), Lir::Label(ready)]);
            if matches!(operation.access, Access::AllocateFilled(_)) {
                let initial = self.value_local(arguments[1])?;
                let base = self.temp_slot(scratch, 1)?;
                let remaining = self.temp_slot(scratch, 2)?;
                let width = self.temp_slot(scratch, 3)?;
                // The raw allocation starts zeroed, but the holder has not
                // escaped and neither the borrow nor the fill may collect.
                // Publish only after every slot contains a valid record.
                let next = self.fresh_label();
                let done = self.fresh_label();
                self.instructions.extend([Lir::LoadSlot(count), Lir::JumpIfZero(done)]);
                self.emit_plain_storage_borrow(runtime, output, true, stride, (base, remaining), scratch);
                self.instructions.extend([
                    Lir::LoadI64(i64::from(stride)), Lir::StoreSlot(width),
                    Lir::Label(next), Lir::LoadSlot(base), Lir::LoadSlotToRcx(initial), Lir::LoadSlotToRdx(width), Lir::CopyBytes,
                    Lir::LoadSlot(remaining), Lir::AddRaxImmediate(-1), Lir::StoreSlot(remaining), Lir::JumpIfZero(done),
                    Lir::LoadSlot(base), Lir::LoadSlotToRcx(width), Lir::Operator(X86_64OperatorCode::I64Add), Lir::StoreSlot(base),
                    Lir::Jump(next), Lir::Label(done),
                ]);
            }
            self.uses_failure_exit = true;
            return Ok(());
        }
        if matches!(operation.access, Access::CopyDisjoint) {
            let destination = self.acquire_plain_storage_view(runtime, arguments[0], true, stride)?;
            let source = self.acquire_plain_storage_view(runtime, arguments[2], false, stride)?;
            let destination_start = self.value_local(arguments[1])?;
            let source_start = self.value_local(arguments[3])?;
            let count = self.value_local(arguments[4])?;
            self.emit_plain_disjoint_copy(destination, source, destination_start, source_start, count, stride)?;
            self.uses_failure_exit = true;
            return Ok(());
        }
        if matches!(operation.access, Access::CopyFromRawDisjoint) {
            let destination = self.acquire_plain_storage_view(runtime, arguments[0], true, stride)?;
            let destination_start = self.value_local(arguments[1])?;
            let from = self.value_local(arguments[2])?;
            let count = self.value_local(arguments[3])?;
            self.emit_plain_copy_range_check(destination.1, destination_start, count);
            let done = self.fresh_label();
            self.instructions.extend([
                Lir::LoadSlot(count), Lir::JumpIfZero(done), Lir::LoadSlot(from), Lir::JumpIfZero(self.failure_label),
            ]);
            // The raw source is an already-authorized read pointer outside the
            // tracked object graph. Its initialization and extent are the caller's
            // obligation. The machine checks destination bounds, address overflow
            // and disjointness without exposing the destination's borrowed base.
            let to = self.reserve_temps(1);
            self.emit_plain_storage_address(destination.0, destination_start, stride);
            self.push(Lir::StoreSlot(to));
            self.emit_plain_disjoint_bytes(to, from, count, stride)?;
            self.push(Lir::Label(done));
            self.uses_failure_exit = true;
            return Ok(());
        }
        if let Access::Win64WidePath(call) = operation.access {
            return self.emit_win64_wide_path(instruction, call, arguments, stride, runtime);
        }
        let writable = matches!(operation.access, Access::Store);
        let (base, len) = self.acquire_plain_storage_view(runtime, arguments[0], writable, stride)?;
        if matches!(operation.access, Access::Length) {
            self.push(Lir::LoadSlot(len));
        } else {
            let index = self.value_local(arguments[1])?;
            self.instructions.extend([
                Lir::LoadSlot(index), Lir::LoadSlotToRcx(len),
                Lir::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned), Lir::JumpIfZero(self.failure_label),
            ]);
            match (operation.access, operation.element) {
                (Access::Load, Element::Scalar { width, signed }) => {
                    self.emit_plain_storage_address(base, index, stride);
                    self.push(Lir::LoadMemoryAtRax { width, signed });
                }
                (Access::Store, Element::Scalar { width, .. }) => {
                    self.emit_plain_storage_address(base, index, stride);
                    self.push(Lir::LoadSlotToRdx(self.value_local(arguments[2])?));
                    self.push(Lir::StoreMemoryAtRaxFromRdx { width });
                }
                (Access::Load, Element::Record { has_references: false, .. } | Element::Sum { has_references: false, .. }) => {
                    let output = self.require_output_local(instruction)?;
                    let scratch = self.reserve_temps(7);
                    let bytes = self.temp_slot(scratch, 1)?;
                    let allocated = self.fresh_label();
                    // A distinct value is materialized in a box; the window
                    // remains rooted and the checked address never escapes.
                    self.instructions.extend(compiler_emitter::emitter_backend_machine::allocate_traced_object_win64(
                        runtime, self.heap_slot(), stride, align, &[], scratch, allocated, self.failure_label,
                    )?);
                    self.push(Lir::StoreSlot(output));
                    self.emit_plain_storage_address(base, index, stride);
                    self.instructions.extend([
                        Lir::StoreSlot(scratch), Lir::LoadI64(i64::from(stride)), Lir::StoreSlot(bytes), Lir::LoadSlotToRdx(bytes),
                        Lir::LoadSlotToRcx(scratch), Lir::LoadSlot(output), Lir::CopyBytes,
                    ]);
                    self.push(Lir::LoadSlot(output));
                }
                (Access::Store, Element::Record { has_references: false, .. } | Element::Sum { has_references: false, .. }) => {
                    let source = self.value_local(arguments[2])?;
                    let scratch = self.reserve_temps(1);
                    self.instructions.extend([Lir::LoadI64(i64::from(stride)), Lir::StoreSlot(scratch)]);
                    self.emit_plain_storage_address(base, index, stride);
                    self.instructions.extend([Lir::LoadSlotToRcx(source), Lir::LoadSlotToRdx(scratch), Lir::CopyBytes]);
                }
                _ => return Err("unverified fixed storage access".into()),
            }
        }
        if !writable { self.push(Lir::StoreSlot(self.require_output_local(instruction)?)); }
        self.uses_failure_exit = true;
        Ok(())
    }

    fn emit_win64_wide_path(
        &mut self, instruction: &ValkyrieMirInstruction, call: super::win64_import::WidePathCall,
        holders: &[MirValueId], stride: u32, runtime: NativeRuntimeLink<'_>,
    ) -> Result<(), String> {
        use super::win64_import::WidePathCall;
        use X64TextInstruction as Lir;
        if self.abi != X64CallConv::Win64 || stride != 2 || holders.len() != call.borrows().len() {
            return Err("Win64 path import requires the bound two-byte UTF-16 windows".into());
        }
        let reject = self.fresh_label();
        let done = self.fresh_label();
        let mut bases = Vec::with_capacity(holders.len());
        for &holder in holders {
            let (base, length) = self.acquire_plain_storage_view(runtime, holder, false, stride)?;
            self.check_win64_path_terminator(base, length, reject);
            bases.push(base);
        }
        for (index, &slot) in bases.iter().enumerate() {
            self.push(Lir::LoadSlotToArg { slot, index: index as u8 });
        }
        if matches!(call, WidePathCall::ReplaceFile) {
            // MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH. No cross-volume copy.
            let flags = self.reserve_temps(1);
            self.instructions.extend([Lir::LoadI64(9), Lir::StoreSlot(flags), Lir::LoadSlotToArg { slot: flags, index: 2 }]);
        }
        self.push(Lir::CallImport { module: "kernel32.dll".into(), field: call.export().into() });
        match call {
            WidePathCall::DeleteFile => self.instructions.extend([
                Lir::SignExtend32, Lir::Jump(done), Lir::Label(reject), Lir::LoadI64(0),
            ]),
            WidePathCall::ReplaceFile => {
                let failed = self.fresh_label();
                let unspecified_failure = self.fresh_label();
                self.instructions.extend([
                    Lir::ZeroExtend32, Lir::JumpIfZero(failed), Lir::LoadI64(0), Lir::Jump(done),
                    Lir::Label(failed), Lir::CallImport { module: "kernel32.dll".into(), field: "GetLastError".into() },
                    Lir::ZeroExtend32, Lir::JumpIfZero(unspecified_failure), Lir::Jump(done),
                    Lir::Label(unspecified_failure), Lir::LoadI64(31), Lir::Jump(done), // ERROR_GEN_FAILURE
                    Lir::Label(reject), Lir::LoadI64(123), // ERROR_INVALID_NAME
                ]);
            }
        }
        self.push(Lir::Label(done));
        self.push(Lir::StoreSlot(self.require_output_local(instruction)?));
        self.uses_failure_exit = true;
        Ok(())
    }

    fn check_win64_path_terminator(&mut self, base: u16, length: u16, reject: u32) {
        use X64TextInstruction as Lir;
        let index = self.reserve_temps(1);
        let scan = self.fresh_label();
        let advance = self.fresh_label();
        self.instructions.extend([
            Lir::LoadSlot(length), Lir::JumpIfZero(reject),
            Lir::LoadI64(0), Lir::StoreSlot(index), Lir::Label(scan),
        ]);
        self.emit_plain_storage_address(base, index, 2);
        self.instructions.extend([
            Lir::LoadMemoryAtRax { width: 2, signed: false }, Lir::JumpIfZero(advance),
            Lir::LoadSlot(index), Lir::AddRaxImmediate(1), Lir::StoreSlot(index),
            Lir::LoadSlotToRcx(length), Lir::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned),
            Lir::JumpIfZero(reject), Lir::Jump(scan), Lir::Label(advance),
            // The first terminator must be the final code unit. An embedded
            // NUL must not silently target a shorter path.
            Lir::LoadSlot(index), Lir::AddRaxImmediate(1), Lir::LoadSlotToRcx(length),
            Lir::Operator(X86_64OperatorCode::I64CompareEqual), Lir::JumpIfZero(reject),
        ]);
    }

    /// The guest constructor owns publication and its private representation.
    fn emit_bound_array_construction(
        &mut self, instruction: &ValkyrieMirInstruction, array: compiler_types::TypeId,
        elements: &[MirValueId], constructor: ItemInstanceId,
    ) -> Result<(), String> {
        use super::storage_element::Element;
        use X64TextInstruction as Lir;
        use compiler_emitter::emitter_backend_machine::{Win64ConditionalReference, Win64TagTest, Win64TraceRegion,
            allocate_traced_object_win64, allocate_typed_storage_win64};

        let runtime = self.managed.as_ref().ok_or("selected array construction input requires its declared tracing domain")?.runtime;
        let invalid = || format!("invalid selected array constructor {constructor:?} for {array:?}");
        let body = self.ctx.function(&constructor).ok_or_else(invalid)?;
        let [(_, holder_type)] = body.parameters.as_slice() else { return Err(invalid()) };
        let layout = super::plain_storage::fresh_holder_layout(self.ctx, *holder_type).ok_or_else(invalid)?;
        let layout = self.layouts.layout(layout).ok_or_else(invalid)?;
        let Some(CanonicalTypeKind::Array { element, length: None }) = self.ctx.linked().types.get(&array).map(|row| &row.kind) else {
            return Err(invalid());
        };
        if super::plain_storage::element(self.ctx, *holder_type) != Some(*element) {
            return Err(invalid());
        }
        let plan = Element::classify(self.ctx, *element, self.text_constructor.map(|(_, layout)| layout))?
            .ok_or_else(|| format!("array constructor {constructor:?} has no closed storage plan for {element:?}: {}", super::storage_element::describe(self.ctx, *element)))?;
        let (bytes, alignment) = plan.physical_extent(self.layouts)?;
        let (references, tags) = self.storage_box_edges(plan)?;
        let tests = tags.into_iter().map(|expected| [Win64TagTest::U32 { offset: 0, expected }]).collect::<Vec<_>>();
        let conditional = tests.iter().map(|tests| Win64ConditionalReference { offset: SUM_PAYLOAD_OFFSET as u32, tests }).collect::<Vec<_>>();
        let region = Win64TraceRegion { bytes, references: &references, conditional: &conditional };
        let heap = self.heap_slot();
        let holder = self.reserve_temps(14);
        let count = self.temp_slot(holder, 1)?;
        let index_slot = self.temp_slot(holder, 2)?;
        let address = self.temp_slot(holder, 3)?;
        let width = self.temp_slot(holder, 4)?;
        let append = self.temp_slot(holder, 5)?;
        let working = self.temp_slot(holder, 6)?;
        let scratch = self.temp_slot(holder, 7)?;
        let ready = self.fresh_label();
        self.uses_failure_exit = true;
        // The preceding safepoint publishes the element operands. No operation
        // that materializes this private owner can collect or run guest code.
        self.instructions.extend(allocate_traced_object_win64(runtime, heap, layout.size, layout.align, &[], scratch, ready, self.failure_label)?);
        let length = i64::try_from(elements.len()).map_err(|_| "array literal length exceeds target integer range")?;
        self.instructions.extend([Lir::StoreSlot(holder), Lir::LoadI64(length), Lir::StoreSlot(count)]);
        let ready = self.fresh_label();
        let (allocate, end) = allocate_typed_storage_win64(runtime, heap, holder, alignment, region, count, scratch, ready, self.failure_label)?;
        self.reserve_temps(usize::from(end - holder));
        self.instructions.extend(allocate);
        self.instructions.extend([Lir::LoadI64(i64::from(bytes)), Lir::StoreSlot(width), Lir::LoadI64(1), Lir::StoreSlot(append)]);
        let detach = !self.storage_nested_boxes(plan)?.is_empty();
        for (index, &value) in elements.iter().enumerate() {
            let value = self.value_local(value)?;
            if detach {
                self.allocate_storage_box(plan, 7)?;
                self.push(Lir::StoreSlot(working));
                self.copy_storage_box(value, working, bytes, 7)?;
                self.detach_storage_members(plan, working, 7)?;
                self.push(Lir::LoadSlot(working));
            } else if plan.is_value_box() {
                self.push(Lir::LoadSlot(value));
            } else {
                self.push(Lir::LoadSlotAddress(value));
            }
            self.instructions.extend([Lir::StoreSlot(address), Lir::LoadI64(index as i64), Lir::StoreSlot(index_slot)]);
            let symbol = "nyar_gc_v0_storage_write";
            self.emit_integer_call_slots(symbol, &[heap, holder, index_slot, address, width, append])?;
            self.finish_storage_call(runtime, symbol)?;
        }
        // The complete holder crosses an ordinary guest call boundary. Its
        // callee entry roots the parameter before any collecting operation.
        let name = self.names.get(&constructor).ok_or_else(invalid)?.clone();
        self.emit_guest_call_slots(&name, vec![(holder, None)])?;
        self.push(Lir::Call(name.clone()));
        self.check_managed_call();
        let return_type = &self.ctx.view(&constructor).ok_or_else(invalid)?.return_type;
        self.store_call_result(instruction, &name, return_type)
    }

    fn emit_typed_storage_operation(
        &mut self, instruction: &ValkyrieMirInstruction, operation: super::typed_storage::Operation, arguments: &[MirValueId],
    ) -> Result<(), String> {
        use super::{storage_element::Element, typed_storage::Access};
        use X64TextInstruction as Lir;
        use compiler_emitter::emitter_backend_machine::{Win64ConditionalReference, Win64TagTest, Win64TraceRegion,
            allocate_traced_object_win64, allocate_typed_storage_win64};

        let runtime = self.managed.as_ref().ok_or("reference storage requires a selected tracing domain")?.runtime;
        let heap = self.heap_slot();
        let access = operation.access;
        let locals = arguments.iter().map(|&arg| self.value_local(arg)).collect::<Result<Vec<_>, _>>()?;
        let scratch = self.reserve_temps(7);
        self.uses_failure_exit = true;
        // Access and allocation share this same physical element shape. In
        // particular, a scalar payload can occupy the same bytes as a reference.
        let (bytes, alignment) = operation.element.physical_extent(self.layouts)?;
        let (references, tags) = self.storage_box_edges(operation.element)?;
        let tag_tests: Vec<_> = tags.into_iter().map(|expected| [Win64TagTest::U32 { offset: 0, expected }]).collect();
        let guarded = tag_tests.iter().map(|tests| Win64ConditionalReference { offset: SUM_PAYLOAD_OFFSET as u32, tests }).collect::<Vec<_>>();
        let region = Win64TraceRegion { bytes, references: &references, conditional: &guarded };
        if let Access::Reserve(layout) | Access::View { layout, .. } = access {
            let output = self.require_output_local(instruction)?;
            let layout = self.layouts.layout(layout).ok_or("reference storage lacks a physical holder layout")?;
            let ready = self.fresh_label();
            let (size, align) = (layout.size, layout.align);
            // No runtime call in this sequence collects. Only the source
            // holder (if any) needs to be published at the preceding safepoint.
            self.instructions.extend(allocate_traced_object_win64(runtime, heap, size, align, &[], scratch, ready, self.failure_label)?);
            self.push(Lir::StoreSlot(output));
            if matches!(access, Access::Reserve(_)) {
                let ready = self.fresh_label();
                let (attach, end) = allocate_typed_storage_win64(runtime, heap, output, alignment, region, locals[0], scratch, ready, self.failure_label)?;
                self.reserve_temps(usize::from(end - scratch));
                self.instructions.extend(attach);
                return Ok(());
            }
            let Access::View { writable, .. } = access else { unreachable!() };
            let flag = self.temp_slot(scratch, 0)?;
            self.instructions.extend([Lir::LoadI64(i64::from(writable)), Lir::StoreSlot(flag)]);
            let symbol = "nyar_gc_v0_storage_view";
            self.emit_integer_call_slots(symbol, &[heap, output, locals[0], locals[1], locals[2], flag])?;
            return self.finish_storage_call(runtime, symbol);
        }

        if matches!(access, Access::Capacity | Access::Length) {
            let output = self.require_output_local(instruction)?;
            self.instructions.extend([Lir::LoadSlotAddress(output), Lir::StoreSlot(scratch)]);
            let symbol = if matches!(access, Access::Capacity) { "nyar_gc_v0_storage_capacity" } else { "nyar_gc_v0_storage_length" };
            self.emit_integer_call_slots(symbol, &[heap, locals[0], scratch])?;
            return self.finish_storage_call(runtime, symbol);
        }

        if matches!(access, Access::AppendRange) {
            let symbol = "nyar_gc_v0_storage_append_range";
            self.emit_integer_call_slots(symbol, &[heap, locals[0], locals[1], locals[2], locals[3], locals[4]])?;
            return self.finish_storage_call(runtime, symbol);
        }

        if matches!(access, Access::Truncate) {
            let symbol = "nyar_gc_v0_storage_truncate";
            self.emit_integer_call_slots(symbol, &[heap, locals[0], locals[1]])?;
            return self.finish_storage_call(runtime, symbol);
        }

        let output = matches!(access, Access::Load { .. }).then(|| self.require_output_local(instruction)).transpose()?;
        let value = output.unwrap_or_else(|| locals[if matches!(access, Access::Insert) { 3 } else { 2 }]);
        let address = self.temp_slot(scratch, 0)?;
        let width = self.temp_slot(scratch, 1)?;
        let append = self.temp_slot(scratch, 2)?;
        if !operation.element.is_value_box() {
            self.push(Lir::LoadSlotAddress(value));
        } else {
            // Writes with nested value boxes take a private snapshot before
            // publishing the slot. Bulk copies can share those snapshots:
            // a load also detaches nested values before returning to MIR.
            let working = self.temp_slot(scratch, 6)?;
            if let Some(output) = output {
                self.allocate_storage_box(operation.element, 7)?;
                self.push(Lir::StoreSlot(output));
                self.push(Lir::LoadSlot(output));
            } else if !self.storage_nested_boxes(operation.element)?.is_empty() {
                self.allocate_storage_box(operation.element, 7)?;
                self.push(Lir::StoreSlot(working));
                self.copy_storage_box(value, working, bytes, 7)?;
                self.detach_storage_members(operation.element, working, 7)?;
                self.push(Lir::LoadSlot(working));
            } else {
                self.push(Lir::LoadSlot(value));
            }
        }
        self.instructions.extend([Lir::StoreSlot(address), Lir::LoadI64(i64::from(bytes)), Lir::StoreSlot(width)]);
        if let Some(output) = output {
            let symbol = if matches!(access, Access::Load { fixed: true }) { "nyar_gc_v0_storage_read_view" } else { "nyar_gc_v0_storage_read" };
            self.emit_integer_call_slots(symbol, &[heap, locals[0], locals[1], address, width])?;
            self.finish_storage_call(runtime, symbol)?;
            self.detach_storage_members(operation.element, output, 7)
        } else if matches!(access, Access::Insert) {
            let symbol = "nyar_gc_v0_storage_insert";
            self.emit_integer_call_slots(symbol, &[heap, locals[0], locals[1], locals[2], address, width])?;
            self.finish_storage_call(runtime, symbol)
        } else if matches!(access, Access::Replace { fixed: true }) {
            let symbol = "nyar_gc_v0_storage_replace_view";
            self.emit_integer_call_slots(symbol, &[heap, locals[0], locals[1], address, width])?;
            self.finish_storage_call(runtime, symbol)
        } else {
            let symbol = "nyar_gc_v0_storage_write";
            self.instructions.extend([Lir::LoadI64(i64::from(matches!(access, Access::Append))), Lir::StoreSlot(append)]);
            self.emit_integer_call_slots(symbol, &[heap, locals[0], locals[1], address, width, append])?;
            self.finish_storage_call(runtime, symbol)
        }
    }

    fn storage_record_members(&self, ty: compiler_types::TypeId, layout: LayoutId) -> Result<Vec<(u32, super::storage_element::Element)>, String> {
        use super::storage_element::{Element, record_members};
        let fields = &self.layouts.layout(layout).ok_or("missing storage record extent")?.fields;
        let utf8 = self.text_constructor.map(|(_, layout)| layout);
        record_members(self.ctx, ty, layout)?.into_iter().zip(fields).map(|(member, field)| {
            let plan = Element::classify(self.ctx, member, utf8)?.ok_or_else(|| format!("no storage plan for member {member:?}"))?;
            let valid = match plan {
                Element::Scalar { width, .. } => field.size >= u32::from(width) && matches!(field.size, 4 | 8),
                _ => field.size == 8 && field.offset % 8 == 0,
            };
            if !valid { return Err(format!("invalid storage carrier for {ty:?}.{} ({member:?})", field.name)); }
            Ok((field.offset, plan))
        }).collect()
    }

    fn storage_sum_members(&self, nominal: NominalInstanceId) -> Result<Vec<(u32, super::storage_element::Element)>, String> {
        use super::storage_element::{Element, sum_members};
        let utf8 = self.text_constructor.map(|(_, layout)| layout);
        sum_members(self.ctx, nominal).map(|(tag, member)| {
            Element::classify(self.ctx, member, utf8)?.map(|plan| (tag, plan))
                .ok_or_else(|| format!("no storage plan for {nominal:?} tag {tag} payload {member:?}"))
        }).collect()
    }

    fn storage_box_edges(&self, element: super::storage_element::Element) -> Result<(Vec<u32>, Vec<u32>), String> {
        use super::storage_element::Element;
        let edge = |plan: Element| matches!(plan, Element::Reference) || plan.is_value_box();
        Ok(match element {
            Element::Reference => (vec![0], vec![]),
            Element::Record { ty, layout, .. } => (self.storage_record_members(ty, layout)?.into_iter()
                .filter_map(|(offset, plan)| edge(plan).then_some(offset)).collect(), vec![]),
            Element::Sum { nominal, .. } => (vec![], self.storage_sum_members(nominal)?.into_iter()
                .filter_map(|(tag, plan)| edge(plan).then_some(tag)).collect()),
            _ => (vec![], vec![]),
        })
    }

    fn storage_nested_boxes(&self, element: super::storage_element::Element) -> Result<Vec<(Option<u32>, u32, super::storage_element::Element)>, String> {
        use super::storage_element::Element;
        Ok(match element {
            Element::Record { ty, layout, .. } => self.storage_record_members(ty, layout)?.into_iter()
                .filter_map(|(offset, plan)| plan.is_value_box().then_some((None, offset, plan))).collect(),
            Element::Sum { nominal, .. } => self.storage_sum_members(nominal)?.into_iter()
                .filter_map(|(tag, plan)| plan.is_value_box().then_some((Some(tag), SUM_PAYLOAD_OFFSET as u32, plan))).collect(),
            _ => vec![],
        })
    }

    fn allocate_storage_box(&mut self, element: super::storage_element::Element, start: usize) -> Result<(), String> {
        use compiler_emitter::emitter_backend_machine::{Win64ConditionalReference, Win64GuardedAllocation, Win64TagTest, Win64TraceRegion,
            allocate_guarded_win64, allocate_traced_object_win64};
        let (bytes, alignment) = element.physical_extent(self.layouts)?;
        let (references, tags) = self.storage_box_edges(element)?;
        let runtime = self.managed.as_ref().ok_or("storage box requires a tracing domain")?.runtime;
        let heap = self.heap_slot();
        let base = self.reserve_temps(start + references.len() + 7);
        let scratch = self.temp_slot(base, start)?;
        let ready = self.fresh_label();
        // The entire private snapshot is built between safepoints. Allocation,
        // slot transfer and copying do not collect or run guest code.
        if tags.is_empty() {
            self.instructions.extend(allocate_traced_object_win64(runtime, heap, bytes, alignment, &references, scratch, ready, self.failure_label)?);
        } else {
            let tests: Vec<_> = tags.into_iter().map(|expected| [Win64TagTest::U32 { offset: 0, expected }]).collect();
            let guarded: Vec<_> = tests.iter().map(|tests| Win64ConditionalReference { offset: SUM_PAYLOAD_OFFSET as u32, tests }).collect();
            let prefix = Win64TraceRegion { bytes, references: &references, conditional: &guarded };
            let (allocate, end) = allocate_guarded_win64(runtime, heap, Win64GuardedAllocation { alignment, prefix, tail: None }, scratch, ready, self.failure_label)?;
            self.reserve_temps(usize::from(end - base));
            self.instructions.extend(allocate);
        }
        Ok(())
    }

    fn copy_storage_box(&mut self, source: u16, target: u16, bytes: u32, start: usize) -> Result<(), String> {
        use X64TextInstruction as Lir;
        if bytes == 0 { return Ok(()); }
        let base = self.reserve_temps(start + 1);
        let size = self.temp_slot(base, start)?;
        self.instructions.extend([Lir::LoadI64(i64::from(bytes)), Lir::StoreSlot(size), Lir::LoadSlotToRdx(size),
            Lir::LoadSlotToRcx(source), Lir::LoadSlot(target), Lir::CopyBytes]);
        Ok(())
    }

    fn detach_storage_members(&mut self, element: super::storage_element::Element, target: u16, start: usize) -> Result<(), String> {
        use X64TextInstruction as Lir;
        for (tag, offset, member) in self.storage_nested_boxes(element)? {
            let next = self.fresh_label();
            let base = self.reserve_temps(start + 2);
            let source_slot = self.temp_slot(base, start)?;
            let new_slot = self.temp_slot(base, start + 1)?;
            if let Some(tag) = tag {
                self.instructions.extend([Lir::LoadI64(i64::from(tag)), Lir::StoreSlot(source_slot), Lir::LoadSlot(target),
                    Lir::LoadDwordFromRax, Lir::LoadSlotToRcx(source_slot), Lir::Operator(X86_64OperatorCode::I64CompareEqual), Lir::JumpIfZero(next)]);
            }
            let offset = i32::try_from(offset).map_err(|_| "storage field displacement overflow")?;
            self.instructions.extend([Lir::LoadSlot(target), Lir::LoadFromRaxDisplacement(offset),
                Lir::JumpIfZero(self.failure_label), Lir::StoreSlot(source_slot)]);
            self.allocate_storage_box(member, start + 2)?;
            self.push(Lir::StoreSlot(new_slot));
            let (bytes, _) = member.physical_extent(self.layouts)?;
            self.copy_storage_box(source_slot, new_slot, bytes, start + 2)?;
            self.detach_storage_members(member, new_slot, start + 2)?;
            self.instructions.extend([Lir::LoadSlotToRdx(new_slot), Lir::LoadSlot(target), Lir::StoreRdxToRaxDisplacement(offset), Lir::Label(next)]);
        }
        Ok(())
    }

    fn finish_storage_call(&mut self, runtime: NativeRuntimeLink<'_>, symbol: &str) -> Result<(), String> {
        use X64TextInstruction as Lir;
        let ready = self.fresh_label();
        self.instructions.extend([runtime.call(symbol), Lir::ZeroExtend32, Lir::JumpIfZero(ready), Lir::Jump(self.failure_label), Lir::Label(ready)]);
        Ok(())
    }

    fn acquire_plain_storage_view(
        &mut self, runtime: NativeRuntimeLink<'_>, holder: MirValueId, writable: bool, width: u32,
    ) -> Result<(u16, u16), String> {
        use X64TextInstruction as Lir;
        let &(base, len, acquired) = self.plain_borrows.get(&(holder, writable)).ok_or("missing fixed storage borrow slots")?;
        let holder_slot = self.value_local(holder)?;
        let borrow = self.fresh_label();
        let use_view = self.fresh_label();
        // Acquire lazily: a view in a skipped branch must not be checked or
        // fail early. A fixed view cannot resize, revoke its grant, or move.
        self.instructions.extend([
            Lir::LoadSlot(acquired), Lir::JumpIfZero(borrow), Lir::Jump(use_view), Lir::Label(borrow),
        ]);
        let scratch = self.reserve_temps(1);
        self.emit_plain_storage_borrow(runtime, holder_slot, writable, width, (base, len), scratch);
        self.instructions.extend([Lir::LoadI64(1), Lir::StoreSlot(acquired), Lir::Label(use_view)]);
        Ok((base, len))
    }

    fn emit_plain_storage_borrow(
        &mut self, runtime: NativeRuntimeLink<'_>, holder: u16, writable: bool, width: u32, result: (u16, u16), scratch: u16,
    ) {
        use X64TextInstruction as Lir;
        let (base, len) = result;
        let finish = self.fresh_label();
        self.instructions.extend([
            Lir::LoadSlotToArg { slot: self.heap_slot(), index: 0 },
            Lir::LoadSlotToArg { slot: holder, index: 1 },
            Lir::LoadI64(i64::from(width)), Lir::StoreSlot(scratch), Lir::LoadSlotToArg { slot: scratch, index: 2 },
            Lir::LoadI64(i64::from(writable)), Lir::StoreSlot(scratch), Lir::LoadSlotToArg { slot: scratch, index: 3 },
            Lir::StoreSlotAddressToStackArg { slot: base, index: 0 }, Lir::StoreSlotAddressToStackArg { slot: len, index: 1 },
            runtime.call("nyar_gc_v0_borrow_plain_storage_view"), Lir::ZeroExtend32, Lir::JumpIfZero(finish), Lir::Jump(self.failure_label),
            Lir::Label(finish),
        ]);
    }

    fn emit_plain_storage_address(&mut self, base: u16, index: u16, width: u32) {
        use X64TextInstruction as Lir;
        self.emit_plain_storage_scale(index, width);
        self.instructions.extend([Lir::LoadSlotToRcx(base), Lir::Operator(X86_64OperatorCode::I64Add)]);
    }

    fn emit_plain_storage_scale(&mut self, count: u16, width: u32) {
        use X64TextInstruction as Lir;
        if width.is_power_of_two() {
            self.push(Lir::LoadSlot(count));
            if width != 1 { self.push(Lir::ShiftLeftRaxImmediate(width.trailing_zeros() as u8)); }
        } else {
            // The allocator checked capacity * stride. The caller has
            // already checked the requested range against that capacity.
            self.instructions.extend([
                Lir::LoadI64(i64::from(width)), Lir::LoadSlotToRcx(count),
                Lir::Operator(X86_64OperatorCode::I64Multiply),
            ]);
        }
    }

    fn emit_plain_copy_range_check(&mut self, length: u16, start: u16, count: u16) {
        use X64TextInstruction as Lir;
        let valid = self.fresh_label();
        let fits = self.fresh_label();
        self.instructions.extend([
            Lir::LoadSlot(length), Lir::LoadSlotToRcx(start), Lir::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned),
            Lir::JumpIfZero(valid), Lir::Jump(self.failure_label), Lir::Label(valid),
            Lir::LoadSlot(length), Lir::LoadSlotToRcx(start), Lir::Operator(X86_64OperatorCode::I64Subtract),
            Lir::LoadSlotToRcx(count), Lir::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned),
            Lir::JumpIfZero(fits), Lir::Jump(self.failure_label), Lir::Label(fits),
        ]);
    }

    fn emit_plain_disjoint_copy(
        &mut self, destination: (u16, u16), source: (u16, u16), destination_start: u16, source_start: u16, count: u16, width: u32,
    ) -> Result<(), String> {
        use X64TextInstruction as Lir;
        let scratch = self.reserve_temps(2);
        let to = self.temp_slot(scratch, 0)?;
        let from = self.temp_slot(scratch, 1)?;
        self.emit_plain_copy_range_check(destination.1, destination_start, count);
        self.emit_plain_copy_range_check(source.1, source_start, count);
        let done = self.fresh_label();
        self.instructions.extend([Lir::LoadSlot(count), Lir::JumpIfZero(done)]);
        self.emit_plain_storage_address(destination.0, destination_start, width);
        self.push(Lir::StoreSlot(to));
        self.emit_plain_storage_address(source.0, source_start, width);
        self.push(Lir::StoreSlot(from));
        self.emit_plain_disjoint_bytes(to, from, count, width)?;
        self.push(Lir::Label(done));
        Ok(())
    }

    // Destination capacity and the layout width prove that count * width
    // fits. Check both ends before looking for a disjoint interval, including
    // when the source pointer came from outside the heap.
    fn emit_plain_disjoint_bytes(&mut self, to: u16, from: u16, count: u16, width: u32) -> Result<(), String> {
        use X64TextInstruction as Lir;
        // Slots 0 and 1 may already contain the two addresses.
        let temp = self.reserve_temps(5);
        let bytes = self.temp_slot(temp, 2)?;
        let to_end = self.temp_slot(temp, 3)?;
        let from_end = self.temp_slot(temp, 4)?;
        self.emit_plain_storage_scale(count, width);
        self.push(Lir::StoreSlot(bytes));
        for (start, end) in [(to, to_end), (from, from_end)] {
            let fits = self.fresh_label();
            self.instructions.extend([
                Lir::LoadSlot(start), Lir::LoadSlotToRcx(bytes), Lir::Operator(X86_64OperatorCode::I64Add), Lir::StoreSlot(end),
                Lir::LoadSlotToRcx(start), Lir::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned),
                Lir::JumpIfZero(fits), Lir::Jump(self.failure_label), Lir::Label(fits),
            ]);
        }
        let copy = self.fresh_label();
        for (other, end) in [(from, to_end), (to, from_end)] {
            self.instructions.extend([
                Lir::LoadSlot(other), Lir::LoadSlotToRcx(end), Lir::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned),
                Lir::JumpIfZero(copy),
            ]);
        }
        self.instructions.extend([
            Lir::Jump(self.failure_label), Lir::Label(copy), Lir::LoadSlot(to), Lir::LoadSlotToRcx(from),
            Lir::LoadSlotToRdx(bytes), Lir::CopyBytes,
        ]);
        Ok(())
    }

    fn emit_guest_call_arguments(&mut self, symbol: &str, parameter_types: &[SemanticType], arguments: &[MirValueId]) -> Result<(), String> {
        let slots = self.stage_call_arguments(symbol, parameter_types, arguments)?;
        self.emit_guest_call_slots(symbol, slots)
    }

    fn emit_guest_call_slots(&mut self, symbol: &str, slots: Vec<(u16, Option<bool>)>) -> Result<(), String> {
        let context = self.managed.as_ref().map(|_| (self.context_slot(), None));
        self.emit_call_slots(symbol, context.into_iter().chain(slots))
    }

    fn stage_call_arguments(&mut self, symbol: &str, parameter_types: &[SemanticType], arguments: &[MirValueId]) -> Result<Vec<(u16, Option<bool>)>, String> {
        if parameter_types.len() != arguments.len() {
            return Err(format!(
                "x86_64 lowering：调用 `{}` 实参数量与冻结签名不符: function={} expected={} actual={}",
                symbol,
                self.view.symbol,
                parameter_types.len(),
                arguments.len()
            ));
        }
        // 与块参数周转同理：先全部落临时槽，再按序装入实参寄存器。
        let base = self.reserve_temps(arguments.len());
        let mut slots = Vec::with_capacity(arguments.len());
        for (index, (argument, ty)) in arguments.iter().zip(parameter_types).enumerate() {
            let slot = self.temp_slot(base, index)?;
            self.emit_operand_to_rax(*argument)?;
            self.push(X64TextInstruction::StoreSlot(slot));
            let float_width = match ty {
                SemanticType::Float32 => Some(true),
                SemanticType::Float64 => Some(false),
                _ => None,
            };
            slots.push((slot, float_width));
        }
        Ok(slots)
    }

    // ABI pointers and out parameters are already materialized in physical slots.
    fn emit_integer_call_slots(&mut self, symbol: &str, slots: &[u16]) -> Result<(), String> {
        self.emit_call_slots(symbol, slots.iter().map(|&slot| (slot, None)))
    }

    fn emit_call_slots(&mut self, symbol: &str, slots: impl IntoIterator<Item = (u16, Option<bool>)>) -> Result<(), String> {
        let mut allocator = X64ArgumentAllocator::new();
        for (index, (slot, float_width)) in slots.into_iter().enumerate() {
            let placement = allocator.place(self.abi, index, float_width.is_some()).ok_or_else(|| {
                format!("x86_64 lowering：调用 `{symbol}` 的实参超出 {} 参数布局能力", self.abi.name())
            })?;
            self.push(match placement {
                X64ArgumentPlacement::IntegerRegister(index) => X64TextInstruction::LoadSlotToArg { slot, index },
                X64ArgumentPlacement::FloatRegister(index) => X64TextInstruction::LoadSlotToXmmArg {
                    slot,
                    index,
                    single: float_width == Some(true),
                },
                X64ArgumentPlacement::Stack(index) => X64TextInstruction::StoreSlotToStackArg { slot, index },
            });
        }
        Ok(())
    }

    fn store_call_result(&mut self, instruction: &ValkyrieMirInstruction, symbol: &str, return_type: &SemanticType) -> Result<(), String> {
        if matches!(return_type, SemanticType::Unit | SemanticType::Bottom) {
            if self.output_local(instruction)?.is_some() {
                return Err(format!(
                    "x86_64 lowering：void 调用 `{}` 不得绑定结果槽: function={}",
                    symbol, self.view.symbol
                ));
            }
            return Ok(());
        }
        let local = self.require_output_local(instruction)?;
        if matches!(return_type, SemanticType::Boolean) {
            // C `_Bool` / Win64 只保证返回寄存器低字节为 0/1；进入语言槽前统一规范成布尔。
            self.push(X64TextInstruction::ToBool);
        }
        if matches!(return_type, SemanticType::Float32 | SemanticType::Float64) {
            let single = matches!(return_type, SemanticType::Float32);
            self.push(X64TextInstruction::StoreXmm0ToSlot { slot: local, single });
        } else {
            self.push(X64TextInstruction::StoreSlot(local));
        }
        Ok(())
    }

    fn emit_c_import(
        &mut self,
        instruction: &ValkyrieMirInstruction,
        instance: ItemInstanceId,
        symbol: &str,
        locator: &[String],
        parameter_types: &[SemanticType],
        return_type: &SemanticType,
        arguments: &[MirValueId],
    ) -> Result<(), String> {
        let [library, field] = locator else {
            return Err(format!("C import `{symbol}` requires a library and an export name"));
        };
        let is_static = library.to_ascii_lowercase().ends_with(".lib");
        if self.managed.is_some() && !is_static
            && !(self.abi == X64CallConv::Win64
                && super::win64_import::scalar_query(library, field, parameter_types, return_type)
                && self.matches_frozen_scalar_import(instance, instruction, arguments))
        {
            return Err(format!("managed Win64 import lacks a heap-domain contract: {library}::{field} in {}", self.view.symbol));
        }
        let linked = self.ctx.linked();
        let sum_layouts = self.ctx.sum_layout_by_semantic_type();
        let is_c_scalar = |ty: &SemanticType| {
            is_reference_carrier(ty, &linked.aggregate_layouts, sum_layouts)
                || matches!(ty, SemanticType::Boolean | SemanticType::Float32 | SemanticType::Float64 | SemanticType::RawPointer { .. })
                || (x64_int_shape(ty).is_some() && !matches!(ty, SemanticType::Character))
        };
        for (index, ty) in parameter_types.iter().enumerate() {
            if !is_c_scalar(ty) {
                return Err(format!("C import `{symbol}` argument {index} has no C ABI carrier: {ty}"));
            }
        }
        if !is_c_scalar(return_type) && !matches!(return_type, SemanticType::Unit) {
            return Err(format!("C import `{symbol}` result has no C ABI carrier: {return_type}"));
        }
        if library.is_empty() || !library.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            || matches!(library.as_str(), "." | "..")
        {
            return Err(format!("C import `{symbol}` requires a library name without a path"));
        }
        if field.is_empty() || !field.is_ascii() || field.as_bytes().contains(&0) {
            return Err(format!("C import `{symbol}` requires a nonempty ASCII export name"));
        }
        if is_static {
            let definitions = parse_static_link_sources(&self.ctx.linked().link_sources)?;
            let mut matches = definitions.iter().filter(|definition| definition.library.eq_ignore_ascii_case(library) && definition.symbol == *field);
            let definition = matches.next().ok_or_else(|| {
                    format!(
                        "C import `{symbol}` 缺少静态交付体会员 `{library}::{field}`：function={}",
                        self.view.symbol
                    )
                })?;
            if matches.next().is_some() {
                return Err(format!("C import `{symbol}` has multiple static definitions for `{library}::{field}`"));
            }
            if self.managed.is_some()
                && !definition.is_managed_scalar_leaf(parameter_types, return_type)
                && !(definition.is_raw_address_offset_leaf(parameter_types, return_type)
                    && self.matches_raw_address_offset_call(instance, instruction, arguments))
            {
                return Err(format!("managed Win64 static import {library}::{field} lacks a verified leaf contract in {}", self.view.symbol));
            }
            return self.emit_static_library_call(
                instruction,
                symbol,
                definition,
                instance,
                parameter_types,
                return_type,
                arguments,
            );
        }
        self.emit_call_arguments(symbol, parameter_types, arguments)?;
        let module = match self.abi {
            X64CallConv::Win64 => {
                let lower = library.to_ascii_lowercase();
                if lower.ends_with(".dll") || lower.ends_with(".exe") {
                    library.clone()
                }
                else {
                    format!("{library}.dll")
                }
            }
            X64CallConv::SystemV64 => library.clone(),
        };
        self.push(X64TextInstruction::CallImport { module, field: field.clone() });
        if let Some(shape) = x64_int_shape(return_type).filter(|shape| shape.bits < 64) {
            let normalize = narrow_normalize(shape.bits, shape.signed)
                .ok_or_else(|| format!("C import `{symbol}` cannot normalize a {}-bit result", shape.bits))?;
            self.push(normalize);
        }
        self.store_call_result(instruction, symbol, return_type)
    }

    fn matches_frozen_scalar_import(
        &self, instance: ItemInstanceId, instruction: &ValkyrieMirInstruction, arguments: &[MirValueId],
    ) -> bool {
        let Some(signature) = self.ctx.imports().get(&instance).and_then(|import| self.ctx.linked().imports.get(&import.index)) else {
            return false;
        };
        let [result] = instruction.results.as_slice() else { return false; };
        arguments.is_empty()
            && signature.parameter_types.is_empty()
            && self.function.value_types.get(result) == Some(&signature.return_type)
    }

    fn matches_raw_address_offset_call(
        &self, instance: ItemInstanceId, instruction: &ValkyrieMirInstruction, arguments: &[MirValueId],
    ) -> bool {
        let Some(signature) = self.ctx.imports().get(&instance).and_then(|import| self.ctx.linked().imports.get(&import.index)) else {
            return false;
        };
        let ([base, offset], [address, distance], [result]) = (signature.parameter_types.as_slice(), arguments, instruction.results.as_slice()) else {
            return false;
        };
        *base == signature.return_type
            && self.function.value_types.get(address) == Some(base)
            && self.function.value_types.get(distance) == Some(offset)
            && self.function.value_types.get(result) == Some(base)
    }

    fn emit_static_library_call(
        &mut self,
        instruction: &ValkyrieMirInstruction,
        symbol: &str,
        definition: &StaticDefinition,
        instance: ItemInstanceId,
        parameter_types: &[SemanticType],
        return_type: &SemanticType,
        arguments: &[MirValueId],
    ) -> Result<(), String> {
        // `ptr node_env` 静态体借用运行时环境；Node 宿主入口把 env 写入保留数据槽，
        // 由扩展镜像提供的内部 helper 读回，保持静态体无额外显式参数合同。
        if definition.prototype.len() == 2 && definition.prototype[0] == "ptr" && definition.prototype[1] == "node_env" {
            if !arguments.is_empty() || !parameter_types.is_empty() {
                return Err(format!("静态环境读取 `{}` 不接受实参：function={}", definition.symbol, self.view.symbol));
            }
            self.push(X64TextInstruction::Call("__valkyrie_host_environment".to_string()));
            return self.store_call_result(instruction, symbol, return_type);
        }
        if let Some((property, position)) = &definition.relocation {
            if !arguments.is_empty() || !definition.is_layout_relocation(parameter_types, return_type) {
                return Err(format!(
                    "static layout relocation '{}' requires the uint64_t zero-argument placeholder leaf in {}",
                    definition.symbol, self.view.symbol
                ));
            }
            let type_ids = self
                .ctx
                .linked()
                .instance_type_arguments
                .get(&instance)
                .ok_or_else(|| {
                    format!(
                        "静态布局重定位 `{}` 需要实例泛型实参，但 `{instance:?}` 未登记：function={}",
                        definition.symbol, self.view.symbol
                    )
                })?;
            let type_id = *type_ids.get(*position).ok_or_else(|| {
                format!(
                    "静态布局重定位 `{}` 的参数位置 {position} 越界（实参 {} 个）：function={}",
                    definition.symbol,
                    type_ids.len(),
                    self.view.symbol
                )
            })?;
            let (size, alignment) = self.closed_storage_extent(type_id)?;
            let value = match property.as_str() {
                "layout_size" => size,
                "layout_alignment" => alignment,
                other => {
                    return Err(format!(
                        "静态布局重定位 `{}` 属性 `{other}` 未定义：function={}",
                        definition.symbol, self.view.symbol
                    ));
                }
            };
            self.push(X64TextInstruction::LoadI64(value as i64));
            return self.store_call_result(instruction, symbol, return_type);
        }
        let expected_parameters = definition.prototype.len().saturating_sub(1);
        if expected_parameters != parameter_types.len() || arguments.len() != parameter_types.len() {
            return Err(format!(
                "静态交付体 `{}` 形参 {} 个与调用实参 {} 个不一致：function={}",
                definition.symbol,
                expected_parameters,
                arguments.len(),
                self.view.symbol
            ));
        }
        let base = self.reserve_temps(arguments.len() + 3);
        let mut argument_slots = Vec::with_capacity(arguments.len());
        for (index, argument) in arguments.iter().enumerate() {
            let slot = self.temp_slot(base, index)?;
            self.emit_operand_to_rax(*argument)?;
            self.push(X64TextInstruction::StoreSlot(slot));
            argument_slots.push(slot);
        }
        let rax_index = arguments.len();
        let rax_slot = self.temp_slot(base, rax_index)?;
        let rcx_slot = self.temp_slot(base, rax_index + 1)?;
        let rdx_slot = self.temp_slot(base, rax_index + 2)?;
        self.push(X64TextInstruction::LoadI64(0));
        self.push(X64TextInstruction::StoreSlot(rax_slot));
        if let Some(slot) = argument_slots.first() {
            self.push(X64TextInstruction::LoadSlot(*slot));
            self.push(X64TextInstruction::StoreSlot(rcx_slot));
        } else {
            self.push(X64TextInstruction::LoadI64(0));
            self.push(X64TextInstruction::StoreSlot(rcx_slot));
        }
        if let Some(slot) = argument_slots.get(1) {
            self.push(X64TextInstruction::LoadSlot(*slot));
            self.push(X64TextInstruction::StoreSlot(rdx_slot));
        } else {
            self.push(X64TextInstruction::LoadI64(0));
            self.push(X64TextInstruction::StoreSlot(rdx_slot));
        }
        let mut pending_compare: Option<(u16, u16)> = None;
        let mut index = 0usize;
        while index < definition.lines.len() {
            let line = definition.lines[index].as_str();
            index += 1;
            if line == "ret" {
                break;
            }
            if matches!(line, "cdq" | "cqo") {
                continue;
            }
            let (mnemonic, operands) = split_assembly_line(line);
            match mnemonic {
                "mov" => {
                    if operands.len() != 2 {
                        return Err(format!("静态交付体 `{}` 非法 mov `{line}`", definition.symbol));
                    }
                    let Some(destination) = virtual_register_slot(operands[0], rax_slot, rcx_slot, rdx_slot) else {
                        return Err(format!("静态交付体 `{}` 不支持的 mov 目标 `{line}`", definition.symbol));
                    };
                    if let Some(source) = virtual_register_slot(operands[1], rax_slot, rcx_slot, rdx_slot) {
                        self.push(X64TextInstruction::LoadSlot(source));
                        self.push(X64TextInstruction::StoreSlot(destination));
                    } else if let Ok(immediate) = operands[1].parse::<i64>() {
                        self.push(X64TextInstruction::LoadI64(immediate));
                        self.push(X64TextInstruction::StoreSlot(destination));
                    } else {
                        return Err(format!("静态交付体 `{}` 不支持的 mov 源 `{line}`", definition.symbol));
                    }
                }
                "movsxd" => {
                    if operands.len() != 2 || operands[0] != "rax" {
                        return Err(format!("静态交付体 `{}` 不支持的 movsxd `{line}`", definition.symbol));
                    }
                    match operands[1] {
                        "eax" => {
                            self.push(X64TextInstruction::LoadSlot(rax_slot));
                            self.push(X64TextInstruction::SignExtend32);
                            self.push(X64TextInstruction::StoreSlot(rax_slot));
                        }
                        other => {
                            return Err(format!(
                                "静态交付体 `{}` 的 movsxd 源 `{other}` 未在除法前瞻中消化：`{line}`",
                                definition.symbol
                            ));
                        }
                    }
                }
                "cmp" => {
                    if operands.len() != 2 {
                        return Err(format!("静态交付体 `{}` 非法 cmp `{line}`", definition.symbol));
                    }
                    let Some(lhs) = virtual_register_slot(operands[0], rax_slot, rcx_slot, rdx_slot) else {
                        return Err(format!("静态交付体 `{}` 不支持的 cmp 左操作数 `{line}`", definition.symbol));
                    };
                    let Some(rhs) = virtual_register_slot(operands[1], rax_slot, rcx_slot, rdx_slot) else {
                        return Err(format!("静态交付体 `{}` 不支持的 cmp 右操作数 `{line}`", definition.symbol));
                    };
                    pending_compare = Some((lhs, rhs));
                }
                "sete" | "setne" | "setl" | "setle" | "setg" | "setge" | "setb" => {
                    if operands.len() != 1 || operands[0] != "al" {
                        return Err(format!("静态交付体 `{}` 不支持的 setcc `{line}`", definition.symbol));
                    }
                    let (lhs, rhs) = pending_compare
                        .take()
                        .ok_or_else(|| format!("静态交付体 `{}` 的 `{line}` 缺少前驱 cmp", definition.symbol))?;
                    self.push(X64TextInstruction::LoadSlot(lhs));
                    self.push(X64TextInstruction::LoadSlotToRcx(rhs));
                    let code = match mnemonic {
                        "sete" => X86_64OperatorCode::I64CompareEqual,
                        "setne" => X86_64OperatorCode::I64CompareNotEqual,
                        "setl" => X86_64OperatorCode::I64CompareLessThan,
                        "setle" => X86_64OperatorCode::I64CompareLessOrEqual,
                        "setg" => X86_64OperatorCode::I64CompareGreaterThan,
                        "setge" => X86_64OperatorCode::I64CompareGreaterOrEqual,
                        "setb" => X86_64OperatorCode::I64CompareLessThanUnsigned,
                        _ => unreachable!(),
                    };
                    self.push(X64TextInstruction::Operator(code));
                    self.push(X64TextInstruction::StoreSlot(rax_slot));
                }
                "add" | "sub" | "imul" | "and" | "or" | "xor" => {
                    if operands.len() != 2 {
                        return Err(format!("静态交付体 `{}` 不支持的二元指令 `{line}`", definition.symbol));
                    }
                    if mnemonic == "xor"
                        && let Some(destination) = virtual_register_slot(operands[0], rax_slot, rcx_slot, rdx_slot)
                        && virtual_register_slot(operands[1], rax_slot, rcx_slot, rdx_slot) == Some(destination)
                    {
                        self.push(X64TextInstruction::LoadI64(0));
                        self.push(X64TextInstruction::StoreSlot(destination));
                        continue;
                    }
                    if operands[0] != "rax" {
                        return Err(format!("静态交付体 `{}` 不支持的二元指令 `{line}`", definition.symbol));
                    }
                    let Some(rhs) = virtual_register_slot(operands[1], rax_slot, rcx_slot, rdx_slot) else {
                        return Err(format!("静态交付体 `{}` 不支持的二元源 `{line}`", definition.symbol));
                    };
                    self.push(X64TextInstruction::LoadSlot(rax_slot));
                    self.push(X64TextInstruction::LoadSlotToRcx(rhs));
                    let code = match mnemonic {
                        "add" => X86_64OperatorCode::I64Add,
                        "sub" => X86_64OperatorCode::I64Subtract,
                        "imul" => X86_64OperatorCode::I64Multiply,
                        "and" => X86_64OperatorCode::I64BitAnd,
                        "or" => X86_64OperatorCode::I64BitOr,
                        "xor" => X86_64OperatorCode::I64BitXor,
                        _ => unreachable!(),
                    };
                    self.push(X64TextInstruction::Operator(code));
                    self.push(X64TextInstruction::StoreSlot(rax_slot));
                }
                "shl" | "shr" | "sar" => {
                    if operands.len() != 2 || operands[0] != "rax" || operands[1] != "cl" {
                        return Err(format!("静态交付体 `{}` 不支持的移位指令 `{line}`", definition.symbol));
                    }
                    self.push(X64TextInstruction::LoadSlot(rax_slot));
                    self.push(X64TextInstruction::LoadSlotToRcx(rcx_slot));
                    let code = match mnemonic {
                        "shl" => X86_64OperatorCode::I64ShiftLeft,
                        "shr" => X86_64OperatorCode::I64ShiftRightUnsigned,
                        "sar" => X86_64OperatorCode::I64ShiftRight,
                        _ => unreachable!(),
                    };
                    self.push(X64TextInstruction::Operator(code));
                    self.push(X64TextInstruction::StoreSlot(rax_slot));
                }
                "idiv" | "div" => {
                    if operands.len() != 1 {
                        return Err(format!("静态交付体 `{}` 非法除法 `{line}`", definition.symbol));
                    }
                    let signed = mnemonic == "idiv";
                    let next_line = definition.lines.get(index).map(|line| line.trim());
                    let remainder_mov = next_line == Some("mov rax, rdx");
                    let remainder_movsxd = next_line == Some("movsxd rax, edx");
                    let remainder = remainder_mov || remainder_movsxd;
                    if remainder {
                        index += 1;
                    }
                    self.push(X64TextInstruction::LoadSlot(rax_slot));
                    self.push(X64TextInstruction::LoadSlotToRcx(rcx_slot));
                    let code = match (signed, operands[0], remainder) {
                        (true, "ecx", false) => X86_64OperatorCode::I32Divide,
                        (true, "ecx", true) => X86_64OperatorCode::I32Remainder,
                        (true, "rcx", false) => X86_64OperatorCode::I64Divide,
                        (true, "rcx", true) => X86_64OperatorCode::I64Remainder,
                        (false, "ecx", false) => X86_64OperatorCode::I32DivideUnsigned,
                        (false, "ecx", true) => X86_64OperatorCode::I32RemainderUnsigned,
                        (false, "rcx", false) => X86_64OperatorCode::I64DivideUnsigned,
                        (false, "rcx", true) => X86_64OperatorCode::I64RemainderUnsigned,
                        _ => {
                            return Err(format!("静态交付体 `{}` 不支持的除法 `{line}`", definition.symbol));
                        }
                    };
                    self.push(X64TextInstruction::Operator(code));
                    self.push(X64TextInstruction::StoreSlot(rax_slot));
                    if remainder_movsxd {
                        self.push(X64TextInstruction::LoadSlot(rax_slot));
                        self.push(X64TextInstruction::SignExtend32);
                        self.push(X64TextInstruction::StoreSlot(rax_slot));
                    }
                }
                other => {
                    return Err(format!("静态交付体 `{}` 包含未支持指令 `{other}`（{line}）", definition.symbol));
                }
            }
        }
        self.push(X64TextInstruction::LoadSlot(rax_slot));
        self.store_call_result(instruction, symbol, return_type)
    }

    fn frozen_aggregate_layout(&self, ty: &SemanticType) -> Option<LayoutId> {
        if let Some(layout) = self.ctx.aggregate_layouts().frozen_layout_id(ty) {
            return Some(layout);
        }
        let normalized = self.normalize_text_surface_type(ty);
        if normalized != *ty {
            return self.ctx.aggregate_layouts().frozen_layout_id(&normalized);
        }
        None
    }

    fn normalize_text_surface_type(&self, ty: &SemanticType) -> SemanticType {
        let linked = self.ctx.linked();
        let mut encodings: Vec<(String, SemanticType)> = Vec::new();
        for (id, encoding) in &linked.text_encoding_types {
            let Some(spelling) = linked.type_surface_spellings.get(id) else {
                continue;
            };
            let folded = match encoding {
                CanonicalPrimitiveType::Utf8 => SemanticType::Utf8,
                CanonicalPrimitiveType::Utf16 => SemanticType::Utf16,
                _ => continue,
            };
            encodings.push((spelling.to_string(), folded));
        }
        fn normalize(ty: &SemanticType, encodings: &[(String, SemanticType)]) -> SemanticType {
            let fold = |spelling: &compiler_types::Identifier| {
                let text = spelling.to_string();
                encodings.iter().find(|(candidate, _)| *candidate == text).map(|(_, folded)| folded.clone())
            };
            match ty {
                SemanticType::Named(name) => fold(name).unwrap_or_else(|| ty.clone()),
                SemanticType::Nominal { spelling, .. } => fold(spelling).unwrap_or_else(|| ty.clone()),
                SemanticType::Apply(base, arguments) => SemanticType::Apply(
                    Box::new(normalize(base, encodings)),
                    arguments.iter().map(|argument| normalize(argument, encodings)).collect(),
                ),
                SemanticType::Array(element) => SemanticType::Array(Box::new(normalize(element, encodings))),
                SemanticType::Nullable(element) => SemanticType::Nullable(Box::new(normalize(element, encodings))),
                SemanticType::Union(items) => SemanticType::Union(items.iter().map(|item| normalize(item, encodings)).collect()),
                SemanticType::Tuple(items) => SemanticType::Tuple(items.iter().map(|item| normalize(item, encodings)).collect()),
                SemanticType::FixedArray { element, length } => SemanticType::FixedArray {
                    element: Box::new(normalize(element, encodings)),
                    length: *length,
                },
                other => other.clone(),
            }
        }
        normalize(ty, &encodings)
    }

    /// Slot width and alignment for the existing boxed carrier ABI. This
    /// counts an aggregate box pointer, not the bytes of the aggregate value.
    fn storage_layout_shape(&self, ty: &SemanticType, depth: usize) -> Result<(u64, u64), String> {
        let _ = depth;
        let width = match ty {
            SemanticType::Boolean | SemanticType::Integer8 { .. } => 1,
            SemanticType::Integer16 { .. } => 2,
            SemanticType::Integer32 { .. } | SemanticType::Character | SemanticType::Float32 => 4,
            SemanticType::Integer64 { .. }
            | SemanticType::Float64
            | SemanticType::RawPointer { .. }
            | SemanticType::Utf8
            | SemanticType::Utf16
            | SemanticType::Array(_)
            | SemanticType::Function(_)
            | SemanticType::Nullable(_)
            | SemanticType::Union(_)
            | SemanticType::Tuple(_)
            | SemanticType::FixedArray { .. }
            | SemanticType::Nominal { .. }
            | SemanticType::Apply(..)
            | SemanticType::Named(_)
            | SemanticType::Any
            | SemanticType::TraitObject(_) => 8,
            other => {
                return Err(format!("类型 `{other}` 没有机器存储槽布局"));
            }
        };
        Ok((width, width))
    }

    fn closed_storage_extent(&self, ty: compiler_types::TypeId) -> Result<(u64, u64), String> {
        if self.managed.is_none() {
            return self.storage_layout_shape(&self.ctx.lower_type(ty)?, 0);
        }
        let utf8 = self.text_constructor.map(|(_, layout)| layout);
        let Some(element) = super::storage_element::Element::classify(self.ctx, ty, utf8)? else {
            return Err(format!("closed storage layout is not established for {ty:?} ({})", self.ctx.lower_type(ty)?));
        };
        let (size, align) = element.physical_extent(self.layouts)?;
        Ok((u64::from(size), u64::from(align)))
    }

    /// 堆数组元素 `T` 的冻结对象表示：`Array<T>` / `Storage<T>` 的物理偏移与元素步长。
    fn array_rep(&self, element: &SemanticType) -> Result<ArrayRep, String> {
        let normalized = self.normalize_text_surface_type(element);
        let layout = self.ctx.array_layout_for_element(&normalized).or_else(|| self.ctx.array_layout_for_element(element));
        self.legacy_array_rep(element, layout)
    }

    fn array_rep_for_type(&self, array: compiler_types::TypeId, element: &SemanticType) -> Result<ArrayRep, String> {
        self.legacy_array_rep(element, self.ctx.array_layout_for_type(array))
    }

    fn legacy_array_rep(&self, element: &SemanticType, layout: Option<LayoutId>) -> Result<ArrayRep, String> {
        if self.managed.is_some() {
            return Err(format!("array element `{element}` has no verified storage binding for the selected Win64 heap: function={}", self.view.symbol));
        }
        let array_layout = layout.ok_or_else(|| format!("堆数组元素 `{element}` 缺少唯一冻结类布局"))?;
        let (element_size, element_alignment) = self.storage_layout_shape(element, 0)?;
        let ArrayObjectLayout {
            array_storage_offset, storage_base_offset, storage_capacity_offset, storage_stride_offset,
            storage_alignment_offset, array_object_bytes, storage_object_bytes, element_stride, element_alignment,
        } = super::legacy_array::object_layout(self.ctx, self.layouts, array_layout, element_size, element_alignment)?;
        Ok(ArrayRep {
            array_storage_offset, storage_base_offset, storage_capacity_offset, storage_stride_offset,
            storage_alignment_offset, array_object_bytes, storage_object_bytes, element_stride, element_alignment, element_size,
        })
    }

    /// 元素在存储槽中的读写宽度与符号扩展：宽于 8 字节的值聚合暂不落入标量槽。
    fn element_memory_shape(&self, element: &SemanticType, rep: &ArrayRep) -> Result<(u8, bool), String> {
        let width = match rep.element_size {
            1 => 1u8,
            2 => 2,
            4 => 4,
            8 => 8,
            other => {
                return Err(format!(
                    "数组元素 `{element}` 的存储尺寸 {other} 字节超出当前标量槽载体（支持 1/2/4/8）"
                ));
            }
        };
        let signed = match element {
            SemanticType::Integer8 { signed }
            | SemanticType::Integer16 { signed }
            | SemanticType::Integer32 { signed }
            | SemanticType::Integer64 { signed } => *signed,
            _ => false,
        };
        Ok((width, signed))
    }

    fn is_sum_storage_type(&self, ty: &SemanticType) -> bool {
        let linked = self.ctx.linked();
        linked.sum_types.iter().any(|sum| {
            let Some(record) = linked.nominal_instances.get(&sum.nominal) else {
                return false;
            };
            let Ok(instance_ty) = self.ctx.lower_type(record.ty) else {
                return false;
            };
            if &instance_ty == ty || instance_ty.contract_key() == ty.contract_key() {
                return true;
            }
            match (&instance_ty, ty) {
                (SemanticType::Nominal { layout: left, .. }, SemanticType::Apply(base, _)) => {
                    matches!(base.as_ref(), SemanticType::Nominal { layout: right, .. } if left == right)
                }
                (SemanticType::Apply(left_base, _), SemanticType::Apply(right_base, _)) => {
                    matches!((left_base.as_ref(), right_base.as_ref()),
                        (SemanticType::Nominal { layout: left, .. }, SemanticType::Nominal { layout: right, .. }) if left == right)
                }
                _ => false,
            }
        })
    }

    fn nominal_storage_shape(&self, layout_id: LayoutId, depth: usize) -> Result<(u64, u64), String> {
        let layout = self
            .ctx
            .linked()
            .aggregate_layouts
            .layout(layout_id)
            .ok_or_else(|| format!("布局 {layout_id:?} 缺少聚合定义，无法结算存储布局"))?;
        if layout.storage == StorageKind::Reference {
            return Ok((8, 8));
        }
        let field_types = layout.fields.iter().map(|field| field.ty.clone()).collect::<Vec<_>>();
        self.product_layout_shape(&field_types, depth + 1)
    }

    fn product_layout_shape(&self, fields: &[SemanticType], depth: usize) -> Result<(u64, u64), String> {
        if fields.is_empty() {
            return Err("空值聚合没有自然存储布局".to_string());
        }
        let mut size = 0u64;
        let mut alignment = 1u64;
        for field in fields {
            let (field_size, field_align) = self.storage_layout_shape(field, depth + 1)?;
            if field_align == 0 || !field_align.is_power_of_two() {
                return Err(format!("字段类型 `{field}` 的存储对齐 {field_align} 非法"));
            }
            size = (size + field_align - 1) / field_align * field_align;
            size = size
                .checked_add(field_size)
                .ok_or_else(|| "聚合存储尺寸溢出".to_string())?;
            alignment = alignment.max(field_align);
        }
        size = (size + alignment - 1) / alignment * alignment;
        Ok((size, alignment))
    }

    fn emit_import_call(&mut self, instruction: &ValkyrieMirInstruction, instance: ItemInstanceId, arguments: &[MirValueId]) -> Result<(), String> {
        let (binding, link, array_element) = {
            let import = self
                .ctx
                .imports()
                .get(&instance)
                .ok_or_else(|| format!("x86_64 lowering：导入实例 `{instance:?}` 缺失: function={}", self.view.symbol))?;
            let symbol = self.ctx.abi_name(&instance).map(|name| name.to_string()).unwrap_or_default();
            let is_c = |link: &compiler_types::ExternalImportLink| link.matches_host_platform("c");
            let selected = select_unique_target(&import.links, |link| {
                (is_c(link) || x86_64_operator_target(link).is_some()).then_some(())
            })?;
            let binding = match selected {
                Some((link, _)) if is_c(link) => {
                    return self.emit_c_import(instruction, instance, &symbol, link.locator_segments(), &import.parameter_types, &import.return_type, arguments);
                }
                Some((link, _)) => {
                    if let Some(mnemonic) = x86_64_operator_target(link)
                        && is_typed_bridge_operator(mnemonic)
                    {
                        return self.emit_typed_bridge_call(
                            instruction,
                            mnemonic,
                            &import.parameter_types,
                            &import.return_type,
                            arguments,
                        );
                    }
                    freeze_x86_64_operator(link, instance, &symbol, &import.parameter_types, &import.return_type)?
                }
                None => None,
            };
            // 数组 operator 的元素载体必须由计划裁决：值存储聚合等虽然形状像指针，
            // 在本 lane 没有内联槽合同，不能当元素搬运。
            let array_element = match &binding {
                Some(X86OperatorBinding::Array(plan)) => {
                    let ty = match plan.operation {
                        X64ArrayOperation::New => &import.return_type,
                        X64ArrayOperation::Length | X64ArrayOperation::Get | X64ArrayOperation::Set => &import.parameter_types[0],
                    };
                    heap_array_element_type(ty).cloned()
                }
                _ => None,
            };
            let links = import.links.iter().map(|link| link.to_string()).collect::<Vec<_>>().join(", ");
            (binding, links, array_element)
        };
        if let Some(element) = &array_element
            && !self.is_local_carrier(element)
        {
            return Err(format!(
                "x86_64 lowering：数组 operator 元素类型 `{element}` 没有 8 字节槽载体：function={}",
                self.view.symbol
            ));
        }
        let Some(binding) = binding else {
            return Err(format!(
                "x86_64 lowering 尚不支持宿主导入 `{instance:?}`（链接 `{link}`）：缺少宿主导入编码，function={}",
                self.view.symbol
            ));
        };
        let plan = match binding {
            X86OperatorBinding::Array(_) | X86OperatorBinding::Console(_) if self.managed.is_some() => {
                return Err(format!("managed Win64 import lacks a heap-domain contract: {link} ({instance:?}) in {}", self.view.symbol));
            }
            X86OperatorBinding::Array(plan) => return self.emit_array_operator_call(instruction, plan, arguments),
            X86OperatorBinding::Console(operation) => return self.emit_console_write(instruction, operation, arguments),
            X86OperatorBinding::Frozen(plan) => plan,
            X86OperatorBinding::Unfrozen => {
                return Err(format!(
                    "x86_64 目标 operator `{instance:?}` 绑定未冻结（链接 `{link}`）：拒绝补造指令: function={}",
                    self.view.symbol
                ));
            }
        };
        let code = plan.encoding;
        if arguments.len() != plan.arity || plan.arity != code.arity() {
            return Err(format!(
                "x86_64 目标 operator `{instance:?}` 实参数量与冻结 arity 不符: function={} expected={} actual={}",
                self.view.symbol,
                plan.arity,
                arguments.len()
            ));
        }
        if plan.recipe != TargetOperatorRecipe::Operands {
            return Err(format!(
                "x86_64 目标 operator `{instance:?}` 冻结了非 `Operands` 配方：x86_64 只执行机械实参发射: function={}",
                self.view.symbol
            ));
        }
        let expected_operand = code.operand_type();
        if plan.operand_type != expected_operand {
            return Err(format!(
                "x86_64 目标 operator `{instance:?}` 的 operand_type={:?} 与 x86_64 冻结码不符（期望 {expected_operand:?}）: function={}",
                plan.operand_type, self.view.symbol
            ));
        }
        let expected_result = code.result_type();
        if plan.result_type != expected_result {
            return Err(format!(
                "x86_64 目标 operator `{instance:?}` 的 result_type={:?} 与冻结码不符（期望 {expected_result:?}）: function={}",
                plan.result_type, self.view.symbol
            ));
        }
        let local = self.require_output_local(instruction)?;
        if code.is_float() {
            // 浮点载体：操作数在 `xmm0`/`xmm1`，比较结果回到 `rax` 的 0/1，
            // 其余结果留在 `xmm0` 并按其宽度写回 8 字节槽。
            let single = code.is_single_precision();
            self.emit_float_operand_to_xmm(0, arguments[0], single)?;
            if plan.arity == 2 {
                self.emit_float_operand_to_xmm(1, arguments[1], single)?;
            }
            self.push(X64TextInstruction::Operator(code));
            if code.is_comparison() {
                self.push(X64TextInstruction::StoreSlot(local));
            } else {
                self.push(X64TextInstruction::StoreXmm0ToSlot { slot: local, single });
            }
            return Ok(());
        }
        self.emit_operand_to_rax(arguments[0])?;
        if plan.arity == 2 {
            self.emit_operand_to_rcx(arguments[1])?;
        }
        self.push(X64TextInstruction::Operator(code));
        self.push(X64TextInstruction::StoreSlot(local));
        Ok(())
    }

    /// 目标适配器私有的类型化桥接 operator 调用。
    ///
    /// 桥只使用物理访存/分配/失配基底序，签名必须是已声明的原始指针/数组/整数
    /// 语言类型；不把地址伪装为 `u64`，也不向公共 emitter 暴露任何 Valkyrie 符号。
    fn emit_typed_bridge_call(
        &mut self,
        instruction: &ValkyrieMirInstruction,
        mnemonic: &str,
        parameter_types: &[SemanticType],
        return_type: &SemanticType,
        arguments: &[MirValueId],
    ) -> Result<(), String> {
        let wrong = |detail: String| format!("x86_64 桥 operator `{mnemonic}` {detail}: function={}", self.view.symbol);
        if parameter_types.len() != arguments.len() {
            return Err(wrong(format!("声明 arity 与实参数量不符: expected={} actual={}", parameter_types.len(), arguments.len())));
        }
        let expect_pointer = |ty: &SemanticType, position: &str| match ty {
            SemanticType::RawPointer { .. } => Ok(()),
            other => Err(wrong(format!("{position} 类型 `{other}` 不是原始指针"))),
        };
        let expect_usize_like = |ty: &SemanticType, position: &str| match ty {
            SemanticType::Integer64 { .. } | SemanticType::Integer32 { .. } => Ok(()),
            other => Err(wrong(format!("{position} 类型 `{other}` 不是整数宽度"))),
        };
        let expect_byte_array = |ty: &SemanticType, position: &str| match ty {
            SemanticType::Array(element) if matches!(element.as_ref(), SemanticType::Integer8 { signed: false }) => Ok(()),
            other => Err(wrong(format!("{position} 类型 `{other}` 不是 `[u8]` 堆数组"))),
        };
        let is_u8_array = |ty: &SemanticType| {
            matches!(ty, SemanticType::Array(element) if matches!(element.as_ref(), SemanticType::Integer8 { signed: false }))
        };
        let is_unsigned_word = |ty: &SemanticType| matches!(ty, SemanticType::Integer16 { signed: false });
        let is_word_array = |ty: &SemanticType| matches!(ty, SemanticType::Array(element) if is_unsigned_word(element));
        let is_word_pointer = |ty: &SemanticType, writable: bool| {
            matches!(ty, SemanticType::RawPointer { pointee, mutable } if is_unsigned_word(pointee) && (!writable || *mutable))
        };
        match mnemonic {
            "pointer.byte_offset" => {
                if parameter_types.len() != 2
                    || !matches!(&parameter_types[0], SemanticType::RawPointer { .. })
                    || &parameter_types[0] != return_type
                    || !matches!(&parameter_types[1], SemanticType::Integer64 { signed: false })
                {
                    return Err(wrong("要求 (原始指针, 无符号地址宽度偏移) 并保持原指针类型".to_string()));
                }
                let local = self.require_output_local(instruction)?;
                let base = self.reserve_temps(1);
                let offset_slot = self.temp_slot(base, 0)?;
                self.emit_operand_to_rax(arguments[1])?;
                self.push(X64TextInstruction::StoreSlot(offset_slot));
                self.emit_operand_to_rax(arguments[0])?;
                self.push(X64TextInstruction::LoadSlotToRcx(offset_slot));
                self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64Add));
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            "pointer.null" => {
                if !parameter_types.is_empty() || !matches!(return_type, SemanticType::RawPointer { .. }) {
                    return Err(wrong("要求零实参且返回原始指针".to_string()));
                }
                let local = self.require_output_local(instruction)?;
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            "slot.address" => {
                if !parameter_types.is_empty() || !matches!(return_type, SemanticType::RawPointer { .. }) {
                    return Err(wrong("要求零实参且返回原始指针".to_string()));
                }
                let local = self.require_output_local(instruction)?;
                let slot = self.alloc_persistent_slot()?;
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(slot));
                self.push(X64TextInstruction::LoadSlotAddress(slot));
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            "memory.alloc" => {
                if parameter_types.len() != 1 || !matches!(return_type, SemanticType::RawPointer { .. }) {
                    return Err(wrong("要求 1 个长度实参并返回原始指针".to_string()));
                }
                expect_usize_like(&parameter_types[0], "长度实参")?;
                let local = self.require_output_local(instruction)?;
                let base = self.reserve_temps(3);
                let size_slot = self.temp_slot(base, 0)?;
                let auxiliary = self.temp_slot(base, 1)?;
                let condition = self.temp_slot(base, 2)?;
                self.emit_operand_to_rax(arguments[0])?;
                // 预留 1 字节，避免零长度时依赖宿主的零尺寸分配行为。
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.uses_failure_exit = true;
                for item in object_allocate(self.allocator, size_slot, auxiliary, condition, self.failure_label) {
                    self.push(item);
                }
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            "memory.release" => {
                if parameter_types.len() != 1 || !return_type.is_unitish() {
                    return Err(wrong("要求 1 个指针实参且返回 unit".to_string()));
                }
                expect_pointer(&parameter_types[0], "指针实参")?;
                let base = self.reserve_temps(5);
                let slots = ArrayAllocationSlots {
                    count: self.temp_slot(base, 0)?,
                    bytes: self.temp_slot(base, 1)?,
                    auxiliary: self.temp_slot(base, 2)?,
                    condition: self.temp_slot(base, 3)?,
                };
                let zero_slot = self.temp_slot(base, 4)?;
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(zero_slot));
                self.emit_operand_to_rax(arguments[0])?;
                for item in array_free(self.allocator, slots, zero_slot) {
                    self.push(item);
                }
                Ok(())
            }
            "utf8.pack" => {
                if parameter_types.len() != 1 || !matches!(parameter_types[0], SemanticType::Utf8) || !matches!(return_type, SemanticType::RawPointer { .. }) {
                    return Err(wrong("要求 1 个 utf8 实参并返回原始指针".to_string()));
                }
                let local = self.require_output_local(instruction)?;
                let base = self.reserve_temps(10);
                let obj_slot = self.temp_slot(base, 0)?;
                let array_slot = self.temp_slot(base, 1)?;
                let count_slot = self.temp_slot(base, 2)?;
                let buf_slot = self.temp_slot(base, 3)?;
                let size_slot = self.temp_slot(base, 4)?;
                let auxiliary = self.temp_slot(base, 5)?;
                let condition = self.temp_slot(base, 6)?;
                let index_slot = self.temp_slot(base, 7)?;
                let cursor_slot = self.temp_slot(base, 8)?;
                let byte_slot = self.temp_slot(base, 9)?;
                self.emit_operand_to_rax(arguments[0])?;
                self.push(X64TextInstruction::StoreSlot(obj_slot));
                let byte_ty = SemanticType::Integer8 { signed: false };
                let rep = self.array_rep(&byte_ty)?;
                self.push(X64TextInstruction::LoadSlot(obj_slot));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(UTF8_TEXT_CARRIER_LAYOUT.repr_field_byte_offset as i32));
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_capacity_offset));
                self.push(X64TextInstruction::StoreSlot(count_slot));
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_base_offset));
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.push(X64TextInstruction::LoadSlot(count_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.uses_failure_exit = true;
                for item in object_allocate(self.allocator, size_slot, auxiliary, condition, self.failure_label) {
                    self.push(item);
                }
                self.push(X64TextInstruction::StoreSlot(buf_slot));
                self.push(X64TextInstruction::LoadSlot(buf_slot));
                self.push(X64TextInstruction::StoreSlot(cursor_slot));
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(index_slot));
                let repeat = self.fresh_label();
                let done = self.fresh_label();
                self.push(X64TextInstruction::Label(repeat));
                self.push(X64TextInstruction::LoadSlot(index_slot));
                self.push(X64TextInstruction::LoadSlotToRcx(count_slot));
                self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned));
                self.push(X64TextInstruction::JumpIfZero(done));
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::LoadMemoryAtRax { width: 1, signed: false });
                self.push(X64TextInstruction::StoreSlot(byte_slot));
                self.push(X64TextInstruction::LoadSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlotToRdx(byte_slot));
                self.push(X64TextInstruction::StoreByteAtRaxFromRdx);
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.push(X64TextInstruction::LoadSlot(cursor_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.push(X64TextInstruction::StoreSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlot(index_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.push(X64TextInstruction::StoreSlot(index_slot));
                self.push(X64TextInstruction::Jump(repeat));
                self.push(X64TextInstruction::Label(done));
                self.push(X64TextInstruction::LoadSlot(buf_slot));
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            "bytes.pack" | "u16.pack" => {
                let width = if mnemonic == "u16.pack" {
                    if parameter_types.len() != 1 || !is_word_array(&parameter_types[0]) || !is_word_pointer(return_type, true) {
                        return Err(wrong("要求 ([u16]) 并返回可写的原始 u16 指针".to_string()));
                    }
                    PackedArrayElementWidth::Word
                } else {
                    if parameter_types.len() != 1 || !matches!(return_type, SemanticType::RawPointer { .. }) {
                        return Err(wrong("要求 1 个字节数组实参并返回原始指针".to_string()));
                    }
                    expect_byte_array(&parameter_types[0], "字节数组实参")?;
                    PackedArrayElementWidth::Byte
                };
                let pack_element = match width {
                    PackedArrayElementWidth::Byte => SemanticType::Integer8 { signed: false },
                    PackedArrayElementWidth::Word => SemanticType::Integer16 { signed: false },
                };
                let rep = self.array_rep_for_type(self.function.value_types[&arguments[0]], &pack_element)?;
                let pack_width = width.bytes();
                if rep.element_stride != i64::from(pack_width) {
                    return Err(wrong(format!(
                        "打包元素 `{pack_element}` 的存储步长 {} 与打包宽度 {pack_width} 不一致",
                        rep.element_stride
                    )));
                }
                let local = self.require_output_local(instruction)?;
                let base = self.reserve_temps(10);
                let array_slot = self.temp_slot(base, 0)?;
                let count_slot = self.temp_slot(base, 1)?;
                let buffer_slot = self.temp_slot(base, 2)?;
                let size_slot = self.temp_slot(base, 3)?;
                let auxiliary = self.temp_slot(base, 4)?;
                let condition = self.temp_slot(base, 5)?;
                let index_slot = self.temp_slot(base, 6)?;
                let cursor_slot = self.temp_slot(base, 7)?;
                let element_slot = self.temp_slot(base, 8)?;
                self.emit_operand_to_rax(arguments[0])?;
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_capacity_offset));
                self.push(X64TextInstruction::StoreSlot(count_slot));
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_base_offset));
                self.push(X64TextInstruction::StoreSlot(array_slot));
                let element_bytes = i64::from(pack_width);
                // Reserve one complete trailing NUL and reject a count whose byte size cannot fit.
                let exclusive_count_limit = i64::MAX / element_bytes;
                self.push(X64TextInstruction::LoadI64(exclusive_count_limit));
                self.push(X64TextInstruction::StoreSlot(condition));
                self.push(X64TextInstruction::LoadSlotToRcx(condition));
                self.push(X64TextInstruction::LoadSlot(count_slot));
                self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned));
                self.push(X64TextInstruction::JumpIfZero(self.failure_label));
                self.push(X64TextInstruction::LoadSlot(count_slot));
                if matches!(width, PackedArrayElementWidth::Word) {
                    self.push(X64TextInstruction::ShiftLeftRaxImmediate(1));
                }
                self.push(X64TextInstruction::AddRaxImmediate(element_bytes as i32));
                self.uses_failure_exit = true;
                for item in object_allocate(self.allocator, size_slot, auxiliary, condition, self.failure_label) {
                    self.push(item);
                }
                self.push(X64TextInstruction::StoreSlot(buffer_slot));
                self.push(X64TextInstruction::LoadSlot(buffer_slot));
                self.push(X64TextInstruction::StoreSlot(cursor_slot));
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(index_slot));
                let repeat = self.fresh_label();
                let done = self.fresh_label();
                self.push(X64TextInstruction::Label(repeat));
                self.push(X64TextInstruction::LoadSlot(index_slot));
                self.push(X64TextInstruction::LoadSlotToRcx(count_slot));
                self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned));
                self.push(X64TextInstruction::JumpIfZero(done));
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::LoadMemoryAtRax { width: pack_width, signed: false });
                self.push(X64TextInstruction::StoreSlot(element_slot));
                self.push(X64TextInstruction::LoadSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlotToRdx(element_slot));
                self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width: pack_width });
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::AddRaxImmediate(element_bytes as i32));
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.push(X64TextInstruction::LoadSlot(cursor_slot));
                self.push(X64TextInstruction::AddRaxImmediate(element_bytes as i32));
                self.push(X64TextInstruction::StoreSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlot(index_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.push(X64TextInstruction::StoreSlot(index_slot));
                self.push(X64TextInstruction::Jump(repeat));
                self.push(X64TextInstruction::Label(done));
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(element_slot));
                self.push(X64TextInstruction::LoadSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlotToRdx(element_slot));
                self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width: pack_width });
                self.push(X64TextInstruction::LoadSlot(buffer_slot));
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            "bytes.pack_range" => {
                if parameter_types.len() != 3 || !matches!(return_type, SemanticType::RawPointer { .. }) {
                    return Err(wrong("要求 (字节数组, 起始, 长度) 并返回原始指针".to_string()));
                }
                expect_byte_array(&parameter_types[0], "字节数组实参")?;
                expect_usize_like(&parameter_types[1], "起始实参")?;
                expect_usize_like(&parameter_types[2], "长度实参")?;
                let local = self.require_output_local(instruction)?;
                let byte_ty = SemanticType::Integer8 { signed: false };
                let rep = self.array_rep(&byte_ty)?;
                let base = self.reserve_temps(12);
                let array_slot = self.temp_slot(base, 0)?;
                let offset_slot = self.temp_slot(base, 1)?;
                let length_slot = self.temp_slot(base, 2)?;
                let index_slot = self.temp_slot(base, 3)?;
                let buf_slot = self.temp_slot(base, 4)?;
                let size_slot = self.temp_slot(base, 5)?;
                let auxiliary = self.temp_slot(base, 6)?;
                let condition = self.temp_slot(base, 7)?;
                let cursor_slot = self.temp_slot(base, 8)?;
                let byte_slot = self.temp_slot(base, 9)?;
                self.emit_operand_to_rax(arguments[0])?;
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.emit_operand_to_rax(arguments[1])?;
                self.push(X64TextInstruction::StoreSlot(offset_slot));
                self.emit_operand_to_rax(arguments[2])?;
                self.push(X64TextInstruction::StoreSlot(length_slot));
                // 源游标 = 数组元素缓冲基址 + offset（u8 步长 1）。
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_base_offset));
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.push(X64TextInstruction::LoadSlot(offset_slot));
                self.push(X64TextInstruction::LoadSlotToRcx(array_slot));
                self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64Add));
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.push(X64TextInstruction::LoadSlot(length_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.uses_failure_exit = true;
                for item in object_allocate(self.allocator, size_slot, auxiliary, condition, self.failure_label) {
                    self.push(item);
                }
                self.push(X64TextInstruction::StoreSlot(buf_slot));
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(index_slot));
                self.push(X64TextInstruction::LoadSlot(buf_slot));
                self.push(X64TextInstruction::StoreSlot(cursor_slot));
                let repeat = self.fresh_label();
                let done = self.fresh_label();
                self.push(X64TextInstruction::Label(repeat));
                self.push(X64TextInstruction::LoadSlot(index_slot));
                self.push(X64TextInstruction::LoadSlotToRcx(length_slot));
                self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned));
                self.push(X64TextInstruction::JumpIfZero(done));
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::LoadMemoryAtRax { width: 1, signed: false });
                self.push(X64TextInstruction::StoreSlot(byte_slot));
                self.push(X64TextInstruction::LoadSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlotToRdx(byte_slot));
                self.push(X64TextInstruction::StoreByteAtRaxFromRdx);
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.push(X64TextInstruction::LoadSlot(cursor_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.push(X64TextInstruction::StoreSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlot(index_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.push(X64TextInstruction::StoreSlot(index_slot));
                self.push(X64TextInstruction::Jump(repeat));
                self.push(X64TextInstruction::Label(done));
                self.push(X64TextInstruction::LoadSlot(buf_slot));
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            "bytes.unpack" | "u16.unpack" => {
                let width = if mnemonic == "u16.unpack" {
                    if parameter_types.len() != 2 || !is_word_pointer(&parameter_types[0], false) || !is_word_array(return_type) {
                        return Err(wrong("要求 (原始 u16 指针, 长度) 并返回 [u16]".to_string()));
                    }
                    PackedArrayElementWidth::Word
                } else {
                    if parameter_types.len() != 2 || !is_u8_array(return_type) {
                        return Err(wrong("要求 (指针, 长度) 并返回 [u8] 堆数组".to_string()));
                    }
                    expect_pointer(&parameter_types[0], "指针实参")?;
                    PackedArrayElementWidth::Byte
                };
                expect_usize_like(&parameter_types[1], "长度实参")?;
                let unpack_element = match width {
                    PackedArrayElementWidth::Byte => SemanticType::Integer8 { signed: false },
                    PackedArrayElementWidth::Word => SemanticType::Integer16 { signed: false },
                };
                let output = instruction.results.first().ok_or("missing unpacked array result")?;
                let rep = self.array_rep_for_type(self.function.value_types[output], &unpack_element)?;
                let unpack_width = width.bytes();
                if rep.element_stride != i64::from(unpack_width) {
                    return Err(wrong(format!(
                        "解包元素 `{unpack_element}` 的存储步长 {} 与解包宽度 {unpack_width} 不一致",
                        rep.element_stride
                    )));
                }
                let local = self.require_output_local(instruction)?;
                let base = self.reserve_temps(10);
                let pointer_slot = self.temp_slot(base, 0)?;
                let count_slot = self.temp_slot(base, 1)?;
                let array_slot = self.temp_slot(base, 2)?;
                let cursor_slot = self.temp_slot(base, 3)?;
                let index_slot = self.temp_slot(base, 4)?;
                let element_slot = self.temp_slot(base, 5)?;
                self.emit_operand_to_rax(arguments[0])?;
                self.push(X64TextInstruction::StoreSlot(pointer_slot));
                self.emit_operand_to_rax(arguments[1])?;
                self.push(X64TextInstruction::StoreSlot(count_slot));
                self.push(X64TextInstruction::LoadSlot(count_slot));
                self.uses_failure_exit = true;
                self.emit_array_object_allocation(&rep)?;
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
                self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_base_offset));
                self.push(X64TextInstruction::StoreSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlot(pointer_slot));
                self.push(X64TextInstruction::StoreSlot(pointer_slot));
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(index_slot));
                let repeat = self.fresh_label();
                let done = self.fresh_label();
                self.push(X64TextInstruction::Label(repeat));
                self.push(X64TextInstruction::LoadSlot(index_slot));
                self.push(X64TextInstruction::LoadSlotToRcx(count_slot));
                self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned));
                self.push(X64TextInstruction::JumpIfZero(done));
                self.push(X64TextInstruction::LoadSlot(pointer_slot));
                self.push(X64TextInstruction::LoadMemoryAtRax { width: unpack_width, signed: false });
                self.push(X64TextInstruction::StoreSlot(element_slot));
                self.push(X64TextInstruction::LoadSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlotToRdx(element_slot));
                self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width: unpack_width });
                self.push(X64TextInstruction::LoadSlot(pointer_slot));
                self.push(X64TextInstruction::AddRaxImmediate(i32::from(unpack_width)));
                self.push(X64TextInstruction::StoreSlot(pointer_slot));
                self.push(X64TextInstruction::LoadSlot(cursor_slot));
                self.push(X64TextInstruction::AddRaxImmediate(i32::from(unpack_width)));
                self.push(X64TextInstruction::StoreSlot(cursor_slot));
                self.push(X64TextInstruction::LoadSlot(index_slot));
                self.push(X64TextInstruction::AddRaxImmediate(1));
                self.push(X64TextInstruction::StoreSlot(index_slot));
                self.push(X64TextInstruction::Jump(repeat));
                self.push(X64TextInstruction::Label(done));
                self.push(X64TextInstruction::LoadSlot(array_slot));
                self.push(X64TextInstruction::StoreSlot(local));
                Ok(())
            }
            _ => Err(wrong("未登记的桥 operator".to_string())),
        }
    }

    /// 把浮点操作数装入 `xmm0`/`xmm1`。
    ///
    /// MIR 操作数恒为 SSA 值：常量只经 `LoadConstant` 落槽，这里不再有常量分支。
    fn emit_float_operand_to_xmm(&mut self, register: u8, value: MirValueId, single: bool) -> Result<(), String> {
        let slot = self.value_local(value)?;
        match register {
            0 => self.push(X64TextInstruction::LoadSlotToXmm0 { slot, single }),
            1 => self.push(X64TextInstruction::LoadSlotToXmm1 { slot, single }),
            other => {
                return Err(format!(
                    "x86_64 lowering：浮点算子只使用 xmm0/xmm1，收到 xmm{other}: function={}",
                    self.view.symbol
                ));
            }
        }
        Ok(())
    }

    /// 浮点返回值落槽：值操作数直接复用其局部槽。
    fn emit_float_return_value(&mut self, value: MirValueId, _single: bool) -> Result<u16, String> {
        self.value_local(value)
    }

    fn emit_constant_to_rax(&mut self, constant: &ValkyrieMirConstant) -> Result<(), String> {
        match constant {
            ValkyrieMirConstant::Int(value) => {
                self.push(X64TextInstruction::LoadI64(*value));
                Ok(())
            }
            ValkyrieMirConstant::Float64(bits) => {
                // 浮点常量以位模式进入通用寄存器槽；消费方按宽度用 `movsd/movss` 装载。
                self.push(X64TextInstruction::LoadI64(*bits as i64));
                Ok(())
            }
            ValkyrieMirConstant::Bool(value) => {
                self.push(X64TextInstruction::LoadI64(i64::from(*value)));
                Ok(())
            }
            // `unit` 表达式没有可观察载荷：在 8 字节帧槽里放哑值 0。
            ValkyrieMirConstant::Unit => {
                self.push(X64TextInstruction::LoadI64(0));
                Ok(())
            }
            // 编译期文本物化为真实 `Utf8Text` 对象（见 `emit_text_constant`）。
            ValkyrieMirConstant::Utf8(value) => self.emit_text_constant(value),
            // `utf16` 复用静态描述符：本 lane 尚未闭合任何真实的 UTF-16 消费路径
            // （见 `is_local_carrier_type`），语言值图里不会出现读取其内容的边。
            ValkyrieMirConstant::Utf16(value) => {
                self.push(X64TextInstruction::LoadString(value.clone()));
                Ok(())
            }
            // 引用可空的空值就是空指针；标量可空没有内联载体，仍需装箱合同。
            ValkyrieMirConstant::Null => {
                self.push(X64TextInstruction::LoadI64(0));
                Ok(())
            }
            other => Err(format!(
                "x86_64 lowering 尚不支持常量 `{other:?}`：缺少 x86_64 常量载体合同，function={}",
                self.view.symbol
            )),
        }
    }

    /// 把编译期文本物化为 `Utf8Text` 对象：`{ [0] = _repr 数组指针 }`，数组按
    /// `[u8]` 合同逐字节占一个 8 字节槽（见 `array_runtime`）。
    ///
    /// 这是 guest 里语言文本值的唯一载体：std 的内容路径（`FieldGet _repr`、
    /// `equals_repr`、`byte_at`）都按对象读取，静态 `{self_rel,len}` 描述符只
    /// 留给宿主桥的镜像文本，不再充当语言值。分配失败走统一定义好的失败出口。
    fn emit_text_constant(&mut self, value: &str) -> Result<(), String> {
        let bytes = value.as_bytes();
        let byte_ty = SemanticType::Integer8 { signed: false };
        let rep = self.array_rep(&byte_ty)?;
        let base = self.reserve_temps(6);
        let count_slot = self.temp_slot(base, 0)?;
        let size_slot = self.temp_slot(base, 1)?;
        let auxiliary = self.temp_slot(base, 2)?;
        let condition = self.temp_slot(base, 3)?;
        let array_slot = self.temp_slot(base, 4)?;
        let base_slot = self.temp_slot(base, 5)?;
        self.push(X64TextInstruction::LoadI64(bytes.len() as i64));
        self.uses_failure_exit = true;
        self.emit_array_object_allocation(&rep)?;
        self.push(X64TextInstruction::StoreSlot(array_slot));
        // 逐字节写入连续元素缓冲（u8 步长 1，常量长度编译期已知）。
        if !bytes.is_empty() {
            self.push(X64TextInstruction::LoadSlot(array_slot));
            self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
            self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_base_offset));
            self.push(X64TextInstruction::StoreSlot(base_slot));
            for (index, byte) in bytes.iter().enumerate() {
                self.push(X64TextInstruction::LoadSlot(base_slot));
                if index > 0 {
                    let offset = i32::try_from(index)
                        .map_err(|_| format!("文本常量字节偏移超出 i32：function={}", self.view.symbol))?;
                    self.push(X64TextInstruction::AddRaxImmediate(offset));
                }
                self.push(X64TextInstruction::StoreSlot(count_slot));
                self.push(X64TextInstruction::LoadI64(i64::from(*byte)));
                self.push(X64TextInstruction::StoreSlot(condition));
                self.push(X64TextInstruction::LoadSlot(count_slot));
                self.push(X64TextInstruction::LoadSlotToRdx(condition));
                self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width: 1 });
            }
        }
        let _ = count_slot;
        // 对象块按语言结算的文本布局事实分配（宿主桥消费同一事实）。
        self.push(X64TextInstruction::LoadI64(ARRAY_ELEMENT_BYTES * UTF8_TEXT_CARRIER_LAYOUT.object_field_slots as i64));
        for item in object_allocate(self.allocator, size_slot, auxiliary, condition, self.failure_label) {
            self.push(item);
        }
        // `rax` 是对象指针，`rcx` 装入数组指针后写入 `_repr` 字段。
        self.push(X64TextInstruction::LoadSlotToRcx(array_slot));
        self.push(X64TextInstruction::StoreRcxToRaxDisplacement(UTF8_TEXT_CARRIER_LAYOUT.repr_field_byte_offset as i32));
        Ok(())
    }

    fn emit_operand_to_rax(&mut self, value: MirValueId) -> Result<(), String> {
        let local = self.value_local(value)?;
        self.push(X64TextInstruction::LoadSlot(local));
        Ok(())
    }

    /// 把操作数装入算子右操作数寄存器 `rcx`。
    fn emit_operand_to_rcx(&mut self, value: MirValueId) -> Result<(), String> {
        let local = self.value_local(value)?;
        self.push(X64TextInstruction::LoadSlotToRcx(local));
        Ok(())
    }

    /// 把操作数装入数组写入使用的 `rdx`（值槽）。
    fn emit_operand_to_rdx(&mut self, value: MirValueId) -> Result<(), String> {
        let local = self.value_local(value)?;
        self.push(X64TextInstruction::LoadSlotToRdx(local));
        Ok(())
    }

    /// 数组指令的操作数必须是堆数组 `[T]`。
    fn require_heap_array_operand(&self, value: MirValueId) -> Result<(), String> {
        let ty = self.operand_semantic_type(value)?;
        if heap_array_element_type(&ty).is_none() {
            return Err(format!(
                "x86_64 lowering：数组指令的操作数类型 `{ty}` 不是堆数组 `[T]`：function={}",
                self.view.symbol
            ));
        }
        Ok(())
    }

    /// 字段的冻结归属：布局身份、物理偏移与槽宽。
    fn field_physical(&self, field: FieldId) -> Result<(LayoutId, u32, u32), String> {
        let (layout_id, slot) = self
            .ctx
            .linked()
            .aggregate_layout_by_field
            .get(&field)
            .ok_or_else(|| format!("x86_64 lowering：字段 {field:?} 缺少冻结布局绑定：function={}", self.view.symbol))?;
        let layout = self
            .layouts
            .layout(*layout_id)
            .ok_or_else(|| format!("x86_64 lowering：字段 {field:?} 的布局 {layout_id:?} 缺少物理解析：function={}", self.view.symbol))?;
        let field_layout = layout
            .fields
            .get(*slot as usize)
            .ok_or_else(|| format!("x86_64 lowering：字段 {field:?} 的槽 {slot} 超出布局字段数：function={}", self.view.symbol))?;
        Ok((*layout_id, field_layout.offset, field_layout.size))
    }

    /// 聚合物理布局字段（偏移、宽度、语义类型）。
    ///
    /// x86-64 槽统一 8 字节；机器布局计划把值存储聚合的聚合字段按引用槽展开，
    /// 因此对象体内字段宽度只可能是 4（标量）或 8（标量/引用/文本）。
    fn aggregate_fields(&self, layout_id: LayoutId, operation: &str) -> Result<(u32, Vec<(u32, u32, SemanticType)>), String> {
        let layout = self.layouts.layout(layout_id).ok_or_else(|| {
            format!("x86_64 lowering：{operation} 的布局 {layout_id:?} 缺少物理解析：function={}", self.view.symbol)
        })?;
        let mut fields = Vec::with_capacity(layout.fields.len());
        for (index, field) in layout.fields.iter().enumerate() {
            if field.size != 4 && field.size != 8 {
                return Err(format!(
                    "x86_64 lowering：{operation} 布局 `{}` 字段 `{}` 宽 {} 字节，机器槽只支持 4/8 字节字段：function={}",
                    layout.name, field.name, field.size, self.view.symbol
                ));
            }
            let ty = crate::compiler::emitter::pipeline::layout_shapes::semantic_field_type(
                &self.ctx.linked().aggregate_layouts,
                layout_id,
                index,
            )
            .ok_or_else(|| {
                format!(
                    "x86_64 lowering：{operation} 布局 `{}` 字段槽 {index} 缺少语义类型：function={}",
                    layout.name, self.view.symbol
                )
            })?
            .clone();
            fields.push((field.offset, field.size, ty));
        }
        Ok((layout.size, fields))
    }

    /// 字段读写形状：物理宽度 + 窄字段是否按符号扩展读取。
    fn field_memory_shape(width: u32, ty: &SemanticType) -> Result<(u8, bool), String> {
        match width {
            4 => Ok((
                4,
                matches!(
                    ty,
                    SemanticType::Integer8 { signed: true }
                        | SemanticType::Integer16 { signed: true }
                        | SemanticType::Integer32 { signed: true }
                ),
            )),
            8 => Ok((8, false)),
            other => Err(format!("字段宽度 {other} 字节没有原生读写形状")),
        }
    }

    /// 操作数静态类型解析出的冻结聚合身份（引用/值存储都可能是聚合）。
    fn operand_layout_id(&self, value: MirValueId) -> Result<Option<LayoutId>, String> {
        let ty = self.operand_semantic_type(value)?;
        Ok(self.ctx.linked().aggregate_layouts.frozen_layout_id(&ty))
    }

    /// 冻结 sum 表示里的 variant tag；本 lane 物理 tag 固定为 4 字节槽。
    fn sum_variant_tag(&self, nominal: NominalInstanceId, variant: VariantId, operation: &str) -> Result<(u32, bool), String> {
        let rep = self
            .ctx
            .sum_representations()
            .get(&nominal)
            .ok_or_else(|| format!("x86_64 lowering：{operation} 的 sum 实例 {nominal:?} 缺少冻结表示：function={}", self.view.symbol))?;
        let variant_rep = rep
            .variants
            .get(&variant)
            .ok_or_else(|| format!("x86_64 lowering：{operation} 的 variant {variant:?} 不在 sum 表示内：function={}", self.view.symbol))?;
        Ok((variant_rep.tag, variant_rep.payload_type.is_some()))
    }

    /// `StructNew`：按物理布局分配零初始化对象，再逐字段写入。
    fn emit_struct_new(&mut self, instruction: &ValkyrieMirInstruction, nominal: NominalInstanceId, fields: &[(FieldId, MirValueId)]) -> Result<(), String> {
        let local = self.require_output_local(instruction)?;
        let layout_id = *self
            .ctx
            .linked()
            .aggregate_layout_by_nominal
            .get(&nominal)
            .ok_or_else(|| {
                format!("x86_64 lowering：`StructNew` 的名义实例 {nominal:?} 缺少冻结布局身份：function={}", self.view.symbol)
            })?;
        let (object_bytes, layout_fields) = self.aggregate_fields(layout_id, "`StructNew`")?;
        let mut slot_values: Vec<Option<MirValueId>> = vec![None; layout_fields.len()];
        for (field, value) in fields {
            let (owner, _, _) = self.field_physical(*field)?;
            if owner != layout_id {
                return Err(format!(
                    "x86_64 lowering：`StructNew` 字段 {field:?} 属于布局 {owner:?}，与构造布局 {layout_id:?} 冲突：function={}",
                    self.view.symbol
                ));
            }
            let (_, layout_slot) = self
                .ctx
                .linked()
                .aggregate_layout_by_field
                .get(field)
                .copied()
                .ok_or_else(|| format!("x86_64 lowering：字段 {field:?} 缺少冻结槽位：function={}", self.view.symbol))?;
            let target = slot_values.get_mut(layout_slot as usize).ok_or_else(|| {
                format!(
                    "x86_64 lowering：`StructNew` 字段 {field:?} 的槽 {layout_slot} 越界（布局 {layout_id:?} 有 {} 个字段）：function={}",
                    layout_fields.len(),
                    self.view.symbol
                )
            })?;
            if target.replace(*value).is_some() {
                return Err(format!("x86_64 lowering：`StructNew` 字段 {field:?} 重复初始化：function={}", self.view.symbol));
            }
        }
        if let Some(index) = slot_values.iter().position(Option::is_none) {
            return Err(format!(
                "x86_64 lowering：`StructNew` 缺少字段槽 {index} 的初始化值（不静默补默认值）：layout={layout_id:?} function={}",
                self.view.symbol
            ));
        }
        let base = self.reserve_temps(4);
        let pointer_slot = self.temp_slot(base, 0)?;
        let size_slot = self.temp_slot(base, 1)?;
        let auxiliary = self.temp_slot(base, 2)?;
        let condition = self.temp_slot(base, 3)?;
        self.emit_object_allocation(object_bytes as i64, |this| this.traced_fields(layout_id, &layout_fields), size_slot, auxiliary, condition)?;
        self.push(X64TextInstruction::StoreSlot(pointer_slot));
        for (index, value) in slot_values.iter().enumerate() {
            let value = value.expect("字段完整性已校验");
            let (offset, width, _) = layout_fields[index];
            self.emit_operand_to_rdx(value)?;
            self.push(X64TextInstruction::LoadSlot(pointer_slot));
            if offset != 0 {
                self.push(X64TextInstruction::AddRaxImmediate(offset as i32));
            }
            self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width: width as u8 });
        }
        self.push(X64TextInstruction::LoadSlot(pointer_slot));
        self.push(X64TextInstruction::StoreSlot(local));
        Ok(())
    }

    /// `FieldGet`：按冻结字段偏移读取一个 4/8 字节字段。
    fn emit_field_get(&mut self, instruction: &ValkyrieMirInstruction, object: MirValueId, field: FieldId) -> Result<(), String> {
        let local = self.require_output_local(instruction)?;
        let (layout_id, offset, width) = self.field_physical(field)?;
        let (_, layout_fields) = self.aggregate_fields(layout_id, "`FieldGet`")?;
        let (_, slot) = self
            .ctx
            .linked()
            .aggregate_layout_by_field
            .get(&field)
            .copied()
            .ok_or_else(|| format!("x86_64 lowering：`FieldGet` 字段 {field:?} 缺少冻结槽位：function={}", self.view.symbol))?;
        let (_, _, semantic_ty) = layout_fields
            .get(slot as usize)
            .ok_or_else(|| format!("x86_64 lowering：`FieldGet` 字段槽 {slot} 越界：function={}", self.view.symbol))?;
        let (memory_width, signed) = Self::field_memory_shape(width, semantic_ty)?;
        if let Some(object_layout) = self.operand_layout_id(object)?
            && object_layout != layout_id
        {
            return Err(format!(
                "x86_64 lowering：`FieldGet` 字段 {field:?} 属于布局 {layout_id:?}，对象布局却是 {object_layout:?}：function={}",
                self.view.symbol
            ));
        }
        self.emit_operand_to_rax(object)?;
        if offset != 0 {
            self.push(X64TextInstruction::AddRaxImmediate(offset as i32));
        }
        self.push(X64TextInstruction::LoadMemoryAtRax { width: memory_width, signed });
        self.push(X64TextInstruction::StoreSlot(local));
        Ok(())
    }

    /// `FieldSet`：按冻结字段偏移写入一个 4/8 字节字段（`mut self` 修改同一实例）。
    fn emit_field_set(&mut self, instruction: &ValkyrieMirInstruction, object: MirValueId, field: FieldId, value: MirValueId) -> Result<(), String> {
        if self.output_local(instruction)?.is_some() {
            return Err(format!("x86_64 lowering：`FieldSet` 不得绑定结果槽：function={}", self.view.symbol));
        }
        let (layout_id, offset, width) = self.field_physical(field)?;
        self.aggregate_fields(layout_id, "`FieldSet`")?;
        if let Some(object_layout) = self.operand_layout_id(object)?
            && object_layout != layout_id
        {
            return Err(format!(
                "x86_64 lowering：`FieldSet` 字段 {field:?} 属于布局 {layout_id:?}，对象布局却是 {object_layout:?}：function={}",
                self.view.symbol
            ));
        }
        self.emit_operand_to_rdx(value)?;
        self.emit_operand_to_rax(object)?;
        if offset != 0 {
            self.push(X64TextInstruction::AddRaxImmediate(offset as i32));
        }
        self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width: width as u8 });
        Ok(())
    }

    /// 一个元组元素槽的物理合同：偏移 8 字节对齐、与下一元素不重叠、
    /// 载体宽度与类型一致。
    ///
    /// 元组 SSA 值的载体是堆对象指针（8 字节），元素一律按 8 字节槽存取：
    /// 4 字节标量（`bool`/`char`/窄整数）在槽内按本 lane 的帧槽表示加宽，
    /// 高位置零由分配实现保证。浮点元素（载体寄存器类不同）与值存储聚合
    /// （没有内联槽合同）首期不开放，调用点结构化失败。
    fn tuple_field_offset(&self, layout_id: LayoutId, index: usize, operation: &str) -> Result<u32, String> {
        let layout = self.layouts.layout(layout_id).ok_or_else(|| {
            format!("x86_64 lowering：{operation} 的布局 {layout_id:?} 缺少物理解析：function={}", self.view.symbol)
        })?;
        let field = layout.fields.get(index).ok_or_else(|| {
            format!(
                "x86_64 lowering：{operation} 元素槽 {index} 超出布局字段数 {}：function={}",
                layout.fields.len(),
                self.view.symbol
            )
        })?;
        if field.offset % 8 != 0 {
            return Err(format!(
                "x86_64 lowering：{operation} 元素 {index} 偏移 {} 不是 8 字节对齐：function={}",
                field.offset, self.view.symbol
            ));
        }
        if let Some(next) = layout.fields.get(index + 1)
            && next.offset < field.offset + 8
        {
            return Err(format!(
                "x86_64 lowering：{operation} 元素 {index} 的 8 字节槽与下一元素重叠（offset={} next={}）：function={}",
                field.offset,
                next.offset,
                self.view.symbol
            ));
        }
        let field_ty = crate::compiler::emitter::pipeline::layout_shapes::semantic_field_type(
            &self.ctx.linked().aggregate_layouts,
            layout.id,
            index,
        )
        .ok_or_else(|| {
            format!(
                "x86_64 lowering：{operation} 布局 {layout_id:?} 字段槽 {index} 缺少语义类型：function={}",
                self.view.symbol
            )
        })?;
        let width_ok = match field_ty {
            SemanticType::Boolean | SemanticType::Character | SemanticType::Integer8 { .. } | SemanticType::Integer16 { .. } | SemanticType::Integer32 { .. } => field.size == 4,
            SemanticType::Integer64 { .. }
            | SemanticType::Array(_)
            | SemanticType::Utf8
            | SemanticType::Utf16
            | SemanticType::Union(_)
            | SemanticType::Nullable(_)
            | SemanticType::Nominal { .. }
            | SemanticType::Apply(..) => field.size == 8,
            other => {
                return Err(format!(
                    "x86_64 lowering：{operation} 元素 {index} 类型 `{other}` 没有本 lane 开放的元组槽合同：function={}",
                    self.view.symbol
                ));
            }
        };
        if !width_ok {
            return Err(format!(
                "x86_64 lowering：{operation} 元素 {index} 宽度 {} 与类型载体不符：function={}",
                field.size, self.view.symbol
            ));
        }
        Ok(field.offset)
    }

    /// `TupleNew`：分配零初始化的元组堆对象，按冻结偏移逐元素写入 8 字节槽。
    fn emit_tuple_new(&mut self, instruction: &ValkyrieMirInstruction, layout_id: LayoutId, fields: &[MirValueId]) -> Result<(), String> {
        let local = self.require_output_local(instruction)?;
        let field_count = self
            .layouts
            .layout(layout_id)
            .ok_or_else(|| format!("x86_64 lowering：`TupleNew` 的布局 {layout_id:?} 缺少物理解析：function={}", self.view.symbol))?
            .fields
            .len();
        if field_count != fields.len() {
            return Err(format!(
                "x86_64 lowering：`TupleNew` 元素个数 {} 与布局字段数 {field_count} 不符：function={}",
                fields.len(),
                self.view.symbol
            ));
        }
        let mut offsets = Vec::with_capacity(fields.len());
        for index in 0..fields.len() {
            offsets.push(self.tuple_field_offset(layout_id, index, "`TupleNew`")?);
        }
        let output = instruction.results[0];
        if let Some(slots) = self.slots.direct_tuple_fields.get(&output).cloned() {
            // Snapshot the fields now: the slots named by the operands can be
            // rebound by later instructions, even within the same block.
            for (&value, slot) in fields.iter().zip(slots) {
                self.emit_operand_to_rax(value)?;
                self.push(X64TextInstruction::StoreSlot(slot));
            }
            return Ok(());
        }
        let object_bytes = offsets.iter().copied().max().map(|offset| offset + 8).unwrap_or(8);
        let base = self.reserve_temps(4);
        let pointer_slot = self.temp_slot(base, 0)?;
        let size_slot = self.temp_slot(base, 1)?;
        let auxiliary = self.temp_slot(base, 2)?;
        let condition = self.temp_slot(base, 3)?;
        self.emit_object_allocation(object_bytes as i64, |this| {
            let mut refs = Vec::new();
            for (&value, &offset) in fields.iter().zip(&offsets) {
                if this.managed_operand_reference(value)? { refs.push(offset); }
            }
            Ok(refs)
        }, size_slot, auxiliary, condition)?;
        self.push(X64TextInstruction::StoreSlot(pointer_slot));
        for (index, value) in fields.iter().enumerate() {
            self.emit_operand_to_rdx(*value)?;
            self.push(X64TextInstruction::LoadSlot(pointer_slot));
            self.push(X64TextInstruction::StoreRdxToRaxDisplacement(offsets[index] as i32));
        }
        self.push(X64TextInstruction::LoadSlot(pointer_slot));
        self.push(X64TextInstruction::StoreSlot(local));
        Ok(())
    }

    /// `TupleGet`：按冻结偏移读取一个 8 字节元素槽。
    fn emit_tuple_get(&mut self, instruction: &ValkyrieMirInstruction, object: MirValueId, layout_id: LayoutId, index: u32) -> Result<(), String> {
        let local = self.require_output_local(instruction)?;
        let offset = self.tuple_field_offset(layout_id, index as usize, "`TupleGet`")?;
        if let Some(fields) = self.slots.direct_tuple_fields.get(&object) {
            let slot = *fields.get(index as usize).ok_or_else(|| "tuple projection exceeds field slots".to_string())?;
            self.push(X64TextInstruction::LoadSlot(slot));
            self.push(X64TextInstruction::StoreSlot(local));
            return Ok(());
        }
        self.emit_operand_to_rax(object)?;
        self.push(X64TextInstruction::LoadFromRaxDisplacement(offset as i32));
        self.push(X64TextInstruction::StoreSlot(local));
        Ok(())
    }

    /// `AggregateCopy`：按冻结布局把聚合逐 8 字节槽复制进一个新堆对象。
    ///
    /// 值复制语义：结果指针指向新对象，与源不共享可变存储；元素槽合同与
    /// `tuple_field_offset` 一致（8 字节对齐、不重叠、宽度匹配），不满足的
    /// 布局（浮点、值存储内联体）结构化失败，不做按位浅拷贝冒充。
    fn emit_aggregate_copy(&mut self, instruction: &ValkyrieMirInstruction, layout_id: LayoutId, source: MirValueId, dest: MirValueId) -> Result<(), String> {
        // 目标槽与结果槽至少有一个：两者都绑定时写入同一个新对象指针（与 OVM 一致）。
        let output_local = self.output_local(instruction)?;
        let dest_local = Some(self.value_local(dest)?);
        if output_local.is_none() && dest_local.is_none() {
            return Err(format!(
                "x86_64 lowering：`AggregateCopy` 没有可写目标（目标与结果槽均缺失）：function={}",
                self.view.symbol
            ));
        }
        let (object_bytes, layout_fields) = self.aggregate_fields(layout_id, "`AggregateCopy`")?;
        let base = self.reserve_temps(6);
        let source_slot = self.temp_slot(base, 0)?;
        let pointer_slot = self.temp_slot(base, 1)?;
        let size_slot = self.temp_slot(base, 2)?;
        let auxiliary = self.temp_slot(base, 3)?;
        let condition = self.temp_slot(base, 4)?;
        let field_slot = self.temp_slot(base, 5)?;
        self.emit_operand_to_rax(source)?;
        self.push(X64TextInstruction::StoreSlot(source_slot));
        self.emit_object_allocation(object_bytes as i64, |this| this.traced_fields(layout_id, &layout_fields), size_slot, auxiliary, condition)?;
        self.push(X64TextInstruction::StoreSlot(pointer_slot));
        for (offset, width, _) in &layout_fields {
            let offset = *offset;
            let width = *width as u8;
            self.push(X64TextInstruction::LoadSlot(source_slot));
            if offset != 0 {
                self.push(X64TextInstruction::AddRaxImmediate(offset as i32));
            }
            self.push(X64TextInstruction::LoadMemoryAtRax { width, signed: false });
            self.push(X64TextInstruction::StoreSlot(field_slot));
            self.push(X64TextInstruction::LoadSlot(pointer_slot));
            if offset != 0 {
                self.push(X64TextInstruction::AddRaxImmediate(offset as i32));
            }
            self.push(X64TextInstruction::LoadSlotToRdx(field_slot));
            self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width });
        }
        for local in dest_local.into_iter().chain(output_local) {
            self.push(X64TextInstruction::LoadSlot(pointer_slot));
            self.push(X64TextInstruction::StoreSlot(local));
        }
        Ok(())
    }

    /// `SumNew`：分配 `{u32 tag, i64 payload}` 载体并写入 variant。
    fn emit_sum_new(&mut self, instruction: &ValkyrieMirInstruction, nominal: NominalInstanceId, variant: VariantId, payload: Option<&MirValueId>) -> Result<(), String> {
        let local = self.require_output_local(instruction)?;
        let (tag, has_payload) = self.sum_variant_tag(nominal, variant, "`SumNew`")?;
        if payload.is_some() != has_payload {
            return Err(format!(
                "x86_64 lowering：`SumNew` variant {variant:?} 的载荷事实与冻结表示不一致（payload={} expected={has_payload}）：function={}",
                payload.is_some(),
                self.view.symbol
            ));
        }
        if let Some([tag_slot, payload_slot]) = self.slots.direct_sum_fields.get(&instruction.results[0]).copied() {
            // Only tag and payload projections can observe this definition.
            // No copy, edge argument, call or other use can retain its carrier.
            self.push(X64TextInstruction::LoadI64(tag as i64));
            self.push(X64TextInstruction::StoreSlot(tag_slot));
            if let Some(value) = payload {
                self.emit_operand_to_rax(*value)?;
            } else {
                self.push(X64TextInstruction::LoadI64(0));
            }
            self.push(X64TextInstruction::StoreSlot(payload_slot));
            return Ok(());
        }
        let base = self.reserve_temps(4);
        let pointer_slot = self.temp_slot(base, 0)?;
        let size_slot = self.temp_slot(base, 1)?;
        let auxiliary = self.temp_slot(base, 2)?;
        let condition = self.temp_slot(base, 3)?;
        self.emit_object_allocation(SUM_CARRIER_BYTES, |this| {
            if let Some(&value) = payload
                && this.managed_operand_reference(value)?
            { return Ok(vec![SUM_PAYLOAD_OFFSET as u32]); }
            Ok(Vec::new())
        }, size_slot, auxiliary, condition)?;
        self.push(X64TextInstruction::StoreSlot(pointer_slot));
        self.push(X64TextInstruction::LoadI64(tag as i64));
        self.push(X64TextInstruction::StoreSlot(condition));
        self.push(X64TextInstruction::LoadSlotToRcx(condition));
        self.push(X64TextInstruction::LoadSlot(pointer_slot));
        self.push(X64TextInstruction::StoreDwordRcxToRax);
        if let Some(payload) = payload {
            self.emit_operand_to_rdx(*payload)?;
            self.push(X64TextInstruction::LoadSlot(pointer_slot));
            self.push(X64TextInstruction::StoreRdxToRaxDisplacement(SUM_PAYLOAD_OFFSET));
        }
        self.push(X64TextInstruction::LoadSlot(pointer_slot));
        self.push(X64TextInstruction::StoreSlot(local));
        Ok(())
    }

    /// `SumVariantIs`：比较当前 tag 与冻结 discriminant。
    fn emit_sum_variant_is(
        &mut self,
        instruction: &ValkyrieMirInstruction,
        nominal: NominalInstanceId,
        variant: VariantId,
        object: MirValueId,
    ) -> Result<(), String> {
        let local = self.require_output_local(instruction)?;
        let (tag, _) = self.sum_variant_tag(nominal, variant, "`SumVariantIs`")?;
        let base = self.reserve_temps(2);
        let value_slot = self.temp_slot(base, 0)?;
        let expected_slot = self.temp_slot(base, 1)?;
        if let Some([tag, _]) = self.slots.direct_sum_fields.get(&object).copied() {
            self.push(X64TextInstruction::LoadSlot(tag));
        } else {
            self.emit_operand_to_rax(object)?;
            self.push(X64TextInstruction::LoadDwordFromRax);
        }
        self.push(X64TextInstruction::StoreSlot(value_slot));
        self.push(X64TextInstruction::LoadI64(tag as i64));
        self.push(X64TextInstruction::StoreSlot(expected_slot));
        self.push(X64TextInstruction::LoadSlot(value_slot));
        self.push(X64TextInstruction::LoadSlotToRcx(expected_slot));
        self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64CompareEqual));
        self.push(X64TextInstruction::StoreSlot(local));
        Ok(())
    }

    /// `SumPayloadGet`：按冻结偏移读取载荷。
    fn emit_sum_payload_get(
        &mut self,
        instruction: &ValkyrieMirInstruction,
        nominal: NominalInstanceId,
        variant: VariantId,
        object: MirValueId,
    ) -> Result<(), String> {
        let local = self.require_output_local(instruction)?;
        let (_, has_payload) = self.sum_variant_tag(nominal, variant, "`SumPayloadGet`")?;
        if !has_payload {
            return Err(format!(
                "x86_64 lowering：`SumPayloadGet` 的 variant {variant:?} 没有载荷：function={}",
                self.view.symbol
            ));
        }
        if let Some([_, payload]) = self.slots.direct_sum_fields.get(&object).copied() {
            self.push(X64TextInstruction::LoadSlot(payload));
        } else {
            self.emit_operand_to_rax(object)?;
            self.push(X64TextInstruction::LoadFromRaxDisplacement(SUM_PAYLOAD_OFFSET));
        }
        self.push(X64TextInstruction::StoreSlot(local));
        Ok(())
    }

    /// 分配 `length` 个元素槽；输入 `rax = length`，输出 `rax = Array<T>` 对象指针。
    ///
    /// 按标准库 `Array<T>` / `Storage<T>` 的冻结类布局构造对象链，元素缓冲连续
    /// 定步长零初始化；失败（负数/溢出/分配失败）跳到本函数定义的失败出口。
    fn emit_array_object_allocation(&mut self, rep: &ArrayRep) -> Result<(), String> {
        let base = self.reserve_temps(7);
        let slots = ArrayObjectSlots {
            count: self.temp_slot(base, 0)?,
            bytes: self.temp_slot(base, 1)?,
            auxiliary: self.temp_slot(base, 2)?,
            condition: self.temp_slot(base, 3)?,
            base: self.temp_slot(base, 4)?,
            storage: self.temp_slot(base, 5)?,
            value: self.temp_slot(base, 6)?,
        };
        self.uses_failure_exit = true;
        for instruction in array_object_allocate(self.allocator, rep.object_layout(), slots, self.failure_label) {
            self.push(instruction);
        }
        Ok(())
    }

    /// 数组长度：读取 `Array<T>._storage._capacity`，结果在 `rax`。
    fn emit_array_length_from_rax(&mut self, rep: &ArrayRep) {
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_capacity_offset));
    }

    /// 下标边界检查：`0 <= index < capacity`（无符号比较同时拒绝负下标）。
    fn emit_array_bounds_check_rep(&mut self, array: MirValueId, index: MirValueId, rep: &ArrayRep) -> Result<(), String> {
        let base = self.reserve_temps(3);
        let array_slot = self.temp_slot(base, 0)?;
        let index_slot = self.temp_slot(base, 1)?;
        let capacity_slot = self.temp_slot(base, 2)?;
        self.emit_operand_to_rax(array)?;
        self.push(X64TextInstruction::StoreSlot(array_slot));
        self.emit_operand_to_rax(index)?;
        self.push(X64TextInstruction::StoreSlot(index_slot));
        self.push(X64TextInstruction::LoadSlot(array_slot));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_capacity_offset));
        self.push(X64TextInstruction::StoreSlot(capacity_slot));
        self.push(X64TextInstruction::LoadSlot(index_slot));
        self.push(X64TextInstruction::LoadSlotToRcx(capacity_slot));
        self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned));
        self.uses_failure_exit = true;
        self.push(X64TextInstruction::JumpIfZero(self.failure_label));
        Ok(())
    }

    /// 元素地址：`workspace` 起两个临时槽；输出 `rax = base + index * stride`。
    fn emit_array_element_address(&mut self, array_slot: u16, index_slot: u16, rep: &ArrayRep, workspace: u16) -> Result<(), String> {
        let base_slot = workspace;
        let stride_slot = self.temp_slot(workspace, 1)?;
        self.push(X64TextInstruction::LoadSlot(array_slot));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_base_offset));
        self.push(X64TextInstruction::StoreSlot(base_slot));
        self.push(X64TextInstruction::LoadI64(rep.element_stride));
        self.push(X64TextInstruction::StoreSlot(stride_slot));
        self.push(X64TextInstruction::LoadSlot(index_slot));
        self.push(X64TextInstruction::LoadSlotToRcx(stride_slot));
        self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64Multiply));
        self.push(X64TextInstruction::LoadSlotToRcx(base_slot));
        self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64Add));
        Ok(())
    }

    /// 字面量长度的数组分配（`count` 为编译期常量）。
    fn emit_array_allocation_constant(&mut self, count: i64, rep: &ArrayRep) -> Result<(), String> {
        self.push(X64TextInstruction::LoadI64(count));
        self.emit_array_object_allocation(rep)
    }

    /// 数组 operator 调用的机械发射（`[host_provider]` 冻结的 `array.*`）。
    fn emit_array_operator_call(&mut self, instruction: &ValkyrieMirInstruction, plan: X64ArrayOperatorPlan, arguments: &[MirValueId]) -> Result<(), String> {
        if arguments.len() != plan.arity {
            return Err(format!(
                "x86_64 数组 operator 实参数量与冻结 arity 不符: function={} expected={} actual={}",
                self.view.symbol, plan.arity, arguments.len()
            ));
        }
        let array = match plan.operation {
            X64ArrayOperation::New => {
                *instruction.results.first().ok_or_else(|| format!("x86_64 lowering：数组 `new` 缺少结果：function={}", self.view.symbol))?
            }
            _ => arguments[0],
        };
        let array_ty = self.operand_semantic_type(array)?;
        let element = heap_array_element_type(&array_ty).ok_or_else(|| {
            format!("x86_64 lowering：数组 operator 的载体 `{array_ty}` 不是堆数组：function={}", self.view.symbol)
        })?;
        let rep = self.array_rep_for_type(self.function.value_types[&array], element)?;
        let (width, signed) = if matches!(plan.operation, X64ArrayOperation::New | X64ArrayOperation::Length) {
            (8u8, false)
        } else {
            self.element_memory_shape(element, &rep)?
        };
        match plan.operation {
            X64ArrayOperation::New => {
                let local = self.require_output_local(instruction)?;
                self.emit_operand_to_rax(arguments[0])?;
                self.emit_array_object_allocation(&rep)?;
                self.push(X64TextInstruction::StoreSlot(local));
            }
            X64ArrayOperation::Length => {
                let local = self.require_output_local(instruction)?;
                self.emit_operand_to_rax(arguments[0])?;
                self.emit_array_length_from_rax(&rep);
                self.push(X64TextInstruction::StoreSlot(local));
            }
            X64ArrayOperation::Get => {
                let local = self.require_output_local(instruction)?;
                self.emit_array_bounds_check_rep(arguments[0], arguments[1], &rep)?;
                let base = self.reserve_temps(4);
                let array_slot = self.temp_slot(base, 0)?;
                let index_slot = self.temp_slot(base, 1)?;
                self.emit_operand_to_rax(arguments[0])?;
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.emit_operand_to_rax(arguments[1])?;
                self.push(X64TextInstruction::StoreSlot(index_slot));
                self.emit_array_element_address(array_slot, index_slot, &rep, self.temp_slot(base, 2)?)?;
                self.push(X64TextInstruction::LoadMemoryAtRax { width, signed });
                self.push(X64TextInstruction::StoreSlot(local));
            }
            X64ArrayOperation::Set => {
                if self.output_local(instruction)?.is_some() {
                    return Err(format!("x86_64 lowering：数组 `set` 不得绑定结果槽：function={}", self.view.symbol));
                }
                self.emit_array_bounds_check_rep(arguments[0], arguments[1], &rep)?;
                let base = self.reserve_temps(5);
                let array_slot = self.temp_slot(base, 0)?;
                let index_slot = self.temp_slot(base, 1)?;
                let value_slot = self.temp_slot(base, 2)?;
                self.emit_operand_to_rax(arguments[0])?;
                self.push(X64TextInstruction::StoreSlot(array_slot));
                self.emit_operand_to_rax(arguments[1])?;
                self.push(X64TextInstruction::StoreSlot(index_slot));
                self.emit_operand_to_rax(arguments[2])?;
                self.push(X64TextInstruction::StoreSlot(value_slot));
                self.emit_array_element_address(array_slot, index_slot, &rep, self.temp_slot(base, 3)?)?;
                self.push(X64TextInstruction::LoadSlotToRdx(value_slot));
                self.push(X64TextInstruction::StoreMemoryAtRaxFromRdx { width });
            }
        }
        Ok(())
    }

    /// 发射控制台 operator：把 `Utf8Text` 对象的 `_repr` 数组 gather 成连续 UTF-8
    /// 字节后按目标平台的句柄通道写出。
    ///
    /// staging 副本复用数组运行时的分配/释放合同（同一分配器、同一定义失败出口），
    /// 写出后立即释放，有效期就是这一次调用。写出本身是尽力而为（unit 返回、无错误
    /// 通道），但分配失败仍走定义好的失败出口，不拿后续故障充当错误。
    fn emit_console_write(&mut self, instruction: &ValkyrieMirInstruction, operation: X64ConsoleOperation, arguments: &[MirValueId]) -> Result<(), String> {
        match operation {
            X64ConsoleOperation::Write => {}
        }
        if arguments.len() != 2 {
            return Err(format!(
                "x86_64 控制台 operator 实参数量与冻结 arity 不符: function={} expected=2 actual={}",
                self.view.symbol,
                arguments.len()
            ));
        }
        if self.output_local(instruction)?.is_some() {
            return Err(format!("x86_64 lowering：控制台 `write` 不得绑定结果槽：function={}", self.view.symbol));
        }
        let base = self.reserve_temps(13);
        let handle_slot = self.temp_slot(base, 0)?;
        let obj_slot = self.temp_slot(base, 1)?;
        let array_slot = self.temp_slot(base, 2)?;
        let count_slot = self.temp_slot(base, 3)?;
        let bytes_slot = self.temp_slot(base, 4)?;
        let aux_slot = self.temp_slot(base, 5)?;
        let cond_slot = self.temp_slot(base, 6)?;
        let buf_slot = self.temp_slot(base, 7)?;
        let index_slot = self.temp_slot(base, 8)?;
        let cursor_slot = self.temp_slot(base, 9)?;
        let byte_slot = self.temp_slot(base, 10)?;
        let written_slot = self.temp_slot(base, 11)?;
        let zero_slot = self.temp_slot(base, 12)?;
        let slots = ArrayAllocationSlots { count: count_slot, bytes: bytes_slot, auxiliary: aux_slot, condition: cond_slot };
        // 物化句柄与消息对象指针。
        self.emit_operand_to_rax(arguments[0])?;
        self.push(X64TextInstruction::StoreSlot(handle_slot));
        self.emit_operand_to_rax(arguments[1])?;
        self.push(X64TextInstruction::StoreSlot(obj_slot));
        // 按语言结算的文本布局事实取 `_repr` 字段；`_repr` 是 `Array<u8>` 对象。
        let byte_ty = SemanticType::Integer8 { signed: false };
        let rep = self.array_rep(&byte_ty)?;
        self.push(X64TextInstruction::LoadSlot(obj_slot));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(UTF8_TEXT_CARRIER_LAYOUT.repr_field_byte_offset as i32));
        self.push(X64TextInstruction::StoreSlot(array_slot));
        self.push(X64TextInstruction::LoadSlot(array_slot));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_capacity_offset));
        self.push(X64TextInstruction::StoreSlot(count_slot));
        self.push(X64TextInstruction::LoadSlot(array_slot));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.array_storage_offset));
        self.push(X64TextInstruction::LoadFromRaxDisplacement(rep.storage_base_offset));
        self.push(X64TextInstruction::StoreSlot(array_slot));
        // staging：按同一数组合同分配 `count` 个元素槽（每槽只用低字节，连续写出）。
        self.push(X64TextInstruction::LoadSlot(count_slot));
        self.uses_failure_exit = true;
        for item in array_allocate(self.allocator, slots, self.failure_label) {
            self.push(item);
        }
        self.push(X64TextInstruction::StoreSlot(buf_slot));
        self.push(X64TextInstruction::LoadSlot(buf_slot));
        self.push(X64TextInstruction::AddRaxImmediate(ARRAY_ELEMENT_OFFSET));
        self.push(X64TextInstruction::StoreSlot(cursor_slot));
        self.push(X64TextInstruction::LoadI64(0));
        self.push(X64TextInstruction::StoreSlot(index_slot));
        let gather_repeat = self.fresh_label();
        let gather_done = self.fresh_label();
        self.push(X64TextInstruction::Label(gather_repeat));
        self.push(X64TextInstruction::LoadSlot(index_slot));
        self.push(X64TextInstruction::LoadSlotToRcx(count_slot));
        self.push(X64TextInstruction::Operator(X86_64OperatorCode::I64CompareLessThanUnsigned));
        self.push(X64TextInstruction::JumpIfZero(gather_done));
        self.push(X64TextInstruction::LoadSlot(array_slot));
        self.push(X64TextInstruction::LoadMemoryAtRax { width: 1, signed: false });
        self.push(X64TextInstruction::StoreSlot(byte_slot));
        self.push(X64TextInstruction::LoadSlot(cursor_slot));
        self.push(X64TextInstruction::LoadSlotToRdx(byte_slot));
        self.push(X64TextInstruction::StoreByteAtRaxFromRdx);
        self.push(X64TextInstruction::LoadSlot(array_slot));
        self.push(X64TextInstruction::AddRaxImmediate(1));
        self.push(X64TextInstruction::StoreSlot(array_slot));
        self.push(X64TextInstruction::LoadSlot(cursor_slot));
        self.push(X64TextInstruction::AddRaxImmediate(1));
        self.push(X64TextInstruction::StoreSlot(cursor_slot));
        self.push(X64TextInstruction::LoadSlot(index_slot));
        self.push(X64TextInstruction::AddRaxImmediate(1));
        self.push(X64TextInstruction::StoreSlot(index_slot));
        self.push(X64TextInstruction::Jump(gather_repeat));
        self.push(X64TextInstruction::Label(gather_done));
        match self.allocator {
            ArrayAllocator::WindowsProcessHeap => {
                // `SetConsoleOutputCP(CP_UTF8)`：控制台句柄按 UTF-8 呈现；重定向管道不受影响。
                self.push(X64TextInstruction::LoadI64(65001));
                self.push(X64TextInstruction::StoreSlot(aux_slot));
                self.emit_integer_call_slots("SetConsoleOutputCP", &[aux_slot])?;
                self.push(X64TextInstruction::CallImport { module: "kernel32.dll".to_string(), field: "SetConsoleOutputCP".to_string() });
                // `GetStdHandle(nStdHandle)`：-11 标准输出 / -12 标准错误伪句柄。
                self.emit_integer_call_slots("GetStdHandle", &[handle_slot])?;
                self.push(X64TextInstruction::CallImport { module: "kernel32.dll".to_string(), field: "GetStdHandle".to_string() });
                self.push(X64TextInstruction::StoreSlot(handle_slot));
                // `WriteFile(hFile, buf, count, &written, NULL)`：对管道与控制台句柄统一按 UTF-8 字节写出。
                self.push(X64TextInstruction::LoadSlot(buf_slot));
                self.push(X64TextInstruction::AddRaxImmediate(ARRAY_ELEMENT_OFFSET));
                self.push(X64TextInstruction::StoreSlot(aux_slot));
                self.push(X64TextInstruction::LoadSlotAddress(written_slot));
                self.push(X64TextInstruction::StoreSlot(obj_slot));
                self.push(X64TextInstruction::LoadI64(0));
                self.push(X64TextInstruction::StoreSlot(zero_slot));
                self.emit_integer_call_slots("WriteFile", &[handle_slot, aux_slot, count_slot, obj_slot, zero_slot])?;
                self.push(X64TextInstruction::CallImport { module: "kernel32.dll".to_string(), field: "WriteFile".to_string() });
            }
            ArrayAllocator::LinuxMmap => {
                // `write(fd, buf, count)`：句柄即文件描述符（1 标准输出 / 2 标准错误）。
                self.push(X64TextInstruction::LoadSlotToArg { slot: handle_slot, index: 0 });
                self.push(X64TextInstruction::LoadSlot(buf_slot));
                self.push(X64TextInstruction::AddRaxImmediate(ARRAY_ELEMENT_OFFSET));
                self.push(X64TextInstruction::StoreSlot(aux_slot));
                self.push(X64TextInstruction::LoadSlotToArg { slot: aux_slot, index: 1 });
                self.push(X64TextInstruction::LoadSlotToArg { slot: count_slot, index: 2 });
                self.push(X64TextInstruction::SyscallWrite);
            }
        }
        // staging 是一次性副本：写出后立即释放。
        self.push(X64TextInstruction::LoadI64(0));
        self.push(X64TextInstruction::StoreSlot(zero_slot));
        self.push(X64TextInstruction::LoadSlot(buf_slot));
        for item in array_free(self.allocator, slots, zero_slot) {
            self.push(item);
        }
        Ok(())
    }

    /// 操作数在计划中冻结的语义类型。
    ///
    /// `Cast` 的转换语义必须由此决定：`Integer32{signed}` 与 `Integer32{signed:false}`
    /// 占用同一 8 字节帧槽，只有冻结类型能区分符号扩展方向。
    fn operand_semantic_type(&self, value: MirValueId) -> Result<SemanticType, String> {
        self.view
            .value_types
            .get(&value)
            .cloned()
            .ok_or_else(|| format!("x86_64 `Cast` 源 SSA 值 {value:?} 缺少冻结语义类型：function={}", self.view.symbol))
    }

    fn verify_raw_pointer_cast(&self, value: MirValueId, source: &SemanticType, target: &SemanticType) -> Result<(), String> {
        use SemanticType::{Integer64, RawPointer};
        match (source, target) {
            (RawPointer { mutable: from, .. }, RawPointer { mutable: to, .. }) if *to && !*from => {
                Err(format!("raw pointer cast cannot add write permission: function={}", self.view.symbol))
            }
            (RawPointer { .. }, RawPointer { .. } | Integer64 { signed: false }) => Ok(()),
            (RawPointer { .. }, _) => Err(format!("raw pointer observation requires an unsigned address-width integer: function={}", self.view.symbol)),
            (other, RawPointer { .. }) => {
                if x64_int_shape(other).is_some() && self.slots.literal_zeroes.contains(&value) {
                    Ok(())
                } else {
                    Err(format!("raw pointer creation requires a literal zero or a typed pointer: function={}", self.view.symbol))
                }
            }
            _ => Ok(()),
        }
    }

    /// 语言层 `as` 的表示转换（整数走 `rax`，浮点走 `xmm0`，结果回写 64 位帧槽）。
    ///
    /// 帧槽不保证处于规范形态：常量以完整 `i64` 落入，32 位运算零扩展结果。
    /// 因此这里**不假设**高位正确，而是显式「按源位宽/符号性规范化 → 按目标位宽/符号性收窄」。
    /// 浮点参与走 [`Self::emit_float_cast_conversion`] 的 SSE2 单指令转换。
    fn emit_cast_conversion(&mut self, source: &SemanticType, target: &SemanticType) -> Result<(), String> {
        if source == target {
            return Ok(());
        }
        // 原始指针与地址宽度整数的 `as`：指针就是 64 位物理地址，按位宽规范化搬运，
        // 不把语言符号带入公共指令层。
        if matches!(source, SemanticType::RawPointer { .. } | SemanticType::Any)
            || matches!(target, SemanticType::RawPointer { .. } | SemanticType::Any)
        {
            let address_shape = |ty: &SemanticType| match ty {
                SemanticType::RawPointer { .. } | SemanticType::Any => Some(X64IntShape { bits: 64, signed: false }),
                other => x64_int_shape(other),
            };
            let (Some(source_shape), Some(target_shape)) = (address_shape(source), address_shape(target))
            else {
                return Err(format!(
                    "x86_64 后端没有 `{source}` → `{target}` 的原始指针转换语义：只允许指针与整数地址宽度互转，function={}",
                    self.view.symbol
                ));
            };
            if source_shape.bits < 64 {
                let step = narrow_normalize(source_shape.bits, source_shape.signed).ok_or_else(|| {
                    format!("x86_64 后端没有位宽 {} 的整数载体：function={}", source_shape.bits, self.view.symbol)
                })?;
                self.push(step);
            }
            if target_shape.bits < 64 {
                let step = narrow_normalize(target_shape.bits, target_shape.signed).ok_or_else(|| {
                    format!("x86_64 后端没有位宽 {} 的整数载体：function={}", target_shape.bits, self.view.symbol)
                })?;
                self.push(step);
            }
            return Ok(());
        }
        if source.is_float() || target.is_float() {
            return self.emit_float_cast_conversion(source, target);
        }
        if matches!(target, SemanticType::Boolean) {
            self.push(X64TextInstruction::ToBool);
            return Ok(());
        }
        let (Some(source_shape), Some(target_shape)) = (x64_int_shape(source), x64_int_shape(target))
        else {
            return Err(format!(
                "x86_64 后端没有 `{source}` → `{target}` 的确定转换语义：布尔/文本与数值之间的 `as` 缺少目标合同，function={}",
                self.view.symbol
            ));
        };
        if source_shape == target_shape {
            return Ok(());
        }
        // 源规范化：窄整数按源符号性符号/零扩展到 64 位；64 位源已是完整值。
        if source_shape.bits < 64 {
            let step = narrow_normalize(source_shape.bits, source_shape.signed).ok_or_else(|| {
                format!("x86_64 后端没有位宽 {} 的整数载体：function={}", source_shape.bits, self.view.symbol)
            })?;
            self.push(step);
        }
        // 目标表示：窄目标按目标符号性截断并规范化；64 位目标保留当前 64 位值。
        if target_shape.bits < 64 {
            let step = narrow_normalize(target_shape.bits, target_shape.signed).ok_or_else(|| {
                format!("x86_64 后端没有位宽 {} 的整数载体：function={}", target_shape.bits, self.view.symbol)
            })?;
            self.push(step);
        }
        Ok(())
    }

    /// 浮点参与的 `as`：f32/f64 互转、整数 ↔ 浮点与显式截断语义。
    ///
    /// 整数侧先按自身符号性规范化到 64 位再转换；`u64` 与浮点互转缺少单指令合同
    /// （`cvtsi2sd` 只按有符号解释），结构化失败，不用错误符号性冒充。
    fn emit_float_cast_conversion(&mut self, source: &SemanticType, target: &SemanticType) -> Result<(), String> {
        let source_float = matches!(source, SemanticType::Float32 | SemanticType::Float64);
        let target_float = matches!(target, SemanticType::Float32 | SemanticType::Float64);
        let target_single = matches!(target, SemanticType::Float32);
        if source_float {
            // 源位模式已由 `emit_operand_to_rax` 搬进 `rax`；SSE 转换统一从 `xmm0` 取源。
            self.push(X64TextInstruction::LoadRaxToXmm0 { single: matches!(source, SemanticType::Float32) });
        }
        if source_float && target_float {
            return match (source, target) {
                (SemanticType::Float32, SemanticType::Float64) => {
                    self.push(X64TextInstruction::CastFloat(X64FloatCast::F32ToF64));
                    Ok(())
                }
                (SemanticType::Float64, SemanticType::Float32) => {
                    self.push(X64TextInstruction::CastFloat(X64FloatCast::F64ToF32));
                    Ok(())
                }
                _ => Ok(()),
            };
        }
        if source_float {
            let target_shape = x64_int_shape(target).ok_or_else(|| {
                format!(
                    "x86_64 后端没有 `{source}` → `{target}` 的确定转换语义：浮点只转换为整数族，function={}",
                    self.view.symbol
                )
            })?;
            if target_shape.bits == 64 && !target_shape.signed {
                return Err(format!(
                    "x86_64 后端不支持 `{source}` → `{target}`：`cvttsd2si` 只产生有符号 64 位值，`u64` 目标缺少饱和/检查合同，function={}",
                    self.view.symbol
                ));
            }
            // 越界与 NaN 走定义好的失败出口：`cvttsi2sd` 族的非值（INT64_MIN）不得
            // 冒充合法转换结果。边界都是 2 的幂，在 `f32`/`f64` 下精确可表示。
            let single = matches!(source, SemanticType::Float32);
            let base = self.reserve_temps(2);
            let src_slot = self.temp_slot(base, 0)?;
            let bound_slot = self.temp_slot(base, 1)?;
            // `rax` 仍持有源位模式（`LoadRaxToXmm0` 不破坏它），先落槽供逐次比较。
            self.push(X64TextInstruction::StoreSlot(src_slot));
            let failure = self.failure_label;
            self.uses_failure_exit = true;
            let (lower, upper) = float_int_target_bounds(&target_shape);
            let encode_bound = |value: f64| -> i64 {
                if single { u64::from((value as f32).to_bits()) as i64 } else { value.to_bits() as i64 }
            };
            let (ne_code, lt_code, ge_code) = if single {
                (X86_64OperatorCode::F32CompareNotEqual, X86_64OperatorCode::F32CompareLessThan, X86_64OperatorCode::F32CompareGreaterOrEqual)
            } else {
                (X86_64OperatorCode::F64CompareNotEqual, X86_64OperatorCode::F64CompareLessThan, X86_64OperatorCode::F64CompareGreaterOrEqual)
            };
            // NaN：`x != x` 为真。
            let not_nan_label = self.fresh_label();
            self.push(X64TextInstruction::LoadSlotToXmm0 { slot: src_slot, single });
            self.push(X64TextInstruction::LoadSlotToXmm1 { slot: src_slot, single });
            self.push(X64TextInstruction::Operator(ne_code));
            self.push(X64TextInstruction::JumpIfZero(not_nan_label));
            self.push(X64TextInstruction::Jump(failure));
            self.push(X64TextInstruction::Label(not_nan_label));
            // 下界：`x < lower` 越界。
            let above_lower_label = self.fresh_label();
            self.push(X64TextInstruction::LoadI64(encode_bound(lower)));
            self.push(X64TextInstruction::StoreSlot(bound_slot));
            self.push(X64TextInstruction::LoadSlotToXmm0 { slot: src_slot, single });
            self.push(X64TextInstruction::LoadSlotToXmm1 { slot: bound_slot, single });
            self.push(X64TextInstruction::Operator(lt_code));
            self.push(X64TextInstruction::JumpIfZero(above_lower_label));
            self.push(X64TextInstruction::Jump(failure));
            self.push(X64TextInstruction::Label(above_lower_label));
            // 上界：`x >= upper` 越界（上界为排他边界）。
            let below_upper_label = self.fresh_label();
            self.push(X64TextInstruction::LoadI64(encode_bound(upper)));
            self.push(X64TextInstruction::StoreSlot(bound_slot));
            self.push(X64TextInstruction::LoadSlotToXmm0 { slot: src_slot, single });
            self.push(X64TextInstruction::LoadSlotToXmm1 { slot: bound_slot, single });
            self.push(X64TextInstruction::Operator(ge_code));
            self.push(X64TextInstruction::JumpIfZero(below_upper_label));
            self.push(X64TextInstruction::Jump(failure));
            self.push(X64TextInstruction::Label(below_upper_label));
            // 源重新装入 `xmm0` 后按截断转换。
            self.push(X64TextInstruction::LoadSlotToXmm0 { slot: src_slot, single });
            self.push(X64TextInstruction::CastFloat(if single { X64FloatCast::F32ToI64 } else { X64FloatCast::F64ToI64 }));
            if target_shape.bits < 64 {
                let step = narrow_normalize(target_shape.bits, target_shape.signed).ok_or_else(|| {
                    format!("x86_64 后端没有位宽 {} 的整数载体：function={}", target_shape.bits, self.view.symbol)
                })?;
                self.push(step);
            }
            return Ok(());
        }
        let source_shape = x64_int_shape(source).ok_or_else(|| {
            format!(
                "x86_64 后端没有 `{source}` → `{target}` 的确定转换语义：浮点目标只接受整数族源，function={}",
                self.view.symbol
            )
        })?;
        if source_shape.bits == 64 && !source_shape.signed {
            return Err(format!(
                "x86_64 后端不支持 `{source}` → `{target}`：`cvtsi2sd` 只按有符号解释 `rax`，`u64` 源缺少无符号转换合同，function={}",
                self.view.symbol
            ));
        }
        if source_shape.bits < 64 {
            let step = narrow_normalize(source_shape.bits, source_shape.signed).ok_or_else(|| {
                format!("x86_64 后端没有位宽 {} 的整数载体：function={}", source_shape.bits, self.view.symbol)
            })?;
            self.push(step);
        }
        self.push(X64TextInstruction::CastFloat(if target_single { X64FloatCast::I64ToF32 } else { X64FloatCast::I64ToF64 }));
        Ok(())
    }

    fn output_local(&self, instruction: &ValkyrieMirInstruction) -> Result<Option<u16>, String> {
        match self.slots.instruction_output(instruction) {
            None => Ok(None),
            Some(value) => self.value_local(value).map(Some),
        }
    }

    fn require_output_local(&self, instruction: &ValkyrieMirInstruction) -> Result<u16, String> {
        self.output_local(instruction)?
            .ok_or_else(|| format!("x86_64 lowering：指令缺少 SSA 结果槽: function={}", self.view.symbol))
    }

    fn value_local(&self, value: MirValueId) -> Result<u16, String> {
        let local = *self
            .slots
            .value_locals
            .get(&value)
            .ok_or_else(|| format!("x86_64 lowering：SSA 值 {value:?} 缺少规划的局部槽: function={}", self.view.symbol))?;
        if let Some(ty) = self.slots.local_types.get(local as usize)
            && !self.is_local_carrier(ty)
        {
            return Err(format!(
                "x86_64 lowering：SSA 值 {value:?} 的类型 `{ty}` 没有 x86_64 槽载体: function={}",
                self.view.symbol
            ));
        }
        Ok(local)
    }

    /// 帧槽可承载的类型。
    ///
    /// 在标量/数组/文本之外，x86-64 引用对象、unite（sum）与引用可空都是 8 字节
    /// 指针载体；值存储聚合没有内联槽合同，仍在这里结构化失败。
    fn is_local_carrier(&self, ty: &SemanticType) -> bool {
        is_local_carrier_type(ty) || is_reference_carrier(ty, &self.ctx.linked().aggregate_layouts, self.ctx.sum_layout_by_semantic_type())
    }
}

/// 目标适配器私有的类型化桥 operator 助记符集合。
fn is_typed_bridge_operator(mnemonic: &str) -> bool {
    matches!(
        mnemonic,
        "pointer.null" | "pointer.byte_offset" | "slot.address" | "memory.alloc" | "memory.release" | "utf8.pack" | "bytes.pack" | "bytes.pack_range" | "bytes.unpack" | "u16.pack" | "u16.unpack"
    )
}

/// 一个已解析的 Windows 静态交付体会员。
#[derive(Debug, Clone)]
struct StaticDefinition {
    library: String,
    symbol: String,
    prototype: Vec<String>,
    relocation: Option<(String, usize)>,
    lines: Vec<String>,
}

impl StaticDefinition {
    fn is_layout_relocation(&self, params: &[SemanticType], result: &SemanticType) -> bool {
        self.relocation.as_ref().is_some_and(|(property, _)| matches!(property.as_str(), "layout_size" | "layout_alignment"))
            && params.is_empty()
            && *result == (SemanticType::Integer64 { signed: false })
            && self.prototype == ["uint64_t"]
            && self.lines == ["mov rax, 0", "ret"]
    }

    // Recognize the body, not the library or the export name. The leaf
    // computes an address from an existing raw address without dereferencing
    // it, publishing it to another owner, or invoking any foreign code.
    // It establishes neither a live backing allocation nor an access range.
    fn is_raw_address_offset_leaf(&self, params: &[SemanticType], result: &SemanticType) -> bool {
        let [base @ SemanticType::RawPointer { .. }, SemanticType::Integer64 { signed: false }] = params else {
            return false;
        };
        base == result
            && self.relocation.is_none()
            && self.prototype == ["ptr", "ptr", "uint64_t"]
            && self.lines == ["mov rax, rcx", "add rax, rdx", "ret"]
    }

    // Static member bodies are translated to virtual registers and local
    // scalar instructions. The instruction decoder below rejects calls and
    // memory operands. Check the interface before entering that path, rather
    // than assuming that a library suffix proves anything about heap access.
    fn is_managed_scalar_leaf(&self, params: &[SemanticType], result: &SemanticType) -> bool {
        fn prototype(ty: &SemanticType) -> Option<&'static str> {
            use SemanticType::*;
            Some(match ty {
                Boolean => "_Bool",
                Integer8 { signed: true } => "int8_t",
                Integer8 { signed: false } => "uint8_t",
                Integer16 { signed: true } => "int16_t",
                Integer16 { signed: false } => "uint16_t",
                Integer32 { signed: true } => "int32_t",
                Integer32 { signed: false } => "uint32_t",
                Integer64 { signed: true } => "int64_t",
                Integer64 { signed: false } => "uint64_t",
                _ => return None,
            })
        }
        let Some((result_decl, param_decls)) = self.prototype.split_first() else { return false };
        if params.len() > 2 || params.len() != param_decls.len() || prototype(result) != Some(result_decl.as_str())
            || !params.iter().zip(param_decls).all(|(ty, declared)| prototype(ty) == Some(declared.as_str()))
        {
            return false;
        }
        // The compiler evaluates this relocation without emitting foreign code or memory access.
        if self.relocation.is_some() {
            return self.is_layout_relocation(params, result);
        }
        let Some((last, body)) = self.lines.split_last() else { return false };
        last == "ret" && body.iter().all(|line| line != "ret")
    }
}

/// 解析源码组携带的静态交付体文本；仅接受目标平台为 x86_64 Windows 的 `.lib` 会员。
fn parse_static_link_sources(
    sources: &[crate::compiler::valkyrie_mir::linked::LinkedLinkSource],
) -> Result<Vec<StaticDefinition>, String> {
    let mut definitions = Vec::new();
    for source in sources {
        let mut library: Option<String> = None;
        let mut target_windows = false;
        let mut prototype: Option<Vec<String>> = None;
        let mut relocation: Option<(String, usize)> = None;
        let mut current: Option<StaticDefinition> = None;
        for raw in source.source.lines() {
            let line = raw.trim();
            if line.is_empty() {
                if let Some(definition) = current.take() {
                    definitions.push(definition);
                }
                continue;
            }
            if let Some(value) = line.strip_prefix("# target ") {
                target_windows = value.trim() == "x86_64-pc-windows-msvc";
                continue;
            }
            if let Some(value) = line.strip_prefix("# library ") {
                library = Some(value.trim().to_string());
                continue;
            }
            if let Some(value) = line.strip_prefix("# prototype ") {
                if let Some(definition) = current.take() {
                    definitions.push(definition);
                }
                prototype = Some(value.split_whitespace().map(str::to_string).collect());
                continue;
            }
            if let Some(value) = line.strip_prefix("# relocate ") {
                let mut parts = value.split_whitespace();
                let property = parts.next().ok_or_else(|| format!("静态交付源 `{}` 的 relocate 缺少属性", source.path))?;
                let position = parts
                    .next()
                    .ok_or_else(|| format!("静态交付源 `{}` 的 relocate 缺少位置", source.path))?
                    .parse::<usize>()
                    .map_err(|_| format!("静态交付源 `{}` 的 relocate 位置不是整数", source.path))?;
                relocation = Some((property.to_string(), position));
                continue;
            }
            if line.starts_with('#') || line.starts_with('.') {
                continue;
            }
            if let Some(definition) = current.as_mut() {
                definition.lines.push(line.to_string());
                continue;
            }
            if let Some(symbol) = line.strip_suffix(':') {
                if target_windows {
                    let prototype = prototype
                        .take()
                        .ok_or_else(|| format!("静态交付源 `{}` 的 `{symbol}` 缺少 prototype", source.path))?;
                    let library = library
                        .clone()
                        .ok_or_else(|| format!("静态交付源 `{}` 的 `{symbol}` 缺少 library", source.path))?;
                    current = Some(StaticDefinition {
                        library,
                        symbol: symbol.to_string(),
                        prototype,
                        relocation: relocation.take(),
                        lines: Vec::new(),
                    });
                }
                continue;
            }
            return Err(format!("静态交付源 `{}` 无法解析行 `{line}`", source.path));
        }
        if let Some(definition) = current.take() {
            definitions.push(definition);
        }
    }
    Ok(definitions)
}

fn split_assembly_line(line: &str) -> (&str, Vec<&str>) {
    let mut parts = line.split_whitespace();
    let mnemonic = parts.next().unwrap_or("");
    let rest = line[mnemonic.len()..].trim();
    let operands = rest.split(',').map(str::trim).filter(|operand| !operand.is_empty()).collect();
    (mnemonic, operands)
}

fn virtual_register_slot(name: &str, rax: u16, rcx: u16, rdx: u16) -> Option<u16> {
    match name {
        "rax" | "eax" => Some(rax),
        "rcx" | "ecx" => Some(rcx),
        "rdx" | "edx" => Some(rdx),
        _ => None,
    }
}

/// 原始指针访存形状：返回 (字节宽度, 是否符号扩展)。
///
/// A traced object carrier requires a verified storage operation. Copying
/// an address-sized carrier via an ordinary pointer would bypass ownership,
/// reference validation and the collector's edge accounting.
fn pointer_memory_shape(
    ty: &SemanticType,
    aggregate_layouts: &crate::compiler::valkyrie_mir::layout::AggregateLayoutPlan,
    sum_layouts: &BTreeMap<SemanticType, crate::compiler::valkyrie_mir::layout::SumTypeLayout>,
    tracing: bool,
) -> Result<(u8, bool), String> {
    if is_reference_carrier(ty, aggregate_layouts, sum_layouts)
        || matches!(ty, SemanticType::Utf8 | SemanticType::Utf16 | SemanticType::Array(_) | SemanticType::Function(_))
    {
        if tracing {
            return Err(format!("raw pointer cannot access traced object carrier '{ty}'; use authorized typed storage"));
        }
        return Ok((8, false));
    }
    if matches!(ty, SemanticType::RawPointer { .. }) {
        return Ok((8, false));
    }
    super::operator::scalar_memory_shape(ty).ok_or_else(|| {
        format!("被指类型 `{ty}` 没有标量原生槽访存宽度；聚合/文本/可空载荷需要显式布局合同")
    })
}

/// 把一个可达函数实例降低为文本 LIR 程序函数。
pub(crate) fn lower_function(
    ctx: &LaneContext,
    instance: &ItemInstanceId,
    reachable: &[ItemInstanceId],
    names: &BTreeMap<ItemInstanceId, String>,
    platform: X64Platform,
    layouts: &ResolvedLayoutPlan,
) -> Result<X64ProgramFunction, String> {
    lower_function_with_runtime(ctx, instance, reachable, names, platform, layouts, None)
}

// A resolved product must opt in as a whole. A native or host wrapper calling
// these functions passes its domain and failure context before visible arguments.
pub(super) fn lower_function_with_runtime(
    ctx: &LaneContext, instance: &ItemInstanceId, reachable: &[ItemInstanceId], names: &BTreeMap<ItemInstanceId, String>,
    platform: X64Platform, layouts: &ResolvedLayoutPlan, runtime: Option<NativeRuntimeLink<'_>>,
) -> Result<X64ProgramFunction, String> {
    lower_function_for_extension(ctx, instance, reachable, names, platform, layouts, runtime, &Default::default(), &Default::default(), &Default::default(), None)
}

pub(super) fn lower_function_for_extension(
    ctx: &LaneContext, instance: &ItemInstanceId, reachable: &[ItemInstanceId], names: &BTreeMap<ItemInstanceId, String>,
    platform: X64Platform, layouts: &ResolvedLayoutPlan, runtime: Option<NativeRuntimeLink<'_>>, window_operations: &super::byte_window::VerifiedWindowOperations,
    plain_operations: &super::plain_storage::VerifiedOperations, typed_operations: &super::typed_storage::VerifiedOperations,
    text_constructor: Option<(ItemInstanceId, LayoutId)>,
) -> Result<X64ProgramFunction, String> {
    lower_function_with_collection_plan(ctx, instance, reachable, names, platform, layouts, runtime,
        window_operations, plain_operations, typed_operations, text_constructor, &NonCollectingBodies::default())
}

pub(super) fn lower_function_with_collection_plan(
    ctx: &LaneContext, instance: &ItemInstanceId, reachable: &[ItemInstanceId], names: &BTreeMap<ItemInstanceId, String>,
    platform: X64Platform, layouts: &ResolvedLayoutPlan, runtime: Option<NativeRuntimeLink<'_>>, window_operations: &super::byte_window::VerifiedWindowOperations,
    plain_operations: &super::plain_storage::VerifiedOperations, typed_operations: &super::typed_storage::VerifiedOperations,
    text_constructor: Option<(ItemInstanceId, LayoutId)>, non_collecting: &NonCollectingBodies,
) -> Result<X64ProgramFunction, String> {
    if runtime.is_some() && !platform.is_windows() {
        return Err("managed program calling convention currently requires Win64".into());
    }
    let function = ctx
        .function(instance)
        .ok_or_else(|| format!("x86_64 lowering：可达操作 `{instance:?}` 缺少函数体: function={instance:?}"))?;
    let view = ctx.view(instance).ok_or_else(|| "x86_64 lowering：可达操作缺少预解析视图".to_string())?;
    let slots = SlotPlan::plan(function, view)?;
    let local_count = u16::try_from(slots.local_types.len()).map_err(|_| "x86_64 lowering：局部槽数量超出 `u16`".to_string())?;
    // 数组失败出口使用块标签之后的保留标签，避免与 MIR 块编号冲突。
    let failure_label = function
        .blocks
        .values()
        .map(|block| block.id.0)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| "x86_64 lowering：块标签编号已耗尽，无法分配数组失败出口".to_string())?;
    let entry_failure = failure_label.checked_add(1).ok_or("native failure label capacity exhausted")?;
    let corrupt_frame = if runtime.is_some() {
        entry_failure.checked_add(1).ok_or("managed frame label capacity exhausted")?
    } else {
        entry_failure
    };
    let next_label = if runtime.is_some() { corrupt_frame.checked_add(1).ok_or("managed frame label capacity exhausted")? } else { entry_failure };
    let managed = runtime.map(|runtime| ManagedFrame::plan(ctx, function, view, &slots, runtime, entry_failure, corrupt_frame, window_operations, plain_operations, typed_operations,
        text_constructor.map(|(_, layout)| layout), non_collecting, instance)).transpose()?;
    let mut lowerer = FunctionLowerer {
        ctx,
        function,
        view,
        slots,
        reachable,
        names,
        abi: platform.abi(),
        allocator: ArrayAllocator::for_platform(platform),
        layouts,
        local_count,
        temps_used: 0,
        instructions: Vec::new(),
        failure_label,
        next_label,
        uses_failure_exit: false,
        persistent_used: 0,
        managed,
        window_operations,
        plain_operations,
        typed_operations,
        plain_borrows: BTreeMap::new(),
        input_window: None,
        text_constructor,
    };
    lowerer.store_entry_parameters()?;
    lowerer.enter_managed_frame()?;
    lowerer.plan_plain_storage_borrows()?;
    if let Some(grant) = window_operations.direct_borrow(instance) {
        lowerer.borrow_input_window(grant)?;
    }

    let mut order = vec![function.entry];
    for block in collect_reachable_blocks(function) {
        if block != function.entry {
            order.push(block);
        }
    }
    for block_id in order {
        let Some(block) = function.blocks.get(&block_id) else {
            return Err(format!("x86_64 lowering：函数 `{}` 引用了不存在的块 {block_id:?}", view.symbol));
        };
        lowerer.lower_block(block)?;
    }

    if lowerer.managed.is_some() {
        if lowerer.uses_failure_exit {
            lowerer.push(X64TextInstruction::Label(failure_label));
            lowerer.leave_managed_frame();
        }
        lowerer.push(X64TextInstruction::Label(entry_failure));
        lowerer.return_managed_failure();
        lowerer.push(X64TextInstruction::Label(corrupt_frame));
        lowerer.push(X64TextInstruction::Trap);
    } else if lowerer.uses_failure_exit {
        // 定义好的数组失败出口：显式陷入，不伪造返回、不把空指针留到后续故障。
        for instruction in array_failure_exit(lowerer.failure_label) {
            lowerer.push(instruction);
        }
    }

    let temps = u16::try_from(lowerer.temps_used).map_err(|_| "x86_64 lowering：临时槽数量超出 `u16`".to_string())?;
    let slot_count = local_count
        .checked_add(BRIDGE_PERSISTENT_SLOTS)
        .and_then(|value| value.checked_add(temps))
        .ok_or_else(|| "x86_64 lowering：帧槽数量溢出".to_string())?;
    Ok(X64ProgramFunction {
        name: names.get(instance).expect("可达操作有符号名").clone(),
        slot_count,
        instructions: lowerer.instructions,
    })
}

/// 入口块先访问，其余块按 RPO 遍历；与旧公共 IR 路径相同的图构造与遍历顺序。
fn collect_reachable_blocks(function: &ValkyrieMirFunction) -> Vec<ValkyrieMirBlockId> {
    let mut adjacency = Vec::new();
    for block in function.blocks.values() {
        let from = block.id;
        let targets: Vec<ValkyrieMirBlockId> = match &block.terminator {
            ValkyrieMirTerminator::Return { .. } | ValkyrieMirTerminator::RaiseUncaught { .. } | ValkyrieMirTerminator::Unreachable => Vec::new(),
            ValkyrieMirTerminator::Jump { target, .. } => vec![*target],
            ValkyrieMirTerminator::Branch { then_target, else_target, .. } => vec![*then_target, *else_target],
            _ => Vec::new(),
        };
        adjacency.extend(targets.into_iter().map(|target| (from, target)));
    }
    let mut graph = boost_collection::MemoryGraph::new(true);
    graph.add_vertex(function.entry).expect("fresh graph");
    for id in function.blocks.keys() {
        graph.add_vertex(*id).ok();
    }
    for (_, target) in &adjacency {
        graph.add_vertex(*target).ok();
    }
    for (from, target) in adjacency {
        graph.add_edge(from, target, ()).expect("both endpoints were added as vertices");
    }
    boost_math::graph_theory::reverse_postorder(&graph, &function.entry)
        .expect("the entry is a vertex of the graph")
        .into_iter()
        .collect()
}

#[cfg(test)]
mod closure_tests {
    use super::*;
    use crate::compiler::emitter::pipeline::lane::build_lane_context;
    use crate::compiler::hir::ValkyrieCompiler;
    use crate::compiler::hir::lowering::{CompilerSourceFile, CompilerSourceGroup};
    use compiler_emitter::emitter_backend_machine::{LayoutPolicy, resolve_physical_layouts};

    const PRIMITIVES: &str = "namespace std.primitive;\n[primitive(std::primitive::i64)] structure i64 { }\n[primitive(std::primitive::u32)] structure u32 { }\n";

    fn lower_source(source: &str) -> Result<Vec<X64ProgramFunction>, String> {
        lower_source_with_entry(source).map(|(functions, _)| functions)
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn direct_tuple_elides_box_but_returned_tuple_retains_carrier() {
        use compiler_emitter::emitter_backend_machine::{X64ProgramInput, assemble_x64_program_image};

        let local = r#"namespace app;
[export(name: "run")]
micro run() -> i64 { return (19_i64, 23_i64).1 }
"#;
        let escaping = r#"namespace app;
micro pair() -> (i64, i64) { return (19_i64, 23_i64) }
[export(name: "run")]
micro run() -> i64 { return pair().1 }
"#;
        for (label, source, should_allocate) in [("local", local, false), ("escaping", escaping, true)] {
            let (functions, entry) = lower_source_with_entry(source).unwrap_or_else(|error| panic!("{label}: {error}"));
            let lowered = assemble_x64_program_image(&X64ProgramInput::new(X64Platform::windows_x64(), functions, entry))
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(lowered.executable.windows(10).any(|bytes| bytes == b"HeapAlloc\0"), should_allocate, "{label}");
            let path = std::env::temp_dir().join(format!("valkyrie-tuple-{label}-{}.exe", std::process::id()));
            std::fs::write(&path, &lowered.executable).expect("write tuple probe");
            let status = std::process::Command::new(&path).status().expect("execute tuple probe");
            let _ = std::fs::remove_file(&path);
            assert_eq!(status.code(), Some(23), "{label}");
        }
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn projected_sum_elides_box_but_returned_sum_retains_carrier() {
        use compiler_emitter::emitter_backend_machine::{X64ProgramInput, assemble_x64_program_image};

        let declaration = r#"namespace app;
unite Reading {
    [constructor]
    Found { value: i64 }
    Missing
}
"#;
        for (label, maker, expression, should_allocate) in [
            ("local", "", "Reading::Found { value: 23_i64 }", false),
            ("returned", "micro read() -> Reading { return Reading::Found { value: 23_i64 } }", "read()", true),
        ] {
            let source = format!("{declaration}\n{maker}\n[export(name: \"run\")]\nmicro run() -> i64 {{
                let reading: Reading = {expression}
                return match reading {{
                    case Found(value): value
                    case Missing: 1_i64
                }}
            }}");
            let (functions, entry) = lower_source_with_entry(&source).unwrap_or_else(|error| panic!("{label}: {error}"));
            let lowered = assemble_x64_program_image(&X64ProgramInput::new(X64Platform::windows_x64(), functions, entry))
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(lowered.executable.windows(10).any(|bytes| bytes == b"HeapAlloc\0"), should_allocate, "{label}");
            let path = std::env::temp_dir().join(format!("valkyrie-sum-{label}-{}.exe", std::process::id()));
            std::fs::write(&path, &lowered.executable).expect("write sum probe");
            let status = std::process::Command::new(&path).status().expect("execute sum probe");
            let _ = std::fs::remove_file(&path);
            assert_eq!(status.code(), Some(23), "{label}");
        }
    }

    fn lower_source_with_entry(source: &str) -> Result<(Vec<X64ProgramFunction>, String), String> {
        lower_source_for_platform(source, X64Platform::windows_x64())
    }

    fn lower_source_for_platform(source: &str, platform: X64Platform) -> Result<(Vec<X64ProgramFunction>, String), String> {
        lower_source_with_runtime(source, platform, None)
    }

    fn lower_source_with_runtime(source: &str, platform: X64Platform, runtime: Option<NativeRuntimeLink<'_>>) -> Result<(Vec<X64ProgramFunction>, String), String> {
        lower_source_with_runtime_names(source, platform, runtime, false)
    }

    fn lower_source_with_runtime_names(source: &str, platform: X64Platform, runtime: Option<NativeRuntimeLink<'_>>, name_bodies: bool) -> Result<(Vec<X64ProgramFunction>, String), String> {
        let group = CompilerSourceGroup::from_source_files(
            "app",
            "app",
            vec![
                CompilerSourceFile { path: "core_primitive.v".into(), source: PRIMITIVES.into() },
                CompilerSourceFile { path: "main.v".into(), source: source.into() },
            ],
            Vec::new(),
        )
        .as_entry();
        let program = ValkyrieCompiler::default()
            .compile_source_groups_to_program(&[group])
            .map_err(|error| format!("源码编译失败: {error}"))?;
        let canonical = program.mir_program();
        let fragment = canonical.linked.fragments.keys().next().cloned().ok_or_else(|| "程序缺少片段".to_string())?;
        let roots: Vec<_> = canonical.mir.functions.keys().copied().collect();
        let ctx = build_lane_context(&program, &fragment, &roots).map_err(|error| error.to_string())?;
        let reachable = ctx.reachable().to_vec();
        let mut names = reachable
            .iter()
            .enumerate()
            .map(|(index, instance)| {
                let name = if name_bodies { format!("__nyar_fn_{index}_{}", ctx.view(instance).unwrap().symbol) } else { format!("__nyar_fn_{index}") };
                (*instance, name)
            })
            .collect::<BTreeMap<_, _>>();
        let entry = ctx
            .fragment()
            .export_names
            .keys()
            .next()
            .or(ctx.fragment().entry_operation.as_ref())
            .copied()
            .ok_or_else(|| "测试源码缺少导出入口".to_string())?;
        let entry_name = names.get(&entry).cloned().ok_or_else(|| "入口实例不在可达闭包内".to_string())?;
        let physical_plan = crate::compiler::emitter::pipeline::layout_shapes::machine_physical_layout_plan(&ctx.linked().aggregate_layouts);
        let layouts = resolve_physical_layouts(&physical_plan, LayoutPolicy::X64).map_err(|reason| format!("物理布局解析失败: {reason}"))?;
        let plain = if runtime.is_some() { super::super::plain_storage::verify(&ctx, None)? } else { Default::default() };
        let mut functions = super::super::runtime::link_with_guest_operations(&ctx, &mut names, |id| plain.contains_key(&id))?;
        let windows = Default::default();
        let typed = Default::default();
        let non_collecting = NonCollectingBodies::prove(&ctx, &windows, &plain, &typed);
        for instance in &reachable {
            functions.push(lower_function_with_collection_plan(
                &ctx, instance, &reachable, &names, platform, &layouts, runtime,
                &windows, &plain, &typed, None, &non_collecting,
            )?);
        }
        Ok((functions, entry_name))
    }


    #[test]
    fn managed_win64_preserves_collecting_call_edges() {
        let source = r#"namespace app;
private micro scalar(x: i64) -> i64 { return x }
private micro forwarded(x: i64) -> i64 { return scalar(x) }
private micro pair(x: i64) -> (i64, i64) { return (x, 23_i64) }
private micro materialize(x: i64) -> i64 { return pair(x).1 }
private micro invoke(f: micro(i64) -> i64, x: i64) -> i64 { return f(x) }
[export(name: "run")]
micro run(x: i64) -> i64 { return invoke(forwarded, materialize(x)) }
"#;
        let (functions, _) = lower_source_with_runtime_names(source, X64Platform::windows_x64(), Some(NativeRuntimeLink::InImage), true).unwrap();
        for (name, frame, polls) in [("scalar", false, 0), ("forwarded", false, 0), ("pair", true, 1),
            ("materialize", true, 1), ("invoke", true, 1), ("run", true, 3)]
        {
            let body = functions.iter().find(|body| body.name.strip_prefix("__nyar_fn_")
                .and_then(|name| name.split_once('_')).is_some_and(|(_, short)| short.ends_with(name))).expect(name);
            let calls = |symbol| body.instructions.iter().filter(|op| **op == NativeRuntimeLink::InImage.call(symbol)).count();
            assert_eq!(calls("nyar_gc_v0_push_frame"), usize::from(frame), "{name}");
            assert_eq!(calls("nyar_gc_v0_safepoint"), polls, "{name}");
        }
    }

    #[test]
    fn managed_win64_traces_frozen_closed_generic_fields() {
        let source = r#"namespace app;
using std.primitive;

class Cell<T> { value: T }
structure Container { cell: Cell<i64> }

[export(name: "run")]
micro run(value: i64) -> i64 {
    let cell = Cell::<i64> { value: value }
    let record = Container { cell: cell }
    return record.cell.value
}
"#;
        let (functions, _) = lower_source_with_runtime(source, X64Platform::windows_x64(), Some(NativeRuntimeLink::InImage))
            .expect("closed generic field is traced using its frozen layout");
        assert!(functions.iter().flat_map(|function| &function.instructions).any(|instruction| {
            matches!(instruction, X64TextInstruction::Call(target) if target == "nyar_gc_v0_allocate")
        }));
    }

    #[test]
    fn managed_win64_distinguishes_array_root_identity_from_storage_binding() {
        let source = r#"namespace std.collection;
using std.primitive;

class Holder<T> { value: T }
[host_contract] class Array<T> { owner: Holder<T> }
class Snapshot { values: [i64] }

micro make(value: i64) -> [i64] {
    return Array::<i64> { owner: Holder::<i64> { value: value } }
}

[export(name: "run")]
micro run(value: i64) -> i64 {
    let snapshot = Snapshot { values: make(value) }
    let other = make(31_i64)
    return snapshot.values.owner.value
}
"#;
        let platform = X64Platform::windows_x64();
        lower_source_with_runtime(source, platform, Some(NativeRuntimeLink::InImage))
            .expect("closed reference-declared array is rooted and traced without its storage being assumed");

        let unbound = source.replace("return Array::<i64> { owner: Holder::<i64> { value: value } }", "return [value]");
        let error = lower_source_with_runtime(&unbound, platform, Some(NativeRuntimeLink::InImage)).unwrap_err();
        assert!(error.contains("no verified storage binding"), "unexpected refusal: {error}");
    }

    #[test]
    fn managed_win64_keeps_raw_pointers_out_of_the_object_graph() {
        let source = r#"namespace app;
using std.primitive;
structure HostBuffer { address: ◆i64 }
micro new_buffer(address: ◆i64) -> HostBuffer { return HostBuffer { address: address } }
[export(name: "run")]
micro run(address: ◆i64) -> i64 {
    let buffer: HostBuffer = new_buffer(address)
    let read: ◇i64 = buffer.address as ◇i64
    let empty: ◇i64 = 0_i64 as ◇i64
    return read.◇
}
"#;
        let platform = X64Platform::windows_x64();
        let (functions, _) = lower_source_with_runtime(source, platform, Some(NativeRuntimeLink::InImage))
            .expect("raw external address survives a traced aggregate without becoming an object edge");
        assert!(functions.iter().any(|fun| fun.instructions.iter().any(|op| matches!(op,
            X64TextInstruction::LoadMemoryAtRax { width: 8, signed: true }))));

        for (body, expected) in [
            ("let invalid: ◇i64 = 1_i64 as ◇i64; return invalid.◇", "raw pointer creation requires a literal zero"),
            ("let invalid: ◆i64 = read as ◆i64; return invalid.◇", "raw pointer cast cannot add write permission"),
            ("return read as i64", "raw pointer observation requires an unsigned address-width integer"),
        ] {
            let invalid = source.replace("return read.◇", body);
            let error = lower_source_with_runtime(&invalid, platform, Some(NativeRuntimeLink::InImage)).unwrap_err();
            assert!(error.contains(expected), "unexpected refusal: {error}");
        }

        let traced = r#"namespace app;
using std.primitive;
class Cell { value: i64 }
structure Entry { cell: Cell }
[export(name: "run")]
micro run(address: ◆Entry, replacement: Entry) -> Entry {
    return address.◇
}
"#;
        for attempt in [traced.to_owned(), traced.replace("return address.◇", "address.◆ = replacement; return replacement")] {
            let error = lower_source_with_runtime(&attempt, platform, Some(NativeRuntimeLink::InImage)).unwrap_err();
            assert!(error.contains("raw pointer cannot access traced object carrier"), "unexpected refusal: {error}");
        }
    }

    #[test]
    fn raw_address_leaf_rejects_memory_access_and_permission_changes() {
        let pointer = |mutable, pointee| SemanticType::RawPointer { mutable, pointee: Box::new(pointee) };
        let offset = SemanticType::Integer64 { signed: false };
        let byte = SemanticType::Integer8 { signed: false };
        let source = pointer(false, byte.clone());
        let mut leaf = StaticDefinition {
            library: "unrelated.lib".into(),
            symbol: "renamed".into(),
            prototype: ["ptr", "ptr", "uint64_t"].map(str::to_owned).into(),
            relocation: None,
            lines: ["mov rax, rcx", "add rax, rdx", "ret"].map(str::to_owned).into(),
        };
        let args = [source.clone(), offset];
        assert!(leaf.is_raw_address_offset_leaf(&args, &source));
        assert!(!leaf.is_raw_address_offset_leaf(&args, &pointer(true, byte)));
        assert!(!leaf.is_raw_address_offset_leaf(&args, &pointer(false, SemanticType::Integer16 { signed: false })));
        let traced = SemanticType::Utf8;
        assert!(!leaf.is_raw_address_offset_leaf(&[traced.clone(), args[1].clone()], &traced));
        leaf.lines.insert(2, "mov [rcx], rax".into());
        assert!(!leaf.is_raw_address_offset_leaf(&args, &source));
    }

    #[test]
    fn managed_win64_binds_known_scalar_queries_and_rejects_signature_changes() {
        let platform = X64Platform::windows_x64();
        let source = r#"namespace app;
using std.primitive;
[c("kernel32", "GetCurrentProcessId")]
micro external_id() -> u32
[export(name: "run")]
micro run() -> u32 { return external_id() }
"#;
        for field in ["GetCurrentProcessId", "GetCurrentThreadId", "GetLastError"] {
            let source = source.replace("GetCurrentProcessId", field);
            let (functions, _) = lower_source_with_runtime(&source, platform, Some(NativeRuntimeLink::InImage))
                .expect("known Win64 scalar query has no guest heap argument or result");
            assert!(functions.iter().flat_map(|function| &function.instructions).any(|instruction| {
                matches!(instruction, X64TextInstruction::CallImport { module, field: target } if module == "kernel32.dll" && target == field)
            }));
        }
        for rejected in [
            source.replace("GetCurrentProcessId", "GetTickCount"),
            source.replace("kernel32", "other"),
            source.replace(" -> u32", " -> i64"),
        ] {
            lower_source_for_platform(&rejected, platform).expect("ordinary C shapes are valid");
            let error = lower_source_with_runtime(&rejected, platform, Some(NativeRuntimeLink::InImage)).unwrap_err();
            assert!(error.contains("import lacks a heap-domain contract"), "unexpected refusal: {error}");
        }
    }

    #[test]
    fn managed_win64_wide_path_requires_a_readable_window_and_checks_it_before_calling() {
        let source = r#"namespace std.primitive;
[primitive(std::primitive::u16)] structure u16 { }
[primitive(std::primitive::i32)] structure i32 { }
namespace app;
using std.primitive;
class Window<T> {}
[runtime("win64-system-window/v0", "delete_file")]
private micro delete_window(view: Window<u16>) -> i32
[export(name: "run")]
micro run(view: Window<u16>) -> i32 { return delete_window(view) }
"#;
        let target = X64Platform::windows_x64();
        let heap = Some(NativeRuntimeLink::InImage);
        let (functions, _) = lower_source_with_runtime(source, target, heap).expect("bound UTF-16 window");
        let body = functions.iter().find(|body| body.instructions.iter().any(|op| {
            matches!(op, X64TextInstruction::CallImport { module, field } if module == "kernel32.dll" && field == "DeleteFileW")
        })).expect("system call was emitted");
        let borrow = body.instructions.iter().position(|op| {
            matches!(op, X64TextInstruction::Call(symbol) if symbol == "nyar_gc_v0_borrow_plain_storage_view")
        }).expect("runtime resolves the window backing and extent");
        let load = body.instructions.iter().position(|op| {
            matches!(op, X64TextInstruction::LoadMemoryAtRax { width: 2, signed: false })
        }).expect("termination check reads a code unit");
        let call = body.instructions.iter().position(|op| matches!(op, X64TextInstruction::CallImport { .. })).unwrap();
        assert!(borrow < load && load < call);
        for bad in [
            source.replace("Window<u16>", "Window<i64>"),
            source.replace("view: Window<u16>) -> i32", "view: Window<u16>) -> i64"),
            source.replace("delete_window(view) }", "delete_window(Window::<u16> {}) }"),
            source.replace("delete_file", "unrecognized_role"),
        ] {
            let error = lower_source_with_runtime(&bad, target, heap).unwrap_err();
            assert!(error.contains("invalid fixed storage operation signature")
                || error.contains("requires the exact entry view"), "unexpected refusal: {error}");
        }
        assert!(lower_source_for_platform(source, target).unwrap_err().contains("unresolved runtime export"));
    }

    #[test]
    fn managed_win64_replace_checks_both_paths_and_captures_error_at_the_call() {
        let source = r#"namespace std.primitive;
[primitive(std::primitive::u16)] structure u16 { }
namespace app;
using std.primitive;
class Window<T> {}
[runtime("win64-system-window/v0", "replace_file")]
private micro replace_window(from: Window<u16>, to: Window<u16>) -> u32
[export(name: "run")]
micro run(from: Window<u16>, to: Window<u16>) -> u32 { return replace_window(from, to) }
"#;
        let target = X64Platform::windows_x64();
        let heap = Some(NativeRuntimeLink::InImage);
        let (functions, _) = lower_source_with_runtime(source, target, heap).expect("bound pair of UTF-16 windows");
        let body = functions.iter().find(|body| body.instructions.iter().any(|op| {
            matches!(op, X64TextInstruction::CallImport { field, .. } if field == "MoveFileExW")
        })).expect("system call was emitted");
        let imports = body.instructions.iter().filter_map(|op| match op {
            X64TextInstruction::CallImport { field, .. } => Some(field.as_str()),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(imports, ["MoveFileExW", "GetLastError"]);
        let before_call = body.instructions.iter().take_while(|op| !matches!(op, X64TextInstruction::CallImport { .. }));
        assert_eq!(before_call.filter(|op| matches!(op, X64TextInstruction::LoadMemoryAtRax { width: 2, signed: false })).count(), 2);
        let forged = source.replace("replace_window(from, to) }", "replace_window(from, Window::<u16> {}) }");
        assert!(lower_source_with_runtime(&forged, target, heap).unwrap_err().contains("requires the exact entry view"));
    }

    const EXTERNAL_COPY: &str = r#"namespace std.primitive;
[primitive(std::primitive::u64)] structure u64 {}
namespace app;
using std.primitive;
class Slots<T> {}
[runtime("fixed-plain-storage/v0", "allocate_zeroed")]
private micro reserve(count: u64) -> Slots<i64>
[runtime("fixed-plain-storage/v0", "copy_from_raw_disjoint")]
private micro copy_raw(mut destination: Slots<i64>, offset: u64, source: ◇i64, count: u64) -> unit
[runtime("fixed-plain-storage/v0", "load")]
private micro load(owner: Slots<i64>, index: u64) -> i64
private micro append(mut owner: Slots<i64>, offset: u64, source: ◇i64, count: u64) {
    copy_raw(owner, offset, source, count)
}
private micro at(owner: Slots<i64>, index: u64) -> i64 { return load(owner, index) }
[export(name: "run")]
micro run(source: ◇i64, offset: u64, count: u64) -> i64 {
    let mut owner: Slots<i64> = reserve(4_u64)
    append(owner, offset, source, count)
    return at(owner, 2_u64)
}
"#;

    #[test]
    fn managed_win64_bulk_copy_keeps_raw_source_and_storage_grants_separate() {
        let target = X64Platform::windows_x64();
        let heap = Some(NativeRuntimeLink::InImage);
        let (functions, _) = lower_source_with_runtime(EXTERNAL_COPY, target, heap).expect("read-only raw source");
        let copy_body = functions.iter().find(|body| body.instructions.contains(&X64TextInstruction::CopyBytes)).expect("checked bulk copy");
        assert_eq!(copy_body.instructions.iter().filter(|op| **op == X64TextInstruction::CopyBytes).count(), 1);
        assert_eq!(copy_body.instructions.iter().filter(|op| matches!(op, X64TextInstruction::Call(name) if name == "nyar_gc_v0_borrow_plain_storage_view")).count(), 1);
        assert!(copy_body.instructions.iter().all(|op| !matches!(op, X64TextInstruction::Call(name) if name == "nyar_gc_v0_storage_read" || name == "nyar_gc_v0_storage_write")));

        for (invalid, reason) in [
            (EXTERNAL_COPY.replace("source: ◇i64", "source: ◇u64"), "invalid fixed storage operation signature"),
            (EXTERNAL_COPY.replace("source: ◇i64", "source: ◆i64"), "invalid fixed storage operation signature"),
            (EXTERNAL_COPY.replace("append(mut owner:", "append(owner:"), "fixed storage write requires a mutable entry view"),
            (EXTERNAL_COPY.replace("copy_raw(owner,", "copy_raw(Slots::<i64> {},"), "requires the exact entry view"),
        ] {
            let failure = lower_source_with_runtime(&invalid, target, heap).unwrap_err();
            assert!(failure.contains(reason), "{failure}");
        }
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    #[ignore = "requires a separately built native runtime DLL in NYAR_GC_RUNTIME_DLL"]
    fn managed_win64_executes_language_objects_across_collection() {
        use compiler_emitter::emitter_backend_machine::{compile_shared_container, encode_x64_program};
        use std::{ffi::{CStr, c_void}, fs, os::windows::ffi::OsStrExt, path::Path, ptr};

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
            fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
            fn FreeLibrary(module: *mut c_void) -> i32;
        }
        struct Module(*mut c_void);
        impl Module {
            fn open(path: &Path) -> Self {
                assert!(path.is_absolute());
                let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                let handle = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), 0x900) };
                assert!(!handle.is_null(), "load {}: {}", path.display(), std::io::Error::last_os_error());
                Self(handle)
            }
            fn address(&self, name: &CStr) -> *mut c_void {
                let address = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) };
                assert!(!address.is_null(), "missing {name:?}");
                address
            }
        }
        impl Drop for Module {
            fn drop(&mut self) { unsafe { FreeLibrary(self.0); } }
        }
        #[repr(C)]
        #[derive(Default)]
        struct Stats {
            allocations: u64, requested: u64, acquired: u64, swept: u64, released: u64,
            live_requested: usize, live_backing: usize, live_objects: usize,
        }
        #[repr(C)]
        struct Invocation {
            heap: *mut c_void,
            failed: u64,
        }
        let runtime = std::env::var_os("NYAR_GC_RUNTIME_DLL").expect("runtime DLL path");
        let runtime = Path::new(&runtime);
        let runtime_name = runtime.file_name().unwrap().to_str().unwrap();
        let folder = boost_fs::temp::create_folder().expect("probe directory");
        let runtime_copy = folder.path().join(runtime_name);
        fs::copy(runtime, &runtime_copy).expect("stage runtime DLL");
        let mut source = String::from(r#"namespace app;
using std.primitive;

class Cell { value: i64 }
structure Pair { cell: Cell, number: i64 }
[runtime("object/v0", "same_object")]
micro compares_aliases(left: Cell, right: Cell) -> bool
unite Reading {
    [constructor]
    Present { value: Pair }
    [constructor]
    Absent { value: i64 }
}

micro make(seed: i64) -> Reading {
    return Reading::Present { value: Pair { cell: Cell { value: seed }, number: 887_i64 } }
}

micro make_absent(value: i64) -> Reading { return Reading::Absent { value: value } }

micro bundle(value: Reading, number: i64) -> (Reading, i64) { return (value, number) }

micro churn(seed: i64) -> (i64, i64) { return (seed, 73_i64) }

private micro reject(seed: i64) -> i64 { raise make(seed) }

[export(name: "run")]
micro run(seed: i64, use_cell: bool, check_absent: bool, expected: i64, stress: bool) -> i64 {
    if stress {
        if use_cell {
            if check_absent { return expected }
        }
    }
    let pair: (Reading, i64) = bundle(make(seed), expected)
    let assertion: Reading = make_absent(340_i64)
    let temporary: (i64, i64) = churn(pair.1)
    if stress {
        if use_cell {} else {
            if check_absent {} else { return reject(seed) }
        }
        churn_batch_14(seed)
    }
    if check_absent {
        return match assertion {
            case Present(_): 333_i64
            case Absent(code): code
        }
    }
    match pair.0 {
        case Present(record):
            let mut copy: Pair = record
            copy.number = expected
            let mut alias: Cell = copy.cell
            alias.value = temporary.0
            let cell: Cell = record.cell
            let distinct: Cell = Cell { value: temporary.0 }
            if compares_aliases(distinct, cell) { return 999923_i64 }
            if compares_aliases(alias, cell) {} else { return 999924_i64 }
            let callback: micro(i64) -> i64 = micro(x: i64) -> i64 {
                if use_cell {
                    let returned: (i64, i64) = churn(cell.value)
                    return returned.0
                }
                return x
            }
            let transient: (i64, i64) = churn(record.number)
            if stress { churn_batch_14(seed) }
            let result: i64 = callback(transient.0)
            return result
        case Absent(_): return 111_i64
    }
}
"#);
        // 16,384 returning tuple allocations in one invocation, after the
        // parent creates both Reading objects and before it observes them.
        source.push_str("micro churn_batch_0(seed: i64) { let unused = churn(seed) }\n");
        for depth in 1..=14 {
            let child = depth - 1;
            source.push_str(&format!("micro churn_batch_{depth}(seed: i64) {{ churn_batch_{child}(seed); churn_batch_{child}(seed) }}\n"));
        }
        let platform = X64Platform::windows_x64();
        let (mut functions, entry) = lower_source_with_runtime(&source, platform, Some(NativeRuntimeLink::InImage)).expect("lower managed source");
        assert!(functions.iter().flat_map(|f| &f.instructions).all(|op| !matches!(op, X64TextInstruction::CallImport { field, .. } if field == "HeapAlloc")));
        let missing = encode_x64_program(&functions, X64CallConv::Win64).unwrap_err();
        assert!(missing.contains("nyar_gc_v0_"), "unexpected link error: {missing}");
        // Local ABI definitions in the probe forward to the separate reference
        // runtime. A product supplies its own definitions instead.
        for (name, arity) in [("nyar_gc_v0_push_frame", 2), ("nyar_gc_v0_pop_frame", 1),
            ("nyar_gc_v0_safepoint", 3), ("nyar_gc_v0_allocate", 6)] {
            let mut instructions = Vec::new();
            for index in 0..arity {
                instructions.push(if index < 4 {
                    X64TextInstruction::LoadParam { index, slot: index.into() }
                } else {
                    X64TextInstruction::LoadStackParam { index: (index - 4).into(), slot: index.into() }
                });
            }
            for index in 0..arity {
                instructions.push(if index < 4 {
                    X64TextInstruction::LoadSlotToArg { index, slot: index.into() }
                } else {
                    X64TextInstruction::StoreSlotToStackArg { index: (index - 4).into(), slot: index.into() }
                });
            }
            instructions.push(NativeRuntimeLink::Import(runtime_name).call(name));
            instructions.push(X64TextInstruction::Return);
            functions.push(X64ProgramFunction { name: name.into(), slot_count: arity.into(), instructions });
        }
        let image = encode_x64_program(&functions, X64CallConv::Win64).expect("encode the lowered functions");
        let path = folder.path().join("managed_guest.dll");
        fs::write(&path, compile_shared_container(platform, &image).expect("assemble PE")).expect("write PE");
        let guest = Module::open(&path);
        let runtime = Module::open(&runtime_copy);
        let entry = std::ffi::CString::new(entry).unwrap();
        let failure_limit = unsafe {
            let run: unsafe extern "system" fn(*mut Invocation, i64, u64, u64, i64, u64) -> i64 = std::mem::transmute(guest.address(&entry));
            let create: unsafe extern "system" fn() -> *mut c_void = std::mem::transmute(runtime.address(c"nyar_gc_v0_create"));
            let create_bounded: unsafe extern "system" fn(usize) -> *mut c_void = std::mem::transmute(runtime.address(c"nyar_gc_v0_create_bounded"));
            let destroy: unsafe extern "system" fn(*mut c_void) = std::mem::transmute(runtime.address(c"nyar_gc_v0_destroy"));
            let collect: unsafe extern "system" fn(*mut c_void, *mut usize) -> u32 = std::mem::transmute(runtime.address(c"nyar_gc_v0_collect"));
            let stats: unsafe extern "system" fn(*mut c_void, *mut Stats) -> u32 = std::mem::transmute(runtime.address(c"nyar_gc_v0_stats"));
            let pop: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(runtime.address(c"nyar_gc_v0_pop_frame"));
            let mut failed_entry = Invocation { heap: ptr::null_mut(), failed: 0 };
            let _ = run(&mut failed_entry, 33, 1, 0, 79, 0);
            assert_eq!(failed_entry.failed, 1, "failed frame entry did not reach the host");
            let heap = create();
            let mut invoke = Invocation { heap, failed: 0 };
            let (external_copy, copy_entry) = lower_source_with_runtime(
                EXTERNAL_COPY, platform, Some(NativeRuntimeLink::Import(runtime_name)),
            ).expect("compile bounded native copy from caller-owned memory");
            let copy_program = encode_x64_program(&external_copy, X64CallConv::Win64).unwrap();
            let copy_dll = folder.path().join("external_copy.dll");
            fs::write(&copy_dll, compile_shared_container(platform, &copy_program).unwrap()).unwrap();
            let copy_module = Module::open(&copy_dll);
            let copy_symbol = std::ffi::CString::new(copy_entry).unwrap();
            let copy: unsafe extern "system" fn(*mut Invocation, *const i64, u64, u64) -> i64 =
                std::mem::transmute(copy_module.address(&copy_symbol));
            let input = [987i64, -333, 5];
            // Run on the same heap after each rejected copy, including address
            // wraparound, which must be rejected before the source is read.
            for (pointer, offset, count) in [
                (input.as_ptr(), 2, 3), (ptr::null(), 0, 1),
                (std::ptr::without_provenance(usize::MAX - 7), 0, 2),
            ] {
                let _ = copy(&mut invoke, pointer, offset, count);
                assert_eq!(invoke.failed, 1);
                assert_eq!(pop(heap), 3, "a rejected foreign copy leaked a frame");
                invoke.failed = 0;
                assert_eq!(copy(&mut invoke, input.as_ptr(), 1, 3), -333);
                assert_eq!(invoke.failed, 0);
            }
            assert_eq!(copy(&mut invoke, ptr::null(), 4, 0), 0);
            assert_eq!(invoke.failed, 0);
            let mut progress = Stats::default();
            let mut swept = 0;
            for _ in 0..256 {
                let _ = run(&mut invoke, 1123, 0, 0, 7291, 1);
                assert_eq!(invoke.failed, 1, "uncaught raise did not reach the host");
                assert_eq!(pop(heap), 3, "a root frame survived the uncaught raise");
                assert_eq!(collect(heap, &mut swept), 0);
                assert_eq!(stats(heap, &mut progress), 0);
                assert_eq!(progress.live_objects, 0);
                assert_eq!(progress.live_backing, 0);
                invoke.failed = 0;
                assert_eq!(run(&mut invoke, 1123, 0, 1, 7291, 0), 340);
                assert_eq!(invoke.failed, 0);
            }
            assert_eq!(run(&mut invoke, 1123, 1, 0, 7291, 1), 7291);
            assert_eq!(invoke.failed, 0);
            assert_eq!(stats(heap, &mut progress), 0);
            assert!(progress.swept > 0, "no allocation debt collected in the nested call");
            let previously_swept = progress.swept;
            assert_eq!(run(&mut invoke, 1123, 0, 1, 7291, 1), 340);
            assert_eq!(invoke.failed, 0);
            assert_eq!(stats(heap, &mut progress), 0);
            assert!(progress.swept > previously_swept, "the scalar sum branch did not cross collection");
            for turn in 1..=16_384 {
                let from_cell = turn % 2 == 0;
                let absent = turn % 7 == 0;
                assert_eq!(run(&mut invoke, turn, from_cell.into(), absent.into(), 2 * turn, 0),
                    if absent { 340 } else if from_cell { 2 * turn } else { 887 });
                assert_eq!(invoke.failed, 0);
                if turn % 512 == 0 {
                    assert_eq!(stats(heap, &mut progress), 0);
                    assert!(progress.live_backing <= 320 * 1024, "unbounded live heap at turn {turn}");
                }
            }
            assert!(progress.swept > 16_384, "long execution never paid allocation debt");
            assert_eq!(collect(heap, &mut swept), 0);
            assert_eq!(stats(heap, &mut progress), 0);
            assert_eq!(progress.live_objects, 0, "generated frames leaked roots");
            assert_eq!(progress.acquired, progress.released);
            eprintln!("managed Win64: {} allocations, {} requested and {} backing bytes; {} swept, {} live objects after final sweep",
                progress.allocations, progress.requested, progress.acquired, progress.swept, progress.live_objects);
            destroy(heap);

            // Measure the deterministic no-stress call to constrain the heap
            // by one byte, so the final allocation inside the captured call
            // is refused. The short variant must still run on the same heap.
            let measuring = create();
            invoke = Invocation { heap: measuring, failed: 0 };
            assert_eq!(run(&mut invoke, 33, 1, 0, 79, 0), 79);
            assert_eq!(invoke.failed, 0);
            assert_eq!(stats(measuring, &mut progress), 0);
            let limit = usize::try_from(progress.acquired).unwrap() - 1;
            assert!(limit < 256 * 1024);
            destroy(measuring);
            let bounded = create_bounded(limit);
            for _ in 0..8 {
                invoke = Invocation { heap: bounded, failed: 0 };
                let _ = run(&mut invoke, 33, 1, 0, 79, 0);
                assert_eq!(invoke.failed, 1);
                assert_eq!(pop(bounded), 3, "a caller root frame survived failure");
                assert_eq!(collect(bounded, &mut swept), 0);
                assert_eq!(stats(bounded, &mut progress), 0);
                assert_eq!(progress.live_objects, 0);
                invoke.failed = 0;
                assert_eq!(run(&mut invoke, 33, 0, 1, 79, 0), 340);
                assert_eq!(invoke.failed, 0);
                assert_eq!(collect(bounded, &mut swept), 0);
            }
            eprintln!("managed Win64: 8 allocation rejections at {limit} backing bytes; each unwound all frames and allowed a second call");
            destroy(bounded);
            limit
        };
        drop(guest);
        drop(runtime);
        managed_node_probe(folder.path(), functions, entry.to_str().unwrap(), runtime_name, failure_limit);
        folder.close().expect("release probe directory");
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    fn managed_node_probe(
        folder: &std::path::Path, mut functions: Vec<X64ProgramFunction>, entry: &str, runtime_name: &str, limit: usize,
    ) {
        use compiler_emitter::emitter_backend_machine::{
            HostMethod, HostModule, HostParameterKind as Param, HostValueKind, X64ExtensionProgramInput, assemble_x64_extension_image,
            Win64ManagedExtensionTools, Win64ManagedRuntimeArchive, assemble_win64_managed_extension_image,
        };
        use X64TextInstruction as Lir;

        // The .node exercises the real Node boundary. Local ABI definitions
        // forward to the same reference runtime as the direct PE probe.
        for (name, arity) in [("nyar_gc_v0_destroy", 1), ("nyar_gc_v0_collect", 2)] {
            let mut instructions = Vec::new();
            for index in 0..arity {
                instructions.push(Lir::LoadParam { index, slot: index.into() });
            }
            for index in 0..arity {
                instructions.push(Lir::LoadSlotToArg { index, slot: index.into() });
            }
            instructions.push(NativeRuntimeLink::Import(runtime_name).call(name));
            instructions.push(Lir::Return);
            functions.push(X64ProgramFunction { name: name.into(), slot_count: arity.into(), instructions });
        }
        functions.push(X64ProgramFunction {
            name: "nyar_gc_v0_create".into(),
            slot_count: 1,
            instructions: vec![
                Lir::LoadI64(limit as i64), Lir::StoreSlot(0), Lir::LoadSlotToArg { index: 0, slot: 0 },
                NativeRuntimeLink::Import(runtime_name).call("nyar_gc_v0_create_bounded"), Lir::Return,
            ],
        });
        // Read the reference heap's counter ABI inside this fixture only.
        // The diagnostic never gives JavaScript a native pointer.
        functions.push(X64ProgramFunction {
            name: "probe_heap_counter".into(),
            slot_count: 10,
            instructions: vec![
                Lir::LoadParam { index: 0, slot: 0 },
                Lir::LoadParam { index: 1, slot: 1 },
                Lir::LoadSlot(0), Lir::LoadFromRax, Lir::StoreSlot(0),
                Lir::LoadSlotToArg { index: 0, slot: 0 },
                Lir::LoadSlotAddress(9), Lir::StoreSlot(2), Lir::LoadSlotToArg { index: 1, slot: 2 },
                NativeRuntimeLink::Import(runtime_name).call("nyar_gc_v0_stats"),
                Lir::ZeroExtend32, Lir::JumpIfZero(0), Lir::Trap, Lir::Label(0),
                Lir::LoadSlot(1), Lir::JumpIfZero(1),
                Lir::LoadSlot(3), Lir::Return, // live backing bytes, word 6
                Lir::Label(1), Lir::LoadSlot(9), Lir::Return, // cumulative allocations, word 0
            ],
        });
        let method = HostMethod {
            name: "run".into(),
            symbol: entry.into(),
            parameters: vec![Param::Int64, Param::Bool, Param::Bool, Param::Int64, Param::Bool],
            returns: HostValueKind::Int64,
        };
        let image = |functions, methods| X64ExtensionProgramInput::new(
            X64Platform::windows_x64(), HostModule::Node, "node.exe".into(), Vec::new(), functions, methods,
            Vec::new(), None, ".node".into(), None, None,
        ).with_managed_runtime();
        let unsupported = HostMethod { parameters: vec![Param::Utf8], ..method.clone() };
        assert!(image(Vec::new(), vec![unsupported]).err().unwrap().contains("bound guest constructor"));
        let without_runtime = image(functions.iter().filter(|f| f.name != "nyar_gc_v0_collect").cloned().collect(), vec![method.clone()]).unwrap();
        assert!(assemble_x64_extension_image(&without_runtime).unwrap_err().contains("nyar_gc_v0_collect"));

        let counter = HostMethod {
            name: "heapCounter".into(), symbol: "probe_heap_counter".into(), parameters: vec![Param::Bool], returns: HostValueKind::Int64,
        };
        let static_inputs = ["NYAR_GC_STATIC_ARCHIVE", "NYAR_WIN64_LINK", "NYAR_WIN64_LIB", "NYAR_WIN64_KERNEL32"];
        let tools: Vec<_> = static_inputs.into_iter().map(std::env::var_os).collect();
        if let [Some(archive), Some(link), Some(librarian), Some(kernel32)] = tools.as_slice() {
            let mut guest: Vec<_> = functions.iter().filter(|f| !f.name.starts_with("nyar_gc_v0_")).cloned().collect();
            let stats = guest.iter_mut().find(|f| f.name == "probe_heap_counter").unwrap();
            for op in &mut stats.instructions {
                if matches!(op, Lir::CallImport { field, .. } if field == "nyar_gc_v0_stats") {
                    *op = NativeRuntimeLink::InImage.call("nyar_gc_v0_stats");
                }
            }
            use compiler_emitter::emitter_backend_machine::{Win64TraceRegion, allocate_traced_object_win64, allocate_typed_storage_win64};
            // The guest fixture exposes bytes only through its published window.
            // Its holder has no byte address or length fields to inspect.
            // Collect on every conversion to test both the current buffer and all
            // already converted arguments through the same shadow stack.
            let runtime = NativeRuntimeLink::InImage;
            // Verify the typed storage relocation against the selected
            // freestanding archive, in the same image as the Node wrapper.
            let mut typed_storage = vec![
                Lir::LoadParam { index: 0, slot: 0 },
                Lir::LoadSlot(0), Lir::LoadFromRax, Lir::StoreSlot(1),
                Lir::LoadParam { index: 1, slot: 2 },
            ];
            typed_storage.extend(allocate_traced_object_win64(runtime, 1, 8, 8, &[], 6, 0, 3).unwrap());
            typed_storage.extend([Lir::StoreSlot(3), Lir::LoadI64(1), Lir::StoreSlot(4), Lir::LoadI64(0), Lir::StoreSlot(5)]);
            let (attach, end) = allocate_typed_storage_win64(runtime, 1, 3, 1,
                Win64TraceRegion { bytes: 1, references: &[], conditional: &[] }, 4, 8, 1, 3).unwrap();
            typed_storage.extend(attach);
            typed_storage.extend([
                Lir::LoadSlotAddress(2), Lir::StoreSlot(6),
                Lir::LoadSlotToArg { slot: 1, index: 0 }, Lir::LoadSlotToArg { slot: 3, index: 1 },
                Lir::LoadSlotToArg { slot: 5, index: 2 }, Lir::LoadSlotToArg { slot: 6, index: 3 },
                Lir::StoreSlotToStackArg { slot: 4, index: 0 }, Lir::StoreSlotToStackArg { slot: 4, index: 1 },
                runtime.call("nyar_gc_v0_storage_write"), Lir::ZeroExtend32, Lir::JumpIfZero(2), Lir::Jump(3), Lir::Label(2),
                Lir::LoadI64(0), Lir::StoreSlot(7), Lir::LoadSlotAddress(7), Lir::StoreSlot(6),
                Lir::LoadSlotToArg { slot: 1, index: 0 }, Lir::LoadSlotToArg { slot: 3, index: 1 },
                Lir::LoadSlotToArg { slot: 5, index: 2 }, Lir::LoadSlotToArg { slot: 6, index: 3 },
                Lir::StoreSlotToStackArg { slot: 4, index: 0 }, runtime.call("nyar_gc_v0_storage_read"),
                Lir::ZeroExtend32, Lir::JumpIfZero(4), Lir::Jump(3), Lir::Label(4), Lir::LoadSlot(7), Lir::Return,
                Lir::Label(3), Lir::LoadI64(-1), Lir::Return,
            ]);
            guest.push(X64ProgramFunction { name: "fixture_typed_storage".into(), slot_count: end, instructions: typed_storage });
            let read_typed = HostMethod {
                name: "readTyped".into(), symbol: "fixture_typed_storage".into(), parameters: vec![Param::Int64], returns: HostValueKind::Int64,
            };
            let verify_collect = |heap, swept, ready| vec![
                Lir::LoadSlotToArg { slot: heap, index: 0 },
                Lir::LoadSlotAddress(swept), Lir::StoreSlot(swept), Lir::LoadSlotToArg { slot: swept, index: 1 },
                runtime.call("nyar_gc_v0_collect"), Lir::ZeroExtend32, Lir::JumpIfZero(ready), Lir::Trap, Lir::Label(ready),
            ];
            let mut construct = vec![
                Lir::LoadParam { index: 0, slot: 0 }, Lir::LoadParam { index: 1, slot: 1 },
                Lir::LoadSlot(0), Lir::LoadFromRax, Lir::StoreSlot(3),
            ];
            construct.extend(verify_collect(3, 4, 0));
            construct.extend([
                Lir::LoadSlotToArg { slot: 3, index: 0 }, Lir::LoadSlotToArg { slot: 1, index: 1 },
                Lir::LoadSlotAddress(2), Lir::StoreSlot(5), Lir::LoadSlotToArg { slot: 5, index: 2 },
                runtime.call("nyar_gc_v0_byte_window_len"), Lir::ZeroExtend32,
                Lir::JumpIfZero(5), Lir::Trap, Lir::Label(5),
                Lir::LoadI64(13), Lir::LoadSlotToRcx(2), Lir::Eq, Lir::JumpIfZero(1),
                Lir::LoadI64(1), Lir::StoreSlot(4), Lir::LoadSlot(0), Lir::LoadSlotToRcx(4), Lir::StoreRcxToRaxDisplacement(8),
                Lir::LoadI64(0), Lir::Return, Lir::Label(1),
            ]);
            construct.extend(allocate_traced_object_win64(runtime, 3, 8, 8, &[], 6, 2, 3).unwrap());
            construct.extend([
                Lir::StoreSlot(4),
                Lir::LoadI64(0), Lir::StoreSlot(5),
            ]);
            // The terminator must not be obtainable by extending the window.
            construct.extend([Lir::LoadSlot(2), Lir::AddRaxImmediate(1), Lir::StoreSlot(6)]);
            let retain_bytes = |end| [
                Lir::LoadSlotToArg { slot: 3, index: 0 }, Lir::LoadSlotToArg { slot: 4, index: 1 },
                Lir::LoadSlotToArg { slot: 1, index: 2 }, Lir::LoadSlotToArg { slot: 5, index: 3 },
                Lir::StoreSlotToStackArg { slot: end, index: 0 }, runtime.call("nyar_gc_v0_retain_byte_window"), Lir::ZeroExtend32,
            ];
            construct.extend(retain_bytes(6));
            construct.push(Lir::JumpIfZero(3));
            construct.extend(retain_bytes(2));
            construct.extend([Lir::JumpIfZero(4), Lir::Jump(3), Lir::Label(4), Lir::LoadSlot(4), Lir::Return, Lir::Label(3), Lir::Trap]);
            guest.push(X64ProgramFunction { name: "fixture_convert_text".into(), slot_count: 13, instructions: construct });

            // Exercise the fourth visible argument on the Win64 stack. Read
            // initialized byte length and first byte after forcing collection.
            let mut inspect = vec![
                Lir::LoadParam { index: 0, slot: 0 }, Lir::LoadParam { index: 1, slot: 1 }, Lir::LoadParam { index: 2, slot: 2 },
                Lir::LoadParam { index: 3, slot: 3 }, Lir::LoadStackParam { index: 0, slot: 4 },
                Lir::LoadSlot(0), Lir::LoadFromRax, Lir::StoreSlot(5),
            ];
            inspect.extend(verify_collect(5, 6, 0));
            use compiler_emitter::emitter_backend_machine::X86_64OperatorCode as Op;
            inspect.extend([Lir::LoadI64(0), Lir::StoreSlot(7)]);
            for slot in 1..=4 {
                let ready = u32::from(slot) * 3 + 10;
                let empty = ready + 2;
                inspect.extend([
                    Lir::LoadSlotToArg { slot: 5, index: 0 }, Lir::LoadSlotToArg { slot, index: 1 },
                    Lir::LoadSlotAddress(8), Lir::StoreSlot(9), Lir::LoadSlotToArg { slot: 9, index: 2 },
                    runtime.call("nyar_gc_v0_byte_window_len"), Lir::ZeroExtend32,
                    Lir::JumpIfZero(ready), Lir::Trap, Lir::Label(ready), Lir::LoadSlot(8),
                    Lir::JumpIfZero(empty),
                    Lir::LoadI64(0), Lir::StoreSlot(10),
                    Lir::LoadSlotToArg { slot: 5, index: 0 }, Lir::LoadSlotToArg { slot, index: 1 },
                    Lir::LoadSlotToArg { slot: 10, index: 2 },
                    Lir::LoadSlotAddress(10), Lir::StoreSlot(9), Lir::LoadSlotToArg { slot: 9, index: 3 },
                    runtime.call("nyar_gc_v0_read_window_byte"), Lir::ZeroExtend32,
                    Lir::JumpIfZero(ready + 1), Lir::Trap, Lir::Label(ready + 1), Lir::LoadSlot(10),
                    Lir::LoadSlotToRcx(8), Lir::Operator(Op::I64Add), Lir::StoreSlot(8),
                    Lir::Label(empty),
                    Lir::LoadI64(257), Lir::LoadSlotToRcx(7), Lir::Operator(Op::I64Multiply),
                    Lir::LoadSlotToRcx(8), Lir::Operator(Op::I64Add), Lir::StoreSlot(7),
                ]);
            }
            inspect.extend([Lir::LoadSlot(7), Lir::Return]);
            guest.push(X64ProgramFunction { name: "fixture_inspect_text".into(), slot_count: 11, instructions: inspect });
            let inspect_text = HostMethod {
                name: "inspectText".into(), symbol: "fixture_inspect_text".into(), parameters: vec![Param::Utf8; 4], returns: HostValueKind::Int64,
            };
            // Copy a sealed subrange and borrow the final holder directly.
            // The host owns the source root; borrow cannot collect or move the copy.
            let mut bulk_copy = vec![
                Lir::LoadParam { index: 0, slot: 0 }, Lir::LoadParam { index: 1, slot: 2 },
                Lir::LoadSlot(0), Lir::LoadFromRax, Lir::StoreSlot(1),
            ];
            bulk_copy.extend(allocate_traced_object_win64(runtime, 1, 8, 8, &[], 6, 0, 3).unwrap());
            bulk_copy.extend([
                Lir::StoreSlot(3), Lir::LoadI64(1), Lir::StoreSlot(4), Lir::LoadI64(3), Lir::StoreSlot(5),
                Lir::LoadSlotToArg { slot: 1, index: 0 }, Lir::LoadSlotToArg { slot: 3, index: 1 },
                Lir::LoadSlotToArg { slot: 2, index: 2 }, Lir::LoadSlotToArg { slot: 4, index: 3 },
                Lir::StoreSlotToStackArg { slot: 5, index: 0 }, runtime.call("nyar_gc_v0_copy_byte_window_to_storage"),
                Lir::ZeroExtend32, Lir::JumpIfZero(1), Lir::Jump(3), Lir::Label(1),
                Lir::LoadI64(0), Lir::StoreSlot(5),
                Lir::LoadSlotAddress(7), Lir::StoreSlot(6), Lir::LoadSlotAddress(8), Lir::StoreSlot(9),
                Lir::LoadSlotToArg { slot: 1, index: 0 }, Lir::LoadSlotToArg { slot: 3, index: 1 },
                Lir::LoadSlotToArg { slot: 4, index: 2 }, Lir::LoadSlotToArg { slot: 5, index: 3 },
                Lir::StoreSlotToStackArg { slot: 6, index: 0 }, Lir::StoreSlotToStackArg { slot: 9, index: 1 },
                runtime.call("nyar_gc_v0_borrow_plain_storage_view"),
                Lir::ZeroExtend32, Lir::JumpIfZero(2), Lir::Jump(3), Lir::Label(2),
                Lir::LoadSlot(8), Lir::JumpIfZero(3), Lir::LoadSlot(7), Lir::LoadMemoryAtRax { width: 1, signed: false }, Lir::Return,
                Lir::Label(3), Lir::LoadI64(-1), Lir::Return,
            ]);
            guest.push(X64ProgramFunction { name: "fixture_copy_text".into(), slot_count: 16, instructions: bulk_copy });
            let copy_text = HostMethod {
                name: "copyText".into(), symbol: "fixture_copy_text".into(), parameters: vec![Param::Utf8], returns: HostValueKind::Int64,
            };
            let input = X64ExtensionProgramInput::new(
                X64Platform::windows_x64(), HostModule::Node, "node.exe".into(), Vec::new(), guest,
                vec![method.clone(), counter.clone(), inspect_text, read_typed, copy_text], Vec::new(), None, ".node".into(), None, None,
            ).with_managed_text_input("fixture_convert_text".into()).unwrap();
            use std::path::Path;
            let archive = std::fs::read(archive).expect("read selected runtime archive");
            let digest: [u8; 32] = data_checksum::sha2::Sha256::digest(&archive).into();
            let mut wrong_digest = digest;
            wrong_digest[0] ^= 1;
            assert!(Win64ManagedRuntimeArchive::verify(archive.clone(), wrong_digest).is_err());
            let runtime = Win64ManagedRuntimeArchive::verify(archive, digest).expect("bind selected runtime archive");
            let linked = assemble_win64_managed_extension_image(&input, &runtime, Win64ManagedExtensionTools {
                linker: Path::new(link), librarian: Path::new(librarian), kernel32: Path::new(kernel32),
            }, &folder.join("managed-link")).expect("link and verify single image");
            let bytes = linked.executable;
            let rebuilt = assemble_win64_managed_extension_image(&input, &runtime, Win64ManagedExtensionTools {
                linker: Path::new(link), librarian: Path::new(librarian), kernel32: Path::new(kernel32),
            }, &folder.join("managed-link-rebuilt")).expect("rebuild single image in a fresh directory");
            assert_eq!(bytes, rebuilt.executable, "managed link depends on its scratch directory");
            std::fs::write(folder.join("managed_static.node"), &bytes).expect("write single image");
            use data_binary_pe::pe::{parse_pe, read_delay_imports, read_exports, read_imports};
            let pe = parse_pe(&bytes).expect("parse single image");
            let imports = read_imports(&pe, &bytes).expect("single image imports");
            let libraries = imports.iter().map(|import| import.library.to_ascii_lowercase()).collect::<std::collections::BTreeSet<_>>();
            assert_eq!(libraries, ["kernel32.dll".into(), "node.exe".into()].into_iter().collect());
            assert!(read_delay_imports(&pe, &bytes).unwrap().modules.is_empty());
            let exports = read_exports(&pe, &bytes).expect("single image exports");
            assert_eq!(exports.len(), 1);
            assert_eq!(exports[0].name.as_deref(), Some("napi_register_module_v1"));
            assert!(exports[0].forwarder.is_none());
            let static_script = folder.join("probe-static.cjs");
            std::fs::write(&static_script, r#"
const assert = require('node:assert/strict');
const { run, heapCounter, inspectText, readTyped, copyText } = require('./managed_static.node');
assert.equal(heapCounter(false), 0n);
for (let i = 1n; i <= 1024n; ++i) {
    assert.equal(run(33n, true, false, i, false), i);
    assert.equal(heapCounter(true), 0n);
}
for (const byte of [0n, 1n, 0x83n, 0xffn]) {
    assert.equal(readTyped(byte), byte);
    assert.equal(heapCounter(true), 0n);
}
console.log('managed typed storage: packed bytes through the statically linked ABI, zero live backing after each');
for (const text of ['中🌱', 'ab\0', 'x🌱', '']) {
    const oracle = Buffer.from(text);
    assert.equal(copyText(text), oracle.length >= 3 ? BigInt(oracle[1]) : -1n);
    assert.equal(heapCounter(true), 0n);
}
console.log('sealed host subrange copied once and read directly from final storage, checked with Node Buffer');
assert.equal(run(9223372036854775806n, true, true, 9223372036854775805n, true), 9223372036854775805n);
assert.ok(heapCounter(false) > 1024n);
console.log('managed single image: 1024 successful calls; zero live backing after each call');
function expected(args) {
    return args.reduce((acc, value) => {
        const bytes = Buffer.from(value);
        return acc * 257n + BigInt(bytes.length + (bytes[0] ?? 0));
    }, 0n);
}
for (let i = 0; i < 256; ++i) {
    const args = ['🌱中', '', '\u0000text', 'tail' + i];
    assert.equal(inspectText(...args), expected(args));
    assert.equal(heapCounter(true), 0n);
    assert.throws(() => inspectText('retained', 1, 'later', ''), TypeError);
    assert.equal(heapCounter(true), 0n);
    assert.throws(() => inspectText('retained', '', 'x'.repeat(13), ''), /native runtime .* failed/);
    assert.equal(heapCounter(true), 0n);
}
console.log('managed text input: four arguments, 256 successful calls and 512 partial conversion failures; zero live backing after each');
"#).expect("write single image verification");
            let output = std::process::Command::new("node.exe").arg(static_script).output().expect("start single image fixture");
            assert!(output.status.success(), "managed single image failed: {}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
            eprint!("{}", String::from_utf8_lossy(&output.stdout));
        } else {
            assert!(tools.iter().all(Option::is_none), "set every single image probe tool setting or none");
        }
        let addon = assemble_x64_extension_image(&image(functions, vec![method, counter]).unwrap()).expect("link managed Node fixture");
        let path = folder.join("managed_guest.node");
        std::fs::write(&path, addon.executable).expect("write Node fixture");
        let script = folder.join("probe.cjs");
        std::fs::write(&script, r#"
const assert = require('node:assert/strict');
const { isMainThread, Worker, workerData } = require('node:worker_threads');
const { run, heapCounter } = require('./managed_guest.node');
assert.equal(heapCounter(false), 0n, 'each environment starts with a fresh heap');
function exercise(turns, offset) {
    // The fourth and fifth visible arguments are on the Win64 stack after
    // the bridge prepends the invocation context.
    assert.equal(run(33n, true, true, 9223372036854775805n, true), 9223372036854775805n);
    const allocations = heapCounter(false);
    for (let i = 0; i < turns; i++) {
        const value = BigInt(offset + i);
        assert.throws(() => run(33n, true, false, value, false), /native runtime .* failed/);
        assert.equal(heapCounter(true), 0n, 'failure must release all transient backing');
        assert.equal(run(value, false, true, value + 3n, false), 340n);
        assert.equal(heapCounter(true), 0n, 'success must release all transient backing');
    }
    assert.ok(heapCounter(false) > allocations, 'calls must allocate in the heap that the host observes');
    assert.throws(() => run(33, false, true, 79n, false), TypeError);
    assert.throws(() => run(33n, false, true, 2n ** 64n, false), RangeError);
}
function worker(offset) {
    return new Promise((resolve, reject) => {
        const thread = new Worker(__filename, { workerData: offset });
        thread.once('error', reject);
        thread.once('exit', code => code === 0 ? resolve() : reject(new Error('Worker exited with ' + code)));
    });
}
async function main() {
    const workers = [worker(10000), worker(20000)];
    exercise(4096, 100);
    await Promise.all(workers);
    exercise(4096, 30000);
    await worker(40000);
    exercise(1, 50000);
    console.log('managed Node: 14337 allocation rejections and same-heap successful calls; zero live backing bytes after each call in four environments');
}
if (isMainThread) main().catch(error => { console.error(error); process.exitCode = 1; });
else exercise(2048, workerData);
"#).expect("write Node verification script");
        let output = std::process::Command::new("node.exe").arg(script).output().expect("start Node fixture");
        assert!(output.status.success(), "managed Node failed: {}\n{}", output.status,
            String::from_utf8_lossy(&output.stderr));
        eprint!("{}", String::from_utf8_lossy(&output.stdout));
    }

    /// 从间接调用的函数 LIR 中找出闭包对象读取出的 code/env 槽与调用指令。
    fn closure_call_slots(function: &X64ProgramFunction) -> Option<(u16, u16)> {
        let instructions = &function.instructions;
        let code_slot = instructions.iter().find(|instruction| {
            **instruction == X64TextInstruction::LoadFromRaxDisplacement(CLOSURE_CODE_OFFSET)
        })?;
        let code_index = instructions.iter().position(|instruction| instruction == code_slot)?;
        let X64TextInstruction::StoreSlot(code_slot) = instructions.get(code_index + 1)? else {
            return None;
        };
        let env_index = instructions
            .iter()
            .position(|instruction| *instruction == X64TextInstruction::LoadFromRaxDisplacement(CLOSURE_ENV_OFFSET))?;
        let X64TextInstruction::StoreSlot(env_slot) = instructions.get(env_index + 1)? else {
            return None;
        };
        Some((*code_slot, *env_slot))
    }

    /// 闭包构造点写入 env 字段所用的临时槽。
    fn closure_construction_env_slot(function: &X64ProgramFunction) -> (usize, u16) {
        let instructions = &function.instructions;
        let env_store = instructions
            .iter()
            .position(|instruction| *instruction == X64TextInstruction::StoreRcxToRaxDisplacement(CLOSURE_ENV_OFFSET))
            .expect("闭包构造必须写入 env 字段");
        let slot = match instructions.get(env_store.wrapping_sub(1)) {
            Some(X64TextInstruction::LoadSlotToRcx(slot)) => *slot,
            other => panic!("env 字段写入前必须把 env 槽装入 rcx，实际 {other:?}"),
        };
        (env_store, slot)
    }

    /// 闭包对象 env 槽写入值的来源是否为显式零（无捕获）。
    fn closure_env_is_explicit_zero(function: &X64ProgramFunction) -> bool {
        let (env_store, env_slot) = closure_construction_env_slot(function);
        let value_store = function.instructions[..env_store]
            .iter()
            .rposition(|instruction| *instruction == X64TextInstruction::StoreSlot(env_slot))
            .expect("env 槽必须先由构造点写入");
        matches!(function.instructions[value_store - 1], X64TextInstruction::LoadI64(0))
    }

    /// 闭包构造点 env 槽写入值是否来自已物化的 SSA 值（捕获环境）。
    fn closure_env_comes_from_value_slot(function: &X64ProgramFunction) -> bool {
        let (env_store, env_slot) = closure_construction_env_slot(function);
        let value_store = function.instructions[..env_store]
            .iter()
            .rposition(|instruction| *instruction == X64TextInstruction::StoreSlot(env_slot))
            .expect("env 槽必须先由构造点写入");
        matches!(function.instructions[value_store - 1], X64TextInstruction::LoadSlot(_))
    }

    fn assert_closure_call(function: &X64ProgramFunction, expected_env_index: Option<u8>) -> u16 {
        let (code_slot, env_slot) = closure_call_slots(function).expect("间接调用必须从闭包对象读取 code/env 槽");
        let call_slot = function
            .instructions
            .iter()
            .find_map(|instruction| match instruction {
                X64TextInstruction::CallSlot { slot } => Some(*slot),
                _ => None,
            })
            .expect("间接调用必须经 CallSlot 调用闭包 code 字段");
        assert_eq!(call_slot, code_slot, "CallSlot 必须调用从闭包槽 0 读出的代码指针");
        let env_passed = function.instructions.iter().any(|instruction| match (instruction, expected_env_index) {
            (X64TextInstruction::LoadSlotToArg { slot, index }, Some(expected)) => *slot == env_slot && *index == expected,
            (X64TextInstruction::LoadSlotToArg { slot, .. }, None) => *slot == env_slot,
            (X64TextInstruction::StoreSlotToStackArg { slot, .. }, _) => *slot == env_slot,
            _ => false,
        });
        assert!(
            env_passed,
            "闭包 env 必须作为尾实参传入（期望序位 {expected_env_index:?}）: {:?}",
            function.instructions
        );
        env_slot
    }

    /// 无捕获函数值同样物化为两槽闭包对象，env 槽显式置零，并在间接调用时把
    /// 尾环境实参传给被调函数（无捕获被调函数按 ABI 忽略该额外实参）。
    #[test]
    fn capture_free_function_value_uses_heap_closure_object_with_null_environment() {
        let source = r#"
namespace app;

[export(name: "run")]
micro run() -> i64 {
    let f: micro(i64) -> i64 = micro(x: i64) -> i64 { return x }
    return f(7)
}
"#;
        let functions = lower_source(source).expect("无捕获闭包源码必须降低成功");
        let caller = functions
            .iter()
            .find(|function| closure_call_slots(function).is_some())
            .expect("必须存在经函数值间接调用的函数");
        assert!(
            caller.instructions.iter().any(|instruction| matches!(instruction, X64TextInstruction::LoadFunctionAddress(_))),
            "LoadFunctionRef 必须把目标函数代码地址写入闭包槽 0"
        );
        assert!(
            caller.instructions.contains(&X64TextInstruction::LoadI64(CLOSURE_OBJECT_BYTES)),
            "闭包对象必须按 {CLOSURE_OBJECT_BYTES} 字节堆分配"
        );
        let _ = assert_closure_call(caller, Some(1));
        assert!(closure_env_is_explicit_zero(caller), "无捕获函数值的 env 槽必须显式写 0");
    }

    /// 捕获 lambda 把 MIR 物化的环境聚合指针写入闭包槽 1，并在间接调用时追加
    /// 尾环境实参；合成函数的尾 `__nyar_env` 形参按同一调用约定接收。
    #[test]
    fn capturing_lambda_carries_environment_through_closure_object() {
        let source = r#"
namespace app;

[export(name: "run")]
micro run(seed: i64) -> i64 {
    let f: micro(i64) -> i64 = micro(x: i64) -> i64 { return seed }
    return f(7)
}
"#;
        let functions = lower_source(source).expect("捕获闭包源码必须降低成功");
        let caller = functions
            .iter()
            .find(|function| closure_call_slots(function).is_some())
            .expect("必须存在经捕获 lambda 间接调用的函数");
        let _ = assert_closure_call(caller, Some(1));
        assert!(!closure_env_is_explicit_zero(caller), "捕获闭包 env 槽必须来自捕获环境聚合值而非零");
        assert!(
            closure_env_comes_from_value_slot(caller),
            "捕获环境槽必须来自 MIR 环境聚合 SSA 局部: {:?}",
            caller.instructions
        );
    }

    /// 嵌套 lambda：外层闭包捕获外层变量、内层闭包捕获外层 lambda 形参，两层
    /// 都经闭包对象间接调用，验证环境追加与嵌套调用链在同一条 lowering 内闭合。
    #[test]
    fn nested_capturing_closures_lower_through_chained_indirect_calls() {
        let source = r#"
namespace app;

[export(name: "run")]
micro run() -> i64 {
    let outer: micro(i64) -> i64 = micro(seed: i64) -> i64 {
        let inner: micro() -> i64 = micro() -> i64 { return seed }
        return inner()
    }
    return outer(42)
}
"#;
        let functions = lower_source(source).expect("嵌套捕获闭包源码必须降低成功");
        let callers = functions
            .iter()
            .filter(|function| function.instructions.iter().any(|instruction| matches!(instruction, X64TextInstruction::CallSlot { .. })))
            .collect::<Vec<_>>();
        assert!(callers.len() >= 2, "外层与内层闭包调用都必须走间接调用: {:?}", functions);
        let mut saw_capture_free_outer = false;
        let mut saw_capturing_inner = false;
        for caller in &callers {
            assert!(closure_construction_env_slot(caller).0 < caller.instructions.len(), "每层闭包调用前都必须物化闭包对象");
            if closure_env_is_explicit_zero(caller) {
                saw_capture_free_outer = true;
            }
            else if closure_env_comes_from_value_slot(caller) {
                saw_capturing_inner = true;
            }
            let _ = assert_closure_call(caller, None);
        }
        assert!(saw_capture_free_outer, "外层 lambda 不捕获时闭包 env 必须显式写 0");
        assert!(saw_capturing_inner, "内层 lambda 必须携带来自外层形参的环境聚合指针");
        assert!(
            functions
                .iter()
                .filter(|function| function.instructions.iter().any(|instruction| matches!(instruction, X64TextInstruction::LoadFunctionAddress(_))))
                .count()
                >= 2,
            "外层与内层闭包都必须物化闭包对象"
        );
    }

    /// SysV64 侧同样按「可见实参 + 尾环境形参」装载闭包间接调用：捕获环境
    /// 落在整数实参寄存器序位 1（可见实参占序位 0）。
    #[test]
    fn sysv64_capturing_closure_passes_trailing_environment_argument() {
        let source = r#"
namespace app;

[export(name: "run")]
micro run(seed: i64) -> i64 {
    let f: micro(i64) -> i64 = micro(x: i64) -> i64 { return seed }
    return f(7)
}
"#;
        let (functions, _) = lower_source_for_platform(source, X64Platform::linux_x64()).expect("SysV64 捕获闭包源码必须降低成功");
        let caller = functions
            .iter()
            .find(|function| closure_call_slots(function).is_some())
            .expect("必须存在经捕获 lambda 间接调用的函数");
        let _ = assert_closure_call(caller, Some(1));
        assert!(closure_env_comes_from_value_slot(caller), "SysV64 捕获闭包 env 槽必须来自环境聚合值");
    }

    /// 真实 Win64 产物执行：无捕获、捕获与嵌套闭包分别在生成的 PE 中运行，
    /// 进程退出码必须等于闭包实际返回的语言值。
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn emitted_win64_closures_execute_capture_free_captured_and_nested_calls() {
        use compiler_emitter::emitter_backend_machine::{X64ProgramInput, assemble_x64_program_image};

        let cases = [
            (
                "capture-free",
                r#"
namespace app;

[export(name: "run")]
micro run() -> i64 {
    let f: micro(i64) -> i64 = micro(x: i64) -> i64 { return x }
    return f(7)
}
"#,
                7,
            ),
            (
                "captured",
                r#"
namespace app;

[export(name: "run")]
micro run() -> i64 {
    let seed: i64 = 42
    let f: micro(i64) -> i64 = micro(x: i64) -> i64 { return seed }
    return f(7)
}
"#,
                42,
            ),
            (
                "nested",
                r#"
namespace app;

[export(name: "run")]
micro run() -> i64 {
    let outer: micro(i64) -> i64 = micro(seed: i64) -> i64 {
        let inner: micro() -> i64 = micro() -> i64 { return seed }
        return inner()
    }
    return outer(42)
}
"#,
                42,
            ),
        ];
        for (label, source, expected) in cases {
            let (functions, entry) = lower_source_with_entry(source).unwrap_or_else(|error| panic!("{label}: {error}"));
            let input = X64ProgramInput::new(X64Platform::windows_x64(), functions, entry);
            let lowered = assemble_x64_program_image(&input).unwrap_or_else(|error| panic!("{label}: 装配 PE 失败: {error}"));
            let path = std::env::temp_dir().join(format!("valkyrie-closure-{label}-{}.exe", std::process::id()));
            std::fs::write(&path, &lowered.executable).expect("写入闭包探针 PE");
            let status = std::process::Command::new(&path).status().expect("启动闭包探针 PE");
            let _ = std::fs::remove_file(&path);
            assert_eq!(status.code(), Some(expected), "{label}: Win64 闭包探针退出码必须等于闭包返回值");
        }
    }

    /// 用户自定义运算符重载在 G0 上必须真正执行声明体：`a - a` 命中 `infix -` 返回常量 41，
    /// 而非退化成机器减法（V/G1 已复现的静默错编返回 0）。
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn user_defined_operator_overload_executes_declared_body() {
        use compiler_emitter::emitter_backend_machine::{X64ProgramInput, assemble_x64_program_image};

        let source = r#"
namespace app;

structure Vec { }

imply Vec {
    [infix]
    micro `-`(self: Vec, rhs: Vec) -> i64 {
        return 41
    }
}

[export(name: "run")]
micro run() -> i64 {
    let a: Vec = Vec { }
    return a - a
}
"#;
        let (functions, entry) = lower_source_with_entry(source).unwrap_or_else(|error| panic!("用户运算符重载必须编译: {error}"));
        let input = X64ProgramInput::new(X64Platform::windows_x64(), functions, entry);
        let lowered = assemble_x64_program_image(&input).unwrap_or_else(|error| panic!("装配 PE 失败: {error}"));
        let path = std::env::temp_dir().join(format!("valkyrie-operator-{}.exe", std::process::id()));
        std::fs::write(&path, &lowered.executable).expect("写入运算符探针 PE");
        let status = std::process::Command::new(&path).status().expect("启动运算符探针 PE");
        let _ = std::fs::remove_file(&path);
        assert_eq!(status.code(), Some(41), "`a - a` 必须调用用户重载返回 41，而非机器减法 0");
    }
}
