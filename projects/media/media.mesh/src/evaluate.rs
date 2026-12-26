//! 统一求值：同一修订、同一时刻的关节姿势、摆放位移、形态权重与蒙皮结果。
//!
//! 片段里的旋转、位移、摆放与形态四条通道在这里按同一套时钟采样，得到一份
//! [`EvaluatedState`]；[`MeshDocument::evaluated_view`] 再把这份状态烘成一张
//! 只用于审看或导出的求值视图，保留原对象身份、材质槽与内嵌贴图，所以带姿态
//! 的材质通道和对象拾取仍然指向原材质、原对象。求值视图是临时快照，从不改写
//! 原文档：修订号、片段与编辑历史都留原样。

use std::collections::BTreeMap;

use geometry::{Affine3, Mat3, Quat, Vec3, add3, normalize3, scale3};
use media_motion::{Key, LoopMode, Track};
use media_skeletal_animation::{Influence, JointId, Pose, Skeleton, Skin};
use media_types::Error;

use crate::clip::ClipRecord;
use crate::document::{DefinitionId, MeshDocument, ObjectId};
use crate::morph;
use crate::skin::WeightedVertex;
use crate::Mesh;

/// 一个时刻的完整求值输入：骨架姿势、摆放位移与形态权重覆盖。
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluatedState {
    /// Complete posed joint world matrices when the source uses affine motion.
    pub affine_world: Option<Vec<Affine3>>,
    pub material_poses: Vec<crate::MaterialPose>,
    /// 求值使用的骨架；没有骨架时姿态只能保持静置。
    pub skeleton: Option<Skeleton>,
    /// 关节旋转与位移。
    pub pose: Pose,
    /// 摆放的局部位移偏移量，单位毫米，加在摆放静置平移上。
    pub object_offsets: BTreeMap<ObjectId, Vec3>,
    /// 按「定义 + 形态名」覆盖形态权重；未列出的形态保持文档写入的权重。
    pub morph_weights: BTreeMap<(DefinitionId, String), f32>,
}

impl Default for EvaluatedState {
    fn default() -> Self {
        Self::new()
    }
}

impl EvaluatedState {
    /// 一份没有任何运动的求值状态：静置、零位移、无形态覆盖。
    #[must_use]
    pub fn new() -> Self {
        Self { material_poses: Vec::new(), affine_world: None, skeleton: None, pose: Pose::default(), object_offsets: BTreeMap::new(), morph_weights: BTreeMap::new() }
    }

    /// 是否没有任何关节运动、摆放位移或形态覆盖。
    #[must_use]
    pub fn is_rest(&self) -> bool {
        self.affine_world.is_none() && self.pose.is_rest() && self.object_offsets.values().all(|offset| offset.iter().all(|value| *value == 0.0)) && self.morph_weights.is_empty() && self.material_poses.is_empty()
    }

    /// The single joint transform source used for readback, skinning and checks.
    pub fn joint_world(&self) -> Result<Option<Vec<Affine3>>, Error> {
        match (&self.skeleton, &self.affine_world) {
            (Some(skeleton), Some(world)) if world.len() == skeleton.len() => Ok(Some(world.clone())),
            (_, Some(_)) => Err(Error::invalid_input("affine pose does not match its skeleton")),
            (Some(skeleton), None) => Ok(Some(skeleton.world(&self.pose)?)),
            (None, None) if self.pose.is_rest() => Ok(None),
            _ => Err(Error::invalid_input("a posed view needs a skeleton to solve the pose")),
        }
    }
}

/// 与 [`media_skeletal_animation::Clip`] 同一套循环规则的标量/向量轨道采样。
///
/// 重播片段在末键到片段结尾之间回到首键，其他播放方式交给轨道自身的钳制；
/// 旋转通道走 `Clip::sample`，其余三条通道走这里，所以同一种播放方式对每条
/// 通道含义一致。
fn sample_looped<T: media_motion::Lerp>(track: &Track<T>, clip: &media_skeletal_animation::Clip, frame: f32) -> Option<T> {
    let at = clip.local_frame(frame);
    let first = track.keys.first()?;
    let last = track.keys.last()?;
    if clip.loop_mode() != LoopMode::Repeat {
        return track.at(at);
    }
    if at <= first.at as f32 {
        return Some(first.value.clone());
    }
    if (last.at as f32) < at {
        let span = (clip.length() - last.at) as f32;
        if span <= 0.0 {
            return Some(first.value.clone());
        }
        return Some(T::lerp(&last.value, &first.value, (at - last.at as f32) / span));
    }
    track.at(at)
}

/// 把一条按帧打点的轨道装好并核对关键帧顺序。
fn keyed<T: Clone>(clip: &str, label: &str, keys: Vec<Key<T>>) -> Result<Track<T>, Error> {
    if keys.is_empty() {
        return Err(Error::invalid_input(format!("clip `{clip}`: the track `{label}` has no keys")));
    }
    let track = Track::new(keys);
    if !track.is_sorted() {
        return Err(Error::invalid_input(format!("clip `{clip}`: the keys of `{label}` must ascend")));
    }
    Ok(track)
}

