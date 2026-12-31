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
    Record { layout: LayoutId, has_references: bool },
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
        Ok(record_value_layout(ctx, ty, utf8).map(|(layout, has_references)| Self::Record { layout, has_references })
            .or_else(|| sum_element(ctx, ty, utf8).map(|(nominal, has_references)| Self::Sum { nominal, has_references })))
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
    let selected = linked.closed_host_representations.get(&ty).copied().unwrap_or(ty);
    ctx.has_declared_array_reference(ty) || (
        linked.nominal_instances.values().any(|item| item.ty == selected && item.semantics == NominalValueSemantics::Reference)
        && ctx.layout_for_type(ty).and_then(|id| ctx.aggregate_layouts().layout(id))
            .is_some_and(|layout| layout.storage == StorageKind::Reference)
    )
}

fn record_value_layout(ctx: &LaneContext<'_>, ty: TypeId, utf8: Option<LayoutId>) -> Option<(LayoutId, bool)> {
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
    Some((layout, has_references))
}

fn sum_element(ctx: &LaneContext<'_>, ty: TypeId, utf8: Option<LayoutId>) -> Option<(NominalInstanceId, bool)> {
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
    Some((id, has_references))
}
