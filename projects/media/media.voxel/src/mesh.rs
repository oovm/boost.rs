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

use std::collections::{BTreeMap, BTreeSet};

use geometry::Rgba;
use media_types::Error;

type Cell = (i32, i32, i32);

/// 一次盒操作的格数上限，避免写错坐标把内存吃光。
pub const MAX_EDIT_CELLS: u64 = 4_000_000;

/// 一条模型轴，供镜像与旋转使用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }
}

/// A sparse grid of unit cubes.
#[derive(Default, Debug, Clone)]
pub struct VoxelGrid {
    cells: BTreeMap<Cell, Rgba>,
    /// 自发光格：预览按原色绘制，不做方向阴影。
    emissive: BTreeSet<Cell>,
}

impl VoxelGrid {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores `color` at `at`, replacing any voxel already there. A plain voxel
    /// is not emissive, so this also clears a previous glow on that cell.
    pub fn set(&mut self, at: [i32; 3], color: Rgba) {
        let cell = (at[0], at[1], at[2]);
        self.cells.insert(cell, color);
        self.emissive.remove(&cell);
    }

    /// Stores an emissive voxel: the preview paints it at its own colour,
    /// without the directional shading preset.
    pub fn set_emissive(&mut self, at: [i32; 3], color: Rgba) {
        let cell = (at[0], at[1], at[2]);
        self.cells.insert(cell, color);
        self.emissive.insert(cell);
    }

    /// Removes the voxel at `at`, returning its colour if one was stored.
    pub fn remove(&mut self, at: [i32; 3]) -> Option<Rgba> {
        let cell = (at[0], at[1], at[2]);
        self.emissive.remove(&cell);
        self.cells.remove(&cell)
    }

    #[must_use]
    pub fn get(&self, at: [i32; 3]) -> Option<Rgba> {
        self.cells.get(&(at[0], at[1], at[2])).copied()
    }