/// 把权重轨道采样得到的权重填进 `f32`；权重必须是有限数。
fn checked_weight(weight: f32, clip: &str, track: &str) -> Result<f32, Error> {
    if weight.is_finite() { Ok(weight) } else { Err(Error::invalid_input(format!("clip `{clip}`: the track `{track}` produced a non-finite weight"))) }
}

impl MeshDocument {
    /// 采样文档里存的一个片段，产出全部通道在同一帧的求值状态。
    ///
    /// `frame` 是项目帧：片段带时间窗时先经过 [`media_motion::TimeWindow`] 映射，
    /// 窗外拒绝而不是悄悄钳到边缘。关节按名字解析，摆放与形态同样按名字解析；
    /// 任何名字在求值那一刻找不到都显式拒绝，避免把动作写到错误的骨头或对象上。
    ///
    /// # Errors
    /// 片段不存在、帧不是有限数或落在窗外、关节/摆放/定义/形态名失效、轨道乱序
    /// 或曲线不合格。
    pub fn evaluate_clip(&self, name: &str, frame: f32) -> Result<EvaluatedState, Error> {
        self.evaluate_clip_at_rate(name, frame, None)
    }

    /// Samples a project frame; for source-clock clips an omitted rate uses the source FPS.
    pub fn evaluate_clip_at_rate(&self, name: &str, frame: f32, fps: Option<f32>) -> Result<EvaluatedState, Error> {
        if !frame.is_finite() {
            return Err(Error::invalid_input("a clip frame must be a finite number"));
        }
        let record = self.clip(name).ok_or_else(|| Error::invalid_input(format!("the document has no clip `{name}`")))?;
        let local = match &record.window {
            Some(window) => window
                .local(frame)
                .ok_or_else(|| Error::invalid_input(format!("frame {frame} is outside the window of `{name}`")))?,
            None if record.vmd_motion.is_some() => {
                let fps = fps.unwrap_or(crate::VmdMotion::FPS);
                if !fps.is_finite() || fps <= 0.0 {
                    return Err(Error::invalid_input("VMD invalid evaluation rate"));
                }
                (f64::from(frame) / f64::from(fps) * f64::from(crate::VmdMotion::FPS))
                    .clamp(0.0, f64::from(record.length)) as f32
            }
            None => frame,
        };
        let timed_at = if let Some(motion) = &record.timed_motion {
            let fps = fps.unwrap_or(crate::TimedMotion::FPS);
            if !fps.is_finite() || fps <= 0.0 { return Err(Error::invalid_input("invalid timed motion playback rate")); }
            Some((frame / fps).clamp(0.0, motion.duration))
        } else { None };
        let skeleton = self.skeleton().cloned();
        if skeleton.is_none() && !(record.tracks.is_empty() && record.translations.is_empty()) {
            return Err(Error::invalid_input(format!("clip `{name}` moves joints, which needs a document skeleton")));
        }
        let mut clip = media_skeletal_animation::Clip::new(&record.name, record.length)?;
        clip.set_loop_mode(record.loop_mode);
        let mut state = EvaluatedState { material_poses: record.material_poses.clone(), ..EvaluatedState::new() };
        if let Some(motion) = &record.fbx_motion {
            state.affine_world = Some(motion.sample(skeleton.as_ref(), frame, fps)?);
        }
        if let Some(skeleton) = &skeleton {
            for track in &record.tracks {
                let joint = skeleton
                    .joint_by_name(&track.joint)
                    .ok_or_else(|| Error::invalid_input(format!("clip `{name}` names the unknown joint `{}`", track.joint)))?;
                for key in &track.keys {
                    let rotation = Quat::from_axis_angle(key.axis, key.degrees).ok_or_else(|| {
                        Error::invalid_input(format!("the key at frame {} of `{name}` has no axis for `{}`", key.at, track.joint))
                    })?;
                    clip.insert_key(joint, Key { at: key.at, value: rotation, ease: key.ease, curve: key.curve })?;
                }
            }
            let mut pose = clip.sample(local)?.fitted(skeleton);
            if let Some(motion) = &record.vmd_motion { motion.sample(skeleton, local, &mut pose)?; }
            for track in &record.translations {
                let joint = skeleton
                    .joint_by_name(&track.joint)
                    .ok_or_else(|| Error::invalid_input(format!("clip `{name}` names the unknown joint `{}`", track.joint)))?;
                let keys = track
                    .keys
                    .iter()
                    .map(|key| Key { at: key.at, value: key.offset, ease: key.ease, curve: key.curve })
                    .collect::<Vec<Key<Vec3>>>();
                let sampled = keyed(&record.name, &track.joint, keys)?;
                if let Some(offset) = sample_looped(&sampled, &clip, local) {
                    pose.translate(joint, offset)?;
                }
            }
            if let Some((motion, at)) = record.timed_motion.as_ref().zip(timed_at) { motion.sample_pose(skeleton, at, &mut pose)?; }
            state.pose = pose;
            state.skeleton = Some(skeleton.clone());
        }
        for track in &record.morphs {
            let definition = self
                .definition(DefinitionId(track.definition))
                .ok_or_else(|| Error::invalid_input(format!("clip `{name}` names the missing definition {}", track.definition)))?;
            let morph = definition
                .morphs
                .iter()
                .find(|morph| morph.name == track.morph)
                .ok_or_else(|| Error::invalid_input(format!("clip `{name}` names the unknown morph `{}` of `{}`", track.morph, definition.name)))?;
            let keys = track
                .keys
                .iter()
                .map(|key| Key { at: key.at, value: key.weight, ease: key.ease, curve: key.curve })
                .collect::<Vec<Key<f32>>>();
            let sampled = keyed(&record.name, &track.morph, keys)?;
            let weight = sample_looped(&sampled, &clip, local).unwrap_or(morph.weight);
            state
                .morph_weights
                .insert((definition.id, morph.name.clone()), checked_weight(weight, &record.name, &track.morph)?);
        }
        for track in &record.objects {
            let object = self
                .objects
                .iter()
                .find(|object| object.name == track.object)
                .ok_or_else(|| Error::invalid_input(format!("clip `{name}` names the unknown placement `{}`", track.object)))?;
            let keys = track
                .keys
                .iter()
                .map(|key| Key { at: key.at, value: key.offset, ease: key.ease, curve: key.curve })
                .collect::<Vec<Key<Vec3>>>();
            let sampled = keyed(&record.name, &track.object, keys)?;
            let offset = sample_looped(&sampled, &clip, local).unwrap_or([0.0, 0.0, 0.0]);
            state.object_offsets.insert(object.id, offset);
        }
        if let Some((motion, at)) = record.timed_motion.as_ref().zip(timed_at) { motion.sample_expressions(self, at, &mut state)?; }
        Ok(state)
    }

