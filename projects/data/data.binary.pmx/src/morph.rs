//! Morph records retained from the PMX and evaluated by weight.
//!
//! PMX morphs cover group, vertex, bone, UV, material, flip and impulse kinds.
//! This stage stores every morph's source entries, rejects a cycle in the group
//! nesting, and applies vertex morph offsets at weights 0 / 0.5 / 1. Bone, UV,
//! material, flip and impulse entries are retained as source data; their
//! parameter evaluation is reported as unevaluated rather than folded into a
//! fixed rule.
//!
//! A group morph references other morphs by source index; a cycle in those
//! references is a deterministic failure, so nesting can never loop at save
//! or re-open time.

use std::collections::BTreeSet;

use crate::error::{PmxError, PmxErrorCode};
use crate::resolve::find_cycle;
use crate::spec::MorphType;

/// One retained material morph entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaterialMorphEntry {
    /// Material index; `-1` means every material.
    pub material: i64,
    /// Mix method: 0 multiply, 1 add.
    pub mix: u8,
    /// Diffuse offset.
    pub diffuse: [f32; 4],
    /// Specular offset.
    pub specular: [f32; 3],
    /// Specular strength offset.
    pub specularity: f32,
    /// Ambient offset.
    pub ambient: [f32; 3],
    /// Outline color offset.
    pub edge_color: [f32; 4],
    /// Outline size offset.
    pub edge_size: f32,
    /// Main texture tint offset.
    pub texture_tint: [f32; 4],
    /// Environment texture tint offset.
    pub env_tint: [f32; 4],
    /// Toon texture tint offset.
    pub toon_tint: [f32; 4],
}

/// Material morph mix method: multiply the reference parameter by the offset.
pub const MATERIAL_MIX_MULTIPLY: u8 = 0;
/// Material morph mix method: add the scaled offset to the reference parameter.
pub const MATERIAL_MIX_ADD: u8 = 1;

/// Blend one scalar material channel at morph weight `t`.
///
/// - `MATERIAL_MIX_MULTIPLY`: the reference value interpolates from `base` to
///   `base * offset` as `t` goes from 0 to 1.
/// - `MATERIAL_MIX_ADD`: the reference value becomes `base + t * offset`.
///
/// An unknown mix byte is treated as additive (the PMX default) but a future
/// byte is not silently given a semantic special case; callers validate the
/// entry against the PMX layout first.
///
/// # Panics
/// `t` outside `[0, 1]` or a non-finite value is a caller error.
#[must_use]
pub fn blend_material_channel(base: f32, offset: f32, mix: u8, t: f32) -> f32 {
    assert!((0.0..=1.0).contains(&t), "morph weight must be in [0, 1]");
    assert!(base.is_finite() && offset.is_finite(), "material channels must be finite");
    match mix {
        MATERIAL_MIX_MULTIPLY => base * ((1.0 - t) + t * offset),
        _ => base + t * offset,
    }
}

/// Apply the diffuse four-channel offset of a material morph entry at weight `t`.
#[must_use]
pub fn blend_material_diffuse(base: [f32; 4], entry: &MaterialMorphEntry, t: f32) -> [f32; 4] {
    [0, 1, 2, 3].map(|axis| blend_material_channel(base[axis], entry.diffuse[axis], entry.mix, t))
}

/// One retained morph entry, typed by the morph kind.
#[derive(Debug, Clone, PartialEq)]
pub enum MorphEntry {
    /// Group / flip child morph reference with an influence share.
    Group {
        /// Child morph source index.
        child: i64,
        /// Influence share, 0..=1.
        influence: f32,
    },
    /// Vertex position offset.
    Vertex {
        /// Source vertex index.
        vertex: i64,
        /// Position offset applied at morph weight one.
        offset: [f32; 3],
    },
    /// Bone translation and rotation offset.
    Bone {
        /// Source bone index.
        bone: i64,
        /// Translation offset.
        translation: [f32; 3],
        /// Rotation quaternion offset.
        rotation: [f32; 4],
    },
    /// UV / additional UV offset.
    Uv {
        /// Source vertex index.
        vertex: i64,
        /// Four-channel offset.
        data: [f32; 4],
    },
    /// Material color/parameter offset.
    Material(MaterialMorphEntry),
    /// Impulse applied to a rigid body.
    Impulse {
        /// Source rigid body index.
        rigid: i64,
        /// Whether the impulse is expressed in local space.
        local: f32,
        /// Linear velocity impulse.
        velocity: [f32; 3],
        /// Angular torque impulse.
        torque: [f32; 3],
    },
}

