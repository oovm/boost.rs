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
    /// 带平移的体素实例：同一份模型可以多次摆放，最后合并成一张网格。
    #[serde(default)]
    pub instances: Vec<VoxelInstance>,
}

/// 一个整体平移的体素实例。位置相加后越界是显式错误，不是回绕。
#[derive(Deserialize, Debug)]
pub struct VoxelInstance {
    /// 实例原点；缺省为零。
    #[serde(default)]
    pub at: [i32; 3],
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
    ///
    /// 实例按声明顺序叠加：后声明的体素覆盖同一位置的先前颜色，与单格
    /// `grid.set` 的语义一致。整份输入仍是确定性的顺序回放。
    pub fn grid(&self) -> Result<VoxelGrid, Error> {
        let mut grid = VoxelGrid::new();
        for entry in &self.voxels {
            let color = parse(&entry.color).ok_or_else(|| {
                Error::invalid_input(format!("voxel at [{}, {}, {}]: invalid color '{}'", entry.at[0], entry.at[1], entry.at[2], entry.color))
            })?;
            grid.set(entry.at, color);
        }
        for (index, instance) in self.instances.iter().enumerate() {
            for entry in &instance.voxels {
                let mut at = [0_i32; 3];
                for axis in 0..3 {
                    at[axis] = entry.at[axis].checked_add(instance.at[axis]).ok_or_else(|| {
                        Error::invalid_input(format!(
                            "voxel instance {index} at [{}, {}, {}] overflows on axis {axis}",
                            entry.at[0], entry.at[1], entry.at[2]
                        ))
                    })?;
                }
                let color = parse(&entry.color).ok_or_else(|| {
                    Error::invalid_input(format!(
                        "voxel instance {index} at [{}, {}, {}]: invalid color '{}'",
                        at[0], at[1], at[2], entry.color
                    ))
                })?;
                grid.set(at, color);
            }
        }
        Ok(grid)
    }

    /// 场景声明的体素总数，含实例；供报告使用。
    #[must_use]
    pub fn voxel_count(&self) -> usize {
        self.voxels.len() + self.instances.iter().map(|instance| instance.voxels.len()).sum::<usize>()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(at: [i32; 3], color: &str) -> VoxelEntry {
        VoxelEntry { at, color: color.to_string() }
    }

    fn spec(voxels: Vec<VoxelEntry>, instances: Vec<VoxelInstance>) -> VoxelSpec {
        VoxelSpec { width: None, height: None, background: None, voxels, instances }
    }

    #[test]
    fn an_instance_lands_at_its_offset() {
        let scene = spec(
            vec![entry([0, 0, 0], "#ff0000")],
            vec![VoxelInstance { at: [10, 2, -1], voxels: vec![entry([0, 0, 0], "#0000ff")] }],
        );
        let grid = scene.grid().unwrap();
        assert_eq!(grid.get([0, 0, 0]), parse("#ff0000"));
        assert_eq!(grid.get([10, 2, -1]), parse("#0000ff"));
        assert_eq!(scene.voxel_count(), 2);
    }

    #[test]
    fn later_instances_override_the_same_cell() {
        let scene = spec(
            vec![entry([1, 1, 1], "#ff0000")],
            vec![
                VoxelInstance { at: [0, 0, 0], voxels: vec![entry([1, 1, 1], "#00ff00")] },
                VoxelInstance { at: [0, 0, 0], voxels: vec![entry([1, 1, 1], "#0000ff")] },
            ],
        );
        assert_eq!(scene.grid().unwrap().get([1, 1, 1]), parse("#0000ff"));
    }

    #[test]
    fn an_overflowing_offset_fails_explicitly() {
        let scene = spec(
            Vec::new(),
            vec![VoxelInstance { at: [i32::MAX, 0, 0], voxels: vec![entry([1, 0, 0], "#ffffff")] }],
        );
        let error = scene.grid().unwrap_err();
        assert!(error.message.contains("overflows"), "{error}");
    }
}

