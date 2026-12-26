//! 检查与诊断：静置还原、权重、形态、拓扑、关节限位、应变、翻面与锚点位移。
//!
//! 一次 [`check`] 把同一份文档在静置与求值两个时刻的结果放在一起测量：拓扑与
//! 权重是否合法、形态是否指向活顶点、绑定时逆绑定与摆放变换是否可逆、穿姿态后
//! 棱边被拉伸多少、有没有面翻面或缩成零面积、关节是否越过铰链限位、给名字的锚点
//! 在地面上滑了多远。报告只陈述测到的数字与定位信息，由宿主决定阈值。

use std::collections::{BTreeMap, BTreeSet};

// 翻面判据用每根骨骼相对静置的世界旋转做局部随动基准，再逐三角比较有向
// 法线，所以整体大幅转动不算翻面，局部顶点穿越邻边才算。
use geometry::{Affine3, Vec3, cross3, distance3, dot3, length3, normalize3, sub3};
use media_skeletal_animation::Pose;
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::{Mesh, MeshDocument, VertexId, evaluate::EvaluatedState};

/// 一个被测的地标顶点：按摆放名与顶点 id 点名。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnchorSpec {
    pub name: String,
    /// 摆放名；文档内唯一。
    pub object: String,
    /// 定义里的活顶点 id。
    pub vertex: u32,
}

/// 一条没有通过检查的发现。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub code: String,
    /// `error` 或 `warning`；只有 `error` 让 `ok` 为假。
    pub severity: String,
    pub message: String,
    /// 出问题的摆放名，供宿主在场景树或视口里定位。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    /// 出问题的定义 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<u32>,
    /// 出问题的关节名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joint: Option<String>,
}

/// 一个定义的控制笼拓扑测量。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TopologyCheck {
    pub definition: u32,
    pub name: String,
    pub closed: bool,
    pub boundary_edges: usize,
    pub non_manifold_edges: usize,
    pub degenerate_faces: usize,
    pub duplicate_vertices: usize,
    pub dangling_faces: usize,
    pub surface_area: f32,
    pub signed_volume: f32,
}

/// 全部绑定的权重统计。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WeightsCheck {
    pub skinned_definitions: usize,
    pub bound_vertices: usize,
    pub max_sum_error: f32,
    pub max_influences: usize,
    pub valid: bool,
}

/// 一个形态键的覆盖与合法性。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MorphCheck {
    pub definition: u32,
    pub name: String,
    pub weight: f32,
    pub moved_vertices: usize,
    pub valid: bool,
}

/// 静置姿态下蒙皮与摆放变换的还原误差，世界空间毫米。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RestCheck {
    pub tolerance_mm: f32,
    pub objects: usize,
    pub max_error_mm: f32,
    pub max_error_object: String,
    pub max_error_vertex: u32,
}

/// 一个越过铰链限位的关节。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LimitCheck {
    pub joint: String,
    pub degrees: f32,
    pub low: f32,
    pub high: f32,
}

/// 穿姿态后的棱边应变、面积与翻面统计，世界空间毫米。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StrainCheck {
    pub objects: usize,
    pub max_stretch: f32,
    pub min_stretch: f32,
    pub max_stretch_object: String,
    pub max_stretch_edge: [u32; 2],
    pub min_area_mm2: f32,
    pub flipped_faces: usize,
    pub degenerate_faces: usize,
}

/// 一个锚点在静置与求值后的位置。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AnchorCheck {
    pub name: String,
    pub object: String,
    pub vertex: u32,
    pub rest_mm: Vec3,
    pub posed_mm: Vec3,
    pub displacement_mm: f32,
}

/// 一次检查的完整报告。
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    pub revision: u32,
    pub ok: bool,
    pub topology: Vec<TopologyCheck>,
    pub weights: WeightsCheck,
    pub morphs: Vec<MorphCheck>,
    pub rest: RestCheck,
    pub limits: Vec<LimitCheck>,
    pub strain: StrainCheck,
    pub anchors: Vec<AnchorCheck>,
    pub findings: Vec<Finding>,
}

fn error(findings: &mut Vec<Finding>, code: &str, message: String) {
    locate(findings, code, message, None, None, None);
}

