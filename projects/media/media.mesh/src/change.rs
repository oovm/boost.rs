//! 文档变更集：一次编辑改了哪些定义、摆放与文档级数据，以及为什么改。
//!
//! 修订号只说明「变过」，不能告诉宿主该刷新哪个画面或哪块缓存。这里比较编辑
//! 前后的两份文档，把直接写入（定义与摆放）和间接受影响的摆放分开列出来：
//!
//! - 改共享定义的几何、修改器、权重或形态，所有画它的摆放都进 `affected`；
//! - 只动一个摆放的变换、显隐或材质覆盖，只有它自己进 `objects` 与 `affected`；
//! - 删掉的定义、摆放、材质、贴图、骨骼与片段都留下带原因的记录；
//! - 顶点或面 id 集合变化时附带拓扑增删表，供缓存与重映射判断失效范围。

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::{Definition, Mesh, MeshDocument, Object};

/// 一个实体相对编辑前是新增、删除还是改写。
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PresenceChange {
    Added,
    Removed,
    Changed,
}

/// 共享定义为什么变化。
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum DefinitionReason {
    /// 新建立的定义。
    Added,
    /// 被删除的定义。
    Removed,
    /// 改名，不影响几何或画面。
    Name,
    /// 保留顶点与面 id，顶点坐标发生变化。
    Geometry,
    /// 活顶点 id 集合、面 id 集合或面的顶点环发生变化。
    Topology,
    /// 面的材质槽分配发生变化。
    FaceMaterial,
    /// 命名面组发生变化。
    FaceGroups,
    /// 面角 UV 或接缝发生变化。
    Uv,
    /// 修改器栈变化（增删、调整参数或顺序、烘焙）。
    Modifiers,
    /// 逐顶点蒙皮权重变化。
    Weights,
    /// 形态目标或形态权重变化。
    Morphs,
}

/// 一个摆放为什么变化。
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum ObjectReason {
    Added,
    Removed,
    Name,
    /// 改挂了另一个定义。
    Definition,
    Transform,
    Visibility,
    MaterialOverride,
}

/// 一组 id 的增删对照；id 稳定且永不复用，所以集合差就是完整映射。
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdDelta {
    pub before: usize,
    pub after: usize,
    pub kept: usize,
    pub added: Vec<u32>,
    pub removed: Vec<u32>,
}

