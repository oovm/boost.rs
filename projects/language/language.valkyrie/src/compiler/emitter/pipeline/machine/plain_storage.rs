//! Direct access to fixed, reference-free storage views in a selected heap.

use std::collections::BTreeMap;

use compiler_types::{ItemInstanceId, LayoutId, StorageKind, TypeId, semantic_ids::MirValueId};

use super::{super::lane::LaneContext, storage_element::Element};
use crate::compiler::valkyrie_mir::{ValkyrieMirCallee, ValkyrieMirOperation, linked::{CanonicalTypeKind, NominalValueSemantics}, types::SemanticType};

const ABI: &str = "fixed-plain-storage/v0";

#[derive(Clone, Copy)]
pub(super) enum Access {
    AllocateZeroed(LayoutId),
    AllocateFilled(LayoutId),
    Length,
    Load,
    Store,
    CopyDisjoint,
    CopyFromRawDisjoint,
    Win64WidePath(super::win64_import::WidePathCall),
}

impl Access {
    /// Both the holder index and the access grant for each bounded borrow.
    pub(super) fn borrows(self) -> &'static [(usize, bool)] {
        match self {
            Self::AllocateZeroed(_) | Self::AllocateFilled(_) => &[],
            Self::Length | Self::Load => &[(0, false)],
            Self::Win64WidePath(call) => call.borrows(),
            Self::Store | Self::CopyFromRawDisjoint => &[(0, true)],
            Self::CopyDisjoint => &[(0, true), (2, false)],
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
        matches!(self.access, Access::AllocateZeroed(_) | Access::AllocateFilled(_))
            || (matches!(self.access, Access::Load) && matches!(self.element, Element::Record { .. } | Element::Sum { .. }))
    }
}

pub(super) type VerifiedOperations = BTreeMap<ItemInstanceId, Operation>;

pub(super) fn fresh_holder_layout(ctx: &LaneContext<'_>, ty: TypeId) -> Option<LayoutId> {
    let selected = ctx.linked().closed_host_representations.get(&ty).copied().unwrap_or(ty);
    let layout = ctx.layout_for_type(ty)?;
    (ctx.linked().nominal_instances.values().any(|item| item.ty == selected && item.semantics == NominalValueSemantics::Reference && item.fields.is_empty())
        && ctx.aggregate_layouts().layout(layout).is_some_and(|shape| shape.storage == StorageKind::Reference && shape.fields.is_empty()))
        .then_some(layout)
}

/// A view's single closed type argument identifies its element. The runtime
/// additionally checks the actual fixed view, extent and write grant when it
/// issues the borrow; a matching width alone is never a type proof.
pub(super) fn element(ctx: &LaneContext<'_>, view: TypeId) -> Option<TypeId> {
    let selected = ctx.linked().closed_host_representations.get(&view).copied().unwrap_or(view);
    let element = match &ctx.linked().types.get(&view)?.kind {
        CanonicalTypeKind::Nominal { arguments, .. } => {
            let [element] = arguments.as_slice() else { return None };
            *element
        }
        CanonicalTypeKind::Array { element, length: None } if selected != view => *element,
        _ => return None,
    };
    if !ctx.linked().nominal_instances.values().any(|item| item.ty == selected && item.semantics == NominalValueSemantics::Reference)
        || ctx.aggregate_layouts().layout(ctx.layout_for_type(view)?)?.storage != StorageKind::Reference
    {
        return None;
    }
    Some(element)
}

