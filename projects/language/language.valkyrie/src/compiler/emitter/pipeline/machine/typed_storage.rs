//! Checked access to reference slots in a selected Win64 tracing domain.
//!
//! A reservation owns a mutable visible range. Each retained view owns its
//! own range, so resizing the reservation never changes what a view traces.
//! Unlike a fixed plain view, neither a reservation nor a reference slot
//! grants direct native access to its backing address.

use std::collections::BTreeMap;

use compiler_types::{ItemInstanceId, LayoutId, StorageKind, TypeId};

use super::{super::lane::LaneContext, plain_storage};
use crate::compiler::valkyrie_mir::{ValkyrieMirCallee, ValkyrieMirOperation, linked::{CanonicalTypeKind, NominalValueSemantics}, types::SemanticType};

const ABI: &str = "reference-storage/v0";

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Reserve(LayoutId),
    View { layout: LayoutId, writable: bool },
    Truncate,
    Load,
    Replace,
    Append,
}

impl Operation {
    pub(super) fn allocates(self) -> bool { matches!(self, Self::Reserve(_) | Self::View { .. }) }

    fn receiver_access(self) -> Option<bool> {
        match self {
            Self::Reserve(_) => None,
            Self::View { writable, .. } => Some(writable),
            Self::Load => Some(false),
            Self::Truncate | Self::Replace | Self::Append => Some(true),
        }
    }
}

pub(super) type VerifiedOperations = BTreeMap<ItemInstanceId, Operation>;

fn is_reference_element(ctx: &LaneContext<'_>, ty: TypeId) -> bool {
    // A word with language reference identity is already the complete slot
    // representation. Boxed value records need separate copy semantics and
    // must not be admitted simply because their SSA carrier is also a word.
    let linked = ctx.linked();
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

pub(super) fn verify(ctx: &LaneContext<'_>) -> Result<VerifiedOperations, String> {
    let mut operations = VerifiedOperations::new();
    let size = SemanticType::Integer64 { signed: false };
    for (&instance, import) in ctx.imports() {
        let matches_abi = |link: &compiler_types::ExternalImportLink| {
            link.matches_host_platform("runtime") && link.locator_segments().first().is_some_and(|abi| abi == ABI)
        };
        if !import.links.iter().any(matches_abi) { continue; }
        let [link] = import.links.as_slice() else { return Err("a reference storage operation requires exactly one binding".into()) };
        let invalid = || format!("invalid reference storage operation signature: {link}");
        let [_, role] = link.locator_segments() else { return Err(invalid()) };
        let signature = ctx.linked().imports.get(&import.index).ok_or_else(invalid)?;
        let modes = &ctx.linked().item_instances.get(&instance).ok_or_else(invalid)?.mutable_parameters;
        let params = signature.parameter_types.as_slice();
        let holder = if role == "reserve" { signature.return_type } else { *params.first().ok_or_else(invalid)? };
        let layout = plain_storage::fresh_holder_layout(ctx, holder).ok_or_else(invalid)?;
        let element = plain_storage::element(ctx, holder).filter(|ty| is_reference_element(ctx, *ty)).ok_or_else(invalid)?;
        let argument_is_size = |index| import.parameter_types.get(index) == Some(&size);
        let unit = import.return_type == SemanticType::Unit;
        let operation = match (role.as_str(), params, modes.as_slice()) {
            ("reserve", [_], [false]) if argument_is_size(0) => Operation::Reserve(layout),
            ("view" | "view_mut", [_, _, _], [writable, false, false])
                if *writable == (role == "view_mut") && argument_is_size(1) && argument_is_size(2)
                    && plain_storage::element(ctx, signature.return_type) == Some(element) =>
            {
                Operation::View { layout: plain_storage::fresh_holder_layout(ctx, signature.return_type).ok_or_else(invalid)?, writable: *writable }
            }
            ("truncate", [_, _], [true, false]) if unit && argument_is_size(1) => Operation::Truncate,
            ("load", [_, _], [false, false]) if argument_is_size(1) && signature.return_type == element => Operation::Load,
            ("replace" | "append", [_, _, value], [true, false, false]) if unit && argument_is_size(1) && *value == element =>
                if role == "append" { Operation::Append } else { Operation::Replace },
            _ => return Err(invalid()),
        };
        operations.insert(instance, operation);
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
                    let result_ok = match (operation, instruction.results.as_slice()) {
                        (Operation::Reserve(_) | Operation::View { .. } | Operation::Load, [value]) =>
                            function.value_types.get(value) == Some(&signature.return_type),
                        (Operation::Truncate | Operation::Replace | Operation::Append, []) => true,
                        _ => false,
                    };
                    let invalid = || format!("reference storage access requires the exact entry holder and permission: operation={instance:?}, function={:?}", function.instance);
                    if !result_ok || arguments.len() != signature.parameter_types.len()
                        || arguments.iter().zip(&signature.parameter_types).any(|(value, ty)| function.value_types.get(value) != Some(ty))
                    {
                        return Err(invalid());
                    }
                    if let Some(writable) = operation.receiver_access() {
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
