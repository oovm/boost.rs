//! STL triangle soup records for the `data.binary` family.
//!
//! An STL carries one triangle per record: a facet normal and three corner
//! vertices, with no shared vertex table, no material and no skeleton. The two
//! carriers are handled here: the binary form (80-byte header, a little-endian
//! triangle count, then 50-byte records) and the ASCII `solid`/`facet` text
//! form. This crate validates counts, bounds and finiteness; how a triangle
//! becomes a document definition, and which coordinate conversion applies,
//! stay with whoever owns the mesh.
//!
//! ```
//! # fn main() -> Result<(), data_binary_stl::Error> {
//! let triangle = data_binary_stl::StlTriangle {
//!     normal: [0.0, 0.0, 1.0],
//!     vertices: [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
//! };
//! let bytes = data_binary_stl::write_binary(&[triangle.clone()]);
//! let parsed = data_binary_stl::parse(&bytes)?;
//! assert_eq!(parsed.triangles, vec![triangle]);
//! # Ok(())
//! # }
//! ```

#![warn(missing_docs)]

mod error;

pub use error::Error;

/// Byte length of the binary STL header.
pub const HEADER_LENGTH: usize = 80;
/// Byte length of one binary triangle record.
pub const RECORD_LENGTH: usize = 50;
/// Bytes after the header holding the little-endian triangle count.
const COUNT_LENGTH: usize = 4;

/// One STL facet: a normal and its three corners in file winding order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StlTriangle {
    /// Facet normal as written by the source.
    pub normal: [f32; 3],
    /// The three corners in winding order.
    pub vertices: [[f32; 3]; 3],
}

/// A parsed STL document: facets in file order, the carrier and diagnostics.
#[derive(Clone, Debug, PartialEq)]
pub struct StlDocument {
    /// Facets in file order.
    pub triangles: Vec<StlTriangle>,
    /// Whether the source was the ASCII carrier.
    pub ascii: bool,
    /// Facets whose corners coincide or whose area is (near) zero.
    pub degenerate: usize,
}

impl StlDocument {
    /// Number of facets, kept for parity with the record count.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }
}

/// Parses either carrier, detecting binary versus ASCII from the bytes.
///
/// # Errors
/// A count that disagrees with the length, a truncated record, a non-finite
/// coordinate, an unclosed ASCII facet, or bytes that match neither carrier.
pub fn parse(bytes: &[u8]) -> Result<StlDocument, Error> {
    if looks_ascii(bytes) {
        parse_ascii(bytes)
    }
    else {
        parse_binary(bytes)
    }
}

/// Whether the bytes look like printable ASCII STL text rather than binary.
fn looks_ascii(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let trimmed = text.trim_start();
    let starts_solid = trimmed.starts_with("solid") || trimmed.starts_with("SOLID");
    starts_solid && (text.contains("facet") || text.contains("vertex") || text.contains("endsolid"))
}

/// Parses the binary carrier.
fn parse_binary(bytes: &[u8]) -> Result<StlDocument, Error> {
    let minimum = HEADER_LENGTH + COUNT_LENGTH;
    if bytes.len() < HEADER_LENGTH {
        return Err(Error::NotStl);
    }
    if bytes.len() < minimum {
        return Err(Error::Truncated { offset: 0, need: minimum, have: bytes.len() });
    }
    let count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]);
    let expected = minimum + count as usize * RECORD_LENGTH;
    if expected != bytes.len() {
        return Err(Error::LengthMismatch { count, expected, actual: bytes.len() });
    }
    let mut triangles = Vec::with_capacity(count as usize);
    let mut degenerate = 0usize;
    for index in 0..count as usize {
        let start = minimum + index * RECORD_LENGTH;
        let record = &bytes[start..start + RECORD_LENGTH];
        let normal = read_vector(record, 0)?;
        let vertices = [read_vector(record, 12)?, read_vector(record, 24)?, read_vector(record, 36)?];
        let triangle = StlTriangle { normal, vertices };
        if !normal.iter().all(|component| component.is_finite()) || !vertices.iter().flatten().all(|component| component.is_finite()) {
            return Err(Error::NonFinite { index });
        }
        if is_degenerate(&triangle) {
            degenerate += 1;
        }
        triangles.push(triangle);
    }
    Ok(StlDocument { triangles, ascii: false, degenerate })
}

