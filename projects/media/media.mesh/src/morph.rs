//! 形态目标（shape key）：一组按顶点 id 记的位移，按权重线性叠加。
//!
//! 形态只描述「顶点挪多少」，不改拓扑；所以它和控制笼、权重一样，都是同一份
//! 顶点 id 上的数据。权重为 0 的目标不参与求值，未列出的顶点保持不动。

use std::collections::BTreeSet;

use geometry::{Vec3, add3, scale3};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::{Mesh, VertexId};

/// 一个顶点在一个形态里的位移。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VertexOffset {
    /// 顶点 id。
    pub vertex: VertexId,
    /// 位移，单位毫米，方向与定义空间一致。
    pub offset: Vec3,
}

/// 一个命名形态：默认权重加上逐顶点位移。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Morph {
    /// 作者面名字；同一份定义里唯一。
    pub name: String,
    /// 当前权重；求值时按它线性叠加。
    #[serde(default)]
    pub weight: f32,
    /// 逐顶点位移；未列出的顶点不动。
    #[serde(default)]
    pub offsets: Vec<VertexOffset>,
}

impl Morph {
    /// 权重是否让它真的参与求值。
    #[must_use]
    pub fn active(&self) -> bool {
        self.weight.abs() > 1e-6
    }
}

/// 校验一个形态：名字非空、权重有限、位移指向活顶点且没有重复。
///
/// # Errors
/// 名字为空、权重非有限、位移顶点不存在或同一顶点出现两次。
pub fn validate(mesh: &Mesh, morph: &Morph) -> Result<(), Error> {
    if morph.name.trim().is_empty() {
        return Err(Error::invalid_input("a morph needs a name"));
    }
    if !morph.weight.is_finite() {
        return Err(Error::invalid_input(format!("morph `{}` has a weight that is not a number", morph.name)));
    }
    let mut seen = BTreeSet::new();
    for entry in &morph.offsets {
        if mesh.position(entry.vertex).is_none() {
            return Err(Error::invalid_input(format!("morph `{}` moves vertex {}, which is not alive", morph.name, entry.vertex.0)));
        }
        if !seen.insert(entry.vertex) {
            return Err(Error::invalid_input(format!("morph `{}` moves vertex {} twice", morph.name, entry.vertex.0)));
        }
        if !entry.offset.iter().all(|value| value.is_finite()) {
            return Err(Error::invalid_input(format!("morph `{}` has a non-finite offset on vertex {}", morph.name, entry.vertex.0)));
        }
    }
    Ok(())
}

/// 把一份网格按所有激活的形态形变一次；没有激活形态时原样返回。
///
/// # Errors
/// 位移指向不存在的顶点时返回 `invalid_input`。
pub fn apply(mesh: &Mesh, morphs: &[Morph]) -> Result<Mesh, Error> {
    let mut out = mesh.clone();
    for morph in morphs.iter().filter(|morph| morph.active()) {
        for entry in &morph.offsets {
            let position = mesh
                .position(entry.vertex)
                .ok_or_else(|| Error::invalid_input(format!("morph `{}` moves the missing vertex {}", morph.name, entry.vertex.0)))?;
            let current = out.position(entry.vertex).unwrap_or(position);
            out.set_position(entry.vertex, add3(current, scale3(entry.offset, morph.weight)))?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offset(vertex: u32, offset: Vec3) -> VertexOffset {
        VertexOffset { vertex: VertexId(vertex), offset }
    }

    #[test]
    fn a_morph_moves_only_the_vertices_it_names_and_scales_by_weight() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let lifts_the_top =
            Morph { name: "tall".to_owned(), weight: 0.5, offsets: vec![offset(0, [0.0, 40.0, 0.0]), offset(1, [0.0, 40.0, 0.0])] };
        let moved = apply(&mesh, &[lifts_the_top.clone()]).expect("a morph");
        let start = mesh.position(VertexId(0)).expect("alive")[1];
        assert!((moved.position(VertexId(0)).expect("alive")[1] - (start + 20.0)).abs() < 1e-4, "half of 40 mm");
        assert!((moved.position(VertexId(2)).expect("alive")[1] - mesh.position(VertexId(2)).expect("alive")[1]).abs() < 1e-4, "an unnamed vertex stays");
        let mut quiet = lifts_the_top;
        quiet.weight = 0.0;
        let same = apply(&mesh, &[quiet]).expect("a morph");
        assert_eq!(same, mesh, "a zero weight leaves the mesh bit-identical");
    }

    #[test]
    fn a_morph_refuses_an_empty_name_or_a_dead_vertex() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let error = validate(&mesh, &Morph { name: " ".to_owned(), weight: 1.0, offsets: Vec::new() }).expect_err("a name is required");
        assert!(error.message.contains("name"), "{}", error.message);
        let error = validate(&mesh, &Morph { name: "x".to_owned(), weight: 1.0, offsets: vec![offset(9, [0.0, 1.0, 0.0])] })
            .expect_err("vertex 9 does not exist");
        assert!(error.message.contains("not alive"), "{}", error.message);
        let error = validate(
            &mesh,
            &Morph { name: "x".to_owned(), weight: 1.0, offsets: vec![offset(0, [0.0, 1.0, 0.0]), offset(0, [0.0, 2.0, 0.0])] },
        )
        .expect_err("the same vertex twice");
        assert!(error.message.contains("twice"), "{}", error.message);
        let error = validate(&mesh, &Morph { name: "x".to_owned(), weight: f32::NAN, offsets: Vec::new() }).expect_err("a nan weight");
        assert!(error.message.contains("not a number"), "{}", error.message);
    }
}