    /// Whether the cell at `at` glows in the preview.
    #[must_use]
    pub fn is_emissive(&self, at: [i32; 3]) -> bool {
        self.emissive.contains(&(at[0], at[1], at[2]))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// 当前模型的包围盒，两端都含；空网格是 `None`。
    #[must_use]
    pub fn bounds(&self) -> Option<([i32; 3], [i32; 3])> {
        let mut cells = self.cells.keys();
        let first = *cells.next()?;
        let mut min = [first.0, first.1, first.2];
        let mut max = min;
        for cell in cells {
            let at = [cell.0, cell.1, cell.2];
            for axis in 0..3 {
                min[axis] = min[axis].min(at[axis]);
                max[axis] = max[axis].max(at[axis]);
            }
        }
        Some((min, max))
    }

    /// 填充闭区间盒，两端都含，返回写入的格数。
    ///
    /// `emit` 为真时每格都是自发光；否则是普通体素，已经发光的位置被覆盖成
    /// 不发光，与 [`VoxelGrid::set`] 的语义一致。
    ///
    /// # Errors
    /// 任一端点顺序反了、或体积超出 [`MAX_EDIT_CELLS`]，都是 `invalid_input`
    /// 且网格不变。
    pub fn fill_box(&mut self, min: [i32; 3], max: [i32; 3], color: Rgba, emit: bool) -> Result<usize, Error> {
        let count = box_cells(min, max)?;
        for x in min[0]..=max[0] {
            for y in min[1]..=max[1] {
                for z in min[2]..=max[2] {
                    if emit {
                        self.set_emissive([x, y, z], color);
                    }
                    else {
                        self.set([x, y, z], color);
                    }
                }
            }
        }
        Ok(count)
    }

    /// 挖掉闭区间盒，返回真正移除的格数（原本空的格不算）。
    ///
    /// # Errors
    /// 与 [`VoxelGrid::fill_box`] 相同。
    pub fn carve_box(&mut self, min: [i32; 3], max: [i32; 3]) -> Result<usize, Error> {
        box_cells(min, max)?;
        let mut removed = 0;
        for x in min[0]..=max[0] {
            for y in min[1]..=max[1] {
                for z in min[2]..=max[2] {
                    if self.remove([x, y, z]).is_some() {
                        removed += 1;
                    }
                }
            }
        }
        Ok(removed)
    }

    /// 沿一条轴镜像整个模型：映到自己的包围盒里，模型位置不变。
    ///
    /// 颜色与自发光一起跟着格子走；空网格是无操作。
    pub fn mirror(&mut self, axis: Axis) {
        let Some((min, max)) = self.bounds()
        else {
            return;
        };
        let index = axis.index();
        let span = i64::from(min[index]) + i64::from(max[index]);
        let cells = std::mem::take(&mut self.cells);
        let emissive = std::mem::take(&mut self.emissive);
        for (cell, color) in cells {
            let mut at = [cell.0, cell.1, cell.2];
            at[index] = i32::try_from(span - i64::from(at[index])).expect("a mirrored coordinate always lands inside the source bounding box");
            if emissive.contains(&cell) {
                self.set_emissive(at, color);
            }
            else {
                self.set(at, color);
            }
        }
    }

    /// 绕 Y 轴的四分之一圈旋转，按 `quarter_turns` 圈依次应用。
    ///
    /// 每一步都旋转到自己的包围盒里（新的包围盒最小角保持不变），所以摆位
    /// 不会在转的时候漂走，四圈逐格回到原样。颜色与自发光跟着格子走。
    ///
    /// # Errors
    /// 坐标换算越过 `i32` 时是 `invalid_input`（只有极端坐标才会发生）。
    pub fn rotate_y(&mut self, quarter_turns: u32) -> Result<(), Error> {
        for _ in 0..quarter_turns % 4 {
            let Some((min, _)) = self.bounds()
            else {
                return Ok(());
            };
            let cells = std::mem::take(&mut self.cells);
            let emissive = std::mem::take(&mut self.emissive);
            let mut moved = Vec::with_capacity(cells.len());
            for (cell, color) in cells {
                // (x, z) → (z, -x)：把 +X 送到 -Z，与实例的 Y 轴转向一致。
                let rotated = [i64::from(cell.2), i64::from(cell.1), -i64::from(cell.0)];
                moved.push((rotated, color, emissive.contains(&cell)));
            }
            let mut low = [i64::MAX; 3];
            for (rotated, _, _) in &moved {
                for axis in 0..3 {
                    low[axis] = low[axis].min(rotated[axis]);
                }
            }
            for (rotated, color, emit) in moved {
                let mut at = [0_i32; 3];
                for axis in 0..3 {
                    let value = rotated[axis] + i64::from(min[axis]) - low[axis];
                    at[axis] = i32::try_from(value).map_err(|_| {
                        Error::invalid_input(format!("voxel rotation maps axis {axis} to {value}, outside the 32-bit cell range"))
                    })?;
                }
                if emit {
                    self.set_emissive(at, color);
                }
                else {
                    self.set(at, color);
                }
            }
        }
        Ok(())
    }
}

/// 闭区间盒的格数，同时校验端点顺序与体积上限。
fn box_cells(min: [i32; 3], max: [i32; 3]) -> Result<usize, Error> {
    if let Some(axis) = (0..3).find(|axis| min[*axis] > max[*axis]) {
        return Err(Error::invalid_input(format!(
            "voxel box axis {axis} runs from {} to {}, the minimum must not exceed the maximum",
            min[axis], max[axis]
        )));
    }
    let mut count = 1_u64;
    for axis in 0..3 {
        count *= u64::try_from(i64::from(max[axis]) - i64::from(min[axis]) + 1).expect("a checked box edge is non-negative");
    }
    if count > MAX_EDIT_CELLS {
        return Err(Error::invalid_input(format!("voxel box has {count} cells, above the {MAX_EDIT_CELLS} limit")));
    }
    Ok(count as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(hex: &str) -> Rgba {
        geometry::parse(hex).unwrap()
    }

    /// 格与颜色的有序快照，用来比较「同一份网格」。
    fn snapshot(grid: &VoxelGrid) -> Vec<([i32; 3], [u8; 4], bool)> {
        grid.cells.iter().map(|(cell, color)| ([cell.0, cell.1, cell.2], color.0, grid.emissive.contains(cell))).collect()
    }

    #[test]
    fn a_filled_box_is_solid_and_reports_its_bounds() {
        let mut grid = VoxelGrid::new();
        assert_eq!(grid.bounds(), None);
        assert_eq!(grid.fill_box([0, 0, 0], [1, 1, 1], color("#808080"), false).unwrap(), 8);
        assert_eq!(grid.bounds(), Some(([0, 0, 0], [1, 1, 1])));
        for x in 0..=1 {
            for y in 0..=1 {
                for z in 0..=1 {
                    assert_eq!(grid.get([x, y, z]), Some(color("#808080")));
                }
            }
        }
        // 自发光填充：整盒都发光，普通填充再盖回去就整盒不发光。
        grid.fill_box([0, 0, 0], [0, 0, 0], color("#ffd27f"), true).unwrap();
        assert!(grid.is_emissive([0, 0, 0]));
        grid.fill_box([0, 0, 0], [0, 0, 0], color("#808080"), false).unwrap();
        assert!(!grid.is_emissive([0, 0, 0]));
    }

    #[test]
    fn carving_counts_only_the_cells_that_were_there() {
        let mut grid = VoxelGrid::new();
        grid.fill_box([0, 0, 0], [2, 0, 0], color("#808080"), false).unwrap();
        assert_eq!(grid.carve_box([1, 0, -1], [1, 0, 1]).unwrap(), 1, "只有正中间那一格原本存在");
        assert_eq!(grid.carve_box([1, 0, -1], [1, 0, 1]).unwrap(), 0, "再挖一次什么都没有");
        assert_eq!(grid.get([1, 0, 0]), None);
        assert_eq!(grid.bounds(), Some(([0, 0, 0], [2, 0, 0])));
    }

    #[test]
    fn mirroring_swaps_the_ends_inside_the_same_box() {
        let mut grid = VoxelGrid::new();
        grid.set([2, 0, 0], color("#ff0000"));
        grid.set_emissive([5, 0, 0], color("#00ff00"));
        grid.mirror(Axis::X);
        assert_eq!(grid.get([2, 0, 0]), Some(color("#00ff00")), "右端的光源映到左端");
        assert!(grid.is_emissive([2, 0, 0]), "自发光跟着格子走");
        assert_eq!(grid.get([5, 0, 0]), Some(color("#ff0000")));
        assert!(!grid.is_emissive([5, 0, 0]));
        assert_eq!(grid.bounds(), Some(([2, 0, 0], [5, 0, 0])), "包围盒不变");
    }

    #[test]
    fn four_quarter_turns_return_the_same_grid() {
        let mut grid = VoxelGrid::new();
        grid.set([0, 0, 0], color("#ff0000"));
        grid.set_emissive([1, 2, 0], color("#0000ff"));
        let before = snapshot(&grid);
        grid.rotate_y(1).unwrap();
        // +X 送到 -Z，再映回原来的包围盒最小角。
        assert_eq!(grid.get([0, 2, 0]), Some(color("#0000ff")), "转一圈后原本 +X 的格子到了 -Z 一侧");
        assert!(grid.is_emissive([0, 2, 0]));
        grid.rotate_y(3).unwrap();
        assert_eq!(snapshot(&grid), before, "四圈回到原样");
    }

    #[test]
    fn a_reversed_box_and_an_oversized_volume_are_rejected() {
        let mut grid = VoxelGrid::new();
        let error = grid.fill_box([2, 0, 0], [0, 0, 0], color("#808080"), false).err().expect("reversed box");
        assert!(error.message.contains("minimum must not exceed"), "{error}");
        assert!(grid.is_empty(), "被拒的填充不落格");
        let error = grid.fill_box([0, 0, 0], [200, 200, 200], color("#808080"), false).err().expect("oversized volume");
        assert!(error.message.contains("limit"), "{error}");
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
    /// 自发光面：预览按原色绘制，跳过方向阴影。
    pub emit: bool,
}

/// Every face that touches empty space, in cell order times the fixed
/// direction order.
#[must_use]
pub fn faces(grid: &VoxelGrid) -> Vec<Face> {
    let mut out = Vec::new();
    for (cell, color) in &grid.cells {
        let (x, y, z) = *cell;
        let (fx, fy, fz) = (x as f32, y as f32, z as f32);
        let emit = grid.is_emissive([x, y, z]);
        // +Y (top)
        if grid.get([x, y + 1, z]).is_none() {
            out.push(Face {
                corners: [[fx, fy + 1.0, fz], [fx + 1.0, fy + 1.0, fz], [fx + 1.0, fy + 1.0, fz + 1.0], [fx, fy + 1.0, fz + 1.0]],
                direction: Direction::PosY,
                color: *color,
                emit,
            });
        }
        // -Y (bottom)
        if grid.get([x, y - 1, z]).is_none() {
            out.push(Face {
                corners: [[fx, fy, fz], [fx, fy, fz + 1.0], [fx + 1.0, fy, fz + 1.0], [fx + 1.0, fy, fz]],
                direction: Direction::NegY,
                color: *color,
                emit,
            });
        }
        // +X
        if grid.get([x + 1, y, z]).is_none() {
            out.push(Face {
                corners: [[fx + 1.0, fy, fz], [fx + 1.0, fy + 1.0, fz], [fx + 1.0, fy + 1.0, fz + 1.0], [fx + 1.0, fy, fz + 1.0]],
                direction: Direction::PosX,
                color: *color,
                emit,
            });
        }
        // -X
        if grid.get([x - 1, y, z]).is_none() {
            out.push(Face {
                corners: [[fx, fy, fz + 1.0], [fx, fy + 1.0, fz + 1.0], [fx, fy + 1.0, fz], [fx, fy, fz]],
                direction: Direction::NegX,
                color: *color,
                emit,
            });
        }
        // +Z
        if grid.get([x, y, z + 1]).is_none() {
            out.push(Face {
                corners: [[fx + 1.0, fy, fz + 1.0], [fx + 1.0, fy + 1.0, fz + 1.0], [fx, fy + 1.0, fz + 1.0], [fx, fy, fz + 1.0]],
                direction: Direction::PosZ,
                color: *color,
                emit,
            });
        }
        // -Z
        if grid.get([x, y, z - 1]).is_none() {
            out.push(Face {
                corners: [[fx, fy, fz], [fx, fy + 1.0, fz], [fx + 1.0, fy + 1.0, fz], [fx + 1.0, fy, fz]],
                direction: Direction::NegZ,
                color: *color,
                emit,
            });
        }
    }
    out
}
