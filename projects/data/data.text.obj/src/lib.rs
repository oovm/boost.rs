//! Wavefront OBJ **text records** for the `data.text` family.
//!
//! This crate owns the format's records and their text: `v`, `vt`, `vn`, `f`
//! with the `v/vt/vn` corner forms, `o` and `usemtl`, plus the face and material
//! grouping they describe. It carries no geometry policy: which vertex becomes
//! which index, whether faces are merged, how a texture coordinate is derived
//! and when two corners coincide all stay with whoever owns the mesh.
//!
//! Indices in the records are zero-based; the writer adds the one the text
//! format counts from, and the parser takes it off again. A corner may carry a
//! texture coordinate, a normal, both or neither, which is the full set the
//! format allows.
//!
//! ```
//! use data_text_obj::{Corner, Document, Face};
//!
//! # fn main() -> Result<(), data_text_obj::Error> {
//! let mut document = Document::new();
//! document.name = Some("triangle".to_owned());
//! document.positions.extend([[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
//! document.faces.push(Face {
//!     material: None,
//!     corners: (0..3).map(|position| Corner::new(position)).collect(),
//! });
//! let text = document.to_string();
//! assert!(text.starts_with("o triangle\nv 0.000000 0.000000 0.000000\n"));
//! assert_eq!(Document::parse(&text)?, document);
//! # Ok(())
//! # }
//! ```

#![warn(missing_docs)]

use std::path::Path;

pub mod mtl;

pub use mtl::{MtlDocument, MtlMaterial};

/// One OBJ document: the records and the order they were written in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    /// Object name written as `o <name>`.
    pub name: Option<String>,
    /// Companion material library named by `mtllib <name>`, if present.
    pub mtllib: Option<String>,
    /// Position records, `v`.
    pub positions: Vec<[f32; 3]>,
    /// Texture coordinate records, `vt`.
    pub texture_coordinates: Vec<[f32; 2]>,
    /// Normal records, `vn`.
    pub normals: Vec<[f32; 3]>,
    /// Material names, in the order their first `usemtl` names them.
    pub materials: Vec<String>,
    /// Faces in write order.
    pub faces: Vec<Face>,
}

/// One face: which material it uses and the corners it runs through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Face {
    /// Index into [`Document::materials`]; `None` writes no `usemtl`.
    pub material: Option<usize>,
    /// Corners in winding order.
    pub corners: Vec<Corner>,
}

/// One face corner: a position and the optional texture coordinate and normal
/// that belong to that corner rather than to the vertex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Corner {
    /// Index into [`Document::positions`].
    pub position: usize,
    /// Index into [`Document::texture_coordinates`].
    pub texture_coordinate: Option<usize>,
    /// Index into [`Document::normals`].
    pub normal: Option<usize>,
}

impl Corner {
    /// A corner that names only its position.
    #[must_use]
    pub fn new(position: usize) -> Self {
        Self { position, texture_coordinate: None, normal: None }
    }

    /// The same corner with a texture coordinate.
    #[must_use]
    pub fn with_texture_coordinate(mut self, texture_coordinate: usize) -> Self {
        self.texture_coordinate = Some(texture_coordinate);
        self
    }

    /// The same corner with a normal.
    #[must_use]
    pub fn with_normal(mut self, normal: usize) -> Self {
        self.normal = Some(normal);
        self
    }
}

/// How the text is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteOptions {
    /// Decimal places of every coordinate; clamped to `1..=9`.
    pub precision: usize,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self { precision: 6 }
    }
}

/// Everything that can be wrong with an OBJ document or its text.
#[derive(Debug, boost_error::Error)]
pub enum Error {
    /// A line does not parse.
    #[error("line {line}: {detail}")]
    Line {
        /// One-based line number.
        line: usize,
        /// What the line says and what the format allows.
        detail: String,
    },

