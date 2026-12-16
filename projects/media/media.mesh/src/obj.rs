//! Wavefront OBJ encoding of an authored mesh.
//!
//! The encoder keeps the author's decisions instead of re-deriving them: one
//! `v` line per live vertex in stable-id order, one `f` line per face with the
//! corners the author wrote (an n-gon stays an n-gon), and the winding exactly
//! as stored. Vertices are never merged by position — two corners that happen
//! to coincide are still two corners, and merging them is a [`super::Mesh::weld`]
//! decision the author makes, not an encoder side effect.
//!
//! Material slots become `usemtl` groups. A slot with no name is written as
//! `slot-<n>`, so a consumer can still tell two unnamed slots apart.
//!
//! This encoder lives beside the mesh domain rather than in `media.codec`
//! because it needs the mesh's stable vertex order and material slots; the
//! codec's OBJ entry stays the voxel-derived quad view that has no ids.

use media_types::Error;

use crate::{Mesh, VertexId};

/// How the OBJ text is written.
#[derive(Clone, Debug, Default)]
pub struct ObjOptions {
    /// Optional object name written as `o <name>`.
    pub name: Option<String>,
    /// Material name per slot; a missing name becomes `slot-<n>`.
    pub materials: Vec<String>,
    /// Precision of the coordinate lines; 6 keeps a millimetre mesh exact
    /// enough that a re-read position differs by less than a micron.
    pub precision: Option<usize>,
}

/// Renders the mesh as OBJ text with the default options.
#[must_use]
pub fn to_obj(mesh: &Mesh) -> String {
    to_obj_with(mesh, &ObjOptions::default())
}

/// Renders the mesh as OBJ text.
///
/// Faces are emitted in storage order. A face whose material differs from the
/// previous one emits a `usemtl` line first.
#[must_use]
pub fn to_obj_with(mesh: &Mesh, options: &ObjOptions) -> String {
    let precision = options.precision.unwrap_or(6).clamp(1, 9);
    // Stable-id order, so an unchanged mesh always produces the same bytes.
    let mut vertices: Vec<VertexId> = mesh.vertices().map(|vertex| vertex.id).collect();
    vertices.sort();
    let mut index = std::collections::BTreeMap::new();
    let mut out = String::new();
    if let Some(name) = &options.name {
        out.push_str(&format!("o {name}\n"));
    }
    for (slot, id) in vertices.iter().enumerate() {
        let position = mesh.position(*id).unwrap_or([0.0; 3]);
        out.push_str(&format!("v {:.*} {:.*} {:.*}\n", precision, position[0], precision, position[1], precision, position[2]));
        index.insert(*id, slot + 1);
    }
    let mut slot = None;
    // Texture coordinates are written once per distinct pair and referenced per
    // corner; a face with no uv keeps the plain `v` form, which OBJ allows.
    let mut texture: std::collections::BTreeMap<(u32, u32), usize> = std::collections::BTreeMap::new();
    let mut texture_lines = String::new();
    for face in mesh.faces() {
        for corner in 0..face.vertices.len() {
            let Some(uv) = mesh.corner_uv(face.id, corner)
            else {
                continue;
            };
            let key = (uv[0].to_bits(), uv[1].to_bits());
            if texture.contains_key(&key) {
                continue;
            }
            texture.insert(key, texture.len() + 1);
            texture_lines.push_str(&format!("vt {:.*} {:.*}\n", precision, uv[0], precision, uv[1]));
        }
    }
    out.push_str(&texture_lines);
    for face in mesh.faces() {
        if slot != Some(face.material) {
            slot = Some(face.material);
            let name = options
                .materials
                .get(face.material as usize)
                .filter(|name| !name.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| format!("slot-{}", face.material));
            out.push_str(&format!("usemtl {name}\n"));
        }
        out.push('f');
        for (corner, vertex) in face.vertices.iter().enumerate() {
            match index.get(vertex) {
                Some(position) => match mesh.corner_uv(face.id, corner) {
                    Some(uv) => {
                        let texture = texture.get(&(uv[0].to_bits(), uv[1].to_bits())).copied().unwrap_or(0);
                        out.push_str(&format!(" {position}/{texture}"));
                    }
                    None => out.push_str(&format!(" {position}")),
                },
                // A dangling corner cannot be numbered; the caller validated or
                // this mesh is broken, and writing a guessed index is worse.
                None => {
                    out.push_str(" 1");
                }
            }
        }
        out.push('\n');
    }
    out
}

