//! Shared Spine runtime model produced by JSON and `.skel` binary parsers.

use std::collections::BTreeMap;

/// Spine bone transform inherit mode, normalized from numeric or string forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoneTransformMode {
    Normal,
    OnlyTranslation,
    NoRotationOrReflection,
    NoScale,
    NoScaleOrReflection,
    Unknown(u8),
}

impl BoneTransformMode {
    pub fn from_index(index: u8) -> Self {
        match index {
            0 => Self::Normal,
            1 => Self::OnlyTranslation,
            2 => Self::NoRotationOrReflection,
            3 => Self::NoScale,
            4 => Self::NoScaleOrReflection,
            other => Self::Unknown(other),
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name.to_ascii_lowercase().replace(['_', '-', ' '], "").as_str() {
            "normal" => Self::Normal,
            "onlytranslation" => Self::OnlyTranslation,
            "norotationorreflection" => Self::NoRotationOrReflection,
            "noscale" => Self::NoScale,
            "noscaleorreflection" => Self::NoScaleOrReflection,
            _ => Self::Normal,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::OnlyTranslation => "onlyTranslation",
            Self::NoRotationOrReflection => "noRotationOrReflection",
            Self::NoScale => "noScale",
            Self::NoScaleOrReflection => "noScaleOrReflection",
            Self::Unknown(_) => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineBone {
    pub name: String,
    /// Index into `SpineSkeleton::bones`.
    pub parent: Option<usize>,
    pub length: f32,
    pub x: f32,
    pub y: f32,
    pub rotation: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub shear_x: f32,
    pub shear_y: f32,
    pub transform_mode: BoneTransformMode,
    pub skin_required: bool,
    /// RGBA8888 integer color when nonessential data is present.
    pub color: Option<u32>,
    /// 4.2+ inherit mode string when present (`normal`, `noRotationOrReflection`, ...).
    pub inherit_label: Option<String>,
    pub icon: Option<String>,
    pub visible: bool,
}

impl Default for SpineBone {
    fn default() -> Self {
        Self {
            name: String::new(),
            parent: None,
            length: 0.0,
            x: 0.0,
            y: 0.0,
            rotation: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            shear_x: 0.0,
            shear_y: 0.0,
            transform_mode: BoneTransformMode::Normal,
            skin_required: false,
            color: None,
            inherit_label: None,
            icon: None,
            visible: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineSlot {
    pub name: String,
    pub bone: usize,
    pub color: [f32; 4],
    pub dark_color: Option<[f32; 3]>,
    pub attachment: Option<String>,
    pub blend_mode: String,
    pub visible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpineSequence {
    pub count: usize,
    pub start: usize,
    pub digits: usize,
    pub setup_index: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineSequenceFrame {
    pub time: f32,
    pub mode: u32,
    pub index: i32,
    pub delay: f32,
}

/// Spine vertex storage in official internal layout.
///
/// Unweighted: `bones` is empty and `vertices` is `[x, y, ...]` of length `2 * vertex_count`.
/// Weighted: `bones` is flat `[count, boneIndex, ...]` per vertex and `vertices` is flat
/// `[x, y, weight, ...]` with 3 floats per influence.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpineVertices {
    pub vertex_count: usize,
    pub weighted: bool,
    pub bones: Vec<usize>,
    pub vertices: Vec<f32>,
}

impl SpineVertices {
    /// Unweighted local `(x, y)` positions; for weighted data this returns empty and callers
    /// should use `influence_positions` plus `bones` (or bind-pose world positions).
    pub fn unweighted_xy(&self) -> Vec<[f32; 2]> {
        if self.weighted {
            return Vec::new();
        }
        self.vertices.chunks_exact(2).map(|p| [p[0], p[1]]).collect()
    }

    /// Number of `(x, y)` pairs stored per frame in deform timelines.
    pub fn deform_pair_count(&self) -> usize {
        if self.weighted {
            self.vertices.len() / 3
        } else {
            self.vertex_count
        }
    }

    /// Base `(x, y)` local coordinates in deform-pair order (drops weights for weighted data).
    pub fn base_deform_xy(&self) -> Vec<f32> {
        if self.weighted {
            let mut out = Vec::with_capacity(self.vertices.len() / 3 * 2);
            for triple in self.vertices.chunks_exact(3) {
                out.push(triple[0]);
                out.push(triple[1]);
            }
            out
        } else {
            self.vertices.clone()
        }
    }

    /// Flattens one influence per entry as `(vertex_index, bone_index)` so deform pairs can
    /// be matched to vertices. Unweighted maps 1-to-1.
    pub fn pair_to_vertex_and_bone(&self) -> Vec<(usize, Option<usize>)> {
        if !self.weighted {
            return (0..self.vertex_count).map(|v| (v, None)).collect();
        }
        let mut out = Vec::new();
        let mut b = 0usize;
        for v in 0..self.vertex_count {
            let Some(&n) = self.bones.get(b) else { break };
            b += 1;
            for _ in 0..n {
                if let Some(&bone_idx) = self.bones.get(b) {
                    out.push((v, Some(bone_idx)));
                }
                b += 1;
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineMesh {
    pub name: String,
    pub path: String,
    pub color: [f32; 4],
    pub vertex_count: usize,
    pub uvs: Vec<f32>,
    pub triangles: Vec<u32>,
    pub hull_length: usize,
    pub vertices: SpineVertices,
    pub edges: Vec<u32>,
    pub width: f32,
    pub height: f32,
    pub sequence: Option<SpineSequence>,
    pub linked_parent: Option<String>,
    pub linked_skin: Option<String>,
    pub inherit_timelines: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SpineAttachment {
    Region {
        name: String,
        path: String,
        rotation: f32,
        x: f32,
        y: f32,
        scale_x: f32,
        scale_y: f32,
        width: f32,
        height: f32,
        color: [f32; 4],
        sequence: Option<SpineSequence>,
    },
    Mesh(SpineMesh),
    BoundingBox {
        name: String,
        vertices: SpineVertices,
        color: [f32; 4],
    },
    Path {
        name: String,
        closed: bool,
        constant_speed: bool,
        vertices: SpineVertices,
        lengths: Vec<f32>,
        color: [f32; 4],
    },
    Point {
        name: String,
        x: f32,
        y: f32,
        rotation: f32,
        color: [f32; 4],
    },
    Clipping {
        name: String,
        end_slot: Option<usize>,
        vertices: SpineVertices,
        color: [f32; 4],
    },
}

impl SpineAttachment {
    pub fn name(&self) -> &str {
        match self {
            Self::Region { name, .. }
            | Self::BoundingBox { name, .. }
            | Self::Path { name, .. }
            | Self::Point { name, .. }
            | Self::Clipping { name, .. } => name,
            Self::Mesh(m) => &m.name,
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Region { .. } => "region",
            Self::Mesh(m) => {
                if m.linked_parent.is_some() { "linkedmesh" } else { "mesh" }
            }
            Self::BoundingBox { .. } => "boundingbox",
            Self::Path { .. } => "path",
            Self::Point { .. } => "point",
            Self::Clipping { .. } => "clipping",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineSkin {
    pub name: String,
    pub bones: Vec<usize>,
    pub ik: Vec<usize>,
    pub transform: Vec<usize>,
    pub path: Vec<usize>,
    pub physics: Vec<usize>,
    pub color: Option<[f32; 4]>,
    /// Map slot index -> map attachment key -> attachment.
    pub slots: BTreeMap<usize, BTreeMap<String, SpineAttachment>>,
}

impl SpineSkin {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            bones: Vec::new(),
            ik: Vec::new(),
            transform: Vec::new(),
            path: Vec::new(),
            physics: Vec::new(),
            color: None,
            slots: BTreeMap::new(),
        }
    }

    pub fn find(&self, slot_index: usize, key: &str) -> Option<&SpineAttachment> {
        self.slots.get(&slot_index).and_then(|m| m.get(key))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineIkConstraint {
    pub name: String,
    pub order: usize,
    pub skin_required: bool,
    pub bones: Vec<usize>,
    pub target: usize,
    pub mix: f32,
    pub softness: f32,
    pub bend_positive: bool,
    pub compress: bool,
    pub stretch: bool,
    pub uniform: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineTransformConstraint {
    pub name: String,
    pub order: usize,
    pub skin_required: bool,
    pub bones: Vec<usize>,
    pub target: usize,
    pub local: bool,
    pub relative: bool,
    pub offset_rotation: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub offset_scale_x: f32,
    pub offset_scale_y: f32,
    pub offset_shear_y: f32,
    pub mix_rotate: f32,
    pub mix_x: f32,
    pub mix_y: f32,
    pub mix_scale_x: f32,
    pub mix_scale_y: f32,
    pub mix_shear_y: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpinePathConstraint {
    pub name: String,
    pub order: usize,
    pub skin_required: bool,
    pub bones: Vec<usize>,
    pub target_slot: usize,
    pub position_mode: usize,
    pub spacing_mode: usize,
    pub rotate_mode: usize,
    pub offset_rotation: f32,
    pub position: f32,
    pub spacing: f32,
    pub mix_rotate: f32,
    pub mix_x: f32,
    pub mix_y: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpinePhysicsConstraint {
    pub name: String,
    pub order: usize,
    pub skin_required: bool,
    pub bone: usize,
    pub x: f32,
    pub y: f32,
    pub rotation: f32,
    pub strength: f32,
    pub damping: f32,
    pub mass: f32,
    pub wind: f32,
    pub gravity: f32,
    pub inertia: f32,
    pub mix: f32,
    pub length_scale: f32,
    pub step: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineEventDef {
    pub name: String,
    pub int_value: i32,
    pub float_value: f32,
    pub string_value: String,
    pub audio_path: Option<String>,
    pub volume: f32,
    pub balance: f32,
}

/// Curve specification attached to a frame segment (from this frame to next).
#[derive(Debug, Clone, PartialEq)]
pub enum SpineCurve {
    Linear,
    Stepped,
    /// Per-value `[cx1, cy1, cx2, cy2]` control points in absolute coordinates.
    Bezier(Vec<[f32; 4]>),
}

/// Generic curve keyframe with `values` length = channel component count.
#[derive(Debug, Clone, PartialEq)]
pub struct SpineCurveFrame {
    pub time: f32,
    pub values: Vec<f32>,
    pub curve: SpineCurve,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoneTimelineKind {
    Rotate,
    Translate,
    TranslateX,
    TranslateY,
    Scale,
    ScaleX,
    ScaleY,
    Shear,
    ShearX,
    ShearY,
    Inherit,
}

impl BoneTimelineKind {
    pub fn value_count(self) -> usize {
        match self {
            Self::Translate | Self::Scale | Self::Shear => 2,
            Self::Inherit => 0,
            _ => 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineBoneTimeline {
    pub bone_index: usize,
    pub kind: BoneTimelineKind,
    pub frames: Vec<SpineCurveFrame>,
    /// For Inherit timeline (4.2): per-frame inherit mode codes.
    pub inherit_modes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineSlotTimeline {
    pub slot_index: usize,
    pub kind: String,
    pub frames: Vec<SpineCurveFrame>,
    /// For attachment timeline: per-frame attachment key (`None` hides slot attachment).
    pub attachment_names: Vec<Option<String>>,
    /// For sequence timeline: per-frame sequence frame data.
    pub sequence_frames: Vec<SpineSequenceFrame>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineConstraintTimeline {
    pub index: usize,
    /// Constraint kind: `ik`, `transform`, `path-position`, `path-spacing`, `path-mix`, `physics`.
    pub kind: String,
    pub frames: Vec<SpineCurveFrame>,
    pub bend_positive: Vec<bool>,
    pub compress: Vec<bool>,
    pub stretch: Vec<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineDeformFrame {
    pub time: f32,
    pub curve: SpineCurve,
    /// Resolved `(x, y)` coordinate pairs ready for linear/percent interpolation between frames.
    /// Unweighted: 2*vertex_count floats. Weighted: 2*influence_count floats (one pair per influence).
    pub positions: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineDeformTimeline {
    pub skin_name: String,
    pub slot_index: usize,
    pub attachment_name: String,
    pub weighted: bool,
    pub pair_to_vertex_and_bone: Vec<(usize, Option<usize>)>,
    pub frames: Vec<SpineDeformFrame>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineSequenceTimeline {
    pub skin_name: String,
    pub slot_index: usize,
    pub attachment_name: String,
    pub frames: Vec<SpineSequenceFrame>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineDrawOrderFrame {
    pub time: f32,
    /// Full slot order (`slot_index` per draw position, bottom-to-top).
    pub draw_order: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineEventFrame {
    pub time: f32,
    pub event_name: String,
    pub int_value: i32,
    pub float_value: f32,
    pub string_value: String,
    pub volume: f32,
    pub balance: f32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpineAnimation {
    pub name: String,
    pub bone_timelines: Vec<SpineBoneTimeline>,
    pub slot_timelines: Vec<SpineSlotTimeline>,
    pub ik_timelines: Vec<SpineConstraintTimeline>,
    pub transform_timelines: Vec<SpineConstraintTimeline>,
    pub path_timelines: Vec<SpineConstraintTimeline>,
    pub physics_timelines: Vec<SpineConstraintTimeline>,
    pub deform_timelines: Vec<SpineDeformTimeline>,
    pub sequence_timelines: Vec<SpineSequenceTimeline>,
    pub draw_order: Vec<SpineDrawOrderFrame>,
    pub events: Vec<SpineEventFrame>,
}

impl SpineAnimation {
    /// Duration in seconds: maximum last-key time across all timelines.
    pub fn duration(&self) -> f32 {
        let mut d = 0.0_f32;
        let mut upd = |t: f32| {
            if t.is_finite() && t > d {
                d = t;
            }
        };
        for t in &self.bone_timelines {
            if let Some(f) = t.frames.last() {
                upd(f.time);
            }
        }
        for t in &self.slot_timelines {
            if let Some(f) = t.frames.last() {
                upd(f.time);
            }
        }
        for t in self
            .ik_timelines
            .iter()
            .chain(self.transform_timelines.iter())
            .chain(self.path_timelines.iter())
            .chain(self.physics_timelines.iter())
        {
            if let Some(f) = t.frames.last() {
                upd(f.time);
            }
        }
        for t in &self.deform_timelines {
            if let Some(f) = t.frames.last() {
                upd(f.time);
            }
        }
        for t in &self.sequence_timelines {
            if let Some(f) = t.frames.last() {
                upd(f.time);
            }
        }
        if let Some(f) = self.draw_order.last() {
            upd(f.time);
        }
        for e in &self.events {
            upd(e.time);
        }
        d
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineSkeleton {
    pub version: String,
    pub hash: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub fps: f32,
    pub images_path: Option<String>,
    pub audio_path: Option<String>,
    pub reference_scale: Option<f32>,
    pub bones: Vec<SpineBone>,
    pub slots: Vec<SpineSlot>,
    pub ik_constraints: Vec<SpineIkConstraint>,
    pub transform_constraints: Vec<SpineTransformConstraint>,
    pub path_constraints: Vec<SpinePathConstraint>,
    pub physics_constraints: Vec<SpinePhysicsConstraint>,
    pub skins: Vec<SpineSkin>,
    pub events: Vec<SpineEventDef>,
    pub animations: Vec<SpineAnimation>,
}

impl SpineSkeleton {
    pub fn bone_index(&self, name: &str) -> Option<usize> {
        self.bones.iter().position(|b| b.name == name)
    }

    pub fn slot_index(&self, name: &str) -> Option<usize> {
        self.slots.iter().position(|s| s.name == name)
    }

    pub fn skin(&self, name: &str) -> Option<&SpineSkin> {
        self.skins.iter().find(|s| s.name == name)
    }

    pub fn default_skin(&self) -> Option<&SpineSkin> {
        self.skin("default")
    }

    pub fn animation(&self, name: &str) -> Option<&SpineAnimation> {
        self.animations.iter().find(|a| a.name == name)
    }

    /// Looks up an attachment in a named skin, falling back to default skin.
    pub fn find_attachment(&self, skin_name: Option<&str>, slot_index: usize, key: &str) -> Option<&SpineAttachment> {
        if let Some(skin) = skin_name.and_then(|n| self.skin(n)) {
            if let Some(a) = skin.find(slot_index, key) {
                return Some(a);
            }
        }
        self.default_skin().and_then(|s| s.find(slot_index, key))
    }
}

/// Resolves a linked mesh by copying geometry from its parent mesh.
/// `resolve_one(key_in_skin, skins, current_skin_name, visited)` is implemented via a simple
/// DFS over skins so forward references and cross-skin parents both resolve.
pub fn resolve_linked_meshes(skins: &mut Vec<SpineSkin>) -> Result<usize, String> {
    let mut count = 0usize;
    let skin_count = skins.len();
    for si in 0..skin_count {
        let slot_keys: Vec<(usize, String)> = skins[si]
            .slots
            .iter()
            .flat_map(|(slot, map)| map.keys().map(move |k| (*slot, k.clone())))
            .collect();
        for (slot, key) in slot_keys {
            let is_linked = matches!(
                skins[si].slots.get(&slot).and_then(|m| m.get(&key)),
                Some(SpineAttachment::Mesh(m)) if m.linked_parent.is_some()
            );
            if !is_linked {
                continue;
            }
            let resolved = resolve_mesh_in(skins, si, slot, &key, &mut Vec::new())?;
            if let Some(parent) = skins[si].slots.get_mut(&slot).and_then(|m| m.get_mut(&key)) {
                if let SpineAttachment::Mesh(dst) = parent {
                    let inherit_timelines = dst.inherit_timelines;
                    let dst_name = dst.name.clone();
                    *dst = resolved;
                    dst.name = dst_name;
                    dst.inherit_timelines = inherit_timelines;
                    count += 1;
                }
            }
        }
    }
    Ok(count)
}

fn resolve_mesh_in(
    skins: &[SpineSkin],
    skin_index: usize,
    slot: usize,
    key: &str,
    trail: &mut Vec<(usize, usize, String)>,
) -> Result<SpineMesh, String> {
    if trail.iter().any(|(s, sl, k)| *s == skin_index && *sl == slot && k == key) {
        return Err(format!("linked mesh cycle involving `{key}`"));
    }
    trail.push((skin_index, slot, key.to_owned()));
    let Some(SpineAttachment::Mesh(m)) = skins.get(skin_index).and_then(|s| s.slots.get(&slot)).and_then(|mp| mp.get(key)) else {
        trail.pop();
        return Err(format!("missing attachment `{key}` for linked mesh"));
    };
    let Some(parent_name) = m.linked_parent.clone() else {
        let clone = m.clone();
        trail.pop();
        return Ok(clone);
    };
    let target_skin_idx = m
        .linked_skin
        .as_deref()
        .and_then(|name| skins.iter().position(|s| s.name == name))
        .unwrap_or(0);
    let (p_slot, p_key) = {
        let mut found = None;
        // Prefer same slot with matching key/name, then any slot matching parent name.
        if let Some(mp) = skins.get(target_skin_idx).and_then(|s| s.slots.get(&slot)) {
            if let Some((k, _)) = mp.iter().find(|(k, a)| k.as_str() == parent_name.as_str() || a.name() == parent_name.as_str()) {
                found = Some((slot, k.clone()));
            }
        }
        if found.is_none() {
            found = skins.get(target_skin_idx).and_then(|s| {
                s.slots.iter().flat_map(|(sl, mp)| {
                    let pn = parent_name.as_str(); mp.iter().filter_map(move |(k, a)| if a.name() == pn || k.as_str() == pn { Some((*sl, k.clone())) } else { None })
                }).next()
            });
        }
        found.ok_or_else(|| format!("linked mesh `{key}` parent `{parent_name}` not found"))?
    };    let mut base = resolve_mesh_in(skins, target_skin_idx, p_slot, &p_key, trail)?;
    trail.pop();
    base.name = m.name.clone();
    base.path = m.path.clone();
    base.color = m.color;
    base.sequence = m.sequence.or(base.sequence);
    base.linked_parent = m.linked_parent.clone();
    base.linked_skin = m.linked_skin.clone();
    base.inherit_timelines = m.inherit_timelines;
    Ok(base)
}

/// Expands Spine draw-order offsets into a full `draw_order` array of slot indices
/// (`draw_order[position] = slot_index`), matching official `DrawOrderTimeline.apply`.
pub fn expand_draw_order(slot_count: usize, offsets: &[(usize, i32)]) -> Vec<usize> {
    let mut draw_order: Vec<Option<usize>> = vec![None; slot_count];
    let unchanged_len = slot_count.saturating_sub(offsets.len());
    let mut unchanged: Vec<usize> = vec![0; unchanged_len];
    let mut original_index = 0usize;
    let mut unchanged_index = 0usize;
    for &(slot_index, offset) in offsets {
        if slot_index >= slot_count {
            continue;
        }
        while original_index != slot_index {
            if unchanged_index < unchanged.len() {
                unchanged[unchanged_index] = original_index;
            }
            unchanged_index += 1;
            original_index += 1;
            if original_index >= slot_count {
                break;
            }
        }
        let dest = original_index as i64 + i64::from(offset);
        if dest >= 0 && (dest as usize) < slot_count {
            draw_order[dest as usize] = Some(original_index);
        }
        original_index += 1;
    }
    while original_index < slot_count {
        if unchanged_index < unchanged.len() {
            unchanged[unchanged_index] = original_index;
        }
        unchanged_index += 1;
        original_index += 1;
    }
    let mut uidx = unchanged.len();
    for slot in draw_order.iter_mut().rev() {
        if slot.is_none() && uidx > 0 {
            uidx -= 1;
            *slot = Some(unchanged[uidx]);
        }
    }
    draw_order.into_iter().flatten().collect()
}
