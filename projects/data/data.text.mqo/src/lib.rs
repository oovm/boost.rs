//! Metasequoia MQO text records for the `data.text` family.
//!
//! An MQO document opens with a `Metasequoia Ver x.y` header, then declares
//! `Material` slots and `Object` blocks. Each object lists its vertex table
//! and its face table; a face names its corner vertex indices and an optional
//! `m<index>` material tag. This crate keeps those records and validates
//! indices; material colour interpretation, texture resolution and any
//! coordinate conversion stay with whoever owns the mesh.
//!
//! ```
//! # fn main() -> Result<(), data_text_mqo::Error> {
//! let text = "Metasequoia Ver 3.0\n\
//!     Material \"default\"\n\
//!       color 0.8 0.8 0.8\n\
//!     Object \"cube\"\n\
//!       vertex 3\n\
//!       0 0 0\n\
//!       1 0 0\n\
//!       0 1 0\n\
//!       face 1\n\
//!       3 0 1 2 m0\n\
//!     Eof\n";
//! let doc = data_text_mqo::parse(text)?;
//! assert_eq!(doc.objects[0].faces[0].vertices, vec![0, 1, 2]);
//! assert_eq!(doc.objects[0].faces[0].material, Some(0));
//! # Ok(())
//! # }
//! ```

#![warn(missing_docs)]

mod error;

pub use error::Error;

/// Parsing state while walking sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    None,
    Object,
    Material,
}

/// One MQO object: name, vertex table and faces in file order.
#[derive(Clone, Debug, PartialEq)]
pub struct MqoObject {
    /// Object name as written after `Object`.
    pub name: String,
    /// Vertices in file order.
    pub vertices: Vec<[f32; 3]>,
    /// Faces in file order.
    pub faces: Vec<MqoFace>,
}

/// One MQO face: corner vertex indices and an optional material tag.
#[derive(Clone, Debug, PartialEq)]
pub struct MqoFace {
    /// Corner vertices in winding order, zero-based.
    pub vertices: Vec<usize>,
    /// Index into [`MqoDocument::materials`] when the face names one.
    pub material: Option<usize>,
}

/// One MQO material slot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MqoMaterial {
    /// Material name as written after `Material`.
    pub name: String,
    /// Base colour `color`, three values in [0, 1].
    pub color: Option<[f32; 3]>,
    /// Diffuse texture reference `texture`.
    pub texture: Option<String>,
    /// Opacity `alpha`.
    pub alpha: Option<f32>,
}

/// A parsed MQO document: version, objects, materials and uncarried records.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MqoDocument {
    /// Version string after `Ver`, as written.
    pub version: String,
    /// Objects in file order.
    pub objects: Vec<MqoObject>,
    /// Materials in file order.
    pub materials: Vec<MqoMaterial>,
    /// Records this importer does not carry, tagged with their source line.
    pub unknown: Vec<String>,
}

