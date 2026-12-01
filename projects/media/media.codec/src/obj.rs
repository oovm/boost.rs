//! Wavefront OBJ encoding of a voxel mesh view.
//!
//! The encoder consumes the ordered quad sequence `media.voxel` produces
//! and adds no domain semantics of its own: one `v` line per unique corner
//! in first-seen order, one `f` line per quad with 1-based indices carrying
//! the winding the face already has. Vertex identity is the exact bit
//! pattern of the corner, so the encoder never merges two positions it
//! cannot prove equal.
//!
//! Two deliberate corrections against the absorbed writer:
//! - the brand comment line is gone — the artifact now starts at the first
//!   `v` line, which is the only output change by design;
//! - the old `unwrap_or(&1)` index fallback is gone — the single-pass
//!   construction assigns every corner before its face is emitted, so a
//!   lookup can no longer silently point at vertex one.

use std::collections::BTreeMap;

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
    let mut index: BTreeMap<[u32; 3], usize> = BTreeMap::new();
    let mut corners: Vec<[f32; 3]> = Vec::new();
    let mut quads: Vec<[usize; 4]> = Vec::with_capacity(faces.len());
    for face in faces {
        let mut slots = [0usize; 4];
        for (position, corner) in face.corners.iter().enumerate() {
            let key = corner.map(f32::to_bits);
            let slot = *index.entry(key).or_insert_with(|| {
                corners.push(*corner);
                corners.len()
            });
            slots[position] = slot;
        }
        quads.push(slots);
    }
    let mut out = String::new();
    for corner in &corners {
        out.push_str(&format!("v {} {} {}\n", corner[0], corner[1], corner[2]));
    }
    for slots in &quads {
        out.push_str(&format!("f {} {} {} {}\n", slots[0], slots[1], slots[2], slots[3]));
    }
    out
}

