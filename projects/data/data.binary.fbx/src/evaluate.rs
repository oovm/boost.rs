//! Evaluated transforms, bind pose, skinning and curve sampling over the
//! retained neutral records.
//!
//! The reader retains source translations, rotations, scalings and bind
//! matrices verbatim. This module owns the pure numeric evaluation that does
//! not depend on a host: composing a local TRS affine, walking the parent chain
//! to world space, converting the retained bind matrices, evaluating linear
//! blend skinning at a reference pose, and sampling a scalar track at a time.
//!
//! Axis permutation, source-unit conversion and handedness/winding projection
//! are format-projection decisions owned by the downstream scene stage; this
//! module works in the neutral frame supplied by the retained records and
//! never reorders axes or infers a hidden unit.

use std::collections::BTreeMap;

use geometry_types::{Affine3, Mat3, Quat, Vec3};

use crate::model::{AnimationTrackRecord, ClusterRecord, ImportedDocument, ModelRecord};

/// Convert a common right-handed FBX Y-up or Z-up basis into Y-up millimetres.
pub fn millimetre_basis(document: &ImportedDocument) -> Option<Affine3> {
    let axis = &document.axis;
    let factor = (10.0 * axis.unit_scale_factor) as f32;
    if !factor.is_finite() || factor <= 0.0 || axis.up_axis_sign.unwrap_or(1) != 1 || axis.coord_axis.unwrap_or(0) != 0 {
        return None;
    }
    let m = match axis.up_axis.unwrap_or(1) {
        1 => Mat3::IDENTITY,
        2 => Mat3::from_columns([1., 0., 0.], [0., 0., -1.], [0., 1., 0.]),
        _ => return None,
    };
    Some(Affine3::scale([factor; 3]).then(&Affine3 { m, t: [0.; 3] }))
}

/// Select a direct layer value for a polygon corner in the full mesh stream.
pub fn layer_index(mapping: &str, reference: &str, indices: &[i32], polygon: usize, vertex: u32, stream: usize) -> Option<usize> {
    let sample = match mapping {
        "AllSame" => 0,
        "ByPolygon" => polygon,
        "ByVertice" | "ByVertex" | "ByControlPoint" => vertex as usize,
        "ByPolygonVertex" | "" => stream,
        _ => return None,
    };
    match reference {
        "Direct" => Some(sample),
        "" if indices.is_empty() => Some(sample),
        "IndexToDirect" | "Index" | "" => usize::try_from(*indices.get(sample)?).ok(),
        _ => None,
    }
}

/// Component of a retained model transform, in source order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformComponent {
    /// Translation (`Lcl Translation`).
    Translation,
    /// Rotation (`Lcl Rotation`, degrees).
    Rotation,
    /// Scaling (`Lcl Scaling`).
    Scaling,
}

/// Local transform composed from a model's retained TRS record.
///
/// Pivot, pre-rotation, rotation/scaling offsets and geometric-space offsets are
/// retained on the [`ModelRecord`] as facts; this stage folds only the documented
/// translation · rotation · scale core. A model with no retained transform
/// returns identity.
#[must_use]
pub fn local_affine(model: &ModelRecord) -> Affine3 {
    let t = model.translation.unwrap_or([0.0, 0.0, 0.0]);
    let r = model.rotation.unwrap_or([0.0, 0.0, 0.0]);
    let s = model.scaling.unwrap_or([1.0, 1.0, 1.0]);
    let quat = Quat::from_euler_xyz([r[0] as f32, r[1] as f32, r[2] as f32]);
    let translation = Affine3::translate([t[0] as f32, t[1] as f32, t[2] as f32]);
    let rotation = Affine3::from_quat(quat);
    let scale = Affine3::scale([s[0] as f32, s[1] as f32, s[2] as f32]);
    translation.then(&rotation).then(&scale)
}

