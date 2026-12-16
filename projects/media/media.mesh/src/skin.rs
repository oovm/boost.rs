//! 逐顶点的骨骼权重：只记关节下标与权重，不认识关节本身。
//!
//! 网格不知道骨架长什么样，只知道「这个顶点跟哪几根骨头走」。绑定必须覆盖
//! 每一个活顶点，所以任何一次改动拓扑的编辑都会让旧绑定失效并在这里被拒绝，
//! 而不是悄悄留下几条不会动的顶点。

use std::collections::BTreeSet;

use geometry::{Vec3, distance3};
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
}
