//! 逐顶点的骨骼权重：只记关节下标与权重，不认识关节本身。
//!
//! 网格不知道骨架长什么样，只知道「这个顶点跟哪几根骨头走」。绑定必须覆盖
//! 每一个活顶点，所以任何一次改动拓扑的编辑都会让旧绑定失效并在这里被拒绝，
//! 而不是悄悄留下几条不会动的顶点。

use std::collections::BTreeSet;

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
}