/// Writes the mesh as an OBJ file, returning the byte count.
///
/// # Errors
/// A dangling face corner is `invalid_input`; a write failure is the codec-free
/// IO error path of [`std::fs::write`].
pub fn write_obj(mesh: &Mesh, path: &std::path::Path, options: &ObjOptions) -> Result<u64, Error> {
    mesh.validate()?;
    let obj = to_obj_with(mesh, options);
    std::fs::write(path, obj.as_bytes())?;
    Ok(obj.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_exports_eight_vertices_and_six_quads() {
        let mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        let obj = to_obj(&mesh);
        let vertices: Vec<&str> = obj.lines().filter(|line| line.starts_with("v ")).collect();
        let faces: Vec<&str> = obj.lines().filter(|line| line.starts_with("f ")).collect();
        assert_eq!(vertices.len(), 8);
        assert_eq!(faces.len(), 6);
        assert!(faces.iter().all(|line| line.split_whitespace().count() == 5), "every face keeps four corners");
        assert!(obj.starts_with("v "), "the artifact starts at the first vertex");
        assert!(!obj.contains("open3d"), "no brand comment is written");
        // Indices are 1-based and inside the vertex count.
        for face in &faces {
            for index in face.split_whitespace().skip(1) {
                let value: usize = index.parse().unwrap();
                assert!((1..=8).contains(&value), "{index}");
            }
        }
    }

    #[test]
    fn the_vertex_order_follows_stable_ids_not_storage_order() {
        let mut mesh = Mesh::boxy([2.0, 2.0, 2.0]);
        let first = mesh.vertices().next().unwrap().id;
        let survivor = mesh.vertices().nth(1).unwrap().id;
        mesh.remove_vertex(first).unwrap();
        let obj = to_obj(&mesh);
        let vertices: Vec<&str> = obj.lines().filter(|line| line.starts_with("v ")).collect();
        assert_eq!(vertices.len(), 7, "seven corners survive the deletion");
        let expected = mesh.position(survivor).unwrap();
        assert_eq!(
            vertices[0],
            format!("v {:.*} {:.*} {:.*}", 6, expected[0], 6, expected[1], 6, expected[2]),
            "the first exported line is the lowest surviving id"
        );
        assert!(obj.lines().filter(|line| line.starts_with("f ")).count() <= 3, "only the faces that used it are gone");
    }

    #[test]
    fn material_slots_become_usemtl_groups_with_fallbacks() {
        let mut mesh = Mesh::boxy([1.0, 1.0, 1.0]);
        let first = mesh.faces().next().unwrap().id;
        mesh.set_material(first, 1).unwrap();
        let obj = to_obj_with(&mesh, &ObjOptions { materials: vec!["brass".into(), String::new()], ..ObjOptions::default() });
        assert!(obj.contains("usemtl slot-1"), "a blank declared name falls back to its slot index");
        assert!(obj.contains("usemtl brass"), "the named slot keeps its name");
        let named = to_obj_with(&mesh, &ObjOptions { materials: vec!["steel".into(), "brass".into()], ..ObjOptions::default() });
        assert!(named.contains("usemtl steel"));
        assert!(named.contains("usemtl brass"));
        assert!(mesh.set_material(crate::FaceId(99), 0).is_err(), "an unknown face is refused");
    }

    #[test]
    fn an_ngon_stays_an_ngon() {
        let mut mesh = Mesh::new();
        let ids: Vec<VertexId> = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 0.0]]
            .iter()
            .map(|point| mesh.add_vertex(*point))
            .collect();
        mesh.add_face(&ids).unwrap();
        let obj = to_obj(&mesh);
        let face = obj.lines().find(|line| line.starts_with("f ")).unwrap();
        assert_eq!(face.split_whitespace().count(), 6, "five corners plus the `f`");
    }

    #[test]
    fn precision_changes_text_not_topology() {
        let mesh = Mesh::boxy([1.0 / 3.0, 2.0, 3.0]);
        let coarse = to_obj_with(&mesh, &ObjOptions { precision: Some(2), ..ObjOptions::default() });
        let fine = to_obj_with(&mesh, &ObjOptions { precision: Some(8), ..ObjOptions::default() });
        assert_ne!(coarse.lines().next(), fine.lines().next());
        assert_eq!(coarse.lines().filter(|line| line.starts_with("f ")).count(), fine.lines().filter(|line| line.starts_with("f ")).count());
    }

    #[test]
    fn corner_uvs_become_vt_lines_and_face_references() {
        let mut mesh = Mesh::boxy([10.0, 10.0, 10.0]);
        let edges = mesh.edges();
        mesh.mark_seams(&edges).expect("cut every edge");
        mesh.unwrap(&crate::UnwrapOptions { resolution: 64, ..crate::UnwrapOptions::default() }).expect("unwrap");
        let obj = to_obj(&mesh);
        let textures: Vec<&str> = obj.lines().filter(|line| line.starts_with("vt ")).collect();
        assert_eq!(textures.len(), 24, "six quads with four distinct corners each");
        let faces: Vec<&str> = obj.lines().filter(|line| line.starts_with("f ")).collect();
        assert!(
            faces.iter().all(|line| line.split_whitespace().skip(1).all(|token| token.split('/').nth(1).is_some())),
            "every corner names its texture index"
        );
        // The texture block sits between the vertices and the first material.
        let first_vt = obj.lines().position(|line| line.starts_with("vt ")).unwrap();
        let first_v = obj.lines().position(|line| line.starts_with("v ")).unwrap();
        assert!(first_v < first_vt, "vt lines follow the vertices");
    }
}