    /// 把一份求值状态烘成只读审看视图，同时保留对象身份、材质槽与内嵌贴图。
    ///
    /// 求值顺序与导出和测量共用：控制笼 → 形态 → 蒙皮 → 修改器栈；每个可见摆放
    /// 得到一份世界空间的求值网格，摆放在视图里回到恒等变换。视图里的对象 id、
    /// 名称、材质槽与贴图都来自原文档，所以 `material` 与 `objectId` 通道在带
    /// 姿态的图上仍指向原材质、原对象。原文档不被改写。
    ///
    /// # Errors
    /// 非静置姿态缺少骨架、绑定点指向越界关节、权重或形态求值失败、修改器栈失败。
    pub fn evaluated_view(&self, state: &EvaluatedState) -> Result<MeshDocument, Error> {
        let skeleton = state.skeleton.as_ref();
        let world = state.joint_world()?;
        let skin = match skeleton {
            Some(skeleton) => Some(Skin::bind(skeleton, Affine3::IDENTITY)?),
            None => None,
        };
        // 同一份定义被多个可见摆放引用时必须各自烘一份世界网格：共享几何不能
        // 同时带上两个不同的摆放变换。只被一个可见摆放使用的定义保留原 id。
        let mut uses: BTreeMap<DefinitionId, usize> = BTreeMap::new();
        for object in self.objects.iter().filter(|object| object.visible) {
            *uses.entry(object.definition).or_insert(0) += 1;
        }
        let mut view = self.clone();
        self.validate_material_pose_slots(&state.material_poses)?;
        for &pose in &state.material_poses {
            pose.validate()?;
            if let Some(color) = pose.base_color {
                view.set_material_base_factor(pose.slot, Some(color))?;
            }
            if let Some(uv) = pose.uv_transform {
                view.set_material_uv_transform(pose.slot, uv)?;
            }
            let legacy_outline_uv = pose.uv_transform.and_then(|uv| {
                view.materials()[usize::from(pose.slot)].mtoon.and_then(|m| m.outline).and_then(|o| o.mask)
                    .filter(|mask| mask.legacy_red).map(|_| uv)
            });
            if pose.has_mtoon_channels() || legacy_outline_uv.is_some() {
                let mut shade = view.materials()[usize::from(pose.slot)].mtoon.expect("validated MToon slot");
                if let Some(color) = pose.shade_color { shade.shade_color = color; }
                if let Some(color) = pose.rim_color {
                    shade.rim.get_or_insert_with(crate::MtoonRim::default).color = color;
                }
                if let Some(color) = pose.matcap_color {
                    shade.rim.as_mut().and_then(|rim| rim.matcap.as_mut()).expect("validated MatCap texture").factor = color;
                }
                if let Some(color) = pose.outline_color {
                    shade.outline.as_mut().expect("validated outline").color = color;
                }
                if let Some(uv) = legacy_outline_uv {
                    let mask = shade.outline.as_mut().and_then(|o| o.mask.as_mut()).expect("legacy outline width map");
                    // Outline masks apply transforms in top-left coordinates.
                    let [x, y] = uv.offset;
                    mask.transform = crate::MaterialUvTransform { scale: uv.scale, offset: [x, 1.0 - uv.scale[1] - y] };
                }
                view.set_material_mtoon(pose.slot, Some(shade))?;
            }
            if let Some(color) = pose.emission_color {
                let existing = view.materials().get(usize::from(pose.slot)).and_then(|slot| slot.emission);
                let mut emission = existing.unwrap_or(crate::EmissionLayer {
                    texture: None, mask: None, color, strength: 1.0, mode: crate::EmissionMode::GltfAdd,
                });
                emission.color = color;
                view.set_material_emission(pose.slot, Some(emission))?;
            }
        }
        view.definitions.clear();
        let mut next_definition = self.next_definition.max(self.definitions.iter().map(|definition| definition.id.0 + 1).max().unwrap_or(0));
        let mut placed_objects = Vec::new();
        for object in self.objects.iter().filter(|object| object.visible) {
            let original = self
                .definition(object.definition)
                .ok_or_else(|| Error::invalid_input(format!("object {} names missing definition {}", object.id.0, object.definition.0)))?;
            let keep_id = uses.get(&object.definition).copied().unwrap_or(0) == 1 && object.material_overrides.is_empty();
            let definition_id = if keep_id {
                object.definition
            }
            else {
                let id = DefinitionId(next_definition);
                next_definition += 1;
                id
            };
            let offset = state.object_offsets.get(&object.id).copied().unwrap_or([0.0, 0.0, 0.0]);
            let placement = Affine3 { m: object.transform.m, t: add3(object.transform.t, offset) };
            let evaluated = evaluate_definition(original, &placement, state, skeleton, skin.as_ref(), world.as_deref())?;
            let mut definition = original.clone();
            definition.id = definition_id;
            definition.mesh = evaluated;
            definition.modifiers.clear();
            definition.morphs.clear();
            if !object.material_overrides.is_empty() {
                let mut remapped = definition.mesh.clone();
                let changes: Vec<(crate::FaceId, u16)> = remapped
                    .faces()
                    .filter_map(|face| object.material_overrides.get(&face.material).map(|target| (face.id, *target)))
                    .collect();
                for (face, target) in changes {
                    remapped.set_material(face, target)?;
                }
                definition.mesh = remapped;
            }
            view.definitions.push(definition);
            let mut placed = object.clone();
            placed.definition = definition_id;
            placed.transform = Affine3::IDENTITY;
            placed.material_overrides.clear();
            placed_objects.push(placed);
        }
        view.objects = placed_objects;
        view.next_definition = next_definition;
        Ok(view)
    }
}

