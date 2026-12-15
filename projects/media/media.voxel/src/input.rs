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

/// 一个体素实例：平移、绕原点的 90 度旋转（按 X→Y→Z 顺序）与每轴整数缩放。
///
/// 旋转只接受整 90 度，缩放只接受整数倍，因为体素必须始终落在整数格上；
/// 每格缩放会扩成 `N×N×N` 个实心格，而不是只把坐标拉开留出空洞。
#[derive(Deserialize, Debug)]
pub struct VoxelInstance {
    /// 实例原点；缺省为零。
    #[serde(default)]
    pub at: [i32; 3],
    /// 每个轴绕原点旋转的 90 度圈数，`0..=3`；越界是显式错误。
    #[serde(default)]
    pub turns: [u8; 3],
    /// 每轴整数缩放，缺省 1；`0` 或超过 8 是显式错误。
    #[serde(default = "unit_scale")]
    pub scale: [u32; 3],
    #[serde(default)]
    pub voxels: Vec<VoxelEntry>,
}

fn unit_scale() -> [u32; 3] {
    [1, 1, 1]
}

/// 单轴 90 度旋转，用 64 位中间值避免 `i32::MIN` 取负溢出。
fn turn(at: [i64; 3], axis: usize) -> [i64; 3] {
    match axis {
        0 => [at[0], -at[2], at[1]],
        1 => [at[2], at[1], -at[0]],
        _ => [-at[1], at[0], at[2]],
    }
}

/// 依次绕 X、Y、Z 旋转整数圈。
fn rotated(at: [i64; 3], turns: [u8; 3]) -> [i64; 3] {
    let mut point = at;
    for axis in 0..3 {
        for _ in 0..turns[axis] {
            point = turn(point, axis);
        }
    }
    point
}

