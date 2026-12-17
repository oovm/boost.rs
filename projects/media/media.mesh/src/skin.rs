//! 逐顶点的骨骼权重：只记关节下标与权重，不认识关节本身。
//!
//! 网格不知道骨架长什么样，只知道「这个顶点跟哪几根骨头走」。绑定必须覆盖
//! 每一个活顶点，所以任何一次改动拓扑的编辑都会让旧绑定失效并在这里被拒绝，
//! 而不是悄悄留下几条不会动的顶点。

use std::collections::{BTreeMap, BTreeSet};

use geometry::{Vec3, add3, distance3, dot3, scale3, sub3};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::{Mesh, VertexId};

/// 一个顶点最多挂几根骨头；更多是权重错误，不是风格。
pub const MAX_INFLUENCES: usize = 4;

/// 一个顶点的一条骨骼影响。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Influence {
    /// 宿主骨架里的关节下标。
    pub joint: u32,
    /// 权重，落在 0 与 1 之间。
    pub weight: f32,
}

/// 一个顶点连同它的全部影响。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WeightedVertex {
    /// 顶点 id。
    pub vertex: VertexId,
    /// 这个顶点的骨骼影响，按关节下标区分。
    #[serde(default)]
    pub influences: Vec<Influence>,
}

impl WeightedVertex {
    /// 这个顶点的权重和。
    #[must_use]
    pub fn total(&self) -> f32 {
        self.influences.iter().map(|influence| influence.weight).sum()
    }
}

/// 校验一份完整绑定：每个活顶点恰好一条记录，每条记录 1–4 个关节、权重为正且和为 1。
///
/// # Errors
/// 顶点不存在、顶点重复或缺失、影响条数越界、关节重复、权重不是有限正数，
/// 或权重和不是 1；错误信息会点名第一个出问题的顶点。
pub fn validate(mesh: &Mesh, weights: &[WeightedVertex]) -> Result<(), Error> {
    if weights.is_empty() {
        return Ok(());
    }
    let live: BTreeSet<VertexId> = mesh.vertices().map(|vertex| vertex.id).collect();
    let mut seen: BTreeSet<VertexId> = BTreeSet::new();
    for weighted in weights {
        if mesh.position(weighted.vertex).is_none() {
            return Err(Error::invalid_input(format!("weights name vertex {}, which is not alive", weighted.vertex.0)));
        }
        if !seen.insert(weighted.vertex) {
            return Err(Error::invalid_input(format!("vertex {} is weighted twice", weighted.vertex.0)));
        }
        if weighted.influences.is_empty() {
            return Err(Error::invalid_input(format!("vertex {} has no influences", weighted.vertex.0)));
        }
        if weighted.influences.len() > MAX_INFLUENCES {
            return Err(Error::invalid_input(format!(
                "vertex {} has {} influences, at most {MAX_INFLUENCES} are allowed",
                weighted.vertex.0,
                weighted.influences.len()
            )));
        }
        let mut joints = BTreeSet::new();
        for influence in &weighted.influences {
            if !joints.insert(influence.joint) {
                return Err(Error::invalid_input(format!("vertex {} names joint {} twice", weighted.vertex.0, influence.joint)));
            }
            if !influence.weight.is_finite() || influence.weight <= 0.0 || influence.weight > 1.0 {
                return Err(Error::invalid_input(format!(
                    "vertex {} has weight {} on joint {}, which is outside (0, 1]",
                    weighted.vertex.0, influence.weight, influence.joint
                )));
            }
        }
        let total = weighted.total();
        if (total - 1.0).abs() > 1e-3 {
            return Err(Error::invalid_input(format!("vertex {} has influences that sum to {total}, not 1", weighted.vertex.0)));
        }
    }
    let missing: Vec<u32> = live.difference(&seen).map(|vertex| vertex.0).collect();
    if let Some(vertex) = missing.first() {
        return Err(Error::invalid_input(format!("vertex {vertex} has no weights while {} vertices are bound", seen.len())));
    }
    Ok(())
}