/// 求值一个定义在一个摆放下的世界空间网格。
fn evaluate_definition(
    definition: &crate::document::Definition,
    placement: &Affine3,
    state: &EvaluatedState,
    skeleton: Option<&Skeleton>,
    skin: Option<&Skin>,
    world: Option<&[Affine3]>,
) -> Result<Mesh, Error> {
    let mut morphs = definition.morphs.clone();
    for morph in &mut morphs {
        if let Some(weight) = state.morph_weights.get(&(definition.id, morph.name.clone())) {
            morph.weight = *weight;
        }
    }
    let mut cage = morph::apply(&definition.mesh, &morphs)?;
    let ids: Vec<_> = cage.vertices().map(|vertex| vertex.id).collect();
    let positions: Vec<Vec3> = cage.vertices().map(|vertex| placement.apply_point(vertex.position)).collect();
    let moved = if definition.weights.is_empty() {
        transform_corner_normals(&mut cage, |_| placement.m.normal_matrix())?;
        positions
    }
    else {
        let (Some(_skeleton), Some(skin), Some(world)) = (skeleton, skin, world) else {
            return Err(Error::invalid_input(format!(
                "definition `{}` carries weights, so a non-rest view needs a skeleton",
                definition.name
            )));
        };
        let mut by_vertex = BTreeMap::new();
        for weighted in &definition.weights {
            let mut influences = Vec::with_capacity(weighted.influences.len());
            for influence in &weighted.influences {
                let joint = usize::try_from(influence.joint)
                    .ok()
                    .filter(|joint| *joint < world.len())
                    .ok_or_else(|| {
                        Error::invalid_input(format!(
                            "vertex {} names joint {} of {}",
                            weighted.vertex.0,
                            influence.joint,
                            world.len()
                        ))
                    })?;
                influences.push(Influence { joint: JointId(joint as u32), weight: influence.weight });
            }
            by_vertex.insert(weighted.vertex.0, influences);
        }
        let influences: Vec<Vec<Influence>> = ids.iter().map(|id| by_vertex.remove(&id.0).unwrap_or_default()).collect();
        let moved = skin.deform(&positions, &influences, world, &Affine3::IDENTITY)?;
        if !cage.corner_normals().is_empty() {
            let transforms: Vec<_> = world.iter().zip(&skin.joints).map(|(posed, rest)| {
                rest.m.inverse().map(|inverse| posed.m.then(&inverse).then(&placement.m))
                    .ok_or_else(|| Error::invalid_input("normal: singular joint bind"))
            }).collect::<Result<_, _>>()?;
            let by_vertex: BTreeMap<_, _> = ids.iter().copied().zip(&influences).map(|(id, links)| {
                let mut columns = [[0.0; 3]; 3];
                for link in links {
                    let matrix = transforms[link.joint.0 as usize];
                    for (sum, column) in columns.iter_mut().zip([matrix.x, matrix.y, matrix.z]) {
                        *sum = add3(*sum, scale3(column, link.weight));
                    }
                }
                (id, Mat3::from_columns(columns[0], columns[1], columns[2]).normal_matrix())
            }).collect();
            transform_corner_normals(&mut cage, |vertex| by_vertex.get(&vertex).copied().flatten())?;
        }
        moved
    };
    for (index, id) in ids.iter().enumerate() {
        cage.set_position(*id, moved[index])?;
    }
    cage.evaluate(&definition.modifiers)
}

