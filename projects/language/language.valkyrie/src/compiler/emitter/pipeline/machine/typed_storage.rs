//! Checked reservation and published ranges in a selected Win64 tracing domain.
//!
//! A reservation owns a mutable visible range. Each retained view owns its
//! own range, so resizing the reservation never changes what a view traces.
//! Unlike a fixed plain view, neither a reservation nor a reference slot
//! grants direct native access to its backing address.

use std::collections::BTreeMap;

use compiler_types::{ItemInstanceId, LayoutId};

use super::{super::lane::LaneContext, plain_storage, storage_element::Element};
use crate::compiler::valkyrie_mir::{ValkyrieMirCallee, ValkyrieMirOperation, types::SemanticType};

const ABI: &str = "typed-storage/v0";

#[derive(Clone, Copy)]
pub(super) enum Access {
    Reserve(LayoutId),
    View { layout: LayoutId, writable: bool },
    Truncate,
    Capacity,
    Length,
    Load { fixed: bool },
    Replace { fixed: bool },
    Append,
    AppendRange,
    Insert,
}

impl Access {
    fn receiver_access(self) -> Option<bool> {
        match self {
            Self::Reserve(_) => None,
            Self::View { writable, .. } => Some(writable),
            Self::Capacity | Self::Length | Self::Load { .. } => Some(false),
            Self::Truncate | Self::Replace { .. } | Self::Append | Self::AppendRange | Self::Insert => Some(true),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Operation {
    pub(super) access: Access,
    pub(super) element: Element,
}

impl Operation {
    pub(super) fn allocates(self) -> bool {
        matches!(self.access, Access::Reserve(_) | Access::View { .. })
            || (matches!(self.access, Access::Load { .. } | Access::Replace { .. } | Access::Append | Access::Insert) && self.element.is_value_box())
    }

    /// Only fixed holders can cache an address and bound across safepoints.
    /// The verifier below has already checked the equivalent entry SSA proof.
    pub(super) fn direct_window_access(self) -> Option<plain_storage::Operation> {
        let access = match self.access {
            Access::Load { fixed: true } => plain_storage::Access::Load,
            Access::Replace { fixed: true } => plain_storage::Access::Store,
            _ => return None,
        };
        let element = match self.element {
            Element::Scalar { .. } | Element::Record { has_references: false, .. } | Element::Sum { has_references: false, .. } => self.element,
            Element::RawPointer => Element::Scalar { width: 8, signed: false },
            _ => return None,
        };
        Some(plain_storage::Operation { access, element })
    }
}

pub(super) type VerifiedOperations = BTreeMap<ItemInstanceId, Operation>;

pub(super) fn verify(ctx: &LaneContext<'_>, utf8: Option<LayoutId>) -> Result<VerifiedOperations, String> {
    let mut operations = VerifiedOperations::new();
    let size = SemanticType::Integer64 { signed: false };
    for (&instance, import) in ctx.imports() {
        let matches_abi = |link: &compiler_types::ExternalImportLink| {
            link.matches_host_platform("runtime") && link.locator_segments().first().is_some_and(|abi| abi == ABI)
        };
        if !import.links.iter().any(matches_abi) { continue; }
        let [link] = import.links.as_slice() else { return Err("a reference storage operation requires exactly one binding".into()) };
        let invalid = || format!("invalid typed storage operation signature: {link}");
        let [_, role] = link.locator_segments() else { return Err(invalid()) };
        let signature = ctx.linked().imports.get(&import.index).ok_or_else(invalid)?;
        let modes = &ctx.linked().item_instances.get(&instance).ok_or_else(invalid)?.mutable_parameters;
        let params = signature.parameter_types.as_slice();
        let holder = if role == "reserve" { signature.return_type } else { *params.first().ok_or_else(invalid)? };
        let layout = plain_storage::fresh_holder_layout(ctx, holder).ok_or_else(invalid)?;
        let element = plain_storage::element(ctx, holder).ok_or_else(invalid)?;
        let unsupported = || format!("typed storage operation {link} has no closed physical plan for {element:?} ({})",
            super::storage_element::describe(ctx, element));
        let element_type = Element::classify(ctx, element, utf8).map_err(|reason| format!("{}: {reason}", unsupported()))?
            .ok_or_else(unsupported)?;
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
            ("length", [_], [false]) if import.return_type == size => Access::Length,
            ("truncate", [_, _], [true, false]) if unit && argument_is_size(1) => Access::Truncate,
            ("append_range", [_, _, source, _, _], [true, false, false, false, false])
                if unit && [1, 3, 4].into_iter().all(argument_is_size)
                    && plain_storage::fresh_holder_layout(ctx, *source).is_some()
                    && plain_storage::element(ctx, *source) == Some(element) => Access::AppendRange,
            ("insert", [_, _, _, value], [true, false, false, false])
                if unit && [1, 2].into_iter().all(argument_is_size) && *value == element => Access::Insert,
            ("load" | "load_view", [_, _], [false, false])
                if argument_is_size(1) && signature.return_type == element =>
                Access::Load { fixed: role == "load_view" },
            ("replace" | "replace_view" | "append", [_, _, value], [true, false, false])
                if unit && argument_is_size(1) && *value == element =>
                match role.as_str() {
                    "append" => Access::Append,
                    "replace_view" => Access::Replace { fixed: true },
                    _ => Access::Replace { fixed: false },
                },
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
                        (Access::Reserve(_) | Access::View { .. } | Access::Capacity | Access::Length | Access::Load { .. }, [value]) =>
                            function.value_types.get(value) == Some(&signature.return_type),
                        (Access::Truncate | Access::Replace { .. } | Access::Append | Access::AppendRange | Access::Insert, []) => true,
                        _ => false,
                    };
                    let invalid = || format!("reference storage access requires the exact entry holder and permission: operation={instance:?}, function={:?}", function.instance);
                    if !result_ok || arguments.len() != signature.parameter_types.len()
                        || arguments.iter().zip(&signature.parameter_types).any(|(value, ty)| function.value_types.get(value) != Some(ty))
                    {
                        return Err(invalid());
                    }
                    let mut receivers = [(0, operation.access.receiver_access()), (2, None)];
                    if matches!(operation.access, Access::AppendRange) { receivers[1].1 = Some(false); }
                    for (ordinal, access) in receivers {
                        let Some(writable) = access else { continue };
                        let receiver = (arguments[ordinal], signature.parameter_types[ordinal]);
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
