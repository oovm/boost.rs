//! Sparse voxel grid and exposed-face extraction.
//!
//! The grid is a `BTreeMap` keyed by integer cell coordinates, so negative
//! cells are first-class and every traversal visits the cells in one global
//! order. [`faces`] walks cells in that order and tests the six directions
//! in the fixed sequence +Y, -Y, +X, -X, +Z, -Z. The resulting list is the
//! shared truth: the isometric preview plan and the OBJ encoder both consume
//! it unchanged, which is what keeps preview and export from ever
//! disagreeing. Determinism is the contract — replacing the `BTreeMap` with
//! a hash map or parallelizing the walk would break it.
//!
//! Culling looks at occupancy only: a stored voxel hides the shared face
//! even when its colour is fully transparent.

use std::collections::BTreeMap;

use geometry::Rgba;

type Cell = (i32, i32, i32);

/// A sparse grid of unit cubes.
#[derive(Default, Debug)]
pub struct VoxelGrid {
    cells: BTreeMap<Cell, Rgba>,
}

impl VoxelGrid {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores `color` at `at`, replacing any voxel already there.
    pub fn set(&mut self, at: [i32; 3], color: Rgba) {
        self.cells.insert((at[0], at[1], at[2]), color);
    }

    /// Removes the voxel at `at`, returning its colour if one was stored.
    pub fn remove(&mut self, at: [i32; 3]) -> Option<Rgba> {
        self.cells.remove(&(at[0], at[1], at[2]))
    }

    #[must_use]
    pub fn get(&self, at: [i32; 3]) -> Option<Rgba> {
        self.cells.get(&(at[0], at[1], at[2])).copied()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }
}

/// One of the six axis-aligned cube directions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    PosY,
    NegY,
    PosX,
    NegX,
    PosZ,
    NegZ,
}

/// An exposed quad of the mesh.
///
/// `corners` carry the fixed winding the OBJ `f` lines and the preview
/// polygons are emitted with: the order itself is the contract, pinned by
/// golden tests, not a handedness claim. Brightness is deliberately not a
/// field here — it is a preview-time decision made through
/// [`crate::Shading`], so the mesh stays a neutral geometry view the
/// encoder can consume without inventing any voxel semantics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    pub corners: [[f32; 3]; 4],
    pub direction: Direction,
    pub color: Rgba,
}

/// Every face that touches empty space, in cell order times the fixed
/// direction order.
#[must_use]
pub fn faces(grid: &VoxelGrid) -> Vec<Face> {
    let mut out = Vec::new();
    for (cell, color) in &grid.cells {
        let (x, y, z) = *cell;
        let (fx, fy, fz) = (x as f32, y as f32, z as f32);
        // +Y (top)
        if grid.get([x, y + 1, z]).is_none() {
            out.push(Face {
                corners: [[fx, fy + 1.0, fz], [fx + 1.0, fy + 1.0, fz], [fx + 1.0, fy + 1.0, fz + 1.0], [fx, fy + 1.0, fz + 1.0]],
                direction: Direction::PosY,
                color: *color,
            });
        }
        // -Y (bottom)
        if grid.get([x, y - 1, z]).is_none() {
            out.push(Face {
                corners: [[fx, fy, fz], [fx, fy, fz + 1.0], [fx + 1.0, fy, fz + 1.0], [fx + 1.0, fy, fz]],
                direction: Direction::NegY,
                color: *color,
            });
        }
        // +X
        if grid.get([x + 1, y, z]).is_none() {
            out.push(Face {
                corners: [[fx + 1.0, fy, fz], [fx + 1.0, fy + 1.0, fz], [fx + 1.0, fy + 1.0, fz + 1.0], [fx + 1.0, fy, fz + 1.0]],
                direction: Direction::PosX,
                color: *color,
            });
        }
        // -X
        if grid.get([x - 1, y, z]).is_none() {
            out.push(Face {
                corners: [[fx, fy, fz + 1.0], [fx, fy + 1.0, fz + 1.0], [fx, fy + 1.0, fz], [fx, fy, fz]],
                direction: Direction::NegX,
                color: *color,
            });
        }
        // +Z
        if grid.get([x, y, z + 1]).is_none() {
            out.push(Face {
                corners: [[fx + 1.0, fy, fz + 1.0], [fx + 1.0, fy + 1.0, fz + 1.0], [fx, fy + 1.0, fz + 1.0], [fx, fy, fz + 1.0]],
                direction: Direction::PosZ,
                color: *color,
            });
        }
        // -Z
        if grid.get([x, y, z - 1]).is_none() {
            out.push(Face {
                corners: [[fx, fy, fz], [fx, fy + 1.0, fz], [fx + 1.0, fy + 1.0, fz], [fx + 1.0, fy, fz]],
                direction: Direction::NegZ,
                color: *color,
            });
        }
    }
    out
}