/// 记一条带定位信息的错误；未知的定位字段留空。
fn locate(findings: &mut Vec<Finding>, code: &str, message: String, object: Option<&str>, definition: Option<u32>, joint: Option<&str>) {
    findings.push(Finding {
        code: code.to_owned(),
        severity: "error".to_owned(),
        message,
        object: object.map(str::to_owned),
        definition,
        joint: joint.map(str::to_owned),
    });
}

/// 以世界坐标读取一个网格里所有活顶点。
fn positions(mesh: &Mesh) -> BTreeMap<VertexId, Vec3> {
    mesh.vertices().map(|vertex| (vertex.id, vertex.position)).collect()
}

/// 测量整份文档，并把一个求值状态与静置姿态对照。
///
/// 报告中的 `rest` 对照控制笼经摆放后的世界位置与静置蒙皮求值的位置，验证非恒等
/// 父变换下绑定仍然还原；`strain` 对照静置与穿姿态后的棱边长度、面法线与面积；
/// `anchors` 按顶点 id 追踪指定地标。任何结构错误或超限都会进入 `findings`，只有
/// `error` 级发现会让 `ok` 为假。
///
/// # Errors
/// 容忍度不是有限正数、锚点指向不存在的摆放/顶点，或求值视图无法构建。
pub fn check_document(
    document: &MeshDocument,
    state: &EvaluatedState,
    anchors: &[AnchorSpec],
    rest_tolerance_mm: f32,
) -> Result<CheckReport, Error> {
    if !rest_tolerance_mm.is_finite() || rest_tolerance_mm < 0.0 {
        return Err(Error::invalid_input(format!("check: rest tolerance {rest_tolerance_mm} is not a non-negative number")));
    }
    let mut findings = Vec::new();

    // --- topology -----------------------------------------------------------
    let mut topology = Vec::with_capacity(document.definitions().len());
    for definition in document.definitions() {
        let mesh = &definition.mesh;
        let facts = mesh.diagnose(1e-3);
        topology.push(TopologyCheck {
            definition: definition.id.0,
            name: definition.name.clone(),
            closed: facts.is_closed_body(),
            boundary_edges: facts.boundary_edges.len(),
            non_manifold_edges: facts.non_manifold_edges.len(),
            degenerate_faces: facts.degenerate_faces.len(),
            duplicate_vertices: facts.duplicate_vertices.len(),
            dangling_faces: facts.dangling_faces.len(),
            surface_area: mesh.surface_area(),
            signed_volume: mesh.signed_volume(),
        });
        if !facts.non_manifold_edges.is_empty() {
            locate(
                &mut findings,
                "non_manifold_edges",
                format!("definition `{}` has {} non-manifold edges", definition.name, facts.non_manifold_edges.len()),
                None,
                Some(definition.id.0),
                None,
            );
        }
        if !facts.degenerate_faces.is_empty() {
            locate(
                &mut findings,
                "degenerate_faces",
                format!("definition `{}` has {} degenerate faces", definition.name, facts.degenerate_faces.len()),
                None,
                Some(definition.id.0),
                None,
            );
        }
        if !facts.dangling_faces.is_empty() {
            locate(
                &mut findings,
                "dangling_faces",
                format!("definition `{}` has {} dangling faces", definition.name, facts.dangling_faces.len()),
                None,
                Some(definition.id.0),
                None,
            );
        }
    }

    // --- weights & morphs ---------------------------------------------------
    let mut weights = WeightsCheck { skinned_definitions: 0, bound_vertices: 0, max_sum_error: 0.0, max_influences: 0, valid: true };
    let mut morphs = Vec::new();
    for definition in document.definitions() {
        if !definition.weights.is_empty() {
            weights.skinned_definitions += 1;
            weights.bound_vertices += definition.weights.len();
            for weighted in &definition.weights {
                weights.max_sum_error = weights.max_sum_error.max((weighted.total() - 1.0).abs());
                weights.max_influences = weights.max_influences.max(weighted.influences.len());
            }
            if let Err(failure) = crate::skin::validate(&definition.mesh, &definition.weights) {
                weights.valid = false;
                locate(
                    &mut findings,
                    "invalid_weights",
                    format!("definition `{}`: {}", definition.name, failure.message),
                    None,
                    Some(definition.id.0),
                    None,
                );
            }
        }
        for morph in &definition.morphs {
            let valid = crate::morph::validate(&definition.mesh, morph).is_ok();
            if !valid {
                locate(
                    &mut findings,
                    "invalid_morph",
                    format!("definition `{}`: morph `{}` names a missing vertex or invalid weight", definition.name, morph.name),
                    None,
                    Some(definition.id.0),
                    None,
                );
            }
            morphs.push(MorphCheck {
                definition: definition.id.0,
                name: morph.name.clone(),
                weight: morph.weight,
                moved_vertices: morph.offsets.len(),
                valid,
            });
        }
    }

    // --- rest restoration ---------------------------------------------------
    let rest_skeleton = document.skeleton().cloned();
    let rest_state = EvaluatedState {
        affine_world: None,
        material_poses: Vec::new(),
        skeleton: rest_skeleton,
        pose: document.skeleton().map_or_else(Pose::default, Pose::rest),
        object_offsets: BTreeMap::new(),
        morph_weights: BTreeMap::new(),
    };
    let rest_view = document.evaluated_view(&rest_state)?;
    let mut rest =
        RestCheck { tolerance_mm: rest_tolerance_mm, objects: 0, max_error_mm: 0.0, max_error_object: String::new(), max_error_vertex: 0 };
    for object in document.objects().iter().filter(|object| object.visible) {
        let Some(raw) = document.evaluated_mesh(object.definition)?
        else {
            continue;
        };
        let Some(viewed) = rest_view.object(object.id)
        else {
            continue;
        };
        let Some(viewed_mesh) = rest_view.definition_mesh(viewed.definition)
        else {
            continue;
        };
        rest.objects += 1;
        for vertex in raw.vertices() {
            let (Some(local), Some(baked)) = (raw.position(vertex.id), viewed_mesh.position(vertex.id))
            else {
                continue;
            };
            let world = object.transform.apply_point(local);
            let gap = distance3(world, baked);
            if gap > rest.max_error_mm {
                rest.max_error_mm = gap;
                rest.max_error_object = object.name.clone();
                rest.max_error_vertex = vertex.id.0;
            }
        }
    }
    if rest.max_error_mm > rest_tolerance_mm {
        locate(
            &mut findings,
            "rest_drift",
            format!(
                "rest pose drifts {:.6} mm on `{}` vertex {} (tolerance {rest_tolerance_mm} mm)",
                rest.max_error_mm, rest.max_error_object, rest.max_error_vertex
            ),
            Some(&rest.max_error_object),
            None,
            None,
        );
    }

    // --- joint limits -------------------------------------------------------
    let mut limits = Vec::new();
    if let Some(skeleton) = &state.skeleton {
        for joint in skeleton.joints() {
            let Some(hinge) = joint.hinge
            else {
                continue;
            };
            let Some(axis) = normalize3(hinge.axis)
            else {
                continue;
            };
            let rotation = state.pose.rotation(joint.id);
            let mut degrees = (2.0 * (rotation.x * axis[0] + rotation.y * axis[1] + rotation.z * axis[2]).atan2(rotation.w)).to_degrees();
            while degrees > 180.0 {
                degrees -= 360.0;
            }
            while degrees <= -180.0 {
                degrees += 360.0;
            }
            if degrees < hinge.low - 1e-3 || degrees > hinge.high + 1e-3 {
                limits.push(LimitCheck { joint: joint.name.clone(), degrees, low: hinge.low, high: hinge.high });
                locate(
                    &mut findings,
                    "joint_limit",
                    format!("joint `{}` turns {degrees:.2} degrees outside [{}, {}]", joint.name, hinge.low, hinge.high),
                    None,
                    None,
                    Some(&joint.name),
                );
            }
        }
    }

    // --- strain and flips ---------------------------------------------------
    let posed_view = document.evaluated_view(state)?;
    let mut strain = StrainCheck {
        objects: 0,
        max_stretch: 1.0,
        min_stretch: 1.0,
        max_stretch_object: String::new(),
        max_stretch_edge: [0, 0],
        min_area_mm2: f32::INFINITY,
        flipped_faces: 0,
        degenerate_faces: 0,
    };
    // 每根骨骼从静置到当前姿态的世界旋转增量：逐顶点按权重加权得到局部随动
    // 基准。整体刚转 190 度时基准跟着转，点积仍为正；顶点穿过邻边才为负。
    let joint_turns: Option<Vec<Affine3>> = match &state.skeleton {
        Some(skeleton) => {
            let rest_world = skeleton.world(&Pose::rest(skeleton))?;
            let posed_world = state.joint_world()?.ok_or_else(|| Error::invalid_input("check: no posed world"))?;
            let mut turns = Vec::with_capacity(rest_world.len());
            for (rest, posed) in rest_world.iter().zip(posed_world.iter()) {
                let inverse = rest.inverse().ok_or_else(|| Error::invalid_input("check: a rest joint world transform is singular"))?;
                turns.push(posed.then(&inverse));
            }
            Some(turns)
        }
        None => None,
    };
    let mut first_flipped: Option<String> = None;
    let mut first_degenerate: Option<String> = None;
    for object in document.objects().iter().filter(|object| object.visible) {
        let (Some(rest_viewed), Some(posed_viewed)) = (rest_view.object(object.id), posed_view.object(object.id))
        else {
            continue;
        };
        let (Some(rest_mesh), Some(posed_mesh)) =
            (rest_view.definition_mesh(rest_viewed.definition), posed_view.definition_mesh(posed_viewed.definition))
        else {
            continue;
        };
        strain.objects += 1;
        let rest_at = positions(rest_mesh);
        let posed_at = positions(posed_mesh);
        let weights_by_vertex: BTreeMap<u32, Vec<(usize, f32)>> = document
            .weights(object.definition)
            .iter()
            .map(|weighted| {
                (weighted.vertex.0, weighted.influences.iter().map(|influence| (influence.joint as usize, influence.weight)).collect())
            })
            .collect();
        let mut edges: BTreeSet<(u32, u32)> = BTreeSet::new();
        for face in rest_mesh.faces() {
            for index in 0..face.vertices.len() {
                let a = face.vertices[index].0;
                let b = face.vertices[(index + 1) % face.vertices.len()].0;
                edges.insert(if a <= b { (a, b) } else { (b, a) });
            }
        }
        for (a, b) in edges {
            let (Some(rest_a), Some(rest_b), Some(posed_a), Some(posed_b)) =
                (rest_at.get(&VertexId(a)), rest_at.get(&VertexId(b)), posed_at.get(&VertexId(a)), posed_at.get(&VertexId(b)))
            else {
                continue;
            };
            let rest_len = distance3(*rest_a, *rest_b);
            let posed_len = distance3(*posed_a, *posed_b);
            if rest_len <= 1e-6 {
                continue;
            }
            let ratio = posed_len / rest_len;
            if ratio > strain.max_stretch {
                strain.max_stretch = ratio;
                strain.max_stretch_object = object.name.clone();
                strain.max_stretch_edge = [a, b];
            }
            if ratio < strain.min_stretch {
                strain.min_stretch = ratio;
            }
        }
        for face in posed_mesh.faces() {
            let Some(area) = posed_mesh.face_area(face.id)
            else {
                continue;
            };
            if area < strain.min_area_mm2 {
                strain.min_area_mm2 = area;
            }
            if area < 1e-4 {
                strain.degenerate_faces += 1;
                if first_degenerate.is_none() {
                    first_degenerate = Some(object.name.clone());
                }
            }
            let rest_points: Vec<Vec3> = face.vertices.iter().filter_map(|id| rest_at.get(id).copied()).collect();
            let posed_points: Vec<Vec3> = face.vertices.iter().filter_map(|id| posed_at.get(id).copied()).collect();
            if rest_points.len() != face.vertices.len() || posed_points.len() != face.vertices.len() || rest_points.len() < 3 {
                continue;
            }
            if face_area_of(&rest_points) <= 1e-4 {
                continue;
            }
            let mut flipped = false;
            for corner in 1..rest_points.len() - 1 {
                let rest_cross = cross3(sub3(rest_points[corner], rest_points[0]), sub3(rest_points[corner + 1], rest_points[0]));
                if 0.5 * length3(rest_cross) <= 1e-4 {
                    continue;
                }
                let posed_cross = cross3(sub3(posed_points[corner], posed_points[0]), sub3(posed_points[corner + 1], posed_points[0]));
                if 0.5 * length3(posed_cross) <= 1e-6 {
                    // 缩成零面积由 degenerate_faces 报告。
                    continue;
                }
                let (Some(rest_unit), Some(posed_unit)) = (normalize3(rest_cross), normalize3(posed_cross))
                else {
                    continue;
                };
                let triangle = [face.vertices[0], face.vertices[corner], face.vertices[corner + 1]];
                if let Some(reference) = reference_normal(rest_unit, &triangle, &weights_by_vertex, joint_turns.as_deref())
                    && dot3(posed_unit, reference) < 0.0
                {
                    flipped = true;
                    break;
                }
            }
            if flipped {
                strain.flipped_faces += 1;
                if first_flipped.is_none() {
                    first_flipped = Some(object.name.clone());
                }
            }
        }
    }
    if strain.flipped_faces > 0 {
        locate(
            &mut findings,
            "flipped_faces",
            format!("{} faces flip over during the pose", strain.flipped_faces),
            first_flipped.as_deref(),
            None,
            None,
        );
    }
    if strain.degenerate_faces > 0 {
        locate(
            &mut findings,
            "degenerate_faces_posed",
            format!("{} faces collapse to zero area in the pose", strain.degenerate_faces),
            first_degenerate.as_deref(),
            None,
            None,
        );
    }
    if !strain.min_area_mm2.is_finite() {
        strain.min_area_mm2 = 0.0;
    }

    // --- anchors ------------------------------------------------------------
    let mut anchor_checks = Vec::with_capacity(anchors.len());
    for anchor in anchors {
        let object =
            document.objects().iter().find(|object| object.name == anchor.object).ok_or_else(|| {
                Error::invalid_input(format!("check: anchor `{}` names the missing placement `{}`", anchor.name, anchor.object))
            })?;
        let vertex = VertexId(anchor.vertex);
        let local = document.definition_mesh(object.definition).and_then(|mesh| mesh.position(vertex)).ok_or_else(|| {
            Error::invalid_input(format!("check: anchor `{}` names the missing vertex {} of `{}`", anchor.name, anchor.vertex, anchor.object))
        })?;
        let rest_mm = object.transform.apply_point(local);
        let posed_mm = posed_view
            .object(object.id)
            .and_then(|viewed| posed_view.definition_mesh(viewed.definition))
            .and_then(|mesh| mesh.position(vertex))
            .ok_or_else(|| {
                Error::invalid_input(format!("check: anchor `{}` vertex {} does not survive evaluation", anchor.name, anchor.vertex))
            })?;
        anchor_checks.push(AnchorCheck {
            name: anchor.name.clone(),
            object: anchor.object.clone(),
            vertex: anchor.vertex,
            rest_mm,
            posed_mm,
            displacement_mm: distance3(rest_mm, posed_mm),
        });
    }

    let ok = findings.iter().all(|finding| finding.severity != "error");
    Ok(CheckReport { revision: document.revision, ok, topology, weights, morphs, rest, limits, strain, anchors: anchor_checks, findings })
}

