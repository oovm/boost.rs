//! Wavefront OBJ encoding of a voxel mesh view.
//!
//! The encoder consumes the ordered quad sequence `media.voxel` produces and
//! adds no domain semantics of its own: one position record per unique corner
//! in first-seen order, one face record per quad with 1-based indices carrying
//! the winding the face already has. Vertex identity is the exact bit pattern
//! of the corner, so the encoder never merges two positions it cannot prove
//! equal.
//!
//! The records and their text belong to `data.text.obj`, so this entry and the
//! authored-mesh entry in `media.mesh` write one format through one
//! implementation. Only the geometry view differs: this one has no stable ids,
//! no material slots and no texture coordinates.
//!
//! Two deliberate corrections against the absorbed writer:
//! - the brand comment line is gone — the artifact now starts at the first
//!   `v` line, which is the only output change by design;
//! - the old `unwrap_or(&1)` index fallback is gone — every corner is numbered
//!   while its face is built, so a lookup can no longer silently point at
//!   vertex one.

use std::collections::BTreeMap;

use data_text_obj::{Corner, Face as ObjFace};
use media_types::Error;
use media_voxel::Face;

/// Writes the mesh view as an OBJ file, returning the byte count.
pub fn write_obj(faces: &[Face], path: &std::path::Path) -> Result<u64, Error> {
    let obj = to_obj_string(faces);
    std::fs::write(path, obj.as_bytes())?;
    Ok(obj.len() as u64)
}

/// Renders the mesh view as an OBJ string.
#[must_use]
pub fn to_obj_string(faces: &[Face]) -> String {
    let mut document = data_text_obj::Document::new();
    let mut index: BTreeMap<[u32; 3], usize> = BTreeMap::new();
    for face in faces {
        let mut corners = Vec::with_capacity(face.corners.len());
        for corner in &face.corners {
            let key = corner.map(f32::to_bits);
            let slot = match index.get(&key) {
                Some(slot) => *slot,
                None => {
                    document.positions.push(*corner);
                    let slot = document.positions.len() - 1;
                    index.insert(key, slot);
                    slot
                }
            };
            corners.push(Corner::new(slot));
        }
        document.faces.push(ObjFace { material: None, corners });
    }
    document.to_string()
}
