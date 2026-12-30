//! Legacy machine carrier used by the untracked array and host bridges.
//!
//! Its field convention is not a Valkyrie representation contract. Only a
//! consumer of this carrier can validate its shape. A traced delivery instead
//! needs a selected representation that provides lifetime and access facts.

use compiler_emitter::emitter_backend_machine::{ArrayObjectLayout, ResolvedLayoutPlan};
use compiler_types::LayoutId;

use super::super::lane::LaneContext;
use crate::compiler::valkyrie_mir::{linked::CanonicalPrimitiveType, types::SemanticType};

pub(super) fn object_layout(
    ctx: &LaneContext<'_>, layouts: &ResolvedLayoutPlan, array_layout: LayoutId, element_size: u64, alignment: u64,
) -> Result<ArrayObjectLayout, String> {
    let frozen = ctx.aggregate_layouts();
    let declared = frozen.layout(array_layout).ok_or_else(|| format!("missing frozen legacy array layout {array_layout:?}"))?;
    let [storage_field] = declared.fields.as_slice() else {
        return Err(format!("legacy machine array layout {array_layout:?} requires one storage field"));
    };
    let storage_layout = frozen.frozen_layout_id(&storage_field.ty).or_else(|| {
        let folds = ctx.linked().text_encoding_types.iter().filter_map(|(id, encoding)| {
            let spelling = ctx.linked().type_surface_spellings.get(id)?.to_string();
            match encoding {
                CanonicalPrimitiveType::Utf8 => Some((spelling, SemanticType::Utf8)),
                CanonicalPrimitiveType::Utf16 => Some((spelling, SemanticType::Utf16)),
                _ => None,
            }
        }).collect::<Vec<_>>();
        frozen.frozen_layout_id(&fold_text_surface_type(&storage_field.ty, &folds))
    }).ok_or_else(|| format!("legacy machine array storage field `{}` has no frozen layout", storage_field.ty))?;
    let array = layouts.layout(array_layout).ok_or_else(|| format!("missing physical legacy array layout {array_layout:?}"))?;
    let storage = layouts.layout(storage_layout).ok_or_else(|| format!("missing physical legacy storage layout {storage_layout:?}"))?;
    let [storage_field] = array.fields.as_slice() else { return Err("legacy machine array is missing its physical storage slot".into()) };
    let [base, capacity, stride, align] = storage.fields.as_slice() else {
        return Err(format!("legacy machine storage layout {storage_layout:?} requires four carrier slots"));
    };
    let offset = |offset| i32::try_from(offset).map_err(|_| "legacy machine array slot offset exceeds i32".to_string());
    let element_stride = i64::try_from(element_size).map_err(|_| "legacy machine array element stride exceeds i64")?;
    if element_stride == 0 { return Err("legacy machine array element stride is zero".into()); }
    Ok(ArrayObjectLayout {
        array_storage_offset: offset(storage_field.offset)?,
        storage_base_offset: offset(base.offset)?,
        storage_capacity_offset: offset(capacity.offset)?,
        storage_stride_offset: offset(stride.offset)?,
        storage_alignment_offset: offset(align.offset)?,
        array_object_bytes: i64::from(array.size),
        storage_object_bytes: i64::from(storage.size),
        element_stride,
        element_alignment: i64::try_from(alignment.max(1)).map_err(|_| "legacy machine array alignment exceeds i64")?,
    })
}

/// 将文本载体名义拼写按已冻结的文本编码身份折叠为编码基元，供布局索引查询
/// 归一化 `Storage<Utf8Text>` 等仍携带表面拼写的字段类型；不改写类型本身。
fn fold_text_surface_type(ty: &SemanticType, folds: &[(String, SemanticType)]) -> SemanticType {
    let fold = |spelling: &compiler_types::Identifier| {
        let text = spelling.to_string();
        folds.iter().find(|(candidate, _)| *candidate == text).map(|(_, folded)| folded.clone())
    };
    match ty {
        SemanticType::Named(name) => fold(name).unwrap_or_else(|| ty.clone()),
        SemanticType::Nominal { spelling, .. } => fold(spelling).unwrap_or_else(|| ty.clone()),
        SemanticType::Apply(base, arguments) => SemanticType::Apply(
            Box::new(fold_text_surface_type(base, folds)),
            arguments.iter().map(|argument| fold_text_surface_type(argument, folds)).collect(),
        ),
        SemanticType::Array(element) => SemanticType::Array(Box::new(fold_text_surface_type(element, folds))),
        SemanticType::Nullable(element) => SemanticType::Nullable(Box::new(fold_text_surface_type(element, folds))),
        SemanticType::Tuple(items) => SemanticType::Tuple(items.iter().map(|item| fold_text_surface_type(item, folds)).collect()),
        SemanticType::Union(items) => SemanticType::Union(items.iter().map(|item| fold_text_surface_type(item, folds)).collect()),
        SemanticType::FixedArray { element, length } => SemanticType::FixedArray {
            element: Box::new(fold_text_surface_type(element, folds)),
            length: *length,
        },
        other => other.clone(),
    }
}
