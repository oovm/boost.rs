//! Structured VRM sidecar produced from the raw glTF JSON.
//!
//! The reader keeps the glTF geometry and the VRM authoring relations in
//! separate layers: this document owns only the VRM extension facts a host
//! needs to recognize the avatar (meta, humanoid bone map, expressions,
//! look-at, spring bone groups and MToon material hints). Physics, blendshape
//! evaluation and rendering are not reconstructed here.

use std::collections::BTreeSet;

/// Which VRM schema the source carrier declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VrmKind {
    /// VRM 1.0 (VRMC_vrm).
    Vrm10,
    /// VRM 0.x (legacy top-level `extensions.VRM*`).
    Vrm0x,
}

/// Author-facing avatar metadata.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VrmMeta {
    /// Avatar display name.
    pub name: Option<String>,
    /// Author-declared version string.
    pub version: Option<String>,
    /// Author or author list.
    pub authors: Vec<String>,
    /// Contact information.
    pub contact: Option<String>,
    /// Reference URL or document.
    pub reference: Option<String>,
    /// Thumbnail texture index into the glTF `textures` array.
    pub thumbnail_texture: Option<usize>,
    /// License name or copyright notice.
    pub license: Option<String>,
}

/// One humanoid bone mapping: canonical bone name to a glTF node index.
#[derive(Debug, Clone, PartialEq)]
pub struct HumanoidBone {
    /// Canonical VRM bone name, e.g. `hips`, `leftUpperArm`.
    pub bone: String,
    /// glTF node index this bone binds to, when present.
    pub node: Option<usize>,
}

/// One expression / blendshape clip.
#[derive(Debug, Clone, PartialEq)]
pub struct Expression {
    /// Clip name.
    pub name: String,
    /// Preset slot (`aa`, `ih`, `oo`, `ou`, `ee`, `neutral`, ...) when the
    /// source declares one; custom clips leave this `None`.
    pub preset: Option<String>,
    /// Mesh blendshape targets the clip drives: (mesh index, blendshape index).
    pub targets: Vec<(usize, usize)>,
    /// VRM 0.x glTF mesh index, morph index and weight normalized from percent.
    pub legacy_morph_binds: Vec<(usize, usize, f32)>,
    /// Legacy material targets, identified by exact source name and shader property.
    pub legacy_material_values: Vec<LegacyMaterialValue>,
    /// VRM 1.0 glTF node index, morph target index, and linear weight.
    pub morph_binds: Vec<(usize, usize, f32)>,
    /// Target colors, keyed by source material and VRM channel.
    pub material_colors: Vec<(usize, String, [f32; 4])>,
    /// Source material index, target scale, target offset in glTF UV coordinates.
    pub texture_transforms: Vec<(usize, [f32; 2], [f32; 2])>,
    /// An invalid binding invalidates the complete expression.
    pub invalid_binding: bool,
    /// Switches from zero to full weight at one half.
    pub is_binary: bool,
    /// Attenuation of procedural expression groups by this expression.
    pub overrides: ExpressionOverrides,
}

/// Full-weight value from VRM 0.x materialValues, in the named property's source units.
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyMaterialValue {
    pub material: String,
    pub property: String,
    pub target: [f32; 4],
}

/// How an active expression suppresses a procedural group.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExpressionOverride {
    /// Leave the group's weight unchanged.
    #[default]
    None,
    /// Suppress the entire group as soon as the expression is active.
    Block,
    /// Suppress an amount equal to this expression's weight.
    Blend,
}

/// Independent override rules for blink, lip sync, and gaze.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ExpressionOverrides {
    /// Eyelid group.
    pub blink: ExpressionOverride,
    /// Lip-sync group.
    pub mouth: ExpressionOverride,
    /// Gaze group.
    pub look_at: ExpressionOverride,
}

/// Look-at (gaze) configuration.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LookAt {
    /// Look-at type (`headBone`, `bone`).
    pub kind: Option<String>,
    /// Head-bone offset translation, when present.
    pub offset: Option<[f32; 3]>,
    /// Horizontal gaze range in degrees, when present.
    pub range: Option<f32>,
    /// VRM 1.0 authored angular maps, in degrees.
    pub range_maps: Option<LookAtRangeMaps>,
}

/// Converts a positive yaw or pitch magnitude to a rotation or expression strength.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LookAtRangeMap {
    /// Angle, in degrees, at which the output is saturated.
    pub input_max_value: f32,
    /// Output at saturation (degrees for bones, a weight for expressions).
    pub output_scale: f32,
}

/// Four independently authored gaze response curves.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LookAtRangeMaps {
    /// Inward horizontal rotation (bone mode).
    pub horizontal_inner: LookAtRangeMap,
    /// Outward horizontal rotation, or either horizontal expression.
    pub horizontal_outer: LookAtRangeMap,
    /// Downward pitch.
    pub vertical_down: LookAtRangeMap,
    /// Upward pitch.
    pub vertical_up: LookAtRangeMap,
}

/// Shape kind a spring-bone collider carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColliderKind {
    /// Sphere collider (`sphere`).
    Sphere,
    /// Capsule collider (`capsule`).
    Capsule,
    /// Shape the reader does not model; retained as a fact in the loss report.
    #[default]
    Unknown,
}

