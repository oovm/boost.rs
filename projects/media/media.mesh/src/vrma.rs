//! Binds VRM Animation to a document's semantic skeleton and imported VRM presets.
use std::collections::{BTreeMap, BTreeSet};

use data_text_gltf::{AccessorKind, AnimationPath, Document, Interpolation, component_type::FLOAT};
use geometry::{Affine3, Quat, Vec3, distance3, scale3, sub3};
use media_types::Error;

use crate::{
    ClipRecord, MeshDocument, TimedExpression, TimedExpressionGaze, TimedInterpolation, TimedMotion, TimedTrack,
    import::{accessor_floats, node_local, node_parents, node_worlds},
};

const MAX_ACTION_BYTES: usize = 32 * 1024 * 1024;
const MAX_TRACK_SAMPLES: usize = 1_000_000;
const MAX_TOTAL_VALUES: usize = 4_000_000;
const MAX_DURATION: f32 = 86_400.0;

fn fail(detail: impl std::fmt::Display) -> Error {
    Error::invalid_input(format!("VRMA: {detail}"))
}
fn unsupported(detail: impl std::fmt::Display) -> Error {
    Error::unsupported(format!("VRMA: {detail}"))
}
fn conjugate(q: Quat) -> Quat {
    Quat { w: q.w, x: -q.x, y: -q.y, z: -q.z }
}
fn as_quat([x, y, z, w]: [f32; 4]) -> Quat {
    Quat { w, x, y, z }
}

fn rigid_rotation(what: &str, transform: Affine3) -> Result<Quat, Error> {
    let q = Quat::from_basis(&transform.m).ok_or_else(|| fail(format!("{what} has no rotation")))?;
    if transform.t.iter().any(|x| !x.is_finite())
        || Affine3::from_quat(q).basis().into_iter().zip(transform.basis()).any(|(a, b)| distance3(a, b) > 1e-4)
    {
        return Err(unsupported(format!("{what} has a scaled, mirrored, or sheared rest transform")));
    }
    Ok(q)
}

/// One fully bound take and any channel-level losses. No document changes have occurred yet.
#[derive(serde::Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PreparedVrma {
    pub clip: ClipRecord,
    pub warnings: Vec<String>,
}

