//! The host input contract: serde shape, defaults and validation.
//!
//! These types absorb the OpenVoxel N-API's `SceneDto`/`VoxelDto` defaults
//! — width `960`, height `640`, background `#0a0e1a` — with the wire shape
//! unchanged. The deliberate correction: the binding's silent fallback of a
//! malformed voxel colour to light grey is now an explicit
//! [`media_types::Error::invalid_input`].
//!
//! Bindings extract host values, deserialize a [`VoxelSpec`] and call
//! [`VoxelSpec::grid`]; they must not re-implement defaults or validation.

use geometry::{Rgba, parse};
use media_types::Error;
use serde::Deserialize;

use crate::mesh::VoxelGrid;

/// Preview width used when the host omits one. Absorbed from the binding.
pub const DEFAULT_WIDTH: u32 = 960;
/// Preview height used when the host omits one. Absorbed from the binding.
pub const DEFAULT_HEIGHT: u32 = 640;
/// Preview background used when the host omits one. Absorbed from the binding.
pub const DEFAULT_BACKGROUND: Rgba = Rgba([10, 14, 26, 255]);

/// A whole scene as the host sends it.
#[derive(Deserialize, Debug)]
pub struct VoxelSpec {
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub voxels: Vec<VoxelEntry>,
}

/// One voxel as the host sends it. Both fields are required, matching the
/// historical DTO: a missing position or colour fails deserialization.
#[derive(Deserialize, Debug)]
pub struct VoxelEntry {
    pub at: [i32; 3],
    pub color: String,
}

impl VoxelSpec {
    /// Builds the grid. A malformed hex colour is an explicit error,
    /// replacing the binding's silent light-grey fallback.
    pub fn grid(&self) -> Result<VoxelGrid, Error> {
        let mut grid = VoxelGrid::new();
        for entry in &self.voxels {
            let color = parse(&entry.color).ok_or_else(|| {
                Error::invalid_input(format!("voxel at [{}, {}, {}]: invalid color '{}'", entry.at[0], entry.at[1], entry.at[2], entry.color))
            })?;
            grid.set(entry.at, color);
        }
        Ok(grid)
    }

    /// Resolved preview width.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width.unwrap_or(DEFAULT_WIDTH)
    }

    /// Resolved preview height.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height.unwrap_or(DEFAULT_HEIGHT)
    }

    /// Resolved preview background. A present-but-malformed colour is an
    /// explicit error instead of the binding's silent fallback.
    pub fn background(&self) -> Result<Rgba, Error> {
        match self.background.as_deref() {
            None => Ok(DEFAULT_BACKGROUND),
            Some(text) => parse(text).ok_or_else(|| Error::invalid_input(format!("background: invalid color '{text}'"))),
        }
    }
}