/// Parses MQO text into records.
///
/// # Errors
/// A non-numeric coordinate or count, a face vertex that reaches past the
/// object's vertex table, a face material that reaches past the material table,
/// or bytes that do not open with the MQO header is `invalid_input`.
pub fn parse(text: &str) -> Result<MqoDocument, Error> {
    let mut document = MqoDocument::default();
    let mut mode = Mode::None;
    let mut vertex_left = 0usize;
    let mut face_left = 0usize;
    let mut header_seen = false;
    let mut last_line = 0usize;

    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        last_line = line;
        let content = raw.split("//").next().unwrap_or("").trim();
        if content.is_empty() {
            continue;
        }
        let mut parts = content.split_whitespace();
        let head = parts.next().unwrap_or("");

        if mode == Mode::Object && vertex_left > 0 {
            let vertex = vector(&mut content.split_whitespace(), line)?;
            let Some(object) = document.objects.last_mut() else {
                return Err(Error::Line { line, detail: "vertex appears before any Object".to_owned() });
            };
            object.vertices.push(vertex);
            vertex_left -= 1;
            continue;
        }
        if mode == Mode::Object && face_left > 0 {
            let face = parse_face(&mut content.split_whitespace(), line, document.objects.last().map(|object| object.vertices.len()).unwrap_or(0))?;
            let Some(object) = document.objects.last_mut() else {
                return Err(Error::Line { line, detail: "face appears before any Object".to_owned() });
            };
            object.faces.push(face);
            face_left -= 1;
            continue;
        }

        match head {
            "Metasequoia" => {
                header_seen = true;
                document.version = parts.collect::<Vec<_>>().join(" ");
            }
            "Object" => {
                let name = quoted(parts.collect::<Vec<_>>().join(" "));
                document.objects.push(MqoObject { name, vertices: Vec::new(), faces: Vec::new() });
                mode = Mode::Object;
                vertex_left = 0;
                face_left = 0;
            }
            "Material" => {
                let name = quoted(parts.collect::<Vec<_>>().join(" "));
                document.materials.push(MqoMaterial { name, ..MqoMaterial::default() });
                mode = Mode::Material;
            }
            "vertex" => {
                vertex_left = count(parts.next(), line, "vertex")?;
            }
            "face" => {
                face_left = count(parts.next(), line, "face")?;
            }
            "color" => {
                let Some(material) = document.materials.last_mut() else {
                    return Err(Error::Line { line, detail: "color appears before any Material".to_owned() });
                };
                material.color = Some(vector(&mut parts, line)?);
            }
            "texture" => {
                let Some(material) = document.materials.last_mut() else {
                    return Err(Error::Line { line, detail: "texture appears before any Material".to_owned() });
                };
                material.texture = Some(quoted(parts.collect::<Vec<_>>().join(" ")));
            }
            "alpha" => {
                let Some(material) = document.materials.last_mut() else {
                    return Err(Error::Line { line, detail: "alpha appears before any Material".to_owned() });
                };
                let Some(token) = parts.next() else {
                    return Err(Error::Line { line, detail: "alpha needs one value".to_owned() });
                };
                material.alpha = Some(token.parse::<f32>().map_err(|_| Error::Line { line, detail: format!("`{token}` is not an alpha value") })?);
            }
            "Eof" => break,
            other => {
                if header_seen {
                    document.unknown.push(format!("line {line}: unknown record `{other}`"));
                }
            }
        }
    }

    if !header_seen {
        return Err(Error::NotMqo);
    }
    if vertex_left > 0 || face_left > 0 {
        return Err(Error::Line {
            line: last_line,
            detail: format!("file ends with {vertex_left} vertices and {face_left} faces still expected"),
        });
    }
    for object in &document.objects {
        for face in &object.faces {
            if let Some(material) = face.material
                && material >= document.materials.len()
            {
                return Err(Error::MaterialReference { index: material, count: document.materials.len() });
            }
        }
    }
    Ok(document)
}

/// Reads one three-coordinate vertex line.
fn vector<'a>(mut parts: impl Iterator<Item = &'a str>, line: usize) -> Result<[f32; 3], Error> {
    let mut vertex = [0.0; 3];
    for component in vertex.iter_mut() {
        let Some(token) = parts.next() else {
            return Err(Error::Line { line, detail: "vertex needs three coordinates".to_owned() });
        };
        let parsed = token.parse::<f32>().map_err(|_| Error::Line { line, detail: format!("`{token}` is not a coordinate") })?;
        if !parsed.is_finite() {
            return Err(Error::Line { line, detail: format!("coordinate `{token}` is not finite") });
        }
        *component = parsed;
    }
    Ok(vertex)
}

/// Reads a face: corner count, corner indices, then an optional `m<index>` tag.
fn parse_face<'a>(mut parts: impl Iterator<Item = &'a str>, line: usize, vertex_count: usize) -> Result<MqoFace, Error> {
    let Some(token) = parts.next() else {
        return Err(Error::Line { line, detail: "face needs a corner count".to_owned() });
    };
    let corner_count = token.parse::<usize>().map_err(|_| Error::Line { line, detail: format!("`{token}` is not a face count") })?;
    let mut vertices = Vec::with_capacity(corner_count);
    for _ in 0..corner_count {
        let Some(index_token) = parts.next() else {
            return Err(Error::Line { line, detail: "face vertex list is shorter than its count".to_owned() });
        };
        let index = index_token.parse::<usize>().map_err(|_| Error::Line { line, detail: format!("`{index_token}` is not a vertex index") })?;
        if index >= vertex_count {
            return Err(Error::VertexReference { index, count: vertex_count });
        }
        vertices.push(index);
    }
    let mut material = None;
    for tag in parts {
        if let Some(index) = tag.strip_prefix('m') {
            material = Some(index.parse::<usize>().map_err(|_| Error::Line { line, detail: format!("`{tag}` is not a material tag") })?);
        }
    }
    Ok(MqoFace { vertices, material })
}

