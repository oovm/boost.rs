//! Exchange import: OBJ text becomes an editable document.
//!
//! The format records stay with `data.text.obj`; this module decides what each
//! record becomes in the neutral model: one definition per imported file, one
//! placement at identity, named OBJ materials as document slots and per-corner
//! texture coordinates. Authoring history, modifiers and hidden controllers are
//! not invented, and normals (which a mesh does not store) are reported rather
//! than dropped silently.

use geometry::Affine3;
use media_types::Error;

use crate::{CornerUv, Mesh, MeshDocument, VertexId};

/// Counts and limits of one imported asset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Definitions created.
    pub definitions: usize,
    /// Placements created.
    pub objects: usize,
    /// Material slots in the resulting document.
    pub materials: usize,
    /// Live vertices imported.
    pub vertices: usize,
    /// Faces imported.
    pub faces: usize,
    /// Face corners that carry a texture coordinate.
    pub uv_corners: usize,
    /// Skeleton joints created.
    pub joints: usize,
    /// Embedded textures created.
    pub textures: usize,
    /// Stored clips created.
    pub animations: usize,
    /// Source features that could not be represented.
    pub warnings: Vec<String>,
}

/// Imports Wavefront OBJ text into a fresh document and its report.
///
/// # Errors
/// Malformed text, a dangling record reference, a face with fewer than three
/// distinct corners, or a file with no vertices or faces is `invalid_input`.
pub fn import_obj(text: &str) -> Result<(MeshDocument, ImportReport), Error> {
    let parsed = data_text_obj::Document::parse(text).map_err(|error| Error::invalid_input(format!("obj: {error}")))?;
    parsed.validate().map_err(|error| Error::invalid_input(format!("obj: {error}")))?;
    if parsed.positions.is_empty() {
        return Err(Error::invalid_input("obj: the file has no vertices"));
    }
    if parsed.faces.is_empty() {
        return Err(Error::invalid_input("obj: the file has no faces"));
    }
    let mut mesh = Mesh::new();
    let ids: Vec<VertexId> = parsed.positions.iter().map(|position| mesh.add_vertex(*position)).collect();
    let mut document = MeshDocument::new();
    let mut slots = Vec::with_capacity(parsed.materials.len());
    for name in &parsed.materials {
        if name == "default" {
            slots.push(0);
        }
        else {
            slots.push(document.add_material(name, "#b8b8bd")?);
        }
    }
    let mut uv_samples = Vec::new();
    for (index, face) in parsed.faces.iter().enumerate() {
        let loop_ids: Vec<VertexId> = face.corners.iter().map(|corner| ids[corner.position]).collect();
        let id = mesh
            .add_face(&loop_ids)
            .map_err(|error| Error::invalid_input(format!("obj: face {index}: {}", error.message)))?;
        if let Some(material) = face.material {
            mesh.set_material(id, slots[material])?;
        }
        for (corner, entry) in face.corners.iter().enumerate() {
            if let Some(uv) = entry.texture_coordinate {
                uv_samples.push(CornerUv { face: id, corner: corner as u32, uv: parsed.texture_coordinates[uv] });
            }
        }
    }
    if !uv_samples.is_empty() {
        mesh.set_corner_uvs(&uv_samples)?;
    }
    let name = parsed.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).unwrap_or("imported");
    let definition = document.add_definition(name, mesh)?;
    document.add_object(name, definition, Affine3::IDENTITY)?;
    let mut warnings = Vec::new();
    if !parsed.normals.is_empty() {
        warnings.push("obj: vertex normals are not stored by a mesh document".to_owned());
    }
    let report = ImportReport {
        definitions: document.definitions().len(),
        objects: document.objects().len(),
        materials: document.materials().len(),
        vertices: parsed.positions.len(),
        faces: parsed.faces.len(),
        uv_corners: uv_samples.len(),
        joints: 0,
        textures: 0,
        animations: 0,
        warnings,
    };
    Ok((document, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obj_import_keeps_positions_quads_uvs_and_named_materials() {
        let text = "o lid\n\
            v 0 0 0\n\
            v 10 0 0\n\
            v 10 10 0\n\
            v 0 10 0\n\
            vt 0 0\n\
            vt 1 0\n\
            vt 1 1\n\
            vt 0 1\n\
            vn 0 0 1\n\
            usemtl brass\n\
            f 1/1/1 2/2/1 3/3/1 4/4/1\n";
        let (document, report) = import_obj(text).expect("a valid obj");
        assert_eq!(report.definitions, 1);
        assert_eq!(report.objects, 1);
        assert_eq!(report.vertices, 4);
        assert_eq!(report.faces, 1);
        assert_eq!(report.uv_corners, 4);
        assert_eq!(report.materials, 2, "the neutral slot plus the named material");
        assert!(report.warnings.iter().any(|warning| warning.contains("normals")));
        assert_eq!(document.definitions()[0].name, "lid");
        assert_eq!(document.objects()[0].name, "lid");
        assert_eq!(document.materials()[1].name, "brass");
        let mesh = &document.definitions()[0].mesh;
        assert_eq!(mesh.vertex_count(), 4);
        assert_eq!(mesh.face_count(), 1);
        let face = mesh.faces().next().expect("one face");
        assert_eq!(face.vertices.len(), 4, "the quad stays a quad");
        assert_eq!(face.material, 1);
        assert_eq!(mesh.corner_uv(face.id, 2), Some([1.0, 1.0]));
        assert_eq!(mesh.corner_uv(face.id, 3), Some([0.0, 1.0]));
    }

    #[test]
    fn obj_import_round_trips_the_export_mapping() {
        let original = Mesh::boxy([20.0, 10.0, 4.0]);
        let options = crate::ObjOptions { name: Some("box".into()), materials: vec!["default".into()], precision: Some(6) };
        let text = crate::to_obj_with(&original, &options);
        let (document, report) = import_obj(&text).expect("our own export imports");
        assert_eq!(report.vertices, 8);
        assert_eq!(report.faces, 6);
        assert_eq!(report.warnings, Vec::<String>::new());
        let mesh = &document.definitions()[0].mesh;
        assert_eq!(mesh.vertex_count(), original.vertex_count());
        assert_eq!(mesh.face_count(), original.face_count());
        for (left, right) in mesh.vertices().zip(original.vertices()) {
            for axis in 0..3 {
                assert!((left.position[axis] - right.position[axis]).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn obj_import_refuses_malformed_and_empty_files() {
        let error = import_obj("v 0 0 0\nv 1 zero 0\n").expect_err("a bad number is refused");
        assert_eq!(error.code(), "invalid_input");
        assert!(error.message.contains("obj:"), "{}", error.message);
        let error = import_obj("v 0 0 0\nv 1 0 0\n").expect_err("no faces");
        assert!(error.message.contains("no faces"), "{}", error.message);
        let error = import_obj("o empty\n").expect_err("no positions");
        assert!(error.message.contains("no vertices"), "{}", error.message);
    }
}
