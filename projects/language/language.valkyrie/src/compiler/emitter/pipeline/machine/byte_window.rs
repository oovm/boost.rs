//! Win64 guest access to a rooted, sealed host input window.

use std::collections::BTreeMap;

use compiler_types::{ItemInstanceId, StorageKind, TypeId};

use super::super::lane::LaneContext;
use crate::compiler::valkyrie_mir::{ValkyrieMirCallee, ValkyrieMirOperation};
use crate::compiler::valkyrie_mir::linked::NominalValueSemantics;
use crate::compiler::valkyrie_mir::types::SemanticType;

const ABI: &str = "readonly-byte-window/v0";

#[derive(Clone, Copy)]
pub(super) enum ReadOperation {
    Length,
    ReadByte,
}

pub(super) type VerifiedReads = BTreeMap<ItemInstanceId, ReadOperation>;

/// The constructor's first SSA parameter is the grant. The same nominal type
/// in another parameter, an ordinary allocation, or a field carries no grant.
/// A direct leaf read is the only use that consumes its representation. All
/// paths out of the guest therefore transfer ordinary managed values, not the
/// borrowed window or an address into it.
pub(super) fn verify_copy_input(ctx: &LaneContext<'_>, constructor: ItemInstanceId) -> Result<VerifiedReads, String> {
    let body = ctx.function(&constructor).ok_or("managed UTF-8 input constructor has no guest body")?;
    let &[(window, window_type)] = body.parameters.as_slice() else {
        return Err("managed UTF-8 input constructor requires one rooted byte window parameter".into());
    };
    if body.blocks.get(&body.entry).map(|entry| entry.parameters.as_slice()) != Some(&[(window, window_type)]) {
        return Err("managed UTF-8 input constructor entry does not carry the verified window parameter".into());
    }
    if !is_window_slot(ctx, window_type) {
        return Err("managed UTF-8 input constructor requires a nominal reference slot for its rooted byte window".into());
    }

    let mut reads = VerifiedReads::new();
    for (&instance, import) in ctx.imports() {
        if !import.links.iter().any(|link| link.matches_host_platform("runtime") && link.locator_segments().first().is_some_and(|abi| abi == ABI)) {
            continue;
        }
        let [link] = import.links.as_slice() else { return Err("a read-only byte window import must have exactly one binding".into()) };
        let signature = ctx.linked().imports.get(&import.index).ok_or("missing byte window read signature")?;
        let size = SemanticType::Integer64 { signed: false };
        let operation = match (link.locator_segments(), signature.parameter_types.as_slice(), &import.return_type) {
            ([_, role], [receiver], result) if role == "length" && *receiver == window_type && *result == size => ReadOperation::Length,
            ([_, role], [receiver, _], SemanticType::Integer8 { signed: false })
                if role == "read_byte" && *receiver == window_type && import.parameter_types.get(1) == Some(&size) => ReadOperation::ReadByte,
            _ => return Err(format!("invalid rooted byte window read signature: {link}")),
        };
        reads.insert(instance, operation);
    }

    let mut used_read = false;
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
                    ValkyrieMirOperation::LoadFunctionRef { instance: callee, .. } if reads.contains_key(callee) => {
                        return Err("a rooted byte window read cannot form an ordinary function value".into());
                    }
                    ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(callee), arguments } if reads.contains_key(callee) => {
                        let signature = &ctx.linked().imports[&ctx.imports()[callee].index];
                        if *instance != constructor || arguments.first() != Some(&window) || arguments.iter().skip(1).any(|value| *value == window)
                            || arguments.len() != signature.parameter_types.len()
                            || arguments.iter().zip(&signature.parameter_types).any(|(arg, ty)| function.value_types.get(arg) != Some(ty))
                            || instruction.results.len() != 1 || function.value_types.get(&instruction.results[0]) != Some(&signature.return_type)
                        {
                            return Err("byte window read requires the constructor's rooted input and the exact bound signature".into());
                        }
                        used_read = true;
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
    if !used_read { return Err("managed UTF-8 input constructor does not consume a verified rooted byte window".into()); }
    Ok(reads)
}

fn is_window_slot(ctx: &LaneContext<'_>, ty: TypeId) -> bool {
    ctx.linked().nominal_instances.values().any(|item| {
        item.ty == ty && item.semantics == NominalValueSemantics::Reference && item.fields.is_empty()
    }) && ctx.layout_for_type(ty).and_then(|id| ctx.aggregate_layouts().layout(id)).is_some_and(|layout| {
        layout.storage == StorageKind::Reference && layout.fields.is_empty()
    })
}