/// Reads a `count` record's numeric argument.
fn count(token: Option<&str>, line: usize, record: &str) -> Result<usize, Error> {
    let Some(token) = token else {
        return Err(Error::Line { line, detail: format!("`{record}` needs a count") });
    };
    token.parse::<usize>().map_err(|_| Error::Line { line, detail: format!("`{token}` is not a {record} count") })
}

/// Strips a pair of surrounding double quotes from a name.
fn quoted(name: String) -> String {
    let trimmed = name.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_owned()
    }
    else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> &'static str {
        "Metasequoia Ver 3.0\n\
        Material \"default\"\n\
          color 0.8 0.8 0.8\n\
          texture tex.png\n\
        Object \"cube\"\n\
          vertex 3\n\
          0 0 0\n\
          1 0 0\n\
          0 1 0\n\
          face 1\n\
          3 0 1 2 m0\n\
        Eof\n"
    }

    #[test]
    fn parses_objects_materials_and_faces() {
        let doc = parse(sample()).expect("parses");
        assert_eq!(doc.version, "Ver 3.0");
        assert_eq!(doc.materials.len(), 1);
        assert_eq!(doc.materials[0].texture, Some("tex.png".to_owned()));
        assert_eq!(doc.objects.len(), 1);
        assert_eq!(doc.objects[0].name, "cube");
        assert_eq!(doc.objects[0].vertices.len(), 3);
        let face = &doc.objects[0].faces[0];
        assert_eq!(face.vertices, vec![0, 1, 2]);
        assert_eq!(face.material, Some(0));
        assert!(doc.unknown.is_empty());
    }

    #[test]
    fn rejects_a_vertex_out_of_range() {
        let text = "Metasequoia Ver 2.0\nObject \"o\"\nvertex 2\n0 0 0\n1 0 0\nface 1\n3 0 5 1\nEof\n";
        assert!(matches!(parse(text), Err(Error::VertexReference { .. })));
    }

    #[test]
    fn rejects_a_material_out_of_range() {
        let text = "Metasequoia Ver 3.0\nObject \"o\"\nvertex 3\n0 0 0\n1 0 0\n0 1 0\nface 1\n3 0 1 2 m3\nEof\n";
        assert!(matches!(parse(text), Err(Error::MaterialReference { .. })));
    }

    #[test]
    fn rejects_a_non_mqo_header() {
        assert!(matches!(parse("not an mqo"), Err(Error::NotMqo)));
    }

    #[test]
    fn rejects_a_truncated_vertex_table() {
        let text = "Metasequoia Ver 3.0\nObject \"o\"\nvertex 3\n0 0 0\n1 0 0\nEof\n";
        assert!(matches!(parse(text), Err(Error::Line { .. })));
    }

    #[test]
    fn rejects_a_truncated_face_line() {
        let text = "Metasequoia Ver 3.0\nObject \"o\"\nvertex 3\n0 0 0\n1 0 0\n0 1 0\nface 1\n3 0 1\nEof\n";
        assert!(matches!(parse(text), Err(Error::Line { .. })));
    }

    #[test]
    fn unknown_records_are_listed_as_a_loss() {
        let text = "Metasequoia Ver 3.0\nObject \"o\"\nvertex 3\n0 0 0\n1 0 0\n0 1 0\nface 1\n3 0 1 2\nbump something\nEof\n";
        let doc = parse(text).expect("parses");
        assert!(doc.unknown.iter().any(|u| u.contains("bump")), "{:?}", doc.unknown);
    }
}