/// 把 `joint` 的权重抹到 `point` 周围，按半径平滑衰减，其余关节按比例让位。
///
/// `weight` 是笔心处的目标权重：半径内的顶点按平滑衰减从当前值走向它，其他
/// 关节的影响等比例缩放到剩下的份额。只由这一个关节带动的顶点不会被抹成零，
/// 因为那会让它失去全部影响——要给别的关节让位，先抹上那个关节。
///
/// # Errors
/// 半径不是有限正数、权重越出 0..=1、网格没有任何顶点、或抹完后绑定不再合法。
pub fn paint(mesh: &Mesh, weights: &mut Vec<WeightedVertex>, joint: u32, point: Vec3, radius: f32, weight: f32) -> Result<usize, Error> {
    if !radius.is_finite() || radius <= 0.0 {
        return Err(Error::invalid_input(format!("a weight brush needs a positive radius, got {radius}")));
    }
    if !weight.is_finite() || !(0.0..=1.0).contains(&weight) {
        return Err(Error::invalid_input(format!("a weight brush targets 0..=1, got {weight}")));
    }
    let mut painted = 0;
    for weighted in weights.iter_mut() {
        let Some(position) = mesh.position(weighted.vertex)
        else {
            continue;
        };
        let distance = distance3(position, point);
        if distance > radius {
            continue;
        }
        let falloff = 1.0 - distance / radius;
        let t = falloff * falloff * (3.0 - 2.0 * falloff);
        let current = weighted.influences.iter().find(|influence| influence.joint == joint).map_or(0.0, |influence| influence.weight);
        let others: f32 = weighted.influences.iter().filter(|influence| influence.joint != joint).map(|influence| influence.weight).sum();
        if others <= 1e-6 {
            // 只有这一个关节：抹低它就会失去全部影响，保持原样。
            continue;
        }
        let target = (current + (weight - current) * t).clamp(0.0, 0.9999);
        let scale = (1.0 - target) / others;
        let mut next: Vec<Influence> = Vec::with_capacity(weighted.influences.len() + 1);
        for influence in &weighted.influences {
            if influence.joint == joint {
                continue;
            }
            let value = influence.weight * scale;
            if value > 1e-6 {
                next.push(Influence { joint: influence.joint, weight: value });
            }
        }
        if target > 1e-4 {
            if next.len() >= MAX_INFLUENCES && !weighted.influences.iter().any(|influence| influence.joint == joint) {
                // 已经没有位置再加一个关节，这个顶点留到宿主先清掉一条影响。
                continue;
            }
            next.push(Influence { joint, weight: target });
        }
        if next.is_empty() {
            continue;
        }
        next.sort_by_key(|influence| influence.joint);
        weighted.influences = next;
        painted += 1;
    }
    validate(mesh, weights)?;
    Ok(painted)
}

/// 一根骨段：所属关节与头尾位置，单位毫米。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoneSegment {
    /// 宿主骨架里的关节下标。
    pub joint: u32,
    /// 骨段头部，局部空间毫米。
    pub head: Vec3,
    /// 骨段尾部，局部空间毫米。
    pub tail: Vec3,
}

/// 反距离自动配权的选项。
#[derive(Clone, Debug, PartialEq)]
pub struct AutoWeightOptions {
    /// 距离偏置（毫米），必须有限且大于零；避免骨段上的顶点权重发散。
    pub bias: f32,
    /// 反距离幂次，必须有限且大于零。
    pub power: f32,
    /// 每个顶点最多保留的影响数，取值 `1..=MAX_INFLUENCES`。
    pub max_influences: usize,
    /// 归一化后小于等于该阈值的权重被裁剪，取值 `[0, 1)`。
    pub threshold: f32,
    /// 骨段距离上限（毫米）；更远的关节不参与，找不到关节的顶点记为未绑定。
    pub max_distance: Option<f32>,
    /// 锁定顶点：保留已有权重，不参与自动配权。
    pub locked: Vec<VertexId>,
}

