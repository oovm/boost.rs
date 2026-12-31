//! Checked access to reference and value slots in a selected Win64 tracing domain.
//!
//! A reservation owns a mutable visible range. Each retained view owns its
//! own range, so resizing the reservation never changes what a view traces.
//! Unlike a fixed plain view, neither a reservation nor a reference slot
//! grants direct native access to its backing address.

use std::collections::BTreeMap;

use compiler_types::{ItemInstanceId, LayoutId};

use super::{super::lane::LaneContext, plain_storage, storage_element::Element};
use crate::compiler::valkyrie_mir::{ValkyrieMirCallee, ValkyrieMirOperation, types::SemanticType};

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

impl Operation {
    pub(super) fn allocates(self) -> bool {
        matches!(self.access, Access::Reserve(_) | Access::View { .. })
            || (matches!(self.access, Access::Load) && !matches!(self.element, Element::Reference))
    }
}

pub(super) type VerifiedOperations = BTreeMap<ItemInstanceId, Operation>;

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
        let element_type = match (abi.as_str(), Element::classify(ctx, element, utf8)?) {
            (REFERENCE_ABI, Some(Element::Reference)) => Element::Reference,
            (VALUE_ABI, Some(plan @ (Element::Record { has_references: true, .. } | Element::Sum { has_references: true, .. }))) => plan,
            (VALUE_ABI, _) => return Err(format!("invalid value storage element {element:?}: requires a frozen record or sum with scalar and reference slots, at least one reference, and no boxed value slots")),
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