/// The evaluated cage is already in world space. Transform each authored
/// normal by the same local linear blend as its vertex before baking identity.
/// Singular blends have no unique normal, so those corners use geometry normals.
fn transform_corner_normals(cage: &mut Mesh, matrix: impl Fn(crate::VertexId) -> Option<Mat3>) -> Result<(), Error> {
    if cage.corner_normals().is_empty() { return Ok(()); }
    let faces: BTreeMap<_, _> = cage.faces().map(|face| (face.id, &face.vertices)).collect();
    let normals: Vec<_> = cage.corner_normals().iter().filter_map(|sample| {
        let vertex = *faces.get(&sample.face)?.get(sample.corner as usize)?;
        let normal = normalize3(matrix(vertex)?.apply(sample.normal))?;
        Some(crate::CornerNormal { normal, ..*sample })
    }).collect();
    cage.clear_corner_normals();
    cage.set_corner_normals(&normals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_skeletal_animation::{Ease, JointRecord, LoopMode};
    use media_motion::TimeWindow;

    use crate::clip::{MorphTrack, ObjectKey, ObjectTrack, RotationKey, RotationTrack, TranslationKey, TranslationTrack, WeightKey, ClipRecord};
    use crate::morph::{Morph, VertexOffset};
    use crate::skin::WeightedVertex;
    use crate::VertexId;

    fn joint(name: &str, parent: Option<&str>, head: Vec3, tail: Vec3) -> JointRecord {
        JointRecord {
            name: name.to_owned(),
            parent: parent.map(str::to_owned),
            head,
            tail,
            up: [0.0, 0.0, 1.0],
            role: media_skeletal_animation::JointRole::Deform,
            hinge: None,
        }
    }

    /// A 100 mm crate bound to a two-joint chain, with one morph key and a second
    /// unskinned placement.
    fn staged() -> (MeshDocument, DefinitionId, ObjectId, ObjectId) {
        let mut document = MeshDocument::new();
        let part = document.add_definition("part", Mesh::boxy([100.0, 100.0, 100.0])).expect("a box");
        let prop = document.add_definition("prop", Mesh::boxy([20.0, 20.0, 20.0])).expect("a box");
        let placed = document.add_object("part", part, Affine3::IDENTITY).expect("a placement");
        let pushed = document.add_object("prop", prop, Affine3::translate([300.0, 0.0, 0.0])).expect("a placement");
        document
            .set_skeleton(&[joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0]), joint("child", Some("root"), [0.0, 100.0, 0.0], [0.0, 200.0, 0.0])])
            .expect("a skeleton");
        let ids: Vec<VertexId> = document.definition_mesh(part).expect("a cage").vertices().map(|vertex| vertex.id).collect();
        let weights: Vec<WeightedVertex> = ids
            .iter()
            .map(|vertex| WeightedVertex { vertex: *vertex, influences: vec![crate::skin::Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(part, weights).expect("a binding");
        let offsets = ids.iter().map(|vertex| VertexOffset { vertex: *vertex, offset: [0.0, 10.0, 0.0] }).collect();
        document.add_morph(part, Morph { normal_offsets: Vec::new(), name: "lift".to_owned(), weight: 0.0, offsets }).expect("a morph");
        (document, part, placed, pushed)
    }

    #[test]
    fn a_stored_clip_samples_rotation_translation_morph_and_placement() {
        let (mut document, part, _placed, pushed) = staged();
        let clip = ClipRecord {
            fbx_motion: None,
            vmd_motion: None,
            timed_motion: None,
            binary_expression: false,
            expression_overrides: None,
            material_poses: Vec::new(),
            name: "mix".to_owned(),
            length: 8,
            loop_mode: LoopMode::Once,
            window: Some(TimeWindow::once(10, 8)),
            tracks: vec![RotationTrack {
                joint: "root".to_owned(),
                keys: vec![
                    RotationKey { at: 0, axis: [0.0, 0.0, 1.0], degrees: 0.0, ease: Ease::Linear, curve: None },
                    RotationKey { at: 8, axis: [0.0, 0.0, 1.0], degrees: 90.0, ease: Ease::Linear, curve: None },
                ],
            }],
            translations: vec![TranslationTrack {
                joint: "root".to_owned(),
                keys: vec![
                    TranslationKey { at: 0, offset: [0.0, 0.0, 0.0], ease: Ease::Linear, curve: None },
                    TranslationKey { at: 8, offset: [0.0, 0.0, 80.0], ease: Ease::Linear, curve: None },
                ],
            }],
            objects: vec![ObjectTrack {
                object: "prop".to_owned(),
                keys: vec![
                    ObjectKey { at: 0, offset: [0.0, 0.0, 0.0], ease: Ease::Linear, curve: None },
                    ObjectKey { at: 8, offset: [20.0, 0.0, 0.0], ease: Ease::Linear, curve: None },
                ],
            }],
            morphs: vec![MorphTrack {
                definition: part.0,
                morph: "lift".to_owned(),
                keys: vec![
                    WeightKey { at: 0, weight: 0.0, ease: Ease::Linear, curve: None },
                    WeightKey { at: 8, weight: 1.0, ease: Ease::Linear, curve: None },
                ],
            }],
        };
        document.add_clip(clip).expect("a clip");
        // Project frame 14 is local frame 4 under the window: everything halfway.
        let state = document.evaluate_clip("mix", 14.0).expect("a state");
        assert!(state.skeleton.is_some());
        let root = state.skeleton.as_ref().and_then(|skeleton| skeleton.joint_by_name("root")).expect("root");
        let turned = state.pose.rotation(root);
        assert!((turned.w - 0.923_879_5).abs() < 1e-4 && (turned.z - 0.382_683_4).abs() < 1e-4, "45 degrees: {turned:?}");
        assert!((state.pose.translation(root)[2] - 40.0).abs() < 1e-4, "half of 80 mm: {:?}", state.pose.translation(root));
        assert_eq!(state.object_offsets.get(&pushed), Some(&[10.0, 0.0, 0.0]));
        assert!((state.morph_weights.get(&(part, "lift".to_owned())).copied().expect("a weight") - 0.5).abs() < 1e-5);
        assert!(!state.is_rest());
        // The consumer evaluates the same state: the crate corner turns about the
        // root head, lifts 40 mm and receives half of a 10 mm morph.
        let view = document.evaluated_view(&state).expect("a view");
        let definition = view.objects().iter().find(|object| object.name == "part").expect("part").definition;
        let corner = view.definition_mesh(definition).expect("a mesh").vertices().next().expect("a corner").position;
        // World point after skin (root 45° about Z and +40 z) of local (-50,-50,-50) + morph 5 mm.
        let local = [-50.0, -45.0, -50.0];
        let cos = (45.0f32).to_radians().cos();
        let sin = (45.0f32).to_radians().sin();
        let expected = [
            local[0] * cos - local[1] * sin,
            local[0] * sin + local[1] * cos,
            local[2] + 40.0,
        ];
        // The first vertex of a boxy is (-50,-50,-50); its skin is the root rotation.
        for axis in 0..3 {
            assert!((corner[axis] - expected[axis]).abs() < 1e-3, "axis {axis}: {corner:?} vs {expected:?}");
        }
        // The unskinned prop keeps its placement and moves ten millimetres along x.
        let prop = view.objects().iter().find(|object| object.name == "prop").expect("prop").definition;
        let centre = view.definition_mesh(prop).expect("a mesh").bounds();
        assert!(((centre.min[0] + centre.max[0]) / 2.0 - 310.0).abs() < 1e-4, "prop centre moved to x = 310: {centre:?}");
        // The original document is never rewritten.
        assert_eq!(document.summary().clips, 1);
        assert!(document.clip("mix").is_some());
        // Outside the window is refused, not clamped.
        let error = document.evaluate_clip("mix", 9.0).expect_err("before the window");
        assert!(error.message.contains("outside the window"), "{}", error.message);
        let error = document.evaluate_clip("mix", 18.0).expect_err("at the window end");
        assert!(error.message.contains("outside the window"), "{}", error.message);
        let error = document.evaluate_clip("nope", 14.0).expect_err("no such clip");
        assert!(error.message.contains("no clip"), "{}", error.message);
    }

    #[test]
    fn a_repeating_clip_closes_every_channel_back_to_its_first_key() {
        let (mut document, part, _placed, pushed) = staged();
        let clip = ClipRecord {
            fbx_motion: None,
            vmd_motion: None,
            timed_motion: None,
            binary_expression: false,
            expression_overrides: None,
            material_poses: Vec::new(),
            name: "loop".to_owned(),
            length: 8,
            loop_mode: LoopMode::Repeat,
            window: None,
            tracks: Vec::new(),
            translations: vec![TranslationTrack {
                joint: "root".to_owned(),
                keys: vec![
                    TranslationKey { at: 0, offset: [0.0, 0.0, 0.0], ease: Ease::Linear, curve: None },
                    TranslationKey { at: 4, offset: [0.0, 0.0, 80.0], ease: Ease::Linear, curve: None },
                ],
            }],
            objects: vec![ObjectTrack {
                object: "prop".to_owned(),
                keys: vec![
                    ObjectKey { at: 0, offset: [0.0, 0.0, 0.0], ease: Ease::Linear, curve: None },
                    ObjectKey { at: 4, offset: [20.0, 0.0, 0.0], ease: Ease::Linear, curve: None },
                ],
            }],
            morphs: vec![MorphTrack {
                definition: part.0,
                morph: "lift".to_owned(),
                keys: vec![
                    WeightKey { at: 0, weight: 0.0, ease: Ease::Linear, curve: None },
                    WeightKey { at: 4, weight: 1.0, ease: Ease::Linear, curve: None },
                ],
            }],
        };
        document.add_clip(clip).expect("a clip");
        let root = document.skeleton().and_then(|skeleton| skeleton.joint_by_name("root")).expect("root");
        // Frame six is halfway from the last key back to the loop seam.
        let state = document.evaluate_clip("loop", 6.0).expect("a state");
        assert!((state.pose.translation(root)[2] - 40.0).abs() < 1e-3, "halfway back: {:?}", state.pose.translation(root));
        assert_eq!(state.object_offsets.get(&pushed), Some(&[10.0, 0.0, 0.0]));
        assert!((state.morph_weights.get(&(part, "lift".to_owned())).copied().expect("a weight") - 0.5).abs() < 1e-5);
        // Frame eight is the seam: every channel is back at its first key.
        let seam = document.evaluate_clip("loop", 8.0).expect("a state");
        assert_eq!(seam.pose.translation(root), [0.0, 0.0, 0.0]);
        assert_eq!(seam.object_offsets.get(&pushed), Some(&[0.0, 0.0, 0.0]));
        assert!((seam.morph_weights.get(&(part, "lift".to_owned())).copied().expect("a weight")).abs() < 1e-6);
        // A clip without any joint key needs no skeleton.
        let mut loose = MeshDocument::new();
        let boxed = loose.add_definition("box", Mesh::boxy([10.0, 10.0, 10.0])).expect("a box");
        loose.add_object("box", boxed, Affine3::IDENTITY).expect("a placement");
        let only_morph = ClipRecord {
            fbx_motion: None,
            vmd_motion: None,
            timed_motion: None,
            binary_expression: false,
            expression_overrides: None,
            material_poses: Vec::new(),
            name: "puff".to_owned(),
            length: 4,
            loop_mode: LoopMode::Once,
            window: None,
            tracks: Vec::new(),
            translations: Vec::new(),
            objects: Vec::new(),
            morphs: vec![MorphTrack {
                definition: boxed.0,
                morph: "lift".to_owned(),
                keys: vec![WeightKey { at: 0, weight: 0.0, ease: Ease::Linear, curve: None }],
            }],
        };
        let error = loose.add_clip(only_morph).expect_err("no such morph");
        assert!(error.message.contains("unknown morph"), "{}", error.message);
    }

    #[test]
    fn an_evaluated_view_keeps_object_ids_materials_textures_and_shared_geometry() {
        // Two placements share one definition with different transforms: the view
        // must give each its own world-space mesh without changing either id.
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).expect("a box");
        let first = document.add_object("crate-a", definition, Affine3::IDENTITY).expect("a placement");
        let second = document.add_object("crate-b", definition, Affine3::translate([300.0, 0.0, 0.0])).expect("a placement");
        let png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 1, 2, 3];
        let texture = document.add_texture("clay", "image/png", png.clone()).expect("a texture");
        document.assign_texture(0, Some(texture)).expect("the default slot carries the map");
        document.add_material("trim", "#cc9933").expect("a second material");
        let mut mesh = document.definition_mesh(definition).expect("a cage").clone();
        let face = mesh.faces().next().expect("a face").id;
        mesh.set_material(face, 1).expect("a face material");
        document.set_definition_mesh(definition, mesh).expect("the mesh");
        let state = EvaluatedState::new();
        let view = document.evaluated_view(&state).expect("a rest view");
        assert_eq!(view.objects().len(), 2);
        assert_eq!(view.objects()[0].id, first);
        assert_eq!(view.objects()[1].id, second, "object ids are preserved");
        assert_eq!(view.materials(), document.materials(), "every material slot survives, maps included");
        assert_eq!(view.textures(), document.textures(), "textures survive the view");
        assert_eq!(view.revision, document.revision);
        // The two definitions are distinct world-space copies; the second sits 300 mm out.
        let first_def = view.object(first).expect("first").definition;
        let second_def = view.object(second).expect("second").definition;
        assert_ne!(first_def, second_def, "shared geometry splits per placement in the view");
        assert_ne!(first_def, definition, "the shared definition cannot stay shared under two transforms");
        let left = view.definition_mesh(first_def).expect("a mesh").bounds();
        let right = view.definition_mesh(second_def).expect("a mesh").bounds();
        assert_eq!(left, geometry::Aabb3 { min: [-50.0, -50.0, -50.0], max: [50.0, 50.0, 50.0] });
        assert_eq!(right, geometry::Aabb3 { min: [250.0, -50.0, -50.0], max: [350.0, 50.0, 50.0] });
        // The face material assignment travelled with the copy.
        let faces: Vec<u16> = view.definition_mesh(second_def).expect("a mesh").faces().map(|face| face.material).collect();
        assert!(faces.contains(&1), "the trim material stays on its face");
        // A single placement keeps the original definition id so identity is tight.
        let mut lone = document.clone();
        lone.set_object_visible(second, false).expect("hide the second placement");
        let view = lone.evaluated_view(&state).expect("a rest view");
        assert_eq!(view.objects()[0].definition, definition, "a single placement keeps its definition id");
    }

    #[test]
    fn an_instance_material_override_changes_only_that_placement() {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).expect("a box");
        let first = document.add_object("crate-a", definition, Affine3::IDENTITY).expect("a placement");
        let second = document.add_object("crate-b", definition, Affine3::translate([300.0, 0.0, 0.0])).expect("a placement");
        document.add_material("brass", "#cc9933").expect("a slot");
        assert_eq!(document.set_material_override(second, 0, Some(1)).expect("an override"), Some(1));
        assert!(document.set_material_override(second, 0, Some(9)).is_err());
        assert!(document.set_material_override(second, 5, Some(0)).is_err());
        assert!(document.set_material_override(ObjectId(9), 0, Some(1)).is_err());
        // The document keeps both placements on the shared definition; the view
        // bakes the override into a private copy without touching the other one.
        let state = EvaluatedState::new();
        let view = document.evaluated_view(&state).expect("a view");
        let viewed_first = view.object(first).expect("first");
        let viewed_second = view.object(second).expect("second");
        assert_ne!(viewed_first.definition, viewed_second.definition, "the overridden placement gets its own material copy");
        assert!(view.definition_mesh(viewed_first.definition).expect("a mesh").faces().all(|face| face.material == 0));
        assert!(view.definition_mesh(viewed_second.definition).expect("a mesh").faces().all(|face| face.material == 1));
        assert!(document.definition_mesh(definition).expect("a mesh").faces().all(|face| face.material == 0), "the source definition stays untouched");
        assert_eq!(view.materials(), document.materials());
        // Clearing the override returns the placement to the shared definition.
        document.set_material_override(second, 0, None).expect("clear");
        assert_eq!(document.object(second).expect("second").material_overrides.len(), 0);
        // The override survives a save and reload.
        document.set_material_override(second, 0, Some(1)).expect("set again");
        let text = document.to_json().expect("json");
        let reopened = MeshDocument::from_json(&text).expect("the same document");
        assert_eq!(reopened.object(second).expect("second").material_overrides.get(&0), Some(&1));
        assert!(reopened.object(second).expect("second").material_overrides.len() == 1);
        assert!(reopened.object(first).expect("first").material_overrides.is_empty());
        // A hand-edited malformed override map is refused on load.
        let invalid = text.replace("\"material_overrides\":{", "\"material_overrides\":{\"x\":");
        assert!(MeshDocument::from_json(&invalid).is_err());
    }

    #[test]
    fn a_posed_view_requires_a_skeleton_and_refuses_missing_skins() {
        let (document, _part, _placed, _pushed) = staged();
        let mut state = EvaluatedState::new();
        let mut pose = Pose::empty(1);
        pose.rotate(JointId(0), Quat::from_axis_angle([0.0, 0.0, 1.0], 30.0).expect("a turn")).expect("a rotation");
        state.pose = pose;
        let error = document.evaluated_view(&state).expect_err("a posed view needs a skeleton");
        assert!(error.message.contains("needs a skeleton"), "{}", error.message);

        // A clip that names a joint without a document skeleton is refused too.
        let mut finish = EvaluatedState::new();
        let mut pose = Pose::empty(1);
        pose.rotate(JointId(0), Quat::from_axis_angle([0.0, 0.0, 1.0], 30.0).expect("a turn")).expect("a rotation");
        finish.pose = pose;
        assert!(!finish.is_rest());
        let mut loose = MeshDocument::new();
        let part = loose.add_definition("part", Mesh::boxy([10.0; 3])).expect("a box");
        loose.add_object("part", part, Affine3::IDENTITY).expect("a placement");
        loose
            .add_clip(ClipRecord {
                fbx_motion: None,
                vmd_motion: None,
                timed_motion: None,
                binary_expression: false,
                expression_overrides: None,
                material_poses: Vec::new(),
                name: "wave".to_owned(),
                length: 4,
                loop_mode: LoopMode::Once,
                window: None,
                tracks: vec![RotationTrack {
                    joint: "root".to_owned(),
                    keys: vec![RotationKey { at: 0, axis: [0.0, 0.0, 1.0], degrees: 0.0, ease: Ease::Linear, curve: None }],
                }],
                translations: Vec::new(),
                objects: Vec::new(),
                morphs: Vec::new(),
            })
            .expect("a clip without a skeleton can be stored");
        let error = loose.evaluate_clip("wave", 0.0).expect_err("no skeleton to sample the joint");
        assert!(error.message.contains("needs a document skeleton"), "{}", error.message);
    }
}