    /// A record names an item that does not exist.
    #[error("{item} names {index}, but only {count} exist")]
    Reference {
        /// Record the index belongs to.
        item: &'static str,
        /// The index that was written.
        index: usize,
        /// How many items exist.
        count: usize,
    },

    /// A rule the format states is not satisfied.
    #[error("{0}")]
    Constraint(String),

    /// A file could not be written or read.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl Document {
    /// An empty document.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Checks every index against the collections it addresses.
    ///
    /// # Errors
    /// A corner or material that names a missing record, or a face without
    /// corners.
    pub fn validate(&self) -> Result<(), Error> {
        for (index, face) in self.faces.iter().enumerate() {
            if face.corners.is_empty() {
                return Err(Error::Constraint(format!("face {index} has no corners")));
            }
            if let Some(material) = face.material {
                if material >= self.materials.len() {
                    return Err(Error::Reference { item: "face material", index: material, count: self.materials.len() });
                }
            }
            for corner in &face.corners {
                if corner.position >= self.positions.len() {
                    return Err(Error::Reference { item: "corner position", index: corner.position, count: self.positions.len() });
                }
                if let Some(texture) = corner.texture_coordinate {
                    if texture >= self.texture_coordinates.len() {
                        return Err(Error::Reference { item: "corner texture coordinate", index: texture, count: self.texture_coordinates.len() });
                    }
                }
                if let Some(normal) = corner.normal {
                    if normal >= self.normals.len() {
                        return Err(Error::Reference { item: "corner normal", index: normal, count: self.normals.len() });
                    }
                }
            }
        }
        Ok(())
    }

    /// The document as OBJ text with the default precision.
    #[must_use]
    pub fn to_string(&self) -> String {
        self.to_string_with(&WriteOptions::default())
    }

    /// The document as OBJ text.
    ///
    /// Every position, then every texture coordinate, then every normal, then
    /// the faces; a face whose material differs from the previous one writes its
    /// `usemtl` first. A material slot whose name is blank is written as
    /// `slot-<index>` so two unnamed slots stay distinguishable.
    #[must_use]
    pub fn to_string_with(&self, options: &WriteOptions) -> String {
        let precision = options.precision.clamp(1, 9);
        let mut out = String::new();
        if let Some(name) = &self.name {
            out.push_str("o ");
            out.push_str(name);
            out.push('\n');
        }
        if let Some(mtllib) = &self.mtllib {
            out.push_str("mtllib ");
            out.push_str(mtllib);
            out.push('\n');
        }
        for position in &self.positions {
            out.push_str(&format!(
                "v {:.*} {:.*} {:.*}\n",
                precision, position[0], precision, position[1], precision, position[2]
            ));
        }
        for texture in &self.texture_coordinates {
            out.push_str(&format!("vt {:.*} {:.*}\n", precision, texture[0], precision, texture[1]));
        }
        for normal in &self.normals {
            out.push_str(&format!("vn {:.*} {:.*} {:.*}\n", precision, normal[0], precision, normal[1], precision, normal[2]));
        }
        let mut current: Option<usize> = None;
        for face in &self.faces {
            if face.material != current {
                current = face.material;
                if let Some(slot) = current {
                    let named = self.materials.get(slot).filter(|name| !name.trim().is_empty());
                    match named {
                        Some(name) => {
                            out.push_str("usemtl ");
                            out.push_str(name);
                            out.push('\n');
                        }
                        None => out.push_str(&format!("usemtl slot-{slot}\n")),
                    }
                }
            }
            out.push('f');
            for corner in &face.corners {
                out.push_str(&format!(" {}", corner.position + 1));
                match (corner.texture_coordinate, corner.normal) {
                    (Some(texture), Some(normal)) => out.push_str(&format!("/{}/{}", texture + 1, normal + 1)),
                    (Some(texture), None) => out.push_str(&format!("/{}", texture + 1)),
                    (None, Some(normal)) => out.push_str(&format!("//{}", normal + 1)),
                    (None, None) => {}
                }
            }
            out.push('\n');
        }
        out
    }

