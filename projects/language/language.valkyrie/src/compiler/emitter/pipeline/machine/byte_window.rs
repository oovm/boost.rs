//! Win64 guest access to a rooted, sealed host input window.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use compiler_types::{ItemInstanceId, LayoutId, StorageKind, TypeId, semantic_ids::MirValueId};

use super::super::lane::LaneContext;
use crate::compiler::valkyrie_mir::{ValkyrieMirBlockId, ValkyrieMirCallee, ValkyrieMirFunction, ValkyrieMirOperation};
use crate::compiler::valkyrie_mir::linked::NominalValueSemantics;
use crate::compiler::valkyrie_mir::types::SemanticType;

const ABI: &str = "readonly-byte-window/v0";

#[derive(Clone, Copy)]
pub(super) enum WindowOperation {
    Length,
    ReadByte,
    CopyToFreshStorage(LayoutId),
    TransferToFreshStorage(LayoutId),
}

impl WindowOperation {
    pub(super) fn allocates(self) -> bool {
        matches!(self, Self::CopyToFreshStorage(_) | Self::TransferToFreshStorage(_))
    }
}

#[derive(Default)]
pub(super) struct VerifiedWindowOperations {
    imports: BTreeMap<ItemInstanceId, WindowOperation>,
    direct_borrows: BTreeMap<ItemInstanceId, MirValueId>,
}

impl VerifiedWindowOperations {
    pub(super) fn get(&self, import: &ItemInstanceId) -> Option<&WindowOperation> { self.imports.get(import) }

    pub(super) fn direct_borrow(&self, function: &ItemInstanceId) -> Option<MirValueId> {
        self.direct_borrows.get(function).copied()
    }
}

