//! Win64 guest access to a rooted, sealed host input window.

use std::collections::BTreeMap;

use compiler_types::{ItemInstanceId, LayoutId, StorageKind, TypeId};

use super::super::lane::LaneContext;
use crate::compiler::valkyrie_mir::{ValkyrieMirCallee, ValkyrieMirOperation};
use crate::compiler::valkyrie_mir::linked::NominalValueSemantics;
use crate::compiler::valkyrie_mir::types::SemanticType;

const ABI: &str = "readonly-byte-window/v0";

#[derive(Clone, Copy)]
pub(super) enum WindowOperation {
    Length,
    ReadByte,
    CopyToFreshStorage(LayoutId),
}

impl WindowOperation {
    pub(super) fn allocates(self) -> bool {
        matches!(self, Self::CopyToFreshStorage(_))
    }
}

pub(super) type VerifiedWindowOperations = BTreeMap<ItemInstanceId, WindowOperation>;

/// The constructor's first SSA parameter is the grant. The same nominal type
/// in another parameter, an ordinary allocation, or a field carries no grant.
/// Leaf operations read or copy its bytes. The copy creates its own holder,
/// so the caller cannot attach bytes to an already published object.
pub(super) fn verify_copy_input(ctx: &LaneContext<'_>, constructor: ItemInstanceId) -> Result<VerifiedWindowOperations, String> {
    let body = ctx.function(&constructor).ok_or("managed UTF-8 input constructor has no guest body")?;
    let &[(window, window_type)] = body.parameters.as_slice() else {
        return Err("managed UTF-8 input constructor requires one rooted byte window parameter".into());
    };
    if body.blocks.get(&body.entry).map(|entry| entry.parameters.as_slice()) != Some(&[(window, window_type)]) {
        return Err("managed UTF-8 input constructor entry does not carry the verified window parameter".into());
    }
    if !is_empty_reference_slot(ctx, window_type) {
        return Err("managed UTF-8 input constructor requires a nominal reference slot for its rooted byte window".into());
    }

    let mut operations = VerifiedWindowOperations::new();
    for (&instance, import) in ctx.imports() {
        if !import.links.iter().any(|link| link.matches_host_platform("runtime") && link.locator_segments().first().is_some_and(|abi| abi == ABI)) {
            continue;
        }
        let [link] = import.links.as_slice() else { return Err("a read-only byte window import must have exactly one binding".into()) };
        let signature = ctx.linked().imports.get(&import.index).ok_or("missing byte window operation signature")?;
        let size = SemanticType::Integer64 { signed: false };
        let operation = match (link.locator_segments(), signature.parameter_types.as_slice(), &import.return_type) {
            ([_, role], [receiver], result) if role == "length" && *receiver == window_type && *result == size => WindowOperation::Length,
            ([_, role], [receiver, _], SemanticType::Integer8 { signed: false })
                if role == "read_byte" && *receiver == window_type && import.parameter_types.get(1) == Some(&size) => WindowOperation::ReadByte,
            ([_, role], [receiver, _, _], _) if role == "copy_to_fresh_storage" => {
                if *receiver != window_type || import.parameter_types.get(1..) != Some(&[size.clone(), size]) || signature.return_type == window_type {
                    return Err(format!("invalid rooted byte window operation signature: {link}"));
                }
                let ty = signature.return_type;
                let selected = ctx.linked().closed_host_representations.get(&ty).copied();
                let layout = ctx.layout_for_type(ty);
                let element = super::plain_storage::element(ctx, ty);
                let supported = super::plain_storage::fresh_holder_layout(ctx, ty).filter(|layout| {
                    matches!(&import.return_type, SemanticType::Nominal { layout: bound, .. } if layout == bound)
                        && element.is_some_and(|element| ctx.lower_type(element).ok() == Some(SemanticType::Integer8 { signed: false }))
                });
                let Some(holder_layout) = supported else {
                    return Err(format!("invalid rooted byte window operation signature: {link}: copy requires a fresh fixed byte holder; result={ty:?}, selected={selected:?}, layout={layout:?}, element={element:?}, carrier={}", import.return_type));
                };
                WindowOperation::CopyToFreshStorage(holder_layout)
            }
            _ => return Err(format!("invalid rooted byte window operation signature: {link}")),
        };
        operations.insert(instance, operation);
    }

    let mut used_operation = false;
    for instance in ctx.reachable() {
        let function = ctx.function(instance).ok_or("missing reachable native guest body")?;
        for block in function.blocks.values() {
            for instruction in &block.instructions {
                let operation = &instruction.operation;
                match operation {
                    ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(callee), .. }
                    | ValkyrieMirOperation::LoadFunctionRef { instance: callee, .. } if *callee == constructor => {
                        return Err("ordinary guest code cannot call or capture the host byte window constructor".into());
                    }
                    ValkyrieMirOperation::LoadFunctionRef { instance: callee, .. } if operations.contains_key(callee) => {
                        return Err("a rooted byte window operation cannot form an ordinary function value".into());
                    }
                    ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(callee), arguments } if operations.contains_key(callee) => {
                        let signature = &ctx.linked().imports[&ctx.imports()[callee].index];
                        if *instance != constructor || arguments.first() != Some(&window) || arguments.iter().skip(1).any(|value| *value == window)
                            || arguments.len() != signature.parameter_types.len()
                            || arguments.iter().zip(&signature.parameter_types).any(|(arg, ty)| function.value_types.get(arg) != Some(ty))
                            || instruction.results.len() != 1 || function.value_types.get(&instruction.results[0]) != Some(&signature.return_type)
                        {
                            return Err("byte window operation requires the constructor's rooted input and the exact bound signature".into());
                        }
                        used_operation = true;
                        continue;
                    }
                    _ => {}
                }
                if *instance == constructor {
                    let mut escaped = false;
                    operation.visit_inputs(|value| escaped |= value == window);
                    if escaped { return Err("rooted byte window cannot be stored, converted or passed to an ordinary operation".into()); }
                }
            }
            if *instance == constructor {
                let mut escaped = false;
                block.terminator.visit_inputs(|value| escaped |= value == window);
                if escaped { return Err("rooted byte window cannot escape through a terminator".into()); }
            }
        }
    }
    if !used_operation { return Err("managed UTF-8 input constructor does not consume a verified rooted byte window".into()); }
    Ok(operations)
}

fn is_empty_reference_slot(ctx: &LaneContext<'_>, ty: TypeId) -> bool {
    ctx.linked().nominal_instances.values().any(|item| {
        item.ty == ty && item.semantics == NominalValueSemantics::Reference && item.fields.is_empty()
    }) && ctx.layout_for_type(ty).and_then(|id| ctx.aggregate_layouts().layout(id)).is_some_and(|layout| {
        layout.storage == StorageKind::Reference && layout.fields.is_empty()
    })
}
