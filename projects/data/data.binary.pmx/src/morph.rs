//! Morph records retained from the PMX and evaluated by weight.
//!
//! PMX morphs cover vertex, bone, UV, material, group, flip and impulse kinds.
//! This stage stores every morph's source entries, rejects a cycle in the
//! group nesting, and applies vertex morph offsets at weights 0 / 0.5 / 1.
//! Bone, UV, material, flip and impulse entries are retained as source data;
//! their parameter evaluation is reported as unevaluated rather than folded
//! into a fixed rule.
//!
//! A group morph references other morphs by source index; a cycle in those
//! references is a deterministic failure, so nesting can never loop at save
//! or re-open time.

use std::collections::BTreeSet;

use crate::error::{PmxError, PmxErrorCode};
use crate::resolve::find_cycle;

/// Which morph table a record belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MorphKind {
    /// Vertex position/normal offset morph.
    Vertex,
    /// Bone rotation/translation offset morph.
    Bone,
    /// UV offset morph.
    Uv,
    /// Material color/parameter morph.
    Material,
    /// Group morph that blends child morphs.
    Group,
    /// Flip morph (physics impulse record in the PMX table).
    Flip,
    /// Impulse morph.
    Impulse,
}

impl MorphKind {
    /// Decode the morph type byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Vertex),
            1 => Some(Self::Bone),
            2 => Some(Self::Uv),
            3 => Some(Self::Material),
            4 => Some(Self::Group),
            5 => Some(Self::Flip),
            6 => Some(Self::Impulse),
            _ => None,
        }
    }
}

/// One vertex morph entry: the source vertex index and its position offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VertexMorphEntry {
    /// Original PMX vertex index.
    pub vertex: u32,
    /// Position offset applied at morph weight one.
    pub offset: [f32; 3],
}

/// A retained morph record.
#[derive(Debug, Clone, PartialEq)]
pub struct MorphRecord {
    /// Original PMX morph index.
    pub source_index: u32,
    /// Morph display name.
    pub name: String,
    /// Which morph table this record belongs to.
    pub kind: MorphKind,
    /// Vertex position entries (empty for non-vertex morphs).
    pub vertex_entries: Vec<VertexMorphEntry>,
    /// Group morph child morph source indices; empty for non-group morphs.
    pub children: Vec<i64>,
    /// Base morph weight stored in the PMX.
    pub base_weight: f32,
}

impl MorphRecord {
    /// Whether this morph carries entries the current stage can evaluate.
    #[must_use]
    pub fn evaluable(&self) -> bool {
        matches!(self.kind, MorphKind::Vertex)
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
        let mut out = Vec::with_capacity(self.vertex_entries.len());
        for entry in &self.vertex_entries {
            let Some(rest_point) = rest.get(entry.vertex as usize).copied().flatten() else {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "morph targets a vertex that does not exist")
                    .at_segment("morph")
                    .at_index(self.source_index as i64)
                    .with_context("vertex", entry.vertex.to_string()));
            };
            let scaled = Self::scaled_offset(entry.offset, t);
            let point = [0, 1, 2].map(|axis| rest_point[axis] + scaled[axis]);
            if !point.iter().all(|value| value.is_finite()) {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "evaluated morph vertex is not finite")
                    .at_segment("morph")
                    .at_index(self.source_index as i64));
            }
            out.push((entry.vertex, point));
        }
        Ok(out)
    }
}

/// Validate group nesting: a group morph may reference another morph, but the
/// reference graph must stay acyclic. A cycle is refused before any morph is
/// applied.
///
/// `children` for morph `i` lists morph source indices it blends. The graph is
/// `child -> group`, so a cycle means the group references itself directly or
/// through nesting.
///
/// # Errors
/// A child index points outside the morph table, or the nesting contains a
/// cycle.
pub fn validate_group_graph(morphs: &[MorphRecord]) -> Result<(), PmxError> {
    let count = morphs.len();
    let nodes: Vec<String> = (0..count).map(|index| index.to_string()).collect();
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut seen: BTreeSet<(usize, usize)> = BTreeSet::new();
    for morph in morphs {
        if morph.kind != MorphKind::Group {
            continue;
        }
        for &child in &morph.children {
            if child < 0 || child as usize >= count {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "group morph references a morph outside the morph table")
                    .at_segment("morph")
                    .at_index(morph.source_index as i64)
                    .with_context("child", child.to_string()));
            }
            if seen.insert((morph.source_index as usize, child as usize)) {
                edges.push((morph.source_index as usize, child as usize));
            }
        }
    }
    find_cycle(&nodes, &edges).map_err(|cycle| {
        PmxError::fatal(PmxErrorCode::ReferenceCycle, format!("morph group nesting contains a cycle at {cycle:?}"))
            .at_segment("morph")
    })
}