/// Reads one three-component vector at `offset` inside a binary record.
fn read_vector(record: &[u8], offset: usize) -> Result<[f32; 3], Error> {
    let start = offset;
    let mut vector = [0.0; 3];
    for (axis, component) in vector.iter_mut().enumerate() {
        let bytes: [u8; 4] = record[start + axis * 4..start + axis * 4 + 4]
            .try_into()
            .map_err(|_| Error::Truncated { offset: start + axis * 4, need: 4, have: record.len() - start })?;
        *component = f32::from_le_bytes(bytes);
    }
    Ok(vector)
}

/// Parses the ASCII carrier.
fn parse_ascii(bytes: &[u8]) -> Result<StlDocument, Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::NotStl)?;
    let mut triangles = Vec::new();
    let mut degenerate = 0usize;
    let mut current_normal: Option<[f32; 3]> = None;
    let mut current_vertices: Vec<[f32; 3]> = Vec::new();
    let mut facet_index = 0usize;
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let content = raw.split('#').next().unwrap_or("").trim();
        if content.is_empty() {
            continue;
        }
        let mut parts = content.split_whitespace();
        let keyword = parts.next().unwrap_or("");
        match keyword.to_ascii_lowercase().as_str() {
            "facet" => {
                let normal = parse_normal(parts, line, facet_index)?;
                current_normal = Some(normal);
                current_vertices = Vec::new();
            }
            "vertex" => {
                let vertex = parse_vector(parts, line, facet_index)?;
                current_vertices.push(vertex);
            }
            "endfacet" => {
                if current_vertices.len() != 3 {
                    return Err(Error::AsciiFacetVertices { line, index: facet_index, count: current_vertices.len() });
                }
                let triangle = StlTriangle {
                    normal: current_normal.unwrap_or([0.0, 0.0, 0.0]),
                    vertices: [current_vertices[0], current_vertices[1], current_vertices[2]],
                };
                if !triangle.normal.iter().all(|c| c.is_finite()) || !triangle.vertices.iter().flatten().all(|c| c.is_finite()) {
                    return Err(Error::NonFinite { index: facet_index });
                }
                if is_degenerate(&triangle) {
                    degenerate += 1;
                }
                triangles.push(triangle);
                facet_index += 1;
                current_normal = None;
                current_vertices = Vec::new();
            }
            "outer" | "loop" | "endloop" | "solid" | "endsolid" => {}
            _ => {}
        }
    }
    if current_normal.is_some() || !current_vertices.is_empty() {
        return Err(Error::AsciiFacetUnclosed { line: text.lines().count(), index: facet_index });
    }
    if triangles.is_empty() {
        return Err(Error::NotStl);
    }
    Ok(StlDocument { triangles, ascii: true, degenerate })
}

/// Reads the three normal components of a `facet normal` line.
fn parse_normal<'a>(parts: impl Iterator<Item = &'a str>, line: usize, facet: usize) -> Result<[f32; 3], Error> {
    let mut parts = parts.peekable();
    if parts.peek() == Some(&"normal") {
        parts.next();
    }
    let vector = parse_vector(parts, line, facet)?;
    Ok(vector)
}

/// Reads one three-component vector from remaining line tokens.
fn parse_vector<'a>(mut parts: impl Iterator<Item = &'a str>, line: usize, facet: usize) -> Result<[f32; 3], Error> {
    let mut vector = [0.0; 3];
    for component in vector.iter_mut() {
        let Some(token) = parts.next() else {
            return Err(Error::AsciiFacetVertices { line, index: facet, count: 0 });
        };
        let parsed = token.parse::<f32>().map_err(|_| Error::NotStl)?;
        if !parsed.is_finite() {
            return Err(Error::NonFinite { index: facet });
        }
        *component = parsed;
    }
    Ok(vector)
}