/// 一个实例最多展开的格数，避免缩放写错把内存吃光。
const MAX_SCALED_CELLS: u64 = 4_000_000;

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
            if let Some(axis) = instance.turns.iter().position(|turns| *turns > 3) {
                return Err(Error::invalid_input(format!(
                    "voxel instance {index} turns axis {axis} by {} quarter turns, more than a full circle",
                    instance.turns[axis]
                )));
            }
            if let Some(axis) = instance.scale.iter().position(|scale| *scale == 0 || *scale > 8) {
                return Err(Error::invalid_input(format!(
                    "voxel instance {index} axis {axis} scale {} must be within 1..=8",
                    instance.scale[axis]
                )));
            }
            let cells = u64::from(instance.scale[0]) * u64::from(instance.scale[1]) * u64::from(instance.scale[2]);
            let total = cells * instance.voxels.len() as u64;
            if total > MAX_SCALED_CELLS {
                return Err(Error::invalid_input(format!(
                    "voxel instance {index} would expand to {total} cells, above the {MAX_SCALED_CELLS} limit"
                )));
            }
            for entry in &instance.voxels {
                let color = parse(&entry.color).ok_or_else(|| {
                    Error::invalid_input(format!(
                        "voxel instance {index} at [{}, {}, {}]: invalid color '{}'",
                        entry.at[0], entry.at[1], entry.at[2], entry.color
                    ))
                })?;
                let point = rotated(
                    [i64::from(entry.at[0]), i64::from(entry.at[1]), i64::from(entry.at[2])],
                    instance.turns,
                );
                for step_x in 0..instance.scale[0] {
                    for step_y in 0..instance.scale[1] {
                        for step_z in 0..instance.scale[2] {
                            let mut at = [0_i32; 3];
                            let offset = [step_x, step_y, step_z];
                            for axis in 0..3 {
                                let value = point[axis] * i64::from(instance.scale[axis])
                                    + i64::from(offset[axis])
                                    + i64::from(instance.at[axis]);
                                at[axis] = i32::try_from(value).map_err(|_| {
                                    Error::invalid_input(format!(
                                        "voxel instance {index} at [{}, {}, {}] overflows on axis {axis}",
                                        entry.at[0], entry.at[1], entry.at[2]
                                    ))
                                })?;
                            }
                            grid.set(at, color);
                        }
                    }
                }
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

    fn instance(at: [i32; 3], voxels: Vec<VoxelEntry>) -> VoxelInstance {
        VoxelInstance { at, turns: [0, 0, 0], scale: [1, 1, 1], voxels }
    }

    #[test]
    fn an_instance_lands_at_its_offset() {
        let scene = spec(
            vec![entry([0, 0, 0], "#ff0000")],
            vec![instance([10, 2, -1], vec![entry([0, 0, 0], "#0000ff")])],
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
                instance([0, 0, 0], vec![entry([1, 1, 1], "#00ff00")]),
                instance([0, 0, 0], vec![entry([1, 1, 1], "#0000ff")]),
            ],
        );
        assert_eq!(scene.grid().unwrap().get([1, 1, 1]), parse("#0000ff"));
    }

    #[test]
    fn a_quarter_turn_about_y_maps_the_axis() {
        let turned = VoxelInstance { turns: [0, 1, 0], ..instance([0, 0, 0], vec![entry([1, 0, 0], "#ff0000")]) };
        let grid = spec(Vec::new(), vec![turned]).grid().unwrap();
        assert_eq!(grid.get([0, 0, -1]), parse("#ff0000"), "绕 Y 顺时针一格把 +X 送到 -Z");
        assert_eq!(grid.get([1, 0, 0]), None);
    }

    #[test]
    fn a_quarter_turn_about_x_maps_the_axis() {
        let turned = VoxelInstance { turns: [1, 0, 0], ..instance([0, 0, 0], vec![entry([0, 1, 0], "#00ff00")]) };
        let grid = spec(Vec::new(), vec![turned]).grid().unwrap();
        assert_eq!(grid.get([0, 0, 1]), parse("#00ff00"), "绕 X 顺时针一格把 +Y 送到 +Z");
    }

    #[test]
    fn an_integer_scale_expands_each_voxel_into_a_solid_block() {
        let scaled = VoxelInstance { scale: [2, 1, 2], ..instance([0, 0, 0], vec![entry([0, 0, 0], "#0000ff")]) };
        let grid = spec(Vec::new(), vec![scaled]).grid().unwrap();
        for cell in [[0, 0, 0], [1, 0, 0], [0, 0, 1], [1, 0, 1]] {
            assert_eq!(grid.get(cell), parse("#0000ff"), "{cell:?}");
        }
        assert_eq!(grid.len(), 4, "2×1×2 的实心块");
        assert_eq!(grid.get([0, 1, 0]), None);
    }

    #[test]
    fn rotation_and_scale_compose_before_the_offset() {
        let placed = VoxelInstance {
            turns: [0, 1, 0],
            scale: [2, 1, 1],
            ..instance([5, 0, 0], vec![entry([1, 0, 0], "#ffffff")])
        };
        let grid = spec(Vec::new(), vec![placed]).grid().unwrap();
        // 先绕 Y 把 (1,0,0) 送到 (0,0,-1)，再沿 X 扩两格，最后平移 +5。
        assert_eq!(grid.get([5, 0, -1]), parse("#ffffff"));
        assert_eq!(grid.get([6, 0, -1]), parse("#ffffff"));
        assert_eq!(grid.get([5, 0, 0]), None);
    }

    #[test]
    fn an_overflowing_offset_fails_explicitly() {
        let scene = spec(Vec::new(), vec![instance([i32::MAX, 0, 0], vec![entry([1, 0, 0], "#ffffff")])]);
        let error = scene.grid().unwrap_err();
        assert!(error.message.contains("overflows"), "{error}");
    }

    #[test]
    fn turns_and_scales_outside_the_contract_are_rejected() {
        let over_turned = VoxelInstance { turns: [0, 4, 0], ..instance([0, 0, 0], vec![entry([0, 0, 0], "#ffffff")]) };
        let error = spec(Vec::new(), vec![over_turned]).grid().unwrap_err();
        assert!(error.message.contains("turns"), "{error}");

        let flat = VoxelInstance { scale: [0, 1, 1], ..instance([0, 0, 0], vec![entry([0, 0, 0], "#ffffff")]) };
        let error = spec(Vec::new(), vec![flat]).grid().unwrap_err();
        assert!(error.message.contains("scale"), "{error}");

        let many: Vec<VoxelEntry> = (0..20_000).map(|_| entry([0, 0, 0], "#ffffff")).collect();
        let huge = VoxelInstance { scale: [8, 8, 8], ..instance([0, 0, 0], many) };
        let error = spec(Vec::new(), vec![huge]).grid().unwrap_err();
        assert!(error.message.contains("limit"), "{error}");
    }
}