/// 自动配权的结果摘要。
#[derive(Clone, Debug, PartialEq)]
pub struct AutoWeightReport {
    /// 最终有权重的顶点数。
    pub bound: usize,
    /// 没有权重的顶点 id，升序。
    pub unbound: Vec<u32>,
    /// 被锁定并保留已有权重的顶点数。
    pub locked: usize,
    /// 阈值裁剪阶段移除的影响条数。
    pub trimmed: usize,
}

fn segment_distance(point: Vec3, head: Vec3, tail: Vec3) -> f32 {
    let span = sub3(tail, head);
    let length_sq = dot3(span, span);
    let t = if length_sq <= 1e-12 {
        0.0
    }
    else {
        (dot3(sub3(point, head), span) / length_sq).clamp(0.0, 1.0)
    };
    distance3(point, add3(head, scale3(span, t)))
}

/// 按骨段组、反距离衰减、最大影响数、阈值与锁定区批量配权。
///
/// 同一关节可以有多根骨段，取到它们的最短距离。每个未锁定顶点按
/// `1 / (distance + bias)^power` 取权重，保留最大的若干影响并归一化；
/// 归一化后不大于 `threshold` 的权重被裁剪并再次归一化。锁定顶点原样保留
/// 已有权重；没有可用关节的顶点不写入结果并列入 `unbound`。
///
/// # Errors
/// 没有骨段、骨段为零长度或非有限、选项越界、锁定顶点不存在或重复时为
/// `invalid_input`。
pub fn auto_weights(
    mesh: &Mesh,
    segments: &[BoneSegment],
    existing: &[WeightedVertex],
    options: &AutoWeightOptions,
) -> Result<(Vec<WeightedVertex>, AutoWeightReport), Error> {
    if segments.is_empty() {
        return Err(Error::invalid_input("auto weights need at least one bone segment"));
    }
    if !(options.bias.is_finite() && options.bias > 0.0) {
        return Err(Error::invalid_input(format!(
            "auto weights: bias {} must be finite and greater than zero",
            options.bias
        )));
    }
    if !(options.power.is_finite() && options.power > 0.0) {
        return Err(Error::invalid_input(format!(
            "auto weights: power {} must be finite and greater than zero",
            options.power
        )));
    }
    if !(1..=MAX_INFLUENCES).contains(&options.max_influences) {
        return Err(Error::invalid_input(format!(
            "auto weights: max influences {} is outside [1, {MAX_INFLUENCES}]",
            options.max_influences
        )));
    }
    if !(options.threshold.is_finite() && (0.0..1.0).contains(&options.threshold)) {
        return Err(Error::invalid_input(format!(
            "auto weights: threshold {} is outside [0, 1)",
            options.threshold
        )));
    }
    if let Some(limit) = options.max_distance {
        if !(limit.is_finite() && limit > 0.0) {
            return Err(Error::invalid_input(format!(
                "auto weights: max distance {limit} must be finite and greater than zero"
            )));
        }
    }
    let mut groups: BTreeMap<u32, Vec<(Vec3, Vec3)>> = BTreeMap::new();
    for segment in segments {
        if !segment.head.iter().all(|value| value.is_finite()) || !segment.tail.iter().all(|value| value.is_finite()) {
            return Err(Error::invalid_input(format!(
                "auto weights: bone segment for joint {} must be finite",
                segment.joint
            )));
        }
        if distance3(segment.head, segment.tail) <= 1e-9 {
            return Err(Error::invalid_input(format!(
                "auto weights: bone segment for joint {} has zero length",
                segment.joint
            )));
        }
        groups.entry(segment.joint).or_default().push((segment.head, segment.tail));
    }
    let mut locked = BTreeSet::new();
    for id in &options.locked {
        if mesh.live_vertex(*id).is_none() {
            return Err(Error::invalid_input(format!("auto weights: locked vertex {} does not exist", id.0)));
        }
        if !locked.insert(*id) {
            return Err(Error::invalid_input(format!("auto weights: locked vertex {} is listed twice", id.0)));
        }
    }
    let existing_map: BTreeMap<VertexId, &WeightedVertex> = existing.iter().map(|weighted| (weighted.vertex, weighted)).collect();
    let mut weights = Vec::new();
    let mut unbound = Vec::new();
    let mut locked_count = 0usize;
    let mut trimmed = 0usize;
    for vertex in mesh.vertices() {
        if locked.contains(&vertex.id) {
            if let Some(kept) = existing_map.get(&vertex.id) {
                weights.push((*kept).clone());
                locked_count += 1;
            }
            else {
                unbound.push(vertex.id.0);
            }
            continue;
        }
        let mut candidates: Vec<(u32, f32)> = Vec::new();
        for (joint, bones) in &groups {
            let distance = bones
                .iter()
                .map(|(head, tail)| segment_distance(vertex.position, *head, *tail))
                .fold(f32::INFINITY, f32::min);
            if options.max_distance.is_some_and(|limit| distance > limit) {
                continue;
            }
            let denominator = f64::from(distance) + f64::from(options.bias);
            let raw = (1.0 / denominator.powf(f64::from(options.power))) as f32;
            if raw.is_finite() && raw > 0.0 {
                candidates.push((*joint, raw));
            }
        }
        if candidates.is_empty() {
            unbound.push(vertex.id.0);
            continue;
        }
        candidates.sort_by(|left, right| {
            right.1.partial_cmp(&left.1).unwrap_or(std::cmp::Ordering::Equal).then(left.0.cmp(&right.0))
        });
        candidates.truncate(options.max_influences);
        let total: f64 = candidates.iter().map(|(_, weight)| f64::from(*weight)).sum();
        if total <= 0.0 {
            unbound.push(vertex.id.0);
            continue;
        }
        let before = candidates.len();
        let mut selected: Vec<(u32, f64)> = candidates
            .iter()
            .map(|(joint, weight)| (*joint, f64::from(*weight) / total))
            .filter(|(_, weight)| *weight > f64::from(options.threshold))
            .collect();
        trimmed += before - selected.len();
        if selected.is_empty() {
            selected.push((candidates[0].0, 1.0));
        }
        let remaining: f64 = selected.iter().map(|(_, weight)| *weight).sum();
        let mut influences: Vec<Influence> = selected
            .iter()
            .filter_map(|(joint, weight)| {
                let weight = (*weight / remaining) as f32;
                (weight > 0.0 && weight <= 1.0).then_some(Influence { joint: *joint, weight })
            })
            .collect();
        influences.sort_by_key(|influence| influence.joint);
        if influences.is_empty() {
            unbound.push(vertex.id.0);
            continue;
        }
        weights.push(WeightedVertex { vertex: vertex.id, influences });
    }
    let report = AutoWeightReport { bound: weights.len(), unbound, locked: locked_count, trimmed };
    if report.unbound.is_empty() {
        validate(mesh, &weights)?;
    }
    Ok((weights, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weights(pairs: &[(u32, u32, f32)]) -> Vec<WeightedVertex> {
        pairs
            .iter()
            .map(|(vertex, joint, weight)| WeightedVertex {
                vertex: VertexId(*vertex),
                influences: vec![Influence { joint: *joint, weight: *weight }],
            })
            .collect()
    }

    #[test]
    fn a_full_binding_covers_the_mesh_and_a_sparse_one_is_refused() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let pairs: Vec<(u32, u32, f32)> = (0..8).map(|vertex| (vertex, vertex / 2, 1.0)).collect();
        validate(&mesh, &weights(&pairs)).expect("every vertex is bound");
        let error = validate(&mesh, &weights(&pairs[..7])).expect_err("one vertex is missing");
        assert!(error.message.contains("no weights"), "{}", error.message);
    }

    #[test]
    fn a_bad_sum_or_a_repeated_joint_is_refused() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let mut pairs: Vec<(u32, u32, f32)> = (0..8).map(|vertex| (vertex, vertex / 2, 1.0)).collect();
        pairs[0].2 = 0.9;
        let error = validate(&mesh, &weights(&pairs)).expect_err("a short sum");
        assert!(error.message.contains("sum to"), "{}", error.message);
        pairs[0].2 = 1.0;
        let mut doubled = weights(&pairs);
        doubled[0].influences = vec![Influence { joint: 0, weight: 0.5 }, Influence { joint: 0, weight: 0.5 }];
        let error = validate(&mesh, &doubled).expect_err("the same joint twice");
        assert!(error.message.contains("twice"), "{}", error.message);
        doubled[0].influences = vec![
            Influence { joint: 0, weight: 0.2 },
            Influence { joint: 1, weight: 0.2 },
            Influence { joint: 2, weight: 0.2 },
            Influence { joint: 3, weight: 0.2 },
            Influence { joint: 4, weight: 0.2 },
        ];
        let error = validate(&mesh, &doubled).expect_err("five influences");
        assert!(error.message.contains("influences"), "{}", error.message);
    }

    #[test]
    fn a_weight_outside_the_unit_interval_is_refused() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let mut pairs: Vec<(u32, u32, f32)> = (0..8).map(|vertex| (vertex, 0, 1.0)).collect();
        pairs[2].2 = 1.5;
        let error = validate(&mesh, &weights(&pairs)).expect_err("a weight above one");
        assert!(error.message.contains("outside"), "{}", error.message);
    }

    #[test]
    fn a_brush_blends_a_second_joint_into_the_nearby_corners() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let mut bound = weights(&(0..8).map(|vertex| (vertex, 0, 1.0)).collect::<Vec<_>>());
        // The corner at (-50,-50,-50) is the first vertex of a box.
        let painted = paint(&mesh, &mut bound, 1, [-50.0, -50.0, -50.0], 100.0, 1.0).expect("a stroke");
        assert!(painted >= 4, "the near corners take the second joint: {painted}");
        let near = bound[0].influences.iter().find(|influence| influence.joint == 1).expect("the corner itself");
        assert!(near.weight > 0.99, "the brush centre reaches one: {}", near.weight);
        let far = bound[7].influences.iter().find(|influence| influence.joint == 1);
        assert!(far.is_none(), "the opposite corner keeps its single joint");
        validate(&mesh, &bound).expect("a stroke leaves a full binding");
    }

    #[test]
    fn a_brush_leaves_a_single_joint_vertex_alone() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let mut bound = weights(&(0..8).map(|vertex| (vertex, 0, 1.0)).collect::<Vec<_>>());
        let painted = paint(&mesh, &mut bound, 0, [0.0, 0.0, 0.0], 200.0, 0.0).expect("a stroke");
        assert_eq!(painted, 0, "pulling the only joint down would unbind the vertex");
        assert!(bound.iter().all(|weighted| weighted.influences.len() == 1 && weighted.influences[0].weight == 1.0));
    }

    #[test]
    fn a_brush_refuses_a_bad_radius_or_weight() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let mut bound = weights(&(0..8).map(|vertex| (vertex, 0, 1.0)).collect::<Vec<_>>());
        let error = paint(&mesh, &mut bound, 1, [0.0; 3], 0.0, 1.0).expect_err("a zero radius");
        assert!(error.message.contains("radius"), "{}", error.message);
        let error = paint(&mesh, &mut bound, 1, [0.0; 3], 50.0, 1.5).expect_err("a target above one");
        assert!(error.message.contains("0..=1"), "{}", error.message);
    }

    #[test]
    fn a_brush_will_not_grow_past_four_influences() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let mut bound: Vec<WeightedVertex> = (0..8)
            .map(|vertex| WeightedVertex {
                vertex: VertexId(vertex),
                influences: vec![
                    Influence { joint: 0, weight: 0.4 },
                    Influence { joint: 1, weight: 0.3 },
                    Influence { joint: 2, weight: 0.2 },
                    Influence { joint: 3, weight: 0.1 },
                ],
            })
            .collect();
        let painted = paint(&mesh, &mut bound, 4, [0.0, 0.0, 0.0], 500.0, 1.0).expect("a stroke");
        assert_eq!(painted, 0, "every vertex already carries four joints");
        assert_eq!(bound[0].influences.len(), 4);
    }

    #[test]
    fn auto_weights_bind_by_inverse_distance_and_respect_locks_limits_and_thresholds() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let segments = vec![
            BoneSegment { joint: 0, head: [-120.0, 0.0, 0.0], tail: [-80.0, 0.0, 0.0] },
            BoneSegment { joint: 1, head: [80.0, 0.0, 0.0], tail: [120.0, 0.0, 0.0] },
        ];
        let options = AutoWeightOptions {
            bias: 5.0,
            power: 2.0,
            max_influences: 1,
            threshold: 0.0,
            max_distance: None,
            locked: Vec::new(),
        };
        let (bound, report) = auto_weights(&mesh, &segments, &[], &options).expect("auto weights");
        assert_eq!(report.bound, 8);
        assert!(report.unbound.is_empty());
        validate(&mesh, &bound).expect("full binding");
        let left = bound.iter().find(|weighted| mesh.position(weighted.vertex).expect("alive")[0] < 0.0).expect("a left corner");
        assert_eq!(left.influences.len(), 1);
        assert_eq!(left.influences[0].joint, 0);
        assert!((left.influences[0].weight - 1.0).abs() < 1e-5);
        let right = bound.iter().find(|weighted| mesh.position(weighted.vertex).expect("alive")[0] > 0.0).expect("a right corner");
        assert_eq!(right.influences[0].joint, 1);

        let multi = AutoWeightOptions { max_influences: 2, threshold: 0.3, ..options.clone() };
        let (bound, report) = auto_weights(&mesh, &segments, &[], &multi).expect("multi");
        assert!(bound.iter().all(|weighted| weighted.influences.len() <= 2));
        validate(&mesh, &bound).expect("normalized after threshold");
        assert!(report.trimmed > 0, "far-side influences below the threshold are removed");

        let existing = vec![WeightedVertex { vertex: VertexId(0), influences: vec![Influence { joint: 0, weight: 1.0 }] }];
        let locked = AutoWeightOptions { locked: vec![VertexId(0)], ..options.clone() };
        let (bound, report) = auto_weights(&mesh, &segments, &existing, &locked).expect("locked");
        assert_eq!(report.locked, 1);
        assert_eq!(
            bound.iter().find(|weighted| weighted.vertex == VertexId(0)).expect("kept vertex").influences,
            existing[0].influences
        );

        let far = AutoWeightOptions { max_distance: Some(1.0), ..options.clone() };
        let (bound, report) = auto_weights(&mesh, &segments, &[], &far).expect("far");
        assert_eq!(bound.len(), 0);
        assert_eq!(report.unbound.len(), 8);

        assert!(auto_weights(&mesh, &[], &[], &options).unwrap_err().message.contains("bone segment"));
        let bad = AutoWeightOptions { bias: 0.0, ..options.clone() };
        assert!(auto_weights(&mesh, &segments, &[], &bad).unwrap_err().message.contains("bias"));
        let bad = AutoWeightOptions { max_influences: 5, ..options.clone() };
        assert!(auto_weights(&mesh, &segments, &[], &bad).unwrap_err().message.contains("max influences"));
        let bad = AutoWeightOptions { threshold: 1.0, ..options };
        assert!(auto_weights(&mesh, &segments, &[], &bad).unwrap_err().message.contains("threshold"));
    }
}