/// Verify types and uses before lowering. Keeping the exact entry SSA holder
/// in each access is what makes the cached address live across safepoints:
/// ordinary SSA liveness will publish the holder until its last access. The
/// address and length never enter guest SSA and cannot be saved or returned.
pub(super) fn verify(ctx: &LaneContext<'_>, utf8: Option<LayoutId>) -> Result<VerifiedOperations, String> {
    let mut operations = VerifiedOperations::new();
    let mut unclassified = BTreeMap::new();
    let size = SemanticType::Integer64 { signed: false };
    for (&instance, import) in ctx.imports() {
        if !import.links.iter().any(|link| link.matches_host_platform("runtime")
            && link.locator_segments().first().is_some_and(|abi| abi == ABI || abi == super::win64_import::WINDOW_ABI)) {
            continue;
        }
        let [link] = import.links.as_slice() else { return Err("a fixed storage operation must have exactly one binding".into()) };
        let invalid = || format!("invalid fixed storage operation signature: {link}");
        let signature = ctx.linked().imports.get(&import.index).ok_or_else(invalid)?;
        let modes = &ctx.linked().item_instances.get(&instance).ok_or_else(invalid)?.mutable_parameters;
        let (receiver, rest) = signature.parameter_types.split_first().ok_or_else(invalid)?;
        let allocate = matches!(link.locator_segments(), [_, role] if matches!(role.as_str(), "allocate_zeroed" | "allocate_filled"));
        let view = if allocate { signature.return_type } else { *receiver };
        let element = element(ctx, view).ok_or_else(|| format!("{}, {view:?} has no closed storage element", invalid()))?;
        let Some(plan @ (Element::Scalar { .. } | Element::Record { has_references: false, .. } | Element::Sum { has_references: false, .. })) =
            Element::classify(ctx, element, utf8)?
        else {
            let entry = unclassified.entry(element).or_insert((ctx.lower_type(element)?, 0usize));
            entry.1 += 1;
            continue;
        };
        let access = match (link.locator_segments(), rest, &import.return_type) {
            ([abi, role], _, result) if abi == super::win64_import::WINDOW_ABI => {
                use super::win64_import::WidePathCall;
                let call = WidePathCall::bind(role).ok_or_else(invalid)?;
                let signed = matches!(call, WidePathCall::DeleteFile);
                if rest.len() + 1 != call.borrows().len() || rest.iter().any(|ty| ty != receiver)
                    || modes.len() != call.borrows().len() || modes.iter().any(|mode| *mode)
                    || *result != (SemanticType::Integer32 { signed })
                    || ctx.lower_type(element)? != (SemanticType::Integer16 { signed: false })
                {
                    return Err(invalid());
                }
                Access::Win64WidePath(call)
            }
            ([abi, _], _, _) if abi != ABI => return Err(invalid()),
            ([_, role], [], _) if role == "allocate_zeroed" && import.parameter_types[0] == size
                && modes.as_slice() == [false] && matches!(plan, Element::Scalar { .. }) =>
                Access::AllocateZeroed(fresh_holder_layout(ctx, view).ok_or_else(invalid)?),
            ([_, role], [initial], _) if role == "allocate_filled" && import.parameter_types[0] == size
                && *initial == element && modes.as_slice() == [false, false] && matches!(plan, Element::Record { .. } | Element::Sum { .. }) =>
                Access::AllocateFilled(fresh_holder_layout(ctx, view).ok_or_else(invalid)?),
            ([_, role], [], ty) if role == "length" && *ty == size => Access::Length,
            ([_, role], [_], _) if role == "load" && import.parameter_types[1] == size && signature.return_type == element => Access::Load,
            ([_, role], [_, value], SemanticType::Unit) if role == "store" && import.parameter_types[1] == size && *value == element
                && modes.as_slice() == [true, false, false] => Access::Store,
            ([_, role], [_, source, _, _], SemanticType::Unit) if role == "copy_disjoint" && source == receiver
                && [1, 3, 4].into_iter().all(|index| import.parameter_types.get(index) == Some(&size))
                && modes.as_slice() == [true, false, false, false, false] => Access::CopyDisjoint,
            ([_, role], [_, source, _], SemanticType::Unit) if role == "copy_from_raw_disjoint" && matches!(plan, Element::Scalar { .. })
                && [1, 3].into_iter().all(|index| import.parameter_types.get(index) == Some(&size))
                && matches!(ctx.linked().types.get(source).map(|record| &record.kind),
                    Some(CanonicalTypeKind::RawPointer { mutable: false, pointee }) if *pointee == element)
                && modes.as_slice() == [true, false, false, false] => Access::CopyFromRawDisjoint,
            _ => return Err(invalid()),
        };
        operations.insert(instance, Operation { access, element: plan });
    }
    if !unclassified.is_empty() {
        let report = unclassified.into_iter().map(|(ty, (carrier, operations))|
            format!("{ty:?} ({carrier}): {operations} fixed storage operation(s)")
        ).collect::<Vec<_>>().join("; ");
        return Err(format!("fixed storage has no reference-free element binding for: {report}"));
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
        for block in function.blocks.values() {
            for instruction in &block.instructions {
                match &instruction.operation {
                    ValkyrieMirOperation::LoadFunctionRef { instance, .. } if operations.contains_key(instance) => {
                        return Err("a fixed storage operation cannot form an ordinary function value".into());
                    }
                    ValkyrieMirOperation::Invoke { callee: ValkyrieMirCallee::Item(instance), arguments } if operations.contains_key(instance) => {
                        let signature = &ctx.linked().imports[&ctx.imports()[instance].index];
                        let input_type = |value: &MirValueId| function.value_types.get(value);
                        let access = operations[instance].access;
                        let result_ok = match (access, instruction.results.as_slice()) {
                            (Access::Store | Access::CopyDisjoint | Access::CopyFromRawDisjoint, []) => true,
                            (Access::AllocateZeroed(_) | Access::AllocateFilled(_) | Access::Load | Access::Length | Access::Win64WidePath(_), [result]) => input_type(result) == Some(&signature.return_type),
                            _ => false,
                        };
                        if arguments.len() != signature.parameter_types.len()
                            || arguments.iter().zip(&signature.parameter_types).any(|(arg, ty)| input_type(arg) != Some(ty))
                            || !result_ok
                        {
                            return Err(format!("fixed storage access requires the exact entry view and bound signature: operation={instance:?}, function={}",
                                ctx.view(&function.instance).map_or("<unknown>", |view| view.symbol.as_str())));
                        }
                        for &(index, writable) in access.borrows() {
                            let receiver = (arguments[index], signature.parameter_types[index]);
                            let Some(parameter_index) = function.parameters.iter().position(|parameter| *parameter == receiver) else {
                                return Err(format!("fixed storage access requires the exact entry view and bound signature: operation={instance:?}, function={}",
                                    ctx.view(&function.instance).map_or("<unknown>", |view| view.symbol.as_str())));
                            };
                            if has_entry_back_edge || !entry.parameters.contains(&receiver) {
                                return Err(format!("fixed storage access requires the exact entry view and bound signature: operation={instance:?}, function={}",
                                    ctx.view(&function.instance).map_or("<unknown>", |view| view.symbol.as_str())));
                            }
                            if writable && ctx.linked().item_instances[&function.instance].mutable_parameters.get(parameter_index) != Some(&true) {
                                return Err(format!("fixed storage write requires a mutable entry view: function={}",
                                    ctx.view(&function.instance).map_or("<unknown>", |view| view.symbol.as_str())));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(operations)
}