/// Reads an embedded VRMA 1.0 action, preserving sample times and interpolation.
/// Animated semantic bones must map to the target. Declared unsupported channels are named in warnings;
/// strict mode requires every selected channel to bind. The take defaults to source index zero.
pub fn prepare_vrma(document: &MeshDocument, bytes: &[u8], name: &str, take: usize, strict: bool) -> Result<PreparedVrma, Error> {
    if bytes.len() > MAX_ACTION_BYTES {
        return Err(fail("action exceeds 32 MiB"));
    }
    let chunks = data_binary_glb::read(bytes).map_err(fail)?;
    let text = chunks.json_text().map_err(fail)?;
    let roles = data_text_vrm::import_vrm_animation(text)?;
    let doc = Document::from_json_str(text).map_err(fail)?;
    if doc.asset.version != "2.0" {
        return Err(fail("expected a glTF 2.0 carrier"));
    }
    if doc.nodes.len() > 8192 || doc.accessors.len() > 65536 {
        return Err(fail("carrier exceeds node or accessor budget"));
    }
    doc.validate().map_err(fail)?;
    let [buffer] = doc.buffers.as_slice()
    else {
        return Err(unsupported("expected one embedded animation buffer"));
    };
    let bin = chunks.binary.unwrap_or_default();
    if buffer.uri.is_some() {
        return Err(unsupported("external animation buffers"));
    }
    let buf = [bin.get(..buffer.byte_length).ok_or_else(|| fail("truncated BIN buffer"))?];
    let animation = doc.animations.get(take).ok_or_else(|| fail(format!("no take at index {take}")))?;
    let bones: BTreeMap<_, _> = roles.bones.iter().map(|(name, node)| (*node, name.as_str())).collect();
    let world = node_worlds(&doc)?.matrices;
    let parents = node_parents(&doc);
    for node in bones.keys().copied().chain(roles.expressions.keys().copied()).chain(roles.look_at) {
        if world.get(node).and_then(|v| *v).is_none() {
            return Err(fail(format!("role names unreachable node {node}")));
        }
    }
    let target = document.skeleton();
    let rest = target.map(|s| s.rest_world()).transpose()?.unwrap_or_default();
    let target_bones: BTreeMap<_, _> =
        document.humanoid().iter().filter_map(|(key, name)| target?.joint_by_name(name).map(|id| (id, key.as_str()))).collect();
    let mut warnings = Vec::new();
    let mut warn = |message: String| -> Result<(), Error> {
        if strict {
            return Err(unsupported(message));
        }
        warnings.push(format!("VRMA: {message}"));
        Ok(())
    };
    let animated_nodes: BTreeSet<_> = animation.channels.iter().filter_map(|c| c.target.node).collect();
    let mut motion = TimedMotion::default();
    let mut claimed = BTreeSet::new();
    let mut total = 0usize;
    for channel in &animation.channels {
        let node = channel.target.node.expect("validated glTF target");
        let path = channel.target.path;
        if !claimed.insert((node, path as u8)) {
            return Err(fail(format!("duplicate {path:?} channel on node {node}")));
        }
        let sampler = &animation.samplers[channel.sampler];
        let input = &doc.accessors[sampler.input];
        let output = &doc.accessors[sampler.output];
        let interpolation = match sampler.interpolation {
            Interpolation::Linear => TimedInterpolation::Linear,
            Interpolation::Step => TimedInterpolation::Step,
            Interpolation::CubicSpline => TimedInterpolation::CubicSpline,
        };
        let stride = if interpolation == TimedInterpolation::CubicSpline { 3 } else { 1 };
        let values_count = output.count.saturating_mul(output.kind.component_count());
        total = total.saturating_add(input.count).saturating_add(values_count);
        if input.count > MAX_TRACK_SAMPLES || total > MAX_TOTAL_VALUES {
            return Err(fail("animation exceeds sample budget"));
        }
        let times = accessor_floats(&doc, &buf, sampler.input)?;
        if times.iter().any(|t| !t.is_finite() || !(0.0..=MAX_DURATION).contains(t)) || times.windows(2).any(|t| t[0] >= t[1]) {
            return Err(fail(format!("invalid times at node {node}")));
        }
        motion.duration = motion.duration.max(*times.last().ok_or_else(|| fail("empty track"))?);
        let kind = match path {
            AnimationPath::Rotation => AccessorKind::Vec4,
            AnimationPath::Translation | AnimationPath::Scale => AccessorKind::Vec3,
            AnimationPath::Weights => return Err(unsupported("mesh weight channel in a VRMA action")),
        };
        if output.kind != kind || output.component_type != FLOAT || output.count != times.len() * stride {
            return Err(fail(format!("invalid {path:?} sample layout at node {node}")));
        }
        let values = accessor_floats(&doc, &buf, sampler.output)?;
        if values.iter().any(|value| !value.is_finite()) {
            return Err(fail(format!("non-finite samples at node {node}")));
        }
        if path == AnimationPath::Rotation
            && values
                .chunks_exact(4)
                .skip(if stride == 3 { 1 } else { 0 })
                .step_by(stride)
                .any(|v| as_quat(v.try_into().unwrap()).normalize().is_none())
        {
            return Err(fail(format!("zero rotation key at node {node}")));
        }
        if let Some(&semantic) = bones.get(&node) {
            if semantic == "leftEye"
                || semantic == "rightEye"
                || path != AnimationPath::Rotation && (path != AnimationPath::Translation || semantic != "hips")
            {
                return Err(fail(format!("{path:?} is not a VRMA channel for {semantic}")));
            }
            let Some((target, joint)) =
                target.and_then(|s| document.humanoid().get(semantic).and_then(|name| s.joint_by_name(name)).map(|id| (s, id)))
            else {
                return Err(unsupported(format!(
                    "target has no humanoid bone {semantic:?}; reimport a VRM 1.0 target if its semantic map is missing"
                )));
            };
            let entry = target.joint(joint).expect("resolved target joint");
            let rest_target = rest[joint.0 as usize];
            let rest_source = world[node].expect("validated source node");
            // Walk past static support nodes. An animated, unmatched semantic ancestor would
            // need to be redistributed to its descendants; reject instead of changing the motion.
            let mut source_parent = parents[node];
            while let Some(p) = source_parent {
                if bones.get(&p).is_some_and(|role| document.humanoid().contains_key(*role)) {
                    break;
                }
                if animated_nodes.contains(&p) {
                    return Err(unsupported(format!("unmatched animated source ancestor of {semantic}")));
                }
                source_parent = parents[p];
            }
            let mut dest_parent = entry.parent;
            while let Some(p) = dest_parent {
                if target_bones.get(&p).is_some_and(|role| roles.bones.contains_key(*role)) {
                    break;
                }
                dest_parent = target.joint(p).and_then(|j| j.parent);
            }
            if source_parent.and_then(|n| bones.get(&n)) != dest_parent.and_then(|id| target_bones.get(&id)) {
                return Err(unsupported(format!("humanoid parent mismatch at {semantic}")));
            }
            let local_source = node_local(&doc.nodes[node], node)?;
            let q_local = rigid_rotation(semantic, local_source)?;
            let q_world = rigid_rotation(semantic, rest_source)?;
            let q_target = rigid_rotation(semantic, rest_target)?;
            if path == AnimationPath::Rotation {
                // W_dst^-1 W_src L_src^-1 R_src W_src^-1 W_dst.
                // This map is linear in quaternion components; cubic tangents use the same map without normalization.
                let right = conjugate(q_world).mul(&q_target);
                let left = conjugate(right).mul(&conjugate(q_local));
                let values = values
                    .chunks_exact(4)
                    .map(|v| {
                        let q = left.mul(&as_quat(v.try_into().unwrap())).mul(&right);
                        [q.x, q.y, q.z, q.w]
                    })
                    .collect();
                motion.rotations.insert(entry.name.clone(), TimedTrack { times, values, interpolation });
            }
            else {
                let source_parent = parents[node].and_then(|p| world[p]).unwrap_or(Affine3::IDENTITY);
                let target_parent = entry.parent.map(|p| rest[p.0 as usize]).unwrap_or(Affine3::IDENTITY);
                if rest_source.t[1] <= 1e-4 || rest_target.t[1] <= 1e-4 {
                    return Err(unsupported("hips has no positive T-pose height"));
                }
                let scale = rest_target.t[1] / rest_source.t[1];
                rigid_rotation("source hip parent", source_parent)?;
                let tx = target_parent.inverse().ok_or_else(|| fail("singular target hip parent"))?.then(&source_parent);
                let values = values
                    .chunks_exact(3)
                    .enumerate()
                    .map(|(i, v)| {
                        let v: Vec3 = v.try_into().unwrap();
                        let offset = if stride == 1 || i % 3 == 1 { sub3(v, local_source.t) } else { v };
                        scale3(tx.m.apply(offset), scale)
                    })
                    .collect();
                motion.translations.insert(entry.name.clone(), TimedTrack { times, values, interpolation });
            }
        }
        else if let Some((expression, preset)) = roles.expressions.get(&node) {
            if path != AnimationPath::Translation || *preset && matches!(expression.as_str(), "lookUp" | "lookDown" | "lookLeft" | "lookRight")
            {
                return Err(fail(format!("invalid VRMA channel for expression {expression:?}")));
            }
            let Some(pose) = document.clip(&format!("VRM:{expression}")).filter(|p| p.length == 1 && p.timed_motion.is_none())
            else {
                warn(format!("target has no imported expression {expression:?}"))?;
                continue;
            };
            let values = values.chunks_exact(3).map(|v| v[0]).collect();
            motion.expressions.insert(expression.clone(), bind_expression(pose, TimedTrack { times, values, interpolation }));
        }
        else if roles.look_at == Some(node) && path == AnimationPath::Rotation {
            let Some(maps) = document.expression_gaze() else {
                warn(format!("lookAt node {node} needs a target with VRM expression gaze; reimport an older VRM project"))?;
                continue;
            };
            let directions: BTreeMap<_, _> = [
                ("lookLeft", maps.horizontal_outer), ("lookRight", maps.horizontal_outer),
                ("lookDown", maps.vertical_down), ("lookUp", maps.vertical_up),
            ].into_iter().filter_map(|(direction, map)| {
                let clip = document.clip(&format!("VRM:{direction}"))?;
                (clip.length == 1 && clip.timed_motion.is_none() && clip.expression_overrides.is_some())
                    .then(|| (direction.to_owned(), bind_expression(clip, map)))
            }).collect();
            if directions.is_empty() {
                warn(format!("lookAt node {node} has no imported directional expression bindings"))?;
                continue;
            }
            let values = values.chunks_exact(4).map(|v| v.try_into().unwrap()).collect();
            motion.gaze = Some(TimedExpressionGaze { rotation: TimedTrack { times, values, interpolation }, directions });
        }
        else {
            warn(format!("unbound {path:?} channel on node {node}"))?;
        }
    }
    if (motion.expressions.len() > 1 || motion.gaze.is_some()) && motion.expressions.values().any(|e| e.overrides.is_none()) {
        return Err(unsupported("reimport the target VRM 1.0: multi-expression playback needs the avatar's override rules"));
    }
    let length = ((f64::from(motion.duration) * f64::from(TimedMotion::FPS)).ceil() as i32).max(1);
    let clip = ClipRecord {
        name: name.trim().into(),
        length,
        loop_mode: Default::default(),
        window: None,
        fbx_motion: None,
        vmd_motion: None,
        timed_motion: Some(motion),
        binary_expression: false,
        expression_overrides: None,
        material_poses: Vec::new(),
        tracks: Vec::new(),
        translations: Vec::new(),
        objects: Vec::new(),
        morphs: Vec::new(),
    };
    clip.validate()?;
    clip.timed_motion.as_ref().expect("made above").check_targets(document)?;
    if document.clip(&clip.name).is_some() {
        return Err(fail(format!("clip {:?} already exists", clip.name)));
    }
    Ok(PreparedVrma { clip, warnings })
}