/// 多边形的面积；用 Newell 向量的长度的一半。
fn face_area_of(points: &[Vec3]) -> f32 {
    let mut normal = [0.0f32; 3];
    for index in 0..points.len() {
        let a = points[index];
        let b = points[(index + 1) % points.len()];
        normal[0] += (a[1] - b[1]) * (a[2] + b[2]);
        normal[1] += (a[2] - b[2]) * (a[0] + b[0]);
        normal[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    0.5 * length3(normal)
}

/// 一个三角面的局部随动基准法线：把静置法线按三个顶点的骨骼旋转增量加权。
///
/// 没有权重的顶点保持原法线；权重指向未知关节或基准为零时返回 `None`，让调用
/// 方跳过这一三角而不是猜一个方向。
fn reference_normal(
    rest_normal: Vec3,
    triangle: &[VertexId; 3],
    weights_by_vertex: &BTreeMap<u32, Vec<(usize, f32)>>,
    joint_turns: Option<&[Affine3]>,
) -> Option<Vec3> {
    let mut sum = [0.0f32; 3];
    let mut total = 0.0f32;
    for id in triangle {
        match weights_by_vertex.get(&id.0) {
            Some(influences) if !influences.is_empty() => {
                for (joint, weight) in influences {
                    let Some(delta) = joint_turns.and_then(|turns| turns.get(*joint))
                    else {
                        continue;
                    };
                    let turned = delta.apply_vector(rest_normal);
                    sum[0] += turned[0] * weight;
                    sum[1] += turned[1] * weight;
                    sum[2] += turned[2] * weight;
                    total += weight;
                }
            }
            _ => {
                sum[0] += rest_normal[0];
                sum[1] += rest_normal[1];
                sum[2] += rest_normal[2];
                total += 1.0;
            }
        }
    }
    if total <= 1e-6 {
        return None;
    }
    normalize3([sum[0] / total, sum[1] / total, sum[2] / total])
}

#[cfg(test)]
mod tests {
    use super::*;
    use geometry::{Affine3, Quat};
    use media_motion::TimeWindow;
    use media_skeletal_animation::{Hinge, JointRecord, JointRole, LoopMode};

    use crate::{
        Morph, VertexId, VertexOffset,
        clip::{ClipRecord, MorphTrack, RotationKey, RotationTrack, TranslationKey, TranslationTrack, WeightKey},
    };

    fn joint(name: &str, parent: Option<&str>, head: Vec3, tail: Vec3, hinge: Option<Hinge>) -> JointRecord {
        JointRecord {
            name: name.to_owned(),
            parent: parent.map(str::to_owned),
            head,
            tail,
            up: [0.0, 0.0, 1.0],
            role: JointRole::Deform,
            hinge,
        }
    }

    fn staged() -> (MeshDocument, u32) {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).expect("a box");
        let placed =
            Affine3::translate([300.0, 0.0, 0.0]).then(&Affine3::from_quat(Quat::from_axis_angle([0.0, 0.0, 1.0], 30.0).expect("a turn")));
        document.add_object("crate", definition, placed).expect("a placement");
        document
            .set_skeleton(&[
                joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0], Some(Hinge { axis: [0.0, 0.0, 1.0], low: -10.0, high: 10.0 })),
                joint("child", Some("root"), [0.0, 100.0, 0.0], [0.0, 200.0, 0.0], None),
            ])
            .expect("a skeleton");
        let ids: Vec<VertexId> = document.definition_mesh(definition).expect("a cage").vertices().map(|vertex| vertex.id).collect();
        let weights = ids
            .iter()
            .map(|vertex| crate::WeightedVertex {
                vertex: *vertex,
                influences: vec![crate::Influence { joint: 0, weight: 0.5 }, crate::Influence { joint: 1, weight: 0.5 }],
            })
            .collect();
        document.set_weights(definition, weights).expect("a binding");
        document
            .add_morph(
                definition,
                Morph { normal_offsets: Vec::new(), name: "lift".to_owned(), weight: 0.0, offsets: vec![VertexOffset { vertex: ids[4], offset: [0.0, 10.0, 0.0] }] },
            )
            .expect("a morph");
        document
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
                window: Some(TimeWindow::once(10, 4)),
                tracks: vec![RotationTrack {
                    joint: "root".to_owned(),
                    keys: vec![
                        RotationKey { at: 0, axis: [0.0, 0.0, 1.0], degrees: 0.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                        RotationKey { at: 4, axis: [0.0, 0.0, 1.0], degrees: 30.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                    ],
                }],
                translations: vec![TranslationTrack {
                    joint: "root".to_owned(),
                    keys: vec![
                        TranslationKey { at: 0, offset: [0.0, 0.0, 0.0], ease: media_skeletal_animation::Ease::Linear, curve: None },
                        TranslationKey { at: 4, offset: [0.0, 0.0, 20.0], ease: media_skeletal_animation::Ease::Linear, curve: None },
                    ],
                }],
                objects: Vec::new(),
                morphs: vec![MorphTrack {
                    definition: definition.0,
                    morph: "lift".to_owned(),
                    keys: vec![
                        WeightKey { at: 0, weight: 0.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                        WeightKey { at: 4, weight: 1.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                    ],
                }],
            })
            .expect("a clip");
        (document, ids[0].0)
    }

    #[test]
    fn a_rest_check_restores_the_placed_cage_and_a_posed_check_reports_limits_and_strain() {
        let (document, anchor_vertex) = staged();
        let anchors = [AnchorSpec { name: "foot".to_owned(), object: "crate".to_owned(), vertex: anchor_vertex }];
        let rest_state = EvaluatedState {
            affine_world: None,
            material_poses: Vec::new(),
            skeleton: document.skeleton().cloned(),
            pose: Pose::rest(document.skeleton().expect("a skeleton")),
            object_offsets: BTreeMap::new(),
            morph_weights: BTreeMap::new(),
        };
        let rest = check_document(&document, &rest_state, &anchors, 0.01).expect("a rest check");
        assert!(rest.ok, "findings: {:?}", rest.findings);
        assert!(rest.rest.max_error_mm < 1e-3, "non-identity placement restores: {}", rest.rest.max_error_mm);
        assert_eq!(rest.rest.objects, 1);
        assert!(rest.weights.valid && rest.weights.bound_vertices == 8);
        assert_eq!(rest.morphs.len(), 1);
        assert!(rest.limits.is_empty());
        assert!((rest.strain.max_stretch - 1.0).abs() < 1e-5, "rest has no strain: {}", rest.strain.max_stretch);
        assert_eq!(rest.strain.flipped_faces, 0);
        assert_eq!(rest.anchors.len(), 1);
        assert!(rest.anchors[0].displacement_mm < 1e-5, "the rest anchor does not move");

        let state = document.evaluate_clip("wave", 12.0).expect("a posed state");
        let posed = check_document(&document, &state, &anchors, 0.01).expect("a posed check");
        assert!(!posed.ok, "a 15 degree turn breaks the ±10 degree hinge");
        assert_eq!(posed.limits.len(), 1);
        assert_eq!(posed.limits[0].joint, "root");
        let limited = posed.findings.iter().find(|finding| finding.code == "joint_limit").expect("a limit finding");
        assert_eq!(limited.joint.as_deref(), Some("root"), "the finding names the joint to locate");
        assert!(posed.findings.iter().any(|finding| finding.code == "joint_limit"));
        assert!(posed.anchors[0].displacement_mm > 10.0, "the anchor moved: {}", posed.anchors[0].displacement_mm);
        // The window maps project frame 12 to local frame 2: translated 10 mm and
        // turned about the root head, so the edge strain and displacement differ.
        assert!(posed.strain.objects == 1);
    }

    #[test]
    fn a_rigid_half_turn_does_not_report_flipped_faces() {
        // Every vertex follows one joint through 190 degrees. The normals rotate
        // with the bone, so their dot product against the co-moving reference stays
        // positive even though the world normal opposes its rest direction.
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).expect("a box");
        document.add_object("crate", definition, Affine3::IDENTITY).expect("a placement");
        document.set_skeleton(&[joint("turn", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0], None)]).expect("a skeleton");
        let ids: Vec<VertexId> = document.definition_mesh(definition).expect("a cage").vertices().map(|vertex| vertex.id).collect();
        let weights = ids
            .iter()
            .map(|vertex| crate::WeightedVertex { vertex: *vertex, influences: vec![crate::Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, weights).expect("a binding");
        document
            .add_clip(ClipRecord {
                fbx_motion: None,
                vmd_motion: None,
                timed_motion: None,
                binary_expression: false,
                expression_overrides: None,
                material_poses: Vec::new(),
                name: "spin".to_owned(),
                length: 8,
                loop_mode: LoopMode::Once,
                window: None,
                tracks: vec![RotationTrack {
                    joint: "turn".to_owned(),
                    keys: vec![
                        RotationKey { at: 0, axis: [0.0, 1.0, 0.0], degrees: 0.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                        RotationKey { at: 4, axis: [0.0, 1.0, 0.0], degrees: 190.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                    ],
                }],
                translations: Vec::new(),
                objects: Vec::new(),
                morphs: Vec::new(),
            })
            .expect("a clip");
        let state = document.evaluate_clip("spin", 4.0).expect("a posed state");
        let report = check_document(&document, &state, &[], 0.01).expect("a check");
        assert_eq!(report.strain.flipped_faces, 0, "a rigid 190 degree turn is not a flip: {:?}", report.findings);
        assert_eq!(report.strain.degenerate_faces, 0);
        assert!((report.strain.max_stretch - 1.0).abs() < 1e-4, "a rigid turn keeps every edge: {}", report.strain.max_stretch);
    }

    #[test]
    fn a_vertex_crossing_its_neighbours_reports_a_flipped_face() {
        // A 100 x 100 quad: three corners follow the root and the top-right corner
        // follows a child joint turned half a turn about Z, so it swings below the
        // bottom edge. The first fan triangle reverses while the second holds.
        let mut document = MeshDocument::new();
        let mut mesh = Mesh::new();
        let corners = [[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [100.0, 100.0, 0.0], [0.0, 100.0, 0.0]];
        let ids: Vec<VertexId> = corners.iter().map(|corner| mesh.add_vertex(*corner)).collect();
        mesh.add_face(&ids).expect("a quad");
        let definition = document.add_definition("sheet", mesh).expect("a definition");
        document.add_object("sheet", definition, Affine3::IDENTITY).expect("a placement");
        document
            .set_skeleton(&[
                joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0], None),
                joint("knob", Some("root"), [100.0, 0.0, 0.0], [100.0, 100.0, 0.0], None),
            ])
            .expect("a skeleton");
        let weights = ids
            .iter()
            .enumerate()
            .map(|(index, vertex)| crate::WeightedVertex {
                vertex: *vertex,
                influences: vec![crate::Influence { joint: if index == 2 { 1 } else { 0 }, weight: 1.0 }],
            })
            .collect();
        document.set_weights(definition, weights).expect("a binding");
        document
            .add_clip(ClipRecord {
                fbx_motion: None,
                vmd_motion: None,
                timed_motion: None,
                binary_expression: false,
                expression_overrides: None,
                material_poses: Vec::new(),
                name: "fold".to_owned(),
                length: 4,
                loop_mode: LoopMode::Once,
                window: None,
                tracks: vec![RotationTrack {
                    joint: "knob".to_owned(),
                    keys: vec![
                        RotationKey { at: 0, axis: [0.0, 0.0, 1.0], degrees: 0.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                        RotationKey { at: 4, axis: [0.0, 0.0, 1.0], degrees: 180.0, ease: media_skeletal_animation::Ease::Linear, curve: None },
                    ],
                }],
                translations: Vec::new(),
                objects: Vec::new(),
                morphs: Vec::new(),
            })
            .expect("a clip");
        let state = document.evaluate_clip("fold", 4.0).expect("a posed state");
        let report = check_document(&document, &state, &[], 0.01).expect("a check");
        assert_eq!(report.strain.flipped_faces, 1, "the crossed triangle is reported: {:?}", report.findings);
        assert!(!report.ok, "a flipped face fails the health check");
        let flipped = report.findings.iter().find(|finding| finding.code == "flipped_faces").expect("a flip finding");
        assert_eq!(flipped.object.as_deref(), Some("sheet"), "the finding names the placement to locate");
        assert!(report.findings.iter().any(|finding| finding.code == "flipped_faces"));
    }

    #[test]
    fn a_bad_anchor_or_tolerance_is_refused() {
        let (document, _) = staged();
        let state = document.evaluate_clip("wave", 10.0).expect("a state");
        let missing_object = [AnchorSpec { name: "x".to_owned(), object: "ghost".to_owned(), vertex: 0 }];
        assert!(check_document(&document, &state, &missing_object, 0.01).is_err());
        let missing_vertex = [AnchorSpec { name: "x".to_owned(), object: "crate".to_owned(), vertex: 99 }];
        assert!(check_document(&document, &state, &missing_vertex, 0.01).is_err());
        assert!(check_document(&document, &state, &[], -1.0).is_err());
    }
}