/// A retained morph record.
#[derive(Debug, Clone, PartialEq)]
pub struct MorphRecord {
    /// Original PMX morph index.
    pub source_index: u32,
    /// Local-language display name.
    pub name_local: String,
    /// Universal-language display name.
    pub name_universal: String,
    /// Panel position byte retained from the PMX.
    pub panel: u8,
    /// Morph record type.
    pub kind: MorphType,
    /// Retained entries in file order.
    pub entries: Vec<MorphEntry>,
}

impl MorphRecord {
    /// Vertex-position entries, when this morph carries any.
    #[must_use]
    pub fn vertex_entries(&self) -> Vec<(i64, [f32; 3])> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                MorphEntry::Vertex { vertex, offset } => Some((*vertex, *offset)),
                _ => None,
            })
            .collect()
    }

    /// Whether this morph carries entries the current stage can evaluate.
    #[must_use]
    pub fn evaluable(&self) -> bool {
        matches!(self.kind, MorphType::Vertex)
    }

    /// Apply a vertex offset at morph weight `t` to one rest point.
    ///
    /// The offset scales linearly: weight 0 leaves the rest point, weight 1
    /// adds the full offset, weight 0.5 adds half.
    ///
    /// # Panics
    /// `t` outside `[0, 1]` is a caller error.
    #[must_use]
    pub fn scaled_offset(offset: [f32; 3], t: f32) -> [f32; 3] {
        assert!((0.0..=1.0).contains(&t), "morph weight must be in [0, 1]");
        [0, 1, 2].map(|axis| offset[axis] * t)
    }

    /// Compute the evaluated vertex positions at morph weight `t`.
    ///
    /// Returns one entry per retained vertex target, in source order.
    ///
    /// # Errors
    /// A non-finite offset, or an unknown vertex index the caller supplied.
    pub fn evaluate_vertices(&self, t: f32, rest: &[Option<[f32; 3]>]) -> Result<Vec<(u32, [f32; 3])>, PmxError> {
        let mut out = Vec::with_capacity(self.vertex_entries().len());
        for (vertex, offset) in self.vertex_entries() {
            let Some(rest_point) = rest.get(vertex as usize).copied().flatten() else {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "morph targets a vertex that does not exist")
                    .at_segment("morph")
                    .at_index(self.source_index as i64)
                    .with_context("vertex", vertex.to_string()));
            };
            let scaled = Self::scaled_offset(offset, t);
            let point = [0, 1, 2].map(|axis| rest_point[axis] + scaled[axis]);
            if !point.iter().all(|value| value.is_finite()) {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "evaluated morph vertex is not finite")
                    .at_segment("morph")
                    .at_index(self.source_index as i64));
            }
            out.push((vertex as u32, point));
        }
        Ok(out)
    }
}

/// Validate group/flip nesting: a morph may reference another morph, but the
/// reference graph must stay acyclic. A cycle is refused before any morph is
/// applied.
///
/// # Errors
/// A child index points outside the morph table, or the nesting contains a cycle.
pub fn validate_group_graph(morphs: &[MorphRecord]) -> Result<(), PmxError> {
    let count = morphs.len();
    let nodes: Vec<String> = (0..count).map(|index| index.to_string()).collect();
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut seen: BTreeSet<(usize, usize)> = BTreeSet::new();
    for morph in morphs {
        if !morph.kind.references_morph() {
            continue;
        }
        for entry in &morph.entries {
            let MorphEntry::Group { child, .. } = entry else { continue };
            if *child < 0 || *child as usize >= count {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "group morph references a morph outside the morph table")
                    .at_segment("morph")
                    .at_index(morph.source_index as i64)
                    .with_context("child", child.to_string()));
            }
            if seen.insert((morph.source_index as usize, *child as usize)) {
                edges.push((morph.source_index as usize, *child as usize));
            }
        }
    }
    find_cycle(&nodes, &edges).map_err(|cycle| {
        PmxError::fatal(PmxErrorCode::ReferenceCycle, format!("morph group nesting contains a cycle at {cycle:?}"))
            .at_segment("morph")
    })
}