fn bind_expression<T>(pose: &ClipRecord, weight: T) -> TimedExpression<T> {
    TimedExpression {
        weight,
        binary: pose.binary_expression,
        overrides: pose.expression_overrides,
        morphs: pose.morphs.iter().map(|m| (m.definition, m.morph.clone(), m.keys[0].weight)).collect(),
        materials: pose.material_poses.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MaterialPose, MaterialUvTransform};
    use media_skeletal_animation::{JointRecord, JointRole};
    use serde_json::json;

    fn source(bad_time: bool) -> Vec<u8> {
        let time = if bad_time { 0.0 } else { 0.375 };
        let z = std::f32::consts::FRAC_1_SQRT_2;
        // Rest +90° about Z. The action adds +90° about local X (world +Y).
        let samples =
            [0.0f32, time, 0., 0., z, z, 0.5, 0.5, 0.5, 0.5, 0., 1., 0., 0.2, 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 0., 1., 0., 0., 0., 1.];
        let buf: Vec<_> = samples.into_iter().flat_map(f32::to_le_bytes).collect();
        let layout = [(0, 8, "SCALAR"), (8, 32, "VEC4"), (40, 24, "VEC3"), (64, 24, "VEC3"), (88, 32, "VEC4")];
        let views: Vec<_> = layout.iter().map(|(offset, length, _)| json!({"buffer": 0,"byteOffset":offset,"byteLength":length})).collect();
        let mut acc: Vec<_> =
            layout.iter().enumerate().map(|(i, (_, _, typ))| json!({"bufferView":i,"componentType":5126,"count":2,"type":typ})).collect();
        acc[0]["min"] = json!([0]);
        acc[0]["max"] = json!([time]);
        let channels: Vec<_> = [(0, "rotation"), (0, "translation"), (1, "translation"), (2, "rotation")]
            .iter()
            .enumerate()
            .map(|(sampler, (node, path))| json!({"sampler":sampler,"target":{"node":node,"path":path}}))
            .collect();
        let data = json!({"asset":{"version":"2.0"}, "scene":0, "scenes":[{"nodes":[0,1,2]}],
            "nodes":[{"name":"sourceJoint","translation":[0,1,0],"rotation":[0.,0.,z,z]}, {}, {}],
            "extensions":{"VRMC_vrm_animation":{"specVersion":"1.0","humanoid":{"humanBones":{"hips":{"node":0}}},
                "expressions":{"preset":{"happy":{"node":1}}}, "lookAt":{"node":2}}},
            "buffers":[{"byteLength":buf.len()}],"bufferViews":views,"accessors":acc,
            "animations":[{"channels":channels,"samplers":[{"input":0,"output":1},{"input":0,"output":2,"interpolation":"STEP"},
                {"input":0,"output":3},{"input":0,"output":4}]}]});
        data_binary_glb::write(data.to_string().as_bytes(), &buf).unwrap()
    }

    #[test]
    fn source_seconds_bind_rotation_root_step_and_binary_material_to_one_clip() {
        let mut doc = MeshDocument::new();
        doc.set_skeleton(&[JointRecord {
            name: "differentTargetJoint".into(),
            parent: None,
            head: [0., 2000., 0.],
            tail: [0., 2200., 0.],
            up: [0., 0., 1.],
            role: JointRole::Deform,
            hinge: None,
        }])
        .unwrap();
        doc.set_humanoid(BTreeMap::from([("hips".into(), "differentTargetJoint".into())])).unwrap();
        doc.add_clip(ClipRecord {
            name: "VRM:happy".into(),
            length: 1,
            window: None,
            loop_mode: Default::default(),
            fbx_motion: None,
            vmd_motion: None,
            timed_motion: None,
            binary_expression: true,
            expression_overrides: None,
            material_poses: vec![MaterialPose {
                slot: 0,
                uv_transform: Some(MaterialUvTransform { scale: [1.; 2], offset: [0.25, 0.] }),
                ..Default::default()
            }],
            morphs: vec![],
            tracks: vec![],
            translations: vec![],
            objects: vec![],
        })
        .unwrap();
        let bytes = source(false);
        assert!(prepare_vrma(&doc, &bytes, "strict", 0, true).unwrap_err().message.contains("lookAt"));
        assert!(prepare_vrma(&doc, &source(true), "bad clock", 0, false).is_err());
        assert!(prepare_vrma(&doc, &bytes, "missing take", 1, false).is_err());
        let parsed = prepare_vrma(&doc, &bytes, "motion", 0, false).unwrap();
        assert_eq!(parsed.warnings.len(), 1);
        assert_eq!(parsed.clip.length, 12);
        doc.add_clip(parsed.clip).unwrap();
        let doc = MeshDocument::from_json(&doc.to_json().unwrap()).unwrap();
        let pre = doc.evaluate_clip_at_rate("motion", 4.49, Some(24.)).unwrap();
        assert!(pre.material_poses.is_empty());
        let mid = doc.evaluate_clip_at_rate("motion", 4.5, Some(24.)).unwrap();
        assert!(mid.material_poses.is_empty(), "VRM's binary boundary is strictly greater than 0.5");
        let after = doc.evaluate_clip_at_rate("motion", 4.51, Some(24.)).unwrap();
        assert_eq!(after.material_poses[0].uv_transform.unwrap().offset, [0.25, 0.]);
        let world = mid.joint_world().unwrap().unwrap();
        assert!(distance3(world[0].apply_vector([0., 0., 1.]), [std::f32::consts::FRAC_1_SQRT_2, 0., std::f32::consts::FRAC_1_SQRT_2]) < 1e-5);
        assert_eq!(world[0].t, [0., 2000., 0.]);
        assert_eq!(mid, doc.evaluate_clip("motion", 5.625).unwrap());
        let end = doc.evaluate_clip_at_rate("motion", 9., Some(24.)).unwrap();
        assert!(distance3(end.joint_world().unwrap().unwrap()[0].t, [400., 2000., 0.]) < 1e-3);
    }
}