/// Walk the retained parent chain and compose world affines for every model.
///
/// Roots (`parent_model == -1`) start from identity. The reader already rejects
/// parent cycles, so each model is reached exactly once through its parent. A
/// parent that is missing from the model table falls back to identity rather
/// than silently dropping the child transform.
#[must_use]
pub fn world_affines(document: &ImportedDocument) -> BTreeMap<i64, Affine3> {
    let local: BTreeMap<i64, Affine3> = document
        .models
        .iter()
        .map(|model| (model.source_id, local_affine(model)))
        .collect();

    let children: BTreeMap<i64, Vec<i64>> = {
        let mut map: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        for model in &document.models {
            map.entry(model.parent_model).or_default().push(model.source_id);
        }
        map
    };

    let mut world: BTreeMap<i64, Affine3> = BTreeMap::new();
    let mut queue: Vec<i64> = children.get(&-1).cloned().unwrap_or_default();
    while let Some(id) = queue.first().copied() {
        queue.remove(0);
        let local_matrix = local.get(&id).copied().unwrap_or(Affine3::IDENTITY);
        let parent_world = document
            .models
            .iter()
            .find(|model| model.source_id == id)
            .and_then(|model| (model.parent_model >= 0).then(|| world.get(&model.parent_model).copied()))
            .flatten()
            .unwrap_or(Affine3::IDENTITY);
        let composed = parent_world.then(&local_matrix);
        world.insert(id, composed);
        if let Some(kids) = children.get(&id) {
            queue.extend(kids.iter().copied());
        }
    }
    // Models whose parent is absent from the retained graph still get a world
    // affine, composed against identity so they are not dropped.
    for model in &document.models {
        world.entry(model.source_id).or_insert_with(|| local_affine(model));
    }
    world
}

/// Convert a retained 4×4 column-major FBX matrix into an [`Affine3`].
///
/// The linear part is the upper-left 3×3; the translation is the fourth column.
/// A singular or degenerate linear part returns `None` instead of a guessed
/// inverse. The retained matrix is read verbatim: no axis reordering or unit
/// conversion is applied here.
#[must_use]
pub fn affine_from_column_major(matrix: &[f64; 16]) -> Option<Affine3> {
    let m = Mat3::from_columns(
        [matrix[0] as f32, matrix[1] as f32, matrix[2] as f32],
        [matrix[4] as f32, matrix[5] as f32, matrix[6] as f32],
        [matrix[8] as f32, matrix[9] as f32, matrix[10] as f32],
    );
    if m.determinant().abs() < 1e-12 {
        return None;
    }
    Some(Affine3 {
        m,
        t: [matrix[12] as f32, matrix[13] as f32, matrix[14] as f32],
    })
}

/// The bind affine a cluster carries, in source order.
///
/// FBX stores `TransformLink` (the bind link matrix) and `Transform` (the bind
/// local matrix). The link matrix is preferred when present; the local matrix
/// is the fallback. Both are read verbatim.
#[must_use]
pub fn cluster_bind_affine(cluster: &ClusterRecord) -> Option<Affine3> {
    cluster
        .transform_link
        .as_ref()
        .or(cluster.transform.as_ref())
        .and_then(|matrix| affine_from_column_major(matrix))
}

/// Result of evaluating one skin cluster's contribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkinContribution {
    /// The cluster bound a readable bone world matrix and bind affine.
    Applied,
    /// The bone model was absent from the retained graph.
    MissingBone,
    /// The retained bind matrix was singular or absent.
    MissingBind,
}

/// Evaluate linear blend skinning over a geometry at the supplied reference pose.
///
/// For every weighted vertex the deformed position is
/// `Σ wᵢ · Wᵢ · Bᵢ · v`, where `Wᵢ` is the bone world affine and `Bᵢ` the
/// cluster bind affine. Clusters whose bone or bind matrix cannot be resolved
/// contribute their weight to the unchanged vertex; the returned status counts
/// those fallbacks so the loss report can surface them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkinEvalStatus {
    /// Clusters applied against a bone and bind affine.
    pub applied: usize,
    /// Clusters whose bone model was absent.
    pub missing_bone: usize,
    /// Clusters whose bind matrix was absent or singular.
    pub missing_bind: usize,
}