    /// Writes the document as an OBJ file, returning the byte count.
    ///
    /// # Errors
    /// The path cannot be written.
    pub fn write(&self, path: &Path, options: &WriteOptions) -> Result<u64, Error> {
        let text = self.to_string_with(options);
        std::fs::write(path, text.as_bytes())?;
        Ok(text.len() as u64)
    }

    /// Parses OBJ text into records.
    ///
    /// Records this model does not keep — `g`, `s`, `vp`, `l`, `p` and
    /// vendor extensions — are skipped rather than refused, because the format
    /// allows them and refusing would make a legal file unreadable. The
    /// companion `mtllib` name is captured in [`Document::mtllib`]; its material
    /// records are parsed by the `mtl` module.
    ///
    /// # Errors
    /// A coordinate that is not a number, a face corner without a position, a
    /// corner index of zero, or a relative index that reaches before the first
    /// record.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let mut document = Self::new();
        let mut material: Option<usize> = None;
        for (index, raw) in text.lines().enumerate() {
            let line = index + 1;
            let content = raw.split('#').next().unwrap_or("").trim();
            if content.is_empty() {
                continue;
            }
            let mut parts = content.split_whitespace();
            let keyword = parts.next().expect("a non-empty line has a keyword");
            match keyword {
                "o" => {
                    let name = parts.collect::<Vec<_>>().join(" ");
                    if !name.is_empty() {
                        document.name = Some(name);
                    }
                }
                "mtllib" => {
                    let name = parts.collect::<Vec<_>>().join(" ");
                    if !name.is_empty() {
                        document.mtllib = Some(name);
                    }
                }
                "v" => {
                    let values = coordinates(parts, 3, line)?;
                    document.positions.push([values[0], values[1], values[2]]);
                }
                "vt" => {
                    let values = coordinates(parts, 2, line)?;
                    document.texture_coordinates.push([values[0], values[1]]);
                }
                "vn" => {
                    let values = coordinates(parts, 3, line)?;
                    document.normals.push([values[0], values[1], values[2]]);
                }
                "usemtl" => {
                    let name = parts.collect::<Vec<_>>().join(" ");
                    let slot = match document.materials.iter().position(|candidate| *candidate == name) {
                        Some(slot) => slot,
                        None => {
                            document.materials.push(name);
                            document.materials.len() - 1
                        }
                    };
                    material = Some(slot);
                }
                "f" => {
                    let mut corners = Vec::new();
                    for token in parts {
                        corners.push(corner(token, &document, line)?);
                    }
                    if corners.is_empty() {
                        return Err(Error::Line { line, detail: "a face needs at least one corner".to_owned() });
                    }
                    document.faces.push(Face { material, corners });
                }
                _ => {}
            }
        }
        Ok(document)
    }

    /// Reads an OBJ file.
    ///
    /// # Errors
    /// The file cannot be read, or its text does not parse.
    pub fn from_path(path: &Path) -> Result<Self, Error> {
        Self::parse(&std::fs::read_to_string(path)?)
    }
}

/// Reads `count` coordinates from a record.
fn coordinates<'a>(parts: impl Iterator<Item = &'a str>, count: usize, line: usize) -> Result<Vec<f32>, Error> {
    let mut values = Vec::with_capacity(count);
    for part in parts.take(count) {
        values.push(part.parse::<f32>().map_err(|_| Error::Line { line, detail: format!("`{part}` is not a number") })?);
    }
    if values.len() < count {
        return Err(Error::Line { line, detail: format!("{count} coordinates are required, {} were written", values.len()) });
    }
    Ok(values)
}

