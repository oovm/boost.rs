//! Win64 storage facts for a closed element in the selected tracing domain.
//!
//! The physical value copied into a slot is distinct from any SSA box that
//! carries it. Access bindings may further restrict which shapes they accept.

use compiler_emitter::emitter_backend_machine::{ResolvedLayoutPlan, SUM_CARRIER_BYTES};
use compiler_types::{LayoutId, NominalInstanceId, StorageKind, TypeId};

use super::super::lane::LaneContext;
use crate::compiler::valkyrie_mir::{linked::{CanonicalTypeKind, NominalValueSemantics}, types::SemanticType};

#[derive(Clone, Copy)]
pub(super) enum Element {
    Scalar { width: u8, signed: bool },
    RawPointer,
    Reference,
    Record { ty: TypeId, layout: LayoutId, has_references: bool },
    Sum { nominal: NominalInstanceId, has_references: bool },
}

impl Element {
    pub(super) fn physical_extent(self, layouts: &ResolvedLayoutPlan) -> Result<(u32, u32), String> {
        match self {
            Self::Scalar { width, .. } => Ok((u32::from(width), u32::from(width))),
            Self::Reference | Self::RawPointer => Ok((8, 8)),
            Self::Record { layout, .. } => {
                let layout = layouts.layout(layout).ok_or_else(|| format!("storage element lacks physical layout {layout:?}"))?;
                Ok((layout.size, layout.align))
            }
            Self::Sum { .. } => Ok((SUM_CARRIER_BYTES as u32, 8)),
        }
    }

    pub(super) fn classify(ctx: &LaneContext<'_>, ty: TypeId, utf8: Option<LayoutId>) -> Result<Option<Self>, String> {
        let carrier = ctx.lower_type(ty)?;
        if let Some((width, signed)) = super::operator::scalar_memory_shape(&carrier) {
            return Ok(Some(Self::Scalar { width, signed }));
        }
        if is_reference_element(ctx, ty, utf8) {
            return Ok(Some(Self::Reference));
        }
        if matches!(carrier, SemanticType::RawPointer { .. }) {
            return Ok(Some(Self::RawPointer));
        }
        aggregate_element(ctx, ty, utf8, &mut Vec::new())
    }

    pub(super) fn is_value_box(self) -> bool {
        matches!(self, Self::Record { .. } | Self::Sum { .. })
    }
}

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
    ctx.has_object_reference(ty)
}

pub(super) fn record_members(ctx: &LaneContext<'_>, ty: TypeId, layout: LayoutId) -> Result<Vec<TypeId>, String> {
    let linked = ctx.linked();
    let selected = linked.closed_host_representations.get(&ty).copied().unwrap_or(ty);
    let invalid = || format!("missing closed value members for {} ({ty:?}, {layout:?})", describe(ctx, ty));
    let shape = ctx.aggregate_layouts().layout(layout).ok_or_else(invalid)?;
    if shape.storage != StorageKind::Value { return Err(invalid()); }
    let members = match linked.types.get(&selected).map(|row| &row.kind) {
        Some(CanonicalTypeKind::Tuple(items)) => items.clone(),
        Some(CanonicalTypeKind::LabeledTuple { fields }) => fields.iter().map(|(_, ty)| *ty).collect(),
        _ => {
            let record = linked.nominal_instances.values().find(|item| item.ty == selected && item.semantics == NominalValueSemantics::Value).ok_or_else(invalid)?;
            if shape.fields.len() != record.fields.len() { return Err(invalid()); }
            (0..shape.fields.len()).map(|i| {
                ctx.field_type_for_layout_slot(layout, i as u32).ok_or_else(invalid)
            }).collect::<Result<Vec<_>, _>>()?
        }
    };
    if members.len() != shape.fields.len() { return Err(invalid()); }
    Ok(members)
}

pub(super) fn describe(ctx: &LaneContext<'_>, ty: TypeId) -> String {
    let display = |id| ctx.lower_type(id).map_or_else(|_| format!("{id:?}"), |ty| ty.to_string());
    match ctx.linked().types.get(&ty).map(|row| &row.kind) {
        Some(CanonicalTypeKind::Nominal { arguments, .. }) if !arguments.is_empty() => {
            let args = arguments.iter().map(|&arg| format!("{arg:?}: {}", display(arg))).collect::<Vec<_>>().join(", ");
            format!("{} [{args}]", display(ty))
        }
        _ => display(ty),
    }
}

// Box edges belong to the machine trace graph, even for a language value
// whose recursively contained fields have no reference identity. Only
// reference values themselves can be copied by sharing those edges.
fn member_has_edge(ctx: &LaneContext<'_>, ty: TypeId, utf8: Option<LayoutId>, active: &mut Vec<TypeId>) -> Result<bool, String> {
    if is_reference_element(ctx, ty, utf8) { return Ok(true); }
    let carrier = ctx.lower_type(ty)?;
    if super::operator::scalar_memory_shape(&carrier).is_some() || matches!(carrier, SemanticType::RawPointer { .. }) {
        return Ok(false);
    }
    if aggregate_element(ctx, ty, utf8, active)?.is_some() { return Ok(true); }
    Err(format!("unsupported storage member {ty:?} ({})", describe(ctx, ty)))
}

pub(super) fn sum_members<'a>(ctx: &'a LaneContext<'_>, id: NominalInstanceId) -> impl Iterator<Item = (u32, TypeId)> + 'a {
    ctx.sum_representations()[&id].variants.values().filter_map(|variant| variant.payload_type.map(|ty| (variant.tag, ty)))
}

fn aggregate_element(ctx: &LaneContext<'_>, ty: TypeId, utf8: Option<LayoutId>, active: &mut Vec<TypeId>) -> Result<Option<Element>, String> {
    if active.contains(&ty) { return Err(format!("cyclic storage value {ty:?} ({})", describe(ctx, ty))); }
    active.push(ty);
    let result = (|| {
        let linked = ctx.linked();
        let selected = linked.closed_host_representations.get(&ty).copied().unwrap_or(ty);
        if selected == ty && let Some((&id, sum)) = ctx.sum_representations().iter()
            .find(|(id, _)| linked.nominal_instances.get(id).is_some_and(|item| item.ty == ty && item.semantics == NominalValueSemantics::Value))
        {
            let mut has_references = false;
            for (&variant_id, variant) in &sum.variants {
                if let Some(payload) = variant.payload_type {
                    has_references |= member_has_edge(ctx, payload, utf8, active)
                        .map_err(|reason| format!("variant {variant_id:?} payload: {reason}"))?;
                }
            }
            return Ok(Some(Element::Sum { nominal: id, has_references }));
        }
        let Some(layout) = ctx.layout_for_type(ty) else { return Ok(None) };
        let mut has_references = false;
        for (slot, member) in record_members(ctx, ty, layout)?.into_iter().enumerate() {
            has_references |= member_has_edge(ctx, member, utf8, active)
                .map_err(|reason| format!("{layout:?} field {slot}: {reason}"))?;
        }
        Ok(Some(Element::Record { ty, layout, has_references }))
    })();
    active.pop();
    result
}