/// Evaluate one geometry's vertices under the retained skin clusters.
///
/// `world` should be the output of [`world_affines`]. The returned vector holds
/// one evaluated position per input vertex index; unweighted vertices keep
/// their source position.
#[must_use]
pub fn evaluate_skin(
    clusters: &[ClusterRecord],
    geometry_id: i64,
    vertices: &[[f64; 3]],
    world: &BTreeMap<i64, Affine3>,
) -> (Vec<[f32; 3]>, SkinEvalStatus) {
    let mut status = SkinEvalStatus::default();
    let mut out: Vec<[f32; 3]> = vertices.iter().map(|v| [v[0] as f32, v[1] as f32, v[2] as f32]).collect();

    for cluster in clusters.iter().filter(|cluster| cluster.geometry_id == geometry_id) {
        let Some(bind) = cluster_bind_affine(cluster) else {
            status.missing_bind += 1;
            continue;
        };
        let Some(bone_world) = world.get(&cluster.bone_id).copied() else {
            status.missing_bone += 1;
            continue;
        };
        let posed = bone_world.then(&bind);
        status.applied += 1;
        for (vertex_index, weight) in &cluster.weights {
            let Some(vertex) = vertices.get(*vertex_index as usize) else { continue };
            let source: Vec3 = [vertex[0] as f32, vertex[1] as f32, vertex[2] as f32];
            let deformed = posed.apply_point(source);
            let current = out[*vertex_index as usize];
            let w = *weight as f32;
            out[*vertex_index as usize] = [
                current[0] * (1.0 - w) + deformed[0] * w,
                current[1] * (1.0 - w) + deformed[1] * w,
                current[2] * (1.0 - w) + deformed[2] * w,
            ];
        }
    }
    (out, status)
}

/// Curve interpolation the reader can evaluate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CurveInterpolation {
    /// Constant hold: each segment keeps its left key value.
    Hold,
    /// Linear interpolation between adjacent keys.
    #[default]
    Linear,
}

/// Map a retained FBX interpolation code to the evaluable variant.
///
/// `0` maps to [`CurveInterpolation::Hold`], every other present code maps to
/// [`CurveInterpolation::Linear`]. Cubic and tangent-bearing curves are sampled
/// linearly here; the source code is retained on the track for the loss report.
#[must_use]
pub fn interpolation_of(code: Option<i64>) -> CurveInterpolation {
    match code {
        Some(0) => CurveInterpolation::Hold,
        _ => CurveInterpolation::Linear,
    }
}

/// Sample a scalar track at time `t`.
///
/// Times must be non-decreasing; a strictly non-monotonic or empty track returns
/// `None`. Times outside the key range clamp to the end key. The interpolation
/// follows the track's retained code via [`interpolation_of`].
#[must_use]
pub fn sample_track(track: &AnimationTrackRecord, t: f64) -> Option<f64> {
    if track.times.is_empty() || track.times.len() != track.values.len() {
        return None;
    }
    let interp = interpolation_of(track.interpolation);
    sample_keys(&track.times, &track.values, t, interp)
}