/// The constructor's first SSA parameter is the grant. The same nominal type
/// in another parameter, an ordinary allocation, or a field carries no grant.
/// A direct guest call may reborrow that exact SSA value into a read-only
/// entry parameter. Every incoming call to such a helper must carry the
/// grant, and neither the helper nor its input can escape as a value.
pub(super) fn verify_input_operations(ctx: &LaneContext<'_>, constructor: ItemInstanceId) -> Result<VerifiedWindowOperations, String> {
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

    let mut operations = VerifiedWindowOperations::default();
    for (&instance, import) in ctx.imports() {
        if !import.links.iter().any(|link| link.matches_host_platform("runtime") && link.locator_segments().first().is_some_and(|abi| abi == ABI)) {
            continue;
        }
        let [link] = import.links.as_slice() else { return Err("a read-only byte window import must have exactly one binding".into()) };
        let signature = ctx.linked().imports.get(&import.index).ok_or("missing byte window operation signature")?;
        let declaration = ctx.linked().item_instances.get(&instance).ok_or("missing byte window operation declaration")?;
        if declaration.mutable_parameters.first() != Some(&false) {
            return Err("a read-only byte window operation requires a read-only receiver".into());
        }
        let size = SemanticType::Integer64 { signed: false };
        let operation = match (link.locator_segments(), signature.parameter_types.as_slice(), &import.return_type) {
            ([_, role], [receiver], result) if role == "length" && *receiver == window_type && *result == size => WindowOperation::Length,
            ([_, role], [receiver, _], SemanticType::Integer8 { signed: false })
                if role == "read_byte" && *receiver == window_type && import.parameter_types.get(1) == Some(&size) => WindowOperation::ReadByte,
            ([_, role], [receiver, _, _], _) if matches!(role.as_str(), "copy_to_fresh_storage" | "transfer_to_fresh_storage") => {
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
                    return Err(format!("invalid rooted byte window operation signature: {link}: operation requires a fresh fixed byte holder; result={ty:?}, selected={selected:?}, layout={layout:?}, element={element:?}, carrier={}", import.return_type));
                };
                if role == "transfer_to_fresh_storage" {
                    WindowOperation::TransferToFreshStorage(holder_layout)
                } else {
                    WindowOperation::CopyToFreshStorage(holder_layout)
                }
            }
            _ => return Err(format!("invalid rooted byte window operation signature: {link}")),
        };
        operations.imports.insert(instance, operation);
    }

    let grant_at = |instance, index: usize| -> Result<MirValueId, String> {
        let helper = ctx.function(&instance).ok_or("missing guest byte window helper")?;
        let Some(&(value, ty)) = helper.parameters.get(index) else {
            return Err("missing byte window helper input parameter".into());
        };
        if ty != window_type || helper.blocks[&helper.entry].parameters.get(index) != Some(&(value, ty))
            || ctx.linked().item_instances[&instance].mutable_parameters.get(index) != Some(&false)
        {
            return Err("rooted byte window reborrow requires a read-only entry parameter of the same type".into());
        }
        if helper.blocks.values().any(|block| {
            let mut back_edge = false;
            block.terminator.visit_successors(|target| back_edge |= target == helper.entry);
            back_edge
        }) {
            return Err("rooted byte window grant entry cannot have a back edge".into());
        }
        Ok(value)
    };
    let mut grants = BTreeMap::from([(constructor, (0, grant_at(constructor, 0)?))]);
    let mut pending = VecDeque::from([constructor]);
    while let Some(caller) = pending.pop_front() {
        let (_, grant) = grants[&caller];
        let body = ctx.function(&caller).ok_or("missing guest byte window grant body")?;
        for instruction in body.blocks.values().flat_map(|block| &block.instructions) {
            let ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(callee), arguments } = &instruction.operation else { continue };
            let mut positions = arguments.iter().enumerate().filter_map(|(index, &value)| (value == grant).then_some(index));
            let Some(index) = positions.next() else { continue };
            if *callee == constructor || ctx.function(callee).is_none() { continue; }
            if positions.next().is_some() || ctx.fragment().export_names.contains_key(callee) || ctx.fragment().entry_operation == Some(*callee) {
                return Err("rooted byte window reborrow requires one grant to a private guest helper".into());
            }
            let next = (index, grant_at(*callee, index)?);
            match grants.entry(*callee) {
                std::collections::btree_map::Entry::Occupied(entry) if *entry.get() != next => {
                    return Err("byte window helper has inconsistent grant positions".into());
                }
                std::collections::btree_map::Entry::Occupied(_) => {}
                std::collections::btree_map::Entry::Vacant(entry) => { entry.insert(next); pending.push_back(*callee); }
            }
        }
    }

    let mut used_operation = false;
    for instance in ctx.reachable() {
        let function = ctx.function(instance).ok_or("missing reachable native guest body")?;
        let grant = grants.get(instance).map(|&(_, value)| value);
        for block in function.blocks.values() {
            for (index, instruction) in block.instructions.iter().enumerate() {
                let operation = &instruction.operation;
                match operation {
                    ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(callee), .. }
                    | ValkyrieMirOperation::LoadFunctionRef { instance: callee, .. } if *callee == constructor => {
                        return Err("ordinary guest code cannot call or capture the host byte window constructor".into());
                    }
                    ValkyrieMirOperation::LoadFunctionRef { instance: callee, .. } if grants.contains_key(callee) => {
                        return Err("a rooted byte window helper cannot form an ordinary function value".into());
                    }
                    ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(callee), arguments } if grants.contains_key(callee) => {
                        let (position, _) = grants[callee];
                        if grant.is_none() || arguments.get(position).copied() != grant
                            || arguments.iter().filter(|&&value| Some(value) == grant).count() != 1
                        {
                            return Err("byte window helper requires the caller's exact rooted input".into());
                        }
                        continue;
                    }
                    ValkyrieMirOperation::LoadFunctionRef { instance: callee, .. } if operations.get(callee).is_some() => {
                        return Err("a rooted byte window operation cannot form an ordinary function value".into());
                    }
                    ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(callee), arguments } if operations.get(callee).is_some() => {
                        let signature = &ctx.linked().imports[&ctx.imports()[callee].index];
                        if grant.is_none() || arguments.first().copied() != grant || arguments.iter().skip(1).any(|&value| Some(value) == grant)
                            || arguments.len() != signature.parameter_types.len()
                            || arguments.iter().zip(&signature.parameter_types).any(|(arg, ty)| function.value_types.get(arg) != Some(ty))
                            || instruction.results.len() != 1 || function.value_types.get(&instruction.results[0]) != Some(&signature.return_type)
                        {
                            return Err("byte window operation requires the constructor's rooted input and the exact bound signature".into());
                        }
                        if matches!(operations.get(callee), Some(WindowOperation::TransferToFreshStorage(_))) {
                            if *instance != constructor {
                                return Err("byte window transfer must consume the constructor's own input grant".into());
                            }
                            check_final_grant_use(function, block.id, index, arguments[0])?;
                        }
                        if matches!(operations.get(callee), Some(WindowOperation::Length | WindowOperation::ReadByte)) {
                            operations.direct_borrows.insert(*instance, grant.expect("checked byte window grant"));
                        }
                        used_operation = true;
                        continue;
                    }
                    _ => {}
                }
                if let Some(window) = grant {
                    let mut escaped = false;
                    operation.visit_inputs(|value| escaped |= value == window);
                    if escaped { return Err("rooted byte window cannot be stored, converted or passed to an ordinary operation".into()); }
                }
            }
            if let Some(window) = grant {
                let mut escaped = false;
                block.terminator.visit_inputs(|value| escaped |= value == window);
                if escaped { return Err("rooted byte window cannot escape through a terminator".into()); }
            }
        }
    }
    if !used_operation { return Err("managed UTF-8 input constructor does not consume a verified rooted byte window".into()); }
    Ok(operations)
}

/// The grant never enters a block parameter or an ordinary value under the
/// checks above. Use the CFG rather than textual order: a branch can end the
/// loan on either arm, while a loop can reenter a transfer or an earlier read.
fn check_final_grant_use(function: &ValkyrieMirFunction, origin: ValkyrieMirBlockId, index: usize, grant: MirValueId) -> Result<(), String> {
    let mut pending = vec![(origin, index + 1)];
    let mut checked = BTreeSet::new();
    while let Some((id, start)) = pending.pop() {
        if !checked.insert((id, start)) { continue; }
        let block = &function.blocks[&id];
        let mut reused = false;
        for instruction in &block.instructions[start..] {
            instruction.operation.visit_inputs(|argument| reused |= argument == grant);
        }
        block.terminator.visit_inputs(|argument| reused |= argument == grant);
        if reused {
            return Err("byte window transfer requires the final use of the input grant on every continuation".into());
        }
        block.terminator.visit_successors(|next| pending.push((next, 0)));
    }
    Ok(())
}

fn is_empty_reference_slot(ctx: &LaneContext<'_>, ty: TypeId) -> bool {
    ctx.linked().nominal_instances.values().any(|item| {
        item.ty == ty && item.semantics == NominalValueSemantics::Reference && item.fields.is_empty()
    }) && ctx.layout_for_type(ty).and_then(|id| ctx.aggregate_layouts().layout(id)).is_some_and(|layout| {
        layout.storage == StorageKind::Reference && layout.fields.is_empty()
    })
}