/// One spring-bone collider bound to a bone node.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Collider {
    /// Shape kind.
    pub kind: ColliderKind,
    /// Bound bone node index, when present.
    pub node: Option<usize>,
    /// Center offset in the bone local frame, when present.
    pub center: Option<[f32; 3]>,
    /// Sphere or capsule radius, when present.
    pub radius: Option<f32>,
    /// Capsule height, when present.
    pub height: Option<f32>,
    /// Capsule direction in the bone local frame, when present.
    pub direction: Option<[f32; 3]>,
}

/// One spring-bone group: a chain of bones and its collider references.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpringBoneGroup {
    /// Group name, when declared.
    pub name: Option<String>,
    /// Bone node indices in the chain.
    pub bones: Vec<usize>,
    /// Collider group indices this group reacts to.
    pub collider_groups: Vec<usize>,
    /// Colliders declared on this group, in source order.
    pub colliders: Vec<Collider>,
}

/// First-person settings retained from the legacy `VRMFirstPerson` block.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FirstPerson {
    /// First-person bone node index, when present.
    pub bone: Option<usize>,
    /// Offset from the first-person bone, when present.
    pub offset: Option<[f32; 3]>,
    /// Per-mesh first-person flag: (mesh node/index, source flag label).
    pub mesh_flags: Vec<(usize, String)>,
}

/// One MToon material hint carried on a glTF material.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MtoonMaterial {
    /// glTF material index.
    pub material: usize,
    /// Shade color RGBA in 0..1, when present.
    pub shade_color: Option<[f32; 4]>,
    /// Shade texture index into the glTF `textures` array, when present.
    pub shade_texture: Option<usize>,
    /// Whether the source declares a transparent cutout outline.
    pub outline_mode: Option<String>,
    /// Outline width multiplier, when present.
    pub outline_width: Option<f32>,
    /// Outline color RGBA in 0..1, when present.
    pub outline_color: Option<[f32; 4]>,
    /// Rim color RGBA in 0..1, when present.
    pub rim_color: Option<[f32; 4]>,
    /// Rim lighting mix, when present.
    pub rim_lighting_mix: Option<f32>,
    /// Emissive color RGB in 0..1, when present.
    pub emissive_color: Option<[f32; 3]>,
}

/// The complete VRM sidecar.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VrmDocument {
    /// Detected schema.
    pub kind: Option<VrmKind>,
    /// Author metadata.
    pub meta: VrmMeta,
    /// Humanoid bone map.
    pub humanoid: Vec<HumanoidBone>,
    /// Expressions / blendshape clips.
    pub expressions: Vec<Expression>,
    /// Gaze configuration, when present.
    pub look_at: Option<LookAt>,
    /// First-person settings, when present.
    pub first_person: Option<FirstPerson>,
    /// Spring-bone groups.
    pub spring_bones: Vec<SpringBoneGroup>,
    /// MToon material hints.
    pub mtoon: Vec<MtoonMaterial>,
    /// Legacy MToon rendering inputs keyed by carrier material index.
    pub legacy_mtoon: Vec<LegacyMtoon>,
    /// Extension names the source carries but this reader does not represent.
    ///
    /// These are retained as facts for the loss report rather than dropped.
    pub unknown_extensions: BTreeSet<String>,
    /// Per-feature losses the host must surface on a read-only preview.
    pub losses: Vec<String>,
}

/// Source MToon 0.x inputs. RGB base, shade and rim factors are sRGB; emission is linear.
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyMtoon {
    /// glTF material index.
    pub material: usize,
    /// Author RGB and linear alpha.
    pub base: Option<[f32; 4]>,
    /// Source shade RGB and unused alpha.
    pub shade: Option<[f32; 4]>,
    /// Source parametric rim RGB and unused alpha.
    pub rim: Option<[f32; 4]>,
    /// Linear emission RGB.
    pub emission: Option<[f32; 3]>,
    /// Texture transform, in Unity UV space: offset X/Y then scale X/Y.
    pub base_st: Option<[f32; 4]>,
    /// Source texture indices: base, shade, normal, emission, rim mask, sphere add.
    pub textures: [Option<usize>; 6],
    /// Cutoff, blend mode and culling mode, if authored.
    pub surface: [Option<f32>; 3],
    /// Shift and toony values in the legacy shader's range.
    pub shade_response: [Option<f32>; 2],
    /// Rim Fresnel power and lift.
    pub rim_response: [Option<f32>; 2],
    /// Normal map strength.
    pub normal_scale: Option<f32>,
    /// Width mode/value, max distance and lighting mix in the source shader's units.
    pub outline: [Option<f32>; 4],
    /// Source outline RGB (sRGB) and unused alpha.
    pub outline_color: Option<[f32; 4]>,
    /// Width multiplier texture, sampled as linear red.
    pub outline_texture: Option<usize>,
    /// Whether the source asks for a culling mode other than front-face culling.
    pub unsupported_outline_cull: bool,
    /// True when a supported field is ill-typed or non-finite.
    pub invalid: bool,
}