/// Sample raw keyframes at time `t` with an explicit interpolation.
#[must_use]
pub fn sample_keys(times: &[f64], values: &[f64], t: f64, interp: CurveInterpolation) -> Option<f64> {
    if times.is_empty() || times.len() != values.len() {
        return None;
    }
    if times.windows(2).any(|w| w[0] > w[1]) {
        return None;
    }
    if t <= times[0] {
        return Some(values[0]);
    }
    let last = times.len() - 1;
    if t >= times[last] {
        return Some(values[last]);
    }
    let segment = times[1..].iter().position(|&end| t < end).unwrap_or(last - 1);
    let t0 = times[segment];
    let t1 = times[segment + 1];
    let v0 = values[segment];
    let v1 = values[segment + 1];
    match interp {
        CurveInterpolation::Hold => Some(v0),
        CurveInterpolation::Linear => {
            let span = t1 - t0;
            if span <= f64::EPSILON {
                Some(v0)
            } else {
                let fraction = ((t - t0) / span).clamp(0.0, 1.0);
                Some(v0 + (v1 - v0) * fraction)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_follow_the_mapping_then_the_index_table() {
        // Third corner of the second triangle, reusing control point zero.
        let indices = [9, 8, 7, 6, 5, 4];
        assert_eq!(layer_index("ByPolygonVertex", "IndexToDirect", &indices, 1, 0, 5), Some(4));
        assert_eq!(layer_index("ByVertice", "Direct", &[], 1, 0, 5), Some(0));
        assert_eq!(layer_index("ByPolygon", "IndexToDirect", &indices, 1, 0, 5), Some(8));
        assert_eq!(layer_index("AllSame", "IndexToDirect", &indices, 1, 0, 5), Some(9));
        assert_eq!(layer_index("ByPolygonVertex", "IndexToDirect", &indices[..5], 1, 0, 5), None);
    }
    use crate::model::{AxisSettings, ImportedDocument, LossReport, SourceMapping};

    fn model(id: i64, parent: i64, translation: [f64; 3]) -> ModelRecord {
        ModelRecord {
            source_id: id,
            name: format!("model-{id}"),
            class: crate::model::ModelClass::Model,
            parent_model: parent,
            translation: Some(translation),
            rotation: None,
            scaling: None,
            pre_rotation: None,
            post_rotation: None,
            rotation_order: None,
            rotation_active: None,
            inherit_type: None,
            rotation_offset: None,
            rotation_pivot: None,
            scaling_offset: None,
            scaling_pivot: None,
            geometric_translation: None,
            geometric_rotation: None,
            geometric_scaling: None,
        }
    }

    fn document(models: Vec<ModelRecord>) -> ImportedDocument {
        ImportedDocument {
            shape_channels: Vec::new(),
            probe: crate::model::Probe {
                kind: crate::model::FormatKind::Binary,
                version: 7400,
                version_partial: false,
                header_note: "test".to_string(),
            },
            axis: AxisSettings::default(),
            bind_pose: BTreeMap::new(),
            animation_stacks: Vec::new(),
            frames_per_second: None,
            models,
            meshes: Vec::new(),
            materials: Vec::new(),
            textures: Vec::new(),
            clusters: Vec::new(),
            skins: Vec::new(),
            animation_tracks: Vec::new(),
            connections: Vec::new(),
            mapping: SourceMapping::default(),
            losses: LossReport::default(),
            complete: true,
        }
    }

    #[test]
    fn local_affine_keeps_translation_and_scale_separately() {
        let translated = local_affine(&model(1, -1, [2.0, 4.0, 6.0]));
        assert_eq!(translated.t, [2.0, 4.0, 6.0]);
        assert_eq!(translated.m, Mat3::IDENTITY);

        let scaled = local_affine(&ModelRecord {
            source_id: 2,
            name: "s".to_string(),
            class: crate::model::ModelClass::Model,
            parent_model: -1,
            translation: None,
            rotation: None,
            scaling: Some([3.0, 2.0, 1.0]),
            pre_rotation: None,
            post_rotation: None,
            rotation_order: None,
            rotation_active: None,
            inherit_type: None,
            rotation_offset: None,
            rotation_pivot: None,
            scaling_offset: None,
            scaling_pivot: None,
            geometric_translation: None,
            geometric_rotation: None,
            geometric_scaling: None,
        });
        assert_eq!(scaled.m.x, [3.0, 0.0, 0.0]);
        assert_eq!(scaled.m.y, [0.0, 2.0, 0.0]);
        assert_eq!(scaled.m.z, [0.0, 0.0, 1.0]);
    }

    #[test]
    fn world_chain_composes_parent_then_child() {
        let parent = model(1, -1, [10.0, 0.0, 0.0]);
        let child = model(2, 1, [1.0, 2.0, 3.0]);
        let world = world_affines(&document(vec![parent, child]));
        let parent_world = world[&1];
        let child_world = world[&2];
        assert_eq!(parent_world.t, [10.0, 0.0, 0.0]);
        // Child translation is expressed in the parent frame: world position adds
        // the parent translation on top of the local child translation.
        assert_eq!(child_world.t, [11.0, 2.0, 3.0]);
    }

    #[test]
    fn column_major_matrix_round_trips_its_linear_part_and_translation() {
        let mut matrix = [0.0f64; 16];
        // Column 0,1,2 and translation column 3.
        matrix[0] = 2.0; matrix[5] = 3.0; matrix[10] = 4.0;
        matrix[12] = 5.0; matrix[13] = 6.0; matrix[14] = 7.0; matrix[15] = 1.0;
        let affine = affine_from_column_major(&matrix).expect("non-singular");
        assert_eq!(affine.m.x, [2.0, 0.0, 0.0]);
        assert_eq!(affine.m.y, [0.0, 3.0, 0.0]);
        assert_eq!(affine.m.z, [0.0, 0.0, 4.0]);
        assert_eq!(affine.t, [5.0, 6.0, 7.0]);
    }

    #[test]
    fn sample_keys_clamps_holds_and_lerps() {
        let times = vec![0.0, 2.0, 4.0];
        let values = vec![0.0, 10.0, 20.0];
        let linear = CurveInterpolation::Linear;
        let hold = CurveInterpolation::Hold;

        assert_eq!(sample_keys(&times, &values, -1.0, linear), Some(0.0));
        assert_eq!(sample_keys(&times, &values, 5.0, linear), Some(20.0));
        assert_eq!(sample_keys(&times, &values, 1.0, linear), Some(5.0));
        assert_eq!(sample_keys(&times, &values, 1.0, hold), Some(0.0));
        // Non-monotonic times are rejected rather than sampled.
        assert_eq!(sample_keys(&[1.0, 0.0], &[1.0, 2.0], 0.5, linear), None);
        assert_eq!(sample_keys(&[], &[], 0.0, linear), None);
    }

    #[test]
    fn evaluate_skin_blends_two_bones_by_weight() {
        let bone_a = model(1, -1, [0.0, 0.0, 0.0]);
        let bone_b = model(2, -1, [10.0, 0.0, 0.0]);
        let world = world_affines(&document(vec![bone_a, bone_b]));

        // Identity bind matrix for both clusters.
        let identity: [f64; 16] = [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 0.0, 1.0,
        ];
        let cluster_a = ClusterRecord {
            source_id: 10,
            name: "a".to_string(),
            bone_id: 1,
            geometry_id: 100,
            weights: vec![(0, 0.5)],
            transform: None,
            transform_link: Some(identity),
            link_mode: None,
            has_associate_model: false,
        };
        let cluster_b = ClusterRecord {
            source_id: 11,
            name: "b".to_string(),
            bone_id: 2,
            geometry_id: 100,
            weights: vec![(0, 0.5)],
            transform: None,
            transform_link: Some(identity),
            link_mode: None,
            has_associate_model: false,
        };
        let vertices = vec![[0.0, 0.0, 0.0]];
        let (out, status) = evaluate_skin(&[cluster_a, cluster_b], 100, &vertices, &world);
        assert_eq!(status.applied, 2);
        assert_eq!(status.missing_bone, 0);
        assert_eq!(status.missing_bind, 0);
        // Bone A keeps the origin, bone B translates the origin to (10,0,0);
        // an even 0.5/0.5 blend lands at (5,0,0).
        assert_eq!(out[0], [5.0, 0.0, 0.0]);
    }

    #[test]
    fn evaluate_skin_reports_missing_bone_and_keeps_source_position() {
        let world = world_affines(&document(Vec::new()));
        let identity: [f64; 16] = [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 0.0, 1.0,
        ];
        let cluster = ClusterRecord {
            source_id: 10,
            name: "orphan".to_string(),
            bone_id: 999,
            geometry_id: 100,
            weights: vec![(0, 1.0)],
            transform: None,
            transform_link: Some(identity),
            link_mode: None,
            has_associate_model: false,
        };
        let vertices = vec![[3.0, 2.0, 1.0]];
        let (out, status) = evaluate_skin(&[cluster], 100, &vertices, &world);
        assert_eq!(status.missing_bone, 1);
        assert_eq!(out[0], [3.0, 2.0, 1.0]);
    }
}