/// Parses one `f` corner token in the `v`, `v/vt`, `v/vt/vn` or `v//vn` form.
fn corner(token: &str, document: &Document, line: usize) -> Result<Corner, Error> {
    let fields: Vec<&str> = token.split('/').collect();
    if fields.is_empty() || fields.len() > 3 {
        return Err(Error::Line { line, detail: format!("`{token}` is not a face corner") });
    }
    let position = index(fields[0], document.positions.len(), "position", line)?;
    let texture_coordinate = match fields.get(1) {
        Some(field) if !field.is_empty() => Some(index(field, document.texture_coordinates.len(), "texture coordinate", line)?),
        _ => None,
    };
    let normal = match fields.get(2) {
        Some(field) if !field.is_empty() => Some(index(field, document.normals.len(), "normal", line)?),
        _ => None,
    };
    Ok(Corner { position, texture_coordinate, normal })
}

/// Turns one textual index into a zero-based one, resolving the relative form.
fn index(field: &str, count: usize, item: &str, line: usize) -> Result<usize, Error> {
    let value = field.parse::<i64>().map_err(|_| Error::Line { line, detail: format!("`{field}` is not a {item} index") })?;
    if value == 0 {
        return Err(Error::Line { line, detail: "OBJ indices start at one".to_owned() });
    }
    let resolved = if value > 0 {
        usize::try_from(value - 1).expect("a positive index fits")
    }
    else {
        let resolved = count as i64 + value;
        if resolved < 0 {
            return Err(Error::Line { line, detail: format!("relative {item} index {value} reaches before the first record") });
        }
        usize::try_from(resolved).expect("a resolved index is non-negative")
    };
    if resolved >= count {
        return Err(Error::Line { line, detail: format!("{item} index {} names none of the {count} written so far", resolved + 1) });
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed() -> Document {
        let mut document = Document::new();
        document.name = Some("crate".to_owned());
        document.positions = vec![
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 1.0, 1.0],
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
            [-1.0, 1.0, -1.0],
        ];
        document.materials = vec!["brass".to_owned()];
        let corners = |ids: [usize; 4]| Face { material: Some(0), corners: ids.into_iter().map(Corner::new).collect() };
        document.faces = vec![
            corners([0, 1, 2, 3]),
            corners([1, 5, 6, 2]),
            corners([5, 4, 7, 6]),
            corners([4, 0, 3, 7]),
            corners([3, 2, 6, 7]),
            corners([4, 5, 1, 0]),
        ];
        document
    }

    #[test]
    fn a_box_round_trips_through_its_text() {
        let document = boxed();
        document.validate().expect("a valid document");
        let text = document.to_string();
        assert!(text.starts_with("o crate\nv -1.000000 -1.000000 1.000000\n"), "{text}");
        assert_eq!(text.lines().filter(|line| line.starts_with("v ")).count(), 8);
        assert_eq!(text.lines().filter(|line| line.starts_with("usemtl ")).count(), 1, "one group for one slot");
        assert_eq!(text.lines().filter(|line| line.starts_with("f ")).count(), 6);
        assert!(text.lines().filter(|line| line.starts_with("f ")).all(|line| line.split_whitespace().count() == 5), "quads stay quads");
        let parsed = Document::parse(&text).expect("the text parses");
        assert_eq!(parsed, document);
    }

    #[test]
    fn an_unnamed_slot_falls_back_to_its_index() {
        let mut document = Document::new();
        document.positions.extend([[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        document.materials = vec!["steel".to_owned(), String::new()];
        document.faces.push(Face { material: Some(0), corners: vec![Corner::new(0), Corner::new(1), Corner::new(2)] });
        document.faces.push(Face { material: Some(1), corners: vec![Corner::new(2), Corner::new(1), Corner::new(0)] });
        let text = document.to_string();
        assert!(text.contains("usemtl steel"), "{text}");
        assert!(text.contains("usemtl slot-1"), "a blank name falls back to its index: {text}");
        let parsed = Document::parse(&text).expect("parses");
        assert_eq!(parsed.materials, vec!["steel".to_owned(), "slot-1".to_owned()], "the written name is the name that comes back");
    }

    #[test]
    fn corners_carry_texture_coordinates_and_normals_in_their_forms() {
        let mut document = Document::new();
        document.positions.extend([[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        document.texture_coordinates.push([0.0, 0.0]);
        document.normals.push([0.0, 0.0, 1.0]);
        document.faces.push(Face {
            material: None,
            corners: vec![
                Corner::new(0).with_texture_coordinate(0),
                Corner::new(1).with_normal(0),
                Corner::new(2),
                Corner::new(1).with_texture_coordinate(0).with_normal(0),
            ],
        });
        let text = document.to_string();
        let face = text.lines().find(|line| line.starts_with("f ")).expect("a face");
        assert_eq!(face, "f 1/1 2//1 3 2/1/1", "{text}");
        let parsed = Document::parse(&text).expect("parses");
        assert_eq!(parsed.faces, document.faces);
    }

    #[test]
    fn precision_changes_text_not_topology() {
        let document = boxed();
        let coarse = document.to_string_with(&WriteOptions { precision: 2 });
        let fine = document.to_string_with(&WriteOptions { precision: 8 });
        let first_vertex = |text: &str| text.lines().find(|line| line.starts_with("v ")).map(str::to_owned);
        assert_ne!(first_vertex(&coarse), first_vertex(&fine));
        assert_eq!(coarse.lines().filter(|line| line.starts_with("f ")).count(), 6);
        assert_eq!(fine.lines().filter(|line| line.starts_with("f ")).count(), 6);
        assert!(fine.contains("v -1.00000000 -1.00000000 1.00000000"), "{fine}");
    }

    #[test]
    fn a_malformed_record_names_its_line() {
        let error = Document::parse("v 0 0 0\nv 1 zero 0\n").expect_err("not a number");
        assert!(matches!(error, Error::Line { line: 2, .. }), "{error}");
        let error = Document::parse("v 0 0 0\nf 1 2\n").expect_err("missing position");
        assert!(matches!(error, Error::Line { line: 2, .. }), "{error}");
        let error = Document::parse("v 0 0 0\nf 0\n").expect_err("zero is not an index");
        assert!(error.to_string().contains("start at one"), "{error}");
        assert!(Document::parse("v 0 0\n").is_err(), "three coordinates are required");
    }

    #[test]
    fn a_relative_index_resolves_from_the_end() {
        let document = Document::parse("v 0 0 0\nv 1 0 0\nv 0 1 0\nf -3 -2 -1\n").expect("relative indices");
        assert_eq!(document.faces[0].corners.iter().map(|corner| corner.position).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert!(Document::parse("v 0 0 0\nf -2 -1 1\n").is_err(), "an index before the first record is refused");
    }

    #[test]
    fn records_this_model_does_not_keep_are_skipped() {
        let document = Document::parse("mtllib clay.mtl\ng body\ns 1\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").expect("a legal file");
        assert_eq!(document.positions.len(), 3);
        assert_eq!(document.faces.len(), 1);
    }

    #[test]
    fn validate_refuses_a_missing_reference() {
        let mut document = boxed();
        document.faces[0].corners[0].position = 99;
        let error = document.validate().expect_err("no such position");
        assert!(error.to_string().contains("corner position names 99"), "{error}");
        let mut document = boxed();
        document.faces[0].material = Some(3);
        let error = document.validate().expect_err("no such material");
        assert!(error.to_string().contains("face material names 3"), "{error}");
    }

    #[test]
    fn a_file_round_trips() {
        let document = boxed();
        let path = std::env::temp_dir().join(format!("data-text-obj-{}.obj", std::process::id()));
        let written = document.write(&path, &WriteOptions::default()).expect("a file");
        assert_eq!(written as usize, document.to_string().len());
        let read = Document::from_path(&path).expect("read back");
        assert_eq!(read, document);
        std::fs::remove_file(&path).expect("cleanup");
    }
}