/// A facet is degenerate when its corners coincide or its Newell area is zero.
fn is_degenerate(triangle: &StlTriangle) -> bool {
    let [a, b, c] = triangle.vertices;
    if a == b || b == c || a == c {
        return true;
    }
    let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let cross = [
        ab[1] * ac[2] - ab[2] * ac[1],
        ab[2] * ac[0] - ab[0] * ac[2],
        ab[0] * ac[1] - ab[1] * ac[0],
    ];
    cross.iter().all(|component| component.abs() < 1e-12)
}

/// Encodes triangles into the binary carrier (header, count, records).
#[must_use]
pub fn write_binary(triangles: &[StlTriangle]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_LENGTH + COUNT_LENGTH + triangles.len() * RECORD_LENGTH);
    bytes.extend_from_slice(&[0u8; HEADER_LENGTH]);
    bytes.extend_from_slice(&(triangles.len() as u32).to_le_bytes());
    for triangle in triangles {
        append_vector(&mut bytes, triangle.normal);
        for vertex in triangle.vertices {
            append_vector(&mut bytes, vertex);
        }
        bytes.extend_from_slice(&[0u8; 2]);
    }
    bytes
}

/// Appends one vector as three little-endian f32.
fn append_vector(bytes: &mut Vec<u8>, vector: [f32; 3]) {
    for component in vector {
        bytes.extend_from_slice(&component.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> StlTriangle {
        StlTriangle {
            normal: [0.0, 0.0, 1.0],
            vertices: [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        }
    }

    #[test]
    fn binary_round_trips_one_facet() {
        let bytes = write_binary(&[sample()]);
        let parsed = parse(&bytes).expect("binary stl");
        assert!(!parsed.ascii);
        assert_eq!(parsed.triangles, vec![sample()]);
        assert_eq!(parsed.degenerate, 0);
    }

    #[test]
    fn ascii_facets_parse_with_normals_and_winding() {
        let text = "solid cube\n\
            facet normal 0 0 1\n\
            outer loop\n\
            vertex 0 0 0\n\
            vertex 1 0 0\n\
            vertex 0 1 0\n\
            endloop\n\
            endfacet\n\
            endsolid cube\n";
        let parsed = parse(text.as_bytes()).expect("ascii stl");
        assert!(parsed.ascii);
        assert_eq!(parsed.triangles, vec![sample()]);
    }

    #[test]
    fn count_mismatch_and_truncation_are_refused() {
        let mut bytes = write_binary(&[sample(), sample()]);
        bytes.truncate(bytes.len() - 10);
        assert!(matches!(parse(&bytes), Err(Error::LengthMismatch { .. })));
        let short = &bytes[..86];
        assert!(matches!(parse(short), Err(Error::LengthMismatch { .. })));
    }

    #[test]
    fn non_finite_coordinates_are_refused() {
        let mut bad = sample();
        bad.vertices[1][0] = f32::INFINITY;
        let bytes = write_binary(&[bad]);
        assert!(matches!(parse(&bytes), Err(Error::NonFinite { .. })));
    }

    #[test]
    fn degenerate_facets_are_counted_not_dropped() {
        let mut flat = sample();
        flat.vertices[2] = flat.vertices[1];
        let bytes = write_binary(&[flat]);
        let parsed = parse(&bytes).expect("parses");
        assert_eq!(parsed.degenerate, 1);
        assert_eq!(parsed.triangles.len(), 1);
    }

    #[test]
    fn unclosed_ascii_facet_is_refused() {
        let text = "solid x\nfacet normal 0 0 1\nvertex 0 0 0\nvertex 1 0 0\n";
        assert!(matches!(parse(text.as_bytes()), Err(Error::AsciiFacetUnclosed { .. })));
    }

    #[test]
    fn unrecognizable_bytes_are_refused() {
        assert!(matches!(parse(b"not an stl at all"), Err(Error::NotStl)));
    }
}
