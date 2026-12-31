//! Checked access to reference and value slots in a selected Win64 tracing domain.
//!
//! A reservation owns a mutable visible range. Each retained view owns its
//! own range, so resizing the reservation never changes what a view traces.
//! Unlike a fixed plain view, neither a reservation nor a reference slot
//! grants direct native access to its backing address.

use std::collections::BTreeMap;

use compiler_emitter::emitter_backend_machine::{ResolvedLayoutPlan, SUM_CARRIER_BYTES};
use compiler_types::{ItemInstanceId, LayoutId, NominalInstanceId, StorageKind, TypeId};

use super::{super::lane::LaneContext, plain_storage};
use crate::compiler::valkyrie_mir::{ValkyrieMirCallee, ValkyrieMirOperation, linked::{CanonicalTypeKind, NominalValueSemantics}, types::SemanticType};

const REFERENCE_ABI: &str = "reference-storage/v0";
const VALUE_ABI: &str = "value-storage/v0";

#[derive(Clone, Copy)]
pub(super) enum Access {
    Reserve(LayoutId),
    View { layout: LayoutId, writable: bool },
    Truncate,
    Capacity,
    Load,
    Replace,
    Append,
}

impl Access {
    fn receiver_access(self) -> Option<bool> {
        match self {
            Self::Reserve(_) => None,
            Self::View { writable, .. } => Some(writable),
            Self::Capacity | Self::Load => Some(false),
            Self::Truncate | Self::Replace | Self::Append => Some(true),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Operation {
    pub(super) access: Access,
    pub(super) element: Element,
}

#[derive(Clone, Copy)]
pub(super) enum Element {
    Reference,
    // A value box is never itself the element. Copy its checked physical
    // layout, and use its own reference graph for the stored bytes.
    Record(LayoutId),
    Sum(NominalInstanceId),
}

impl Element {
    pub(super) fn physical_extent(self, layouts: &ResolvedLayoutPlan) -> Result<(u32, u32), String> {
        match self {
            Self::Reference => Ok((8, 8)),
            Self::Record(id) => {
                let layout = layouts.layout(id).ok_or_else(|| format!("storage element lacks physical layout {id:?}"))?;
                Ok((layout.size, layout.align))
            }
            Self::Sum(_) => Ok((SUM_CARRIER_BYTES as u32, 8)),
        }
    }
}

impl Operation {
    pub(super) fn allocates(self) -> bool {
        matches!(self.access, Access::Reserve(_) | Access::View { .. })
            || (matches!(self.access, Access::Load) && !matches!(self.element, Element::Reference))
    }
}

pub(super) type VerifiedOperations = BTreeMap<ItemInstanceId, Operation>;

pub(super) fn is_reference_element(ctx: &LaneContext<'_>, ty: TypeId, utf8: Option<LayoutId>) -> bool {
    // A word with language reference identity is already the complete slot
    // representation. Boxed value records need separate copy semantics and
    // must not be admitted simply because their SSA carrier is also a word.
    let linked = ctx.linked();
    if matches!(ctx.lower_type(ty), Ok(SemanticType::Utf8)) {
        return matches!(super::lowerer::managed_value_reference(ctx, ty, &SemanticType::Utf8, utf8), Ok(true));
    }
    if matches!(linked.types.get(&ty).map(|row| &row.kind), Some(CanonicalTypeKind::Function { .. })) {
        return true;
    }
    let selected = linked.closed_host_representations.get(&ty).copied().unwrap_or(ty);
    ctx.has_declared_array_reference(ty) || (
        linked.nominal_instances.values().any(|item| item.ty == selected && item.semantics == NominalValueSemantics::Reference)
        && ctx.layout_for_type(ty).and_then(|id| ctx.aggregate_layouts().layout(id))
            .is_some_and(|layout| layout.storage == StorageKind::Reference)
    )
}

fn record_value_layout(ctx: &LaneContext<'_>, ty: TypeId, utf8: Option<LayoutId>) -> Option<LayoutId> {
    let linked = ctx.linked();
    let selected = linked.closed_host_representations.get(&ty).copied().unwrap_or(ty);
    let layout = ctx.layout_for_type(ty)?;
    let record = linked.nominal_instances.values().find(|item| item.ty == selected && item.semantics == NominalValueSemantics::Value)?;
    let shape = ctx.aggregate_layouts().layout(layout)?;
    // A field stored as a reference may share its target. A field that is
    // itself a boxed value would need recursive value materialization and
    // must remain rejected until that copy plan exists.
    if shape.storage != StorageKind::Value || shape.fields.is_empty() || shape.fields.len() != record.fields.len() {
        return None;
    }
    let mut has_references = false;
    for index in 0..shape.fields.len() {
        let field = ctx.field_type_for_layout_slot(layout, u32::try_from(index).ok()?)?;
        if is_reference_element(ctx, field, utf8) {
            has_references = true;
        } else {
            super::operator::scalar_memory_shape(&ctx.lower_type(field).ok()?)?;
        }
    }
    // Reference-free records need the direct-access plan, not this path.
    has_references.then_some(layout)
}

fn sum_element(ctx: &LaneContext<'_>, ty: TypeId, utf8: Option<LayoutId>) -> Option<NominalInstanceId> {
    let linked = ctx.linked();
    // The carrier and its variant tags must be those of this exact closed
    // sum. A representation replacement needs its own copy proof.
    if linked.closed_host_representations.contains_key(&ty) { return None; }
    let (&id, _) = linked.nominal_instances.iter().find(|(_, item)| item.ty == ty && item.semantics == NominalValueSemantics::Value)?;
    let sum = ctx.sum_representations().get(&id)?;
    let mut has_references = false;
    for variant in sum.variants.values() {
        if let Some(payload) = variant.payload_type {
            if is_reference_element(ctx, payload, utf8) {
                has_references = true;
            } else {
                super::operator::scalar_memory_shape(&ctx.lower_type(payload).ok()?)?;
            }
        }
    }
    has_references.then_some(id)
}

pub(super) fn value_element(ctx: &LaneContext<'_>, ty: TypeId, utf8: Option<LayoutId>) -> Option<Element> {
    record_value_layout(ctx, ty, utf8).map(Element::Record).or_else(|| sum_element(ctx, ty, utf8).map(Element::Sum))
}

pub(super) fn verify(ctx: &LaneContext<'_>, utf8: Option<LayoutId>) -> Result<VerifiedOperations, String> {
    let mut operations = VerifiedOperations::new();
    let size = SemanticType::Integer64 { signed: false };
    for (&instance, import) in ctx.imports() {
        let matches_abi = |link: &compiler_types::ExternalImportLink| {
            link.matches_host_platform("runtime") && link.locator_segments().first().is_some_and(|abi| matches!(abi.as_str(), REFERENCE_ABI | VALUE_ABI))
        };
        if !import.links.iter().any(matches_abi) { continue; }
        let [link] = import.links.as_slice() else { return Err("a reference storage operation requires exactly one binding".into()) };
        let invalid = || format!("invalid reference storage operation signature: {link}");
        let [abi, role] = link.locator_segments() else { return Err(invalid()) };
        let signature = ctx.linked().imports.get(&import.index).ok_or_else(invalid)?;
        let modes = &ctx.linked().item_instances.get(&instance).ok_or_else(invalid)?.mutable_parameters;
        let params = signature.parameter_types.as_slice();
        let holder = if role == "reserve" { signature.return_type } else { *params.first().ok_or_else(invalid)? };
        let layout = plain_storage::fresh_holder_layout(ctx, holder).ok_or_else(invalid)?;
        let element = plain_storage::element(ctx, holder).ok_or_else(invalid)?;
        let element_type = match abi.as_str() {
            REFERENCE_ABI if is_reference_element(ctx, element, utf8) => Element::Reference,
            VALUE_ABI => value_element(ctx, element, utf8)
                .ok_or_else(|| format!("invalid value storage element {element:?}: requires a frozen record or sum with scalar and reference slots, at least one reference, and no boxed value slots"))?,
            _ => return Err(invalid()),
        };
        let argument_is_size = |index| import.parameter_types.get(index) == Some(&size);
        let unit = import.return_type == SemanticType::Unit;
        let operation = match (role.as_str(), params, modes.as_slice()) {
            ("reserve", [_], [false]) if argument_is_size(0) => Access::Reserve(layout),
            ("view" | "view_mut", [_, _, _], [writable, false, false])
                if *writable == (role == "view_mut") && argument_is_size(1) && argument_is_size(2)
                    && plain_storage::element(ctx, signature.return_type) == Some(element) =>
            {
                Access::View { layout: plain_storage::fresh_holder_layout(ctx, signature.return_type).ok_or_else(invalid)?, writable: *writable }
            }
            ("capacity", [_], [false]) if import.return_type == size => Access::Capacity,
            ("truncate", [_, _], [true, false]) if unit && argument_is_size(1) => Access::Truncate,
            ("load", [_, _], [false, false]) if argument_is_size(1) && signature.return_type == element => Access::Load,
            ("replace" | "append", [_, _, value], [true, false, false]) if unit && argument_is_size(1) && *value == element =>
                if role == "append" { Access::Append } else { Access::Replace },
            _ => return Err(invalid()),
        };
        operations.insert(instance, Operation { access: operation, element: element_type });
    }

    if operations.is_empty() { return Ok(operations); }
    for instance in ctx.reachable() {
        let Some(function) = ctx.function(instance) else { continue };
        let entry = &function.blocks[&function.entry];
        let has_entry_back_edge = function.blocks.values().any(|block| {
            let mut reenters = false;
            block.terminator.visit_successors(|target| reenters |= target == function.entry);
            reenters
        });
        for instruction in function.blocks.values().flat_map(|block| &block.instructions) {
            match &instruction.operation {
                ValkyrieMirOperation::LoadFunctionRef { instance, .. } if operations.contains_key(instance) => {
                    return Err("a reference storage operation cannot form an ordinary function value".into());
                }
                ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(instance), arguments } if operations.contains_key(instance) => {
                    let operation = operations[instance];
                    let signature = &ctx.linked().imports[&ctx.imports()[instance].index];
                    let result_ok = match (operation.access, instruction.results.as_slice()) {
                        (Access::Reserve(_) | Access::View { .. } | Access::Capacity | Access::Load, [value]) =>
                            function.value_types.get(value) == Some(&signature.return_type),
                        (Access::Truncate | Access::Replace | Access::Append, []) => true,
                        _ => false,
                    };
                    let invalid = || format!("reference storage access requires the exact entry holder and permission: operation={instance:?}, function={:?}", function.instance);
                    if !result_ok || arguments.len() != signature.parameter_types.len()
                        || arguments.iter().zip(&signature.parameter_types).any(|(value, ty)| function.value_types.get(value) != Some(ty))
                    {
                        return Err(invalid());
                    }
                    if let Some(writable) = operation.access.receiver_access() {
                        let receiver = (arguments[0], signature.parameter_types[0]);
                        let index = function.parameters.iter().position(|parameter| *parameter == receiver).ok_or_else(invalid)?;
                        let mut_entry = ctx.linked().item_instances.get(&function.instance)
                            .and_then(|item| item.mutable_parameters.get(index)) == Some(&true);
                        if has_entry_back_edge || entry.parameters.get(index) != Some(&receiver) || (writable && !mut_entry) {
                            return Err(invalid());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(operations)
}