/// 定义的控制笼拓扑相对编辑前的变化。
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TopologyDelta {
    pub vertices: IdDelta,
    pub faces: IdDelta,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionChange {
    pub id: u32,
    pub kind: PresenceChange,
    /// 去掉 `added` / `removed` 后按固定顺序排列。
    pub reasons: Vec<DefinitionReason>,
    /// 变化后的名字；删除时取变化前的名字。
    pub name: String,
    /// 仅当 `reasons` 含 `topology` 时出现。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topology: Option<TopologyDelta>,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectChange {
    pub id: u32,
    pub kind: PresenceChange,
    pub reasons: Vec<ObjectReason>,
    /// 变化后的名字；删除时取变化前的名字。
    pub name: String,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MaterialChange {
    pub slot: u32,
    pub name: String,
    pub change: PresenceChange,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TextureChange {
    pub index: u32,
    pub name: String,
    pub change: PresenceChange,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClipChange {
    pub name: String,
    pub change: PresenceChange,
}

/// 一次编辑的完整变更集。
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChangeSet {
    /// 直接写入或删除的定义，按 id 升序。
    pub definitions: Vec<DefinitionChange>,
    /// 直接新增、改写或删除的摆放，按 id 升序。
    pub objects: Vec<ObjectChange>,
    /// 画面或求值可能不同的全部摆放：直接改动的摆放、共享定义变化波及的
    /// 实例，以及材质、贴图或骨架变化时文档里的每个摆放。已删除的摆放也列出，
    /// 让缓存可以顺手丢弃。
    pub affected: Vec<u32>,
    pub materials: Vec<MaterialChange>,
    pub textures: Vec<TextureChange>,
    /// 骨架相对编辑前是新增、删除还是改写；没变时不出现。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skeleton: Option<PresenceChange>,
    pub clips: Vec<ClipChange>,
    /// 时间轴音轨相对编辑前是新增、删除还是改写；没变时不出现。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<PresenceChange>,
    /// 模型实例元数据相对编辑前是新增、删除还是改写；没变时不出现。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<PresenceChange>,
}

impl MeshDocument {
    /// 与更早的一份文档相比，这份文档变了什么。
    ///
    /// 比较的是两份文档的最终状态，所以撤销、重做与重新打开后的对照都走同一
    /// 条路径，不依赖具体的编辑命令。
    #[must_use]
    pub fn changes_since(&self, earlier: &MeshDocument) -> ChangeSet {
        let definitions = definition_changes(&earlier.definitions, &self.definitions);
        let objects = object_changes(&earlier.objects, &self.objects);
        let materials = material_changes(earlier, self);
        let textures = texture_changes(earlier, self);
        let clips = clip_changes(earlier, self);
        let skeleton = match (&earlier.skeleton, &self.skeleton) {
            (None, None) => None,
            (None, Some(_)) => Some(PresenceChange::Added),
            (Some(_), None) => Some(PresenceChange::Removed),
            (Some(before), Some(after)) if before == after => None,
            (Some(_), Some(_)) => Some(PresenceChange::Changed),
        };
        let audio = match (&earlier.audio, &self.audio) {
            (None, None) => None,
            (None, Some(_)) => Some(PresenceChange::Added),
            (Some(_), None) => Some(PresenceChange::Removed),
            (Some(before), Some(after)) if before == after => None,
            (Some(_), Some(_)) => Some(PresenceChange::Changed),
        };
        let affected = affected_objects(&definitions, &objects, &materials, &textures, skeleton.is_some(), earlier, self);
        let models = match (earlier.models.is_empty(), self.models.is_empty(), &earlier.models == &self.models) {
            (true, true, _) | (false, false, true) => None,
            (true, false, _) => Some(PresenceChange::Added),
            (false, true, _) => Some(PresenceChange::Removed),
            (false, false, false) => Some(PresenceChange::Changed),
        };
        ChangeSet { definitions, objects, affected, materials, textures, skeleton, clips, audio, models }
    }
}

/// 合并两份摆放表，按 id 升序给出定义级变化。
fn definition_changes(before: &[Definition], after: &[Definition]) -> Vec<DefinitionChange> {
    let before: BTreeMap<u32, &Definition> = before.iter().map(|definition| (definition.id.0, definition)).collect();
    let after: BTreeMap<u32, &Definition> = after.iter().map(|definition| (definition.id.0, definition)).collect();
    let ids: BTreeSet<u32> = before.keys().chain(after.keys()).copied().collect();
    let mut changes = Vec::new();
    for id in ids {
        match (before.get(&id), after.get(&id)) {
            (None, Some(entry)) => changes.push(DefinitionChange {
                id,
                kind: PresenceChange::Added,
                reasons: vec![DefinitionReason::Added],
                name: entry.name.clone(),
                topology: None,
            }),
            (Some(entry), None) => changes.push(DefinitionChange {
                id,
                kind: PresenceChange::Removed,
                reasons: vec![DefinitionReason::Removed],
                name: entry.name.clone(),
                topology: None,
            }),
            (Some(old), Some(new)) => {
                let mut reasons = BTreeSet::new();
                if old.name != new.name {
                    reasons.insert(DefinitionReason::Name);
                }
                let topology = mesh_reasons(&old.mesh, &new.mesh, &mut reasons);
                if old.modifiers != new.modifiers {
                    reasons.insert(DefinitionReason::Modifiers);
                }
                if old.weights != new.weights {
                    reasons.insert(DefinitionReason::Weights);
                }
                if old.morphs != new.morphs {
                    reasons.insert(DefinitionReason::Morphs);
                }
                if !reasons.is_empty() {
                    changes.push(DefinitionChange {
                        id,
                        kind: PresenceChange::Changed,
                        reasons: reasons.into_iter().collect(),
                        name: new.name.clone(),
                        topology,
                    });
                }
            }
            (None, None) => {}
        }
    }
    changes
}

/// 比较两份控制笼，把原因写进 `reasons`，拓扑变化时给出 id 增删表。
fn mesh_reasons(before: &Mesh, after: &Mesh, reasons: &mut BTreeSet<DefinitionReason>) -> Option<TopologyDelta> {
    let old_vertices: BTreeMap<u32, [f32; 3]> = before.vertices().map(|vertex| (vertex.id.0, vertex.position)).collect();
    let new_vertices: BTreeMap<u32, [f32; 3]> = after.vertices().map(|vertex| (vertex.id.0, vertex.position)).collect();
    let old_faces: BTreeMap<u32, (Vec<u32>, u16)> =
        before.faces().map(|face| (face.id.0, (face.vertices.iter().map(|id| id.0).collect(), face.material))).collect();
    let new_faces: BTreeMap<u32, (Vec<u32>, u16)> =
        after.faces().map(|face| (face.id.0, (face.vertices.iter().map(|id| id.0).collect(), face.material))).collect();

    let vertex_delta = id_delta(old_vertices.keys().copied(), new_vertices.keys().copied());
    let face_delta = id_delta(old_faces.keys().copied(), new_faces.keys().copied());

    // 面的顶点环绕变了也算拓扑变化；材质槽变化另记。
    let mut loop_changed = false;
    let mut face_material_changed = false;
    for (id, (new_loop, new_material)) in &new_faces {
        let Some((old_loop, old_material)) = old_faces.get(id)
        else {
            continue;
        };
        if old_loop != new_loop {
            loop_changed = true;
        }
        if old_material != new_material {
            face_material_changed = true;
        }
    }
    let topology_changed = !vertex_delta.added.is_empty()
        || !vertex_delta.removed.is_empty()
        || !face_delta.added.is_empty()
        || !face_delta.removed.is_empty()
        || loop_changed;

    // 保留的顶点里位置变了才算几何变化；新增或删除顶点已由拓扑覆盖。
    let moved = old_vertices.iter().any(|(id, position)| new_vertices.get(id).is_some_and(|next| next != position));
    if moved {
        reasons.insert(DefinitionReason::Geometry);
    }
    if topology_changed {
        reasons.insert(DefinitionReason::Topology);
    }
    if face_material_changed {
        reasons.insert(DefinitionReason::FaceMaterial);
    }
    if before.face_groups() != after.face_groups() {
        reasons.insert(DefinitionReason::FaceGroups);
    }
    if before.corner_uvs() != after.corner_uvs() || before.corner_normals() != after.corner_normals() || before.seams != after.seams {
        reasons.insert(DefinitionReason::Uv);
    }
    if topology_changed { Some(TopologyDelta { vertices: vertex_delta, faces: face_delta }) } else { None }
}

fn id_delta(before: impl Iterator<Item = u32>, after: impl Iterator<Item = u32>) -> IdDelta {
    let before: BTreeSet<u32> = before.collect();
    let after: BTreeSet<u32> = after.collect();
    IdDelta {
        before: before.len(),
        after: after.len(),
        kept: before.intersection(&after).count(),
        added: after.difference(&before).copied().collect(),
        removed: before.difference(&after).copied().collect(),
    }
}

fn object_changes(before: &[Object], after: &[Object]) -> Vec<ObjectChange> {
    let before: BTreeMap<u32, &Object> = before.iter().map(|object| (object.id.0, object)).collect();
    let after: BTreeMap<u32, &Object> = after.iter().map(|object| (object.id.0, object)).collect();
    let ids: BTreeSet<u32> = before.keys().chain(after.keys()).copied().collect();
    let mut changes = Vec::new();
    for id in ids {
        match (before.get(&id), after.get(&id)) {
            (None, Some(entry)) => {
                changes.push(ObjectChange { id, kind: PresenceChange::Added, reasons: vec![ObjectReason::Added], name: entry.name.clone() })
            }
            (Some(entry), None) => {
                changes.push(ObjectChange { id, kind: PresenceChange::Removed, reasons: vec![ObjectReason::Removed], name: entry.name.clone() })
            }
            (Some(old), Some(new)) => {
                let mut reasons = Vec::new();
                if old.name != new.name {
                    reasons.push(ObjectReason::Name);
                }
                if old.definition != new.definition {
                    reasons.push(ObjectReason::Definition);
                }
                if old.transform != new.transform {
                    reasons.push(ObjectReason::Transform);
                }
                if old.visible != new.visible {
                    reasons.push(ObjectReason::Visibility);
                }
                if old.material_overrides != new.material_overrides {
                    reasons.push(ObjectReason::MaterialOverride);
                }
                if !reasons.is_empty() {
                    changes.push(ObjectChange { id, kind: PresenceChange::Changed, reasons, name: new.name.clone() });
                }
            }
            (None, None) => {}
        }
    }
    changes
}

fn material_changes(before: &MeshDocument, after: &MeshDocument) -> Vec<MaterialChange> {
    let count = before.materials.len().max(after.materials.len());
    let mut changes = Vec::new();
    for slot in 0..count {
        let old = before.materials.get(slot);
        let new = after.materials.get(slot);
        match (old, new) {
            (None, None) => {}
            (None, Some(entry)) => changes.push(MaterialChange { slot: slot as u32, name: entry.name.clone(), change: PresenceChange::Added }),
            (Some(entry), None) => {
                changes.push(MaterialChange { slot: slot as u32, name: entry.name.clone(), change: PresenceChange::Removed })
            }
            (Some(old), Some(new)) if old != new => {
                changes.push(MaterialChange { slot: slot as u32, name: new.name.clone(), change: PresenceChange::Changed });
            }
            (Some(_), Some(_)) => {}
        }
    }
    changes
}

fn texture_changes(before: &MeshDocument, after: &MeshDocument) -> Vec<TextureChange> {
    let count = before.textures.len().max(after.textures.len());
    let mut changes = Vec::new();
    for index in 0..count {
        let old = before.textures.get(index);
        let new = after.textures.get(index);
        match (old, new) {
            (None, None) => {}
            (None, Some(entry)) => changes.push(TextureChange { index: index as u32, name: entry.name.clone(), change: PresenceChange::Added }),
            (Some(entry), None) => {
                changes.push(TextureChange { index: index as u32, name: entry.name.clone(), change: PresenceChange::Removed })
            }
            (Some(old), Some(new)) if old != new => {
                changes.push(TextureChange { index: index as u32, name: new.name.clone(), change: PresenceChange::Changed });
            }
            (Some(_), Some(_)) => {}
        }
    }
    changes
}

fn clip_changes(before: &MeshDocument, after: &MeshDocument) -> Vec<ClipChange> {
    let before: BTreeMap<&str, &crate::clip::ClipRecord> = before.clips.iter().map(|clip| (clip.name.as_str(), clip)).collect();
    let after: BTreeMap<&str, &crate::clip::ClipRecord> = after.clips.iter().map(|clip| (clip.name.as_str(), clip)).collect();
    let names: BTreeSet<&str> = before.keys().chain(after.keys()).copied().collect();
    let mut changes = Vec::new();
    for name in names {
        match (before.get(name), after.get(name)) {
            (None, Some(_)) => changes.push(ClipChange { name: name.to_owned(), change: PresenceChange::Added }),
            (Some(_), None) => changes.push(ClipChange { name: name.to_owned(), change: PresenceChange::Removed }),
            (Some(old), Some(new)) if old != new => changes.push(ClipChange { name: name.to_owned(), change: PresenceChange::Changed }),
            _ => {}
        }
    }
    changes
}

/// 汇总需要刷新的摆放：直接改动、定义变化波及的实例，以及按材质槽或蒙皮
/// 精确命中的摆放。
fn affected_objects(
    definitions: &[DefinitionChange],
    objects: &[ObjectChange],
    materials: &[MaterialChange],
    textures: &[TextureChange],
    skeleton_changed: bool,
    earlier: &MeshDocument,
    later: &MeshDocument,
) -> Vec<u32> {
    let mut affected: BTreeSet<u32> = objects.iter().map(|change| change.id).collect();

    // 定义变化里只有纯改名不影响画面；其余原因都让画它的每个摆放失效。
    let visual_definitions: BTreeSet<u32> = definitions
        .iter()
        .filter(|change| change.reasons.iter().any(|reason| !matches!(reason, DefinitionReason::Name)))
        .map(|change| change.id)
        .collect();
    if !visual_definitions.is_empty() {
        for document in [earlier, later] {
            for object in &document.objects {
                if visual_definitions.contains(&object.definition.0) {
                    affected.insert(object.id.0);
                }
            }
        }
    }

    // 材质槽变化只波及用它画面的摆放；贴图变化先换算成引用它的材质槽。
    let mut slots: BTreeSet<u32> = materials.iter().map(|change| change.slot).collect();
    let touched_textures: BTreeSet<u32> = textures.iter().map(|change| change.index).collect();
    if !touched_textures.is_empty() {
        for document in [earlier, later] {
            for (slot, material) in document.materials.iter().enumerate() {
                let uses = [material.texture, material.normal_texture, material.metallic_roughness_texture]
                    .into_iter()
                    .flatten()
                    .chain(material.mtoon.into_iter().flat_map(crate::MtoonShading::textures))
                    .any(|texture| touched_textures.contains(&u32::from(texture)));
                if uses {
                    slots.insert(slot as u32);
                }
            }
        }
    }
    if !slots.is_empty() || skeleton_changed {
        for document in [earlier, later] {
            for object in &document.objects {
                let slot_touched = !slots.is_empty() && object_uses_slots(document, object, &slots);
                // 骨架变化只改变带权重的摆放；刚性摆放在任何姿态下都一样。
                let skinned =
                    skeleton_changed && document.definition(object.definition).is_some_and(|definition| !definition.weights.is_empty());
                if slot_touched || skinned {
                    affected.insert(object.id.0);
                }
            }
        }
    }
    affected.into_iter().collect()
}

/// 一个摆放是否画到、覆盖或替换了这些材质槽中的任何一个。
fn object_uses_slots(document: &MeshDocument, object: &Object, slots: &BTreeSet<u32>) -> bool {
    if object.material_overrides.iter().any(|(source, target)| slots.contains(&u32::from(*source)) || slots.contains(&u32::from(*target))) {
        return true;
    }
    document
        .definition(object.definition)
        .is_some_and(|definition| definition.mesh.faces().any(|face| slots.contains(&u32::from(face.material))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Affine3, DefinitionId, Modifier, ObjectId};
    use geometry::Quat;

    /// Bevel on the four top edges of the 100 mm crate.
    fn top_bevel(width: f32) -> Modifier {
        Modifier::Bevel { edges: vec![[3, 7], [7, 6], [6, 2], [2, 3]], width, segments: 1 }
    }

    fn crate_document() -> (MeshDocument, DefinitionId, ObjectId, ObjectId) {
        let mut document = MeshDocument::new();
        let crate_id = document.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).expect("crate definition");
        let left = document.add_object("crate-a", crate_id, Affine3::IDENTITY).expect("first placement");
        let right = document.add_object("crate-b", crate_id, Affine3::translate([300.0, 0.0, 0.0])).expect("second placement");
        (document, crate_id, left, right)
    }

    #[test]
    fn a_shared_definition_edit_invalidates_every_placement_but_lists_no_object_write() {
        let (document, crate_id, left, right) = crate_document();
        let mut edited = document.clone();
        edited.add_modifier(crate_id, top_bevel(8.0)).expect("bevel");
        let changes = edited.changes_since(&document);
        assert!(changes.objects.is_empty(), "no placement was written directly");
        assert_eq!(changes.definitions.len(), 1);
        let definition = &changes.definitions[0];
        assert_eq!(definition.id, crate_id.0);
        assert_eq!(definition.kind, PresenceChange::Changed);
        assert_eq!(definition.reasons, vec![DefinitionReason::Modifiers]);
        assert!(definition.topology.is_none(), "a modifier edit leaves the control cage alone");
        assert_eq!(changes.affected, vec![left.0, right.0], "both caps refresh");
        assert!(changes.materials.is_empty() && changes.textures.is_empty() && changes.clips.is_empty());
        assert_eq!(changes.skeleton, None);

        // 改宽度只换参数，同样只报修改器变化。
        let mut wider = edited.clone();
        wider.update_modifier(crate_id, 0, top_bevel(12.0)).expect("wider bevel");
        let changes = wider.changes_since(&edited);
        assert_eq!(changes.definitions[0].reasons, vec![DefinitionReason::Modifiers]);
        assert_eq!(changes.affected, vec![left.0, right.0]);
    }

    #[test]
    fn moving_one_placement_touches_only_that_placement() {
        let (document, crate_id, left, right) = crate_document();
        let mut moved = document.clone();
        moved
            .set_object_transform(left, Affine3::from_quat(Quat::from_axis_angle([1.0, 0.0, 0.0], 45.0).expect("a diagonal turn")))
            .expect("rotate cap");
        let changes = moved.changes_since(&document);
        assert!(changes.definitions.is_empty(), "the shared definition is untouched");
        assert_eq!(changes.objects.len(), 1);
        assert_eq!(changes.objects[0].id, left.0);
        assert_eq!(changes.objects[0].reasons, vec![ObjectReason::Transform]);
        assert_eq!(changes.affected, vec![left.0], "only the moved cap refreshes");
        assert!(!changes.affected.contains(&right.0));

        // 目标包围盒确实变了，证明这条记录不是形式主义。
        let before = document.object_world_bounds(right).expect("right bounds");
        let after = moved.object_world_bounds(left).expect("left bounds");
        assert!(after.max[1] > before.max[1] + 15.0, "the diagonal cap reaches higher than the flat one");
        assert!(moved.object_world_bounds(right) == document.object_world_bounds(right), "the other cap stays put");
        let _ = crate_id;
    }

    #[test]
    fn hiding_a_placement_reports_visibility_and_not_the_definition() {
        let (document, _crate_id, left, right) = crate_document();
        let mut hidden = document.clone();
        hidden.set_object_visible(right, false).expect("hide");
        let changes = hidden.changes_since(&document);
        assert!(changes.definitions.is_empty());
        assert_eq!(changes.objects.len(), 1);
        assert_eq!(changes.objects[0].id, right.0);
        assert_eq!(changes.objects[0].reasons, vec![ObjectReason::Visibility]);
        assert_eq!(changes.affected, vec![right.0]);
        assert_eq!(hidden.summary().visible_objects, 1);
        let _ = left;
    }

    #[test]
    fn material_override_texture_and_material_edits_name_their_scope() {
        let (document, _crate_id, left, right) = crate_document();
        let mut overridden = document.clone();
        let brass = overridden.add_material("brass", "#cc9933").expect("brass slot");
        overridden.set_material_override(left, 0, Some(brass)).expect("override");
        let changes = overridden.changes_since(&document);
        assert_eq!(changes.materials, vec![MaterialChange { slot: 1, name: "brass".to_owned(), change: PresenceChange::Added }]);
        assert_eq!(changes.objects.len(), 1);
        assert_eq!(changes.objects[0].reasons, vec![ObjectReason::MaterialOverride]);
        assert_eq!(changes.affected, vec![left.0], "the slot is only referenced by the overridden placement");
        assert_eq!(changes.textures, Vec::new());

        // 新贴图还没挂到任何材质槽上：记录贴图变化，但没有任何摆放因此失效。
        let mut textured = document.clone();
        textured.add_texture("grid", "image/png", vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10]).expect("png");
        let changes = textured.changes_since(&document);
        assert_eq!(changes.textures, vec![TextureChange { index: 0, name: "grid".to_owned(), change: PresenceChange::Added }]);
        assert!(changes.affected.is_empty(), "an unassigned texture changes no placement");

        // 挂到默认材质槽后，画这个槽的两个摆放都失效。
        let mut mapped = textured.clone();
        mapped.assign_texture(0, Some(0)).expect("base texture");
        let changes = mapped.changes_since(&textured);
        assert_eq!(changes.materials, vec![MaterialChange { slot: 0, name: "default".to_owned(), change: PresenceChange::Changed }]);
        assert_eq!(changes.affected, vec![left.0, right.0], "the default slot paints both placements");
    }

    #[test]
    fn topology_delta_lists_added_and_removed_ids_for_a_bevel_apply() {
        let (document, crate_id, left, right) = crate_document();
        let mut baked = document.clone();
        baked.add_modifier(crate_id, top_bevel(5.0)).expect("bevel");
        baked.apply_modifier(crate_id, 0).expect("bake");
        let changes = baked.changes_since(&document);
        let definition = &changes.definitions[0];
        assert!(definition.reasons.contains(&DefinitionReason::Topology), "{:?}", definition.reasons);
        assert!(definition.reasons.contains(&DefinitionReason::Geometry), "{:?}", definition.reasons);
        assert!(!definition.reasons.contains(&DefinitionReason::Modifiers), "baking clears the stack back to empty");
        let topology = definition.topology.as_ref().expect("topology delta");
        assert_eq!(topology.vertices.before, 8);
        assert_eq!(topology.vertices.after, 12);
        assert_eq!(topology.vertices.kept, 8, "the box corners keep their ids");
        assert_eq!(topology.vertices.added.len(), 4);
        assert!(topology.vertices.removed.is_empty());
        assert_eq!(topology.faces.before, 6);
        assert_eq!(topology.faces.after, 10);
        assert_eq!(topology.faces.kept, 6, "every original face survives the chamfer");
        assert_eq!(topology.faces.added, vec![6, 7, 8, 9], "four chamfer strips take fresh ids");
        assert!(topology.faces.removed.is_empty());
        assert_eq!(changes.affected, vec![left.0, right.0]);
    }

    #[test]
    fn skeleton_and_clip_changes_are_reported_by_name() {
        use media_skeletal_animation::JointRecord;
        let (document, _crate_id, left, right) = crate_document();
        let mut rigged = document.clone();
        rigged
            .set_skeleton(&[JointRecord {
                name: "root".to_owned(),
                parent: None,
                head: [0.0, 0.0, 0.0],
                tail: [0.0, 100.0, 0.0],
                up: [0.0, 0.0, 1.0],
                role: media_skeletal_animation::JointRole::Deform,
                hinge: None,
            }])
            .expect("skeleton");
        let changes = rigged.changes_since(&document);
        assert_eq!(changes.skeleton, Some(PresenceChange::Added));
        assert!(changes.affected.is_empty(), "a rigid placement does not move when the skeleton changes");

        // 一旦定义了带权重的摆放，骨架变化就要让它们全部刷新。
        let ids: Vec<u32> = rigged.definition_mesh(DefinitionId(0)).expect("crate mesh").vertices().map(|vertex| vertex.id.0).collect();
        let weights: Vec<crate::WeightedVertex> = ids
            .iter()
            .map(|vertex| crate::WeightedVertex {
                vertex: crate::VertexId(*vertex),
                influences: vec![crate::Influence { joint: 0, weight: 1.0 }],
            })
            .collect();
        let mut bound = rigged.clone();
        bound.set_weights(DefinitionId(0), weights).expect("weights");
        let changes = bound.changes_since(&rigged);
        assert_eq!(changes.definitions[0].reasons, vec![DefinitionReason::Weights]);
        assert_eq!(changes.affected, vec![left.0, right.0], "both placements share the skinned definition");
        let changes = bound.changes_since(&document);
        assert_eq!(changes.skeleton, Some(PresenceChange::Added));
        assert_eq!(changes.affected, vec![left.0, right.0], "with weights bound the skeleton change reaches both");

        let mut animated = rigged.clone();
        animated
            .add_clip(crate::clip::ClipRecord {
                fbx_motion: None,
                vmd_motion: None,
                timed_motion: None,
                binary_expression: false,
                expression_overrides: None,
                material_poses: Vec::new(),
                name: "idle".to_owned(),
                length: 24,
                loop_mode: media_skeletal_animation::LoopMode::Repeat,
                window: None,
                tracks: vec![crate::clip::RotationTrack {
                    joint: "root".to_owned(),
                    keys: vec![
                        crate::clip::RotationKey { at: 0, axis: [0.0, 0.0, 1.0], degrees: 0.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                        crate::clip::RotationKey { at: 24, axis: [0.0, 0.0, 1.0], degrees: 15.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                    ],
                }],
                translations: Vec::new(),
                objects: Vec::new(),
                morphs: Vec::new(),
            })
            .expect("clip");
        let changes = animated.changes_since(&rigged);
        assert_eq!(changes.clips, vec![ClipChange { name: "idle".to_owned(), change: PresenceChange::Added }]);
        assert!(changes.affected.is_empty(), "a stored clip does not change the rest picture");
    }

    #[test]
    fn added_and_removed_entities_keep_their_names() {
        let (document, crate_id, left, right) = crate_document();
        let mut shrunk = document.clone();
        shrunk.objects.retain(|object| object.id != right);
        let changes = shrunk.changes_since(&document);
        assert_eq!(
            changes.objects,
            vec![ObjectChange { id: right.0, kind: PresenceChange::Removed, reasons: vec![ObjectReason::Removed], name: "crate-b".to_owned() }]
        );
        assert_eq!(changes.affected, vec![right.0], "a removed placement is listed so caches drop it");
        let _ = (crate_id, left);

        let changes = document.changes_since(&shrunk);
        assert_eq!(changes.objects[0].kind, PresenceChange::Added);
        assert_eq!(changes.objects[0].reasons, vec![ObjectReason::Added]);
        assert_eq!(changes.affected, vec![right.0]);
    }
}
