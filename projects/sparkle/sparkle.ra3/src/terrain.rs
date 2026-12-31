//! 真实地形不可通行网格、真实高程采样与网格寻路。
//!
//! 位图来自产品导出的 `BlendTileData.impassability`：行主序、每行 `ceil(width/8)` 字节、字节内 LSB 对应更小的 X 格。
//! 高程来自产品导出的 `HeightMapData.elevations`：按格行主序的 u16 LE 原始值，世界高度为
//! `elevation * verticalScale - worldHeightOffset`。本模块只按位图判定可通行格并做 A* 寻路；不推断建筑占地、单位占位或动态阻挡。

use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};

/// 产品导出的位图编码标识。
pub const TERRAIN_ENCODING: &str = "hex-rows-lsb";
/// 产品导出的高程编码标识。
pub const ELEVATION_ENCODING: &str = "u16le-hex-rows";
/// 点击到不可通行格时，在目标周围搜索最近可达可通行格的最大切比雪夫半径（格）。
pub const MAX_GOAL_ADJUST_RADIUS: u32 = 8;

const SQRT_2: f32 = std::f32::consts::SQRT_2;
const PATH_EPSILON: f32 = 1e-4;
const DIRECTIONS: [(i32, i32, f32); 8] = [
    (1, 0, 1.0),
    (-1, 0, 1.0),
    (0, 1, 1.0),
    (0, -1, 1.0),
    (1, 1, SQRT_2),
    (1, -1, SQRT_2),
    (-1, 1, SQRT_2),
    (-1, -1, SQRT_2),
];

/// 寻路失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovePathError {
    /// 起点或目标越出地形网格或坐标不是有限值。
    InvalidTarget,
    /// 目标格（或不可通行点击附近的可达可通行格）不可达。
    Unreachable,
}

/// 一条规划完成的移动路径。
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedPath {
    /// 世界坐标路径点；按顺序推进，最后一点为实际终点。
    pub waypoints: Vec<(f32, f32)>,
    /// 从起点格到目标格的格路径（含起点与目标格）。
    pub cells: Vec<(u32, u32)>,
    /// 实际目标格。
    pub goal_cell: (u32, u32),
    /// 实际终点世界坐标（点击不可通行格时为调整后的可通行格中心，否则为点击目标）。
    pub target_world: (f32, f32),
    /// 沿路径点累计的世界长度。
    pub path_length: f32,
    /// 路径进入的不可通行格数量；按构造恒为 0，用于验收核对。
    pub blocked_entered_cells: u32,
    /// 是否因点击不可通行格而调整了目标格。
    pub adjusted_goal: bool,
}

/// 真实地形不可通行位图、可选真实高程与寻路实现。
#[derive(Debug, Clone, PartialEq)]
pub struct TerrainGrid {
    /// 地图格宽度。
    pub width: u32,
    /// 地图格高度。
    pub height: u32,
    /// 行跨度字节数，等于 `ceil(width/8)`。
    pub row_stride: u32,
    /// 行主序位图原始字节。
    pub impassability: Vec<u8>,
    /// 真实置位（不可通行）格数。
    pub true_count: u32,
    /// v5 场景的真实高程数组（行主序 u16 原始值）；v4 及更旧场景为 `None`。
    pub elevations: Option<Vec<u16>>,
    /// 高程到世界高度的缩放比例。
    pub vertical_scale: f32,
    /// 世界高度零点偏移。
    pub world_height_offset: f32,
}

#[derive(Copy, Clone)]
struct OpenNode {
    f: f32,
    index: u32,
}

impl PartialEq for OpenNode {
    fn eq(&self, other: &Self) -> bool {
        self.f == other.f && self.index == other.index
    }
}

impl Eq for OpenNode {}

impl Ord for OpenNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other.f.total_cmp(&self.f).then_with(|| self.index.cmp(&other.index))
    }
}

impl PartialOrd for OpenNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn distance(a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    (dx * dx + dy * dy).sqrt()
}

impl TerrainGrid {
    /// 解析并校验 `hex-rows-lsb` 位图；长度、跨度、尾部填充位、置位计数或尺寸不符都拒绝。
    pub fn from_hex(width: u32, height: u32, row_stride: u32, hex: &str, expected_true_count: u32) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("terrain.width 与 terrain.height 必须大于零".to_string());
        }
        let expected_stride = width.div_ceil(8);
        if row_stride != expected_stride {
            return Err(format!("terrain.rowStride={row_stride} 与 ceil({width}/8)={expected_stride} 不一致"));
        }
        let expected_bytes = (row_stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "terrain 位图尺寸溢出".to_string())?;
        let bytes = hex.as_bytes();
        if bytes.len() != expected_bytes.saturating_mul(2) {
            return Err(format!(
                "terrain.impassability 十六进制长度 {} 与期望 {} 字节（{} 个字符）不一致",
                bytes.len(),
                expected_bytes,
                expected_bytes.saturating_mul(2)
            ));
        }
        let mut raw = Vec::with_capacity(expected_bytes);
        for pair in bytes.chunks_exact(2) {
            let high = hex_nibble(pair[0]).ok_or_else(|| format!("terrain.impassability 含非法十六进制字符 `{}`", pair[0] as char))?;
            let low = hex_nibble(pair[1]).ok_or_else(|| format!("terrain.impassability 含非法十六进制字符 `{}`", pair[1] as char))?;
            raw.push((high << 4) | low);
        }
        let used_bits = width % 8;
        let padding_mask = if used_bits == 0 { 0 } else { (0xffu8 << used_bits) & 0xff };
        let mut true_count = 0u32;
        for row in 0..height as usize {
            for column in 0..row_stride as usize {
                let byte = raw[row * row_stride as usize + column];
                if column == row_stride as usize - 1 && (byte & padding_mask) != 0 {
                    return Err(format!("terrain.impassability 第 {row} 行尾部填充位非零"));
                }
                true_count += byte.count_ones();
            }
        }
        if true_count != expected_true_count {
            return Err(format!("terrain.trueCount={expected_true_count} 与实际置位数 {true_count} 不一致"));
        }
        Ok(Self {
            width,
            height,
            row_stride,
            impassability: raw,
            true_count,
            elevations: None,
            vertical_scale: 0.0,
            world_height_offset: 0.0,
        })
    }

    /// 解析并校验 `u16le-hex-rows` 高程，要求编码、字符长度、u16 往返范围及最小/最大值与声明一致。
    pub fn with_elevation_hex(
        mut self,
        encoding: &str,
        hex: &str,
        vertical_scale: f64,
        world_height_offset: f64,
        min_elevation: u32,
        max_elevation: u32,
    ) -> Result<Self, String> {
        if encoding != ELEVATION_ENCODING {
            return Err(format!("terrain.elevationEncoding 不支持 `{encoding}`，需要 `{ELEVATION_ENCODING}`"));
        }
        if !(-f64::from(f32::MAX)..=f64::from(f32::MAX)).contains(&vertical_scale) || !vertical_scale.is_finite() || vertical_scale <= 0.0 {
            return Err(format!("terrain.elevationVerticalScale 不合法：{vertical_scale}"));
        }
        if !(-f64::from(f32::MAX)..=f64::from(f32::MAX)).contains(&world_height_offset) || !world_height_offset.is_finite() {
            return Err(format!("terrain.elevationWorldHeightOffset 不合法：{world_height_offset}"));
        }
        if min_elevation > max_elevation || max_elevation > 0xffff {
            return Err(format!("terrain 高程范围不合法：min={min_elevation} max={max_elevation}"));
        }
        let area = (self.width as usize)
            .checked_mul(self.height as usize)
            .ok_or_else(|| "terrain 高程尺寸溢出".to_string())?;
        let expected_chars = area.saturating_mul(4);
        let bytes = hex.as_bytes();
        if bytes.len() != expected_chars {
            return Err(format!(
                "terrain.elevationHex 十六进制长度 {} 与期望 {} 个 u16（{} 个字符）不一致",
                bytes.len(),
                area,
                expected_chars
            ));
        }
        let mut elevations = Vec::with_capacity(area);
        let mut observed_min = u32::MAX;
        let mut observed_max = 0u32;
        for quad in bytes.chunks_exact(4) {
            let nibbles = [
                hex_nibble(quad[0]).ok_or_else(|| format!("terrain.elevationHex 含非法十六进制字符 `{}`", quad[0] as char))?,
                hex_nibble(quad[1]).ok_or_else(|| format!("terrain.elevationHex 含非法十六进制字符 `{}`", quad[1] as char))?,
                hex_nibble(quad[2]).ok_or_else(|| format!("terrain.elevationHex 含非法十六进制字符 `{}`", quad[2] as char))?,
                hex_nibble(quad[3]).ok_or_else(|| format!("terrain.elevationHex 含非法十六进制字符 `{}`", quad[3] as char))?,
            ];
            let low = (nibbles[0] << 4) | nibbles[1];
            let high = (nibbles[2] << 4) | nibbles[3];
            let value = u16::from_le_bytes([low, high]);
            observed_min = observed_min.min(u32::from(value));
            observed_max = observed_max.max(u32::from(value));
            elevations.push(value);
        }
        if observed_min != min_elevation || observed_max != max_elevation {
            return Err(format!(
                "terrain 高程声明范围 {min_elevation}..{max_elevation} 与实际 {observed_min}..{observed_max} 不一致"
            ));
        }
        self.elevations = Some(elevations);
        self.vertical_scale = vertical_scale as f32;
        self.world_height_offset = world_height_offset as f32;
        Ok(self)
    }

    /// 世界坐标处的真实地形高度；无高程数据或坐标非法/越界返回 `None`。
    ///
    /// 将世界坐标转成连续网格坐标后，在各格中心高程之间做双线性插值，再应用
    /// `elevation * verticalScale - worldHeightOffset`；地图边缘夹取到最近的格中心。
    pub fn world_z(&self, border_width: f32, cell_world_size: f32, world_x: f32, world_y: f32) -> Option<f32> {
        let elevations = self.elevations.as_ref()?;
        let (grid_x, grid_y) = self.world_to_grid_f(border_width, cell_world_size, world_x, world_y)?;
        let sample_x = (grid_x - 0.5).clamp(0.0, (self.width - 1) as f32);
        let sample_y = (grid_y - 0.5).clamp(0.0, (self.height - 1) as f32);
        let x0 = sample_x.floor() as u32;
        let y0 = sample_y.floor() as u32;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = sample_x - x0 as f32;
        let ty = sample_y - y0 as f32;
        let sample = |cx: u32, cy: u32| f32::from(elevations[cy as usize * self.width as usize + cx as usize]);
        let top = sample(x0, y0) * (1.0 - tx) + sample(x1, y0) * tx;
        let bottom = sample(x0, y1) * (1.0 - tx) + sample(x1, y1) * tx;
        let elevation = top * (1.0 - ty) + bottom * ty;
        Some(elevation * self.vertical_scale - self.world_height_offset)
    }

    /// 指定格是否不可通行；越界视为不可通行。
    pub fn is_blocked(&self, cell_x: i32, cell_y: i32) -> bool {
        if cell_x < 0 || cell_y < 0 || cell_x >= self.width as i32 || cell_y >= self.height as i32 {
            return true;
        }
        self.is_blocked_cell(cell_x as u32, cell_y as u32)
    }

    /// 指定格是否不可通行；调用方保证格在界内，越界按不可通行处理。
    pub fn is_blocked_cell(&self, cell_x: u32, cell_y: u32) -> bool {
        if cell_x >= self.width || cell_y >= self.height {
            return true;
        }
        let index = cell_y as usize * self.row_stride as usize + (cell_x / 8) as usize;
        let byte = self.impassability[index];
        (byte >> (cell_x % 8)) & 1 != 0
    }

    fn index_of(&self, cell: (u32, u32)) -> usize {
        cell.1 as usize * self.width as usize + cell.0 as usize
    }

    fn cell_of_index(&self, index: usize) -> (u32, u32) {
        ((index % self.width as usize) as u32, (index / self.width as usize) as u32)
    }

    /// 世界坐标到连续网格坐标；坐标非有限或越界返回 `None`。
    pub fn world_to_grid_f(&self, border_width: f32, cell_world_size: f32, world_x: f32, world_y: f32) -> Option<(f32, f32)> {
        if !border_width.is_finite() || !cell_world_size.is_finite() || cell_world_size <= 0.0 || !world_x.is_finite() || !world_y.is_finite() {
            return None;
        }
        let grid_x = world_x / cell_world_size + border_width;
        let grid_y = world_y / cell_world_size + border_width;
        if grid_x < 0.0 || grid_y < 0.0 || grid_x >= self.width as f32 || grid_y >= self.height as f32 {
            return None;
        }
        Some((grid_x, grid_y))
    }

    /// 世界坐标所在格；坐标越界返回 `None`。
    pub fn world_to_cell(&self, border_width: f32, cell_world_size: f32, world_x: f32, world_y: f32) -> Option<(u32, u32)> {
        let (grid_x, grid_y) = self.world_to_grid_f(border_width, cell_world_size, world_x, world_y)?;
        Some((grid_x.floor() as u32, grid_y.floor() as u32))
    }

    /// 格中心对应的世界坐标。
    pub fn cell_center_world(&self, border_width: f32, cell_world_size: f32, cell_x: u32, cell_y: u32) -> (f32, f32) {
        ((cell_x as f32 + 0.5 - border_width) * cell_world_size, (cell_y as f32 + 0.5 - border_width) * cell_world_size)
    }

    fn blocked<F: Fn(u32, u32) -> bool>(&self, cell: (u32, u32), blocked: &F) -> bool {
        self.is_blocked_cell(cell.0, cell.1) || blocked(cell.0, cell.1)
    }

    fn passable_neighbors<'a, F: Fn(u32, u32) -> bool>(
        &'a self,
        cell: (u32, u32),
        blocked: &'a F,
    ) -> impl Iterator<Item = ((u32, u32), f32)> + 'a {
        DIRECTIONS.into_iter().filter_map(move |(dx, dy, cost)| {
            let nx = i64::from(cell.0) + i64::from(dx);
            let ny = i64::from(cell.1) + i64::from(dy);
            if nx < 0 || ny < 0 || nx >= i64::from(self.width) || ny >= i64::from(self.height) {
                return None;
            }
            let next = (nx as u32, ny as u32);
            if self.blocked(next, blocked) {
                return None;
            }
            if dx != 0 && dy != 0 {
                let side_x = (i64::from(cell.0) + i64::from(dx)) as u32;
                let side_y = cell.1;
                let other_x = cell.0;
                let other_y = (i64::from(cell.1) + i64::from(dy)) as u32;
                if self.blocked((side_x, side_y), blocked) || self.blocked((other_x, other_y), blocked) {
                    return None;
                }
            }
            Some((next, cost))
        })
    }

    fn heuristic(&self, cell: (u32, u32), goal: (u32, u32)) -> f32 {
        let dx = (cell.0 as i32 - goal.0 as i32).unsigned_abs() as f32;
        let dy = (cell.1 as i32 - goal.1 as i32).unsigned_abs() as f32;
        dx.max(dy) + (SQRT_2 - 1.0) * dx.min(dy)
    }

    fn find_path_cells<F: Fn(u32, u32) -> bool>(
        &self,
        start: (u32, u32),
        goal: (u32, u32),
        blocked: &F,
    ) -> Option<Vec<(u32, u32)>> {
        if start == goal {
            return Some(vec![start]);
        }
        if self.blocked(goal, blocked) {
            return None;
        }
        let area = (self.width as usize).checked_mul(self.height as usize)?;
        let start_index = self.index_of(start) as u32;
        let goal_index = self.index_of(goal) as u32;
        let mut g_score = vec![f32::INFINITY; area];
        let mut came_from = vec![u32::MAX; area];
        let mut closed = vec![false; area];
        let mut open = BinaryHeap::new();
        g_score[start_index as usize] = 0.0;
        open.push(OpenNode { f: self.heuristic(start, goal), index: start_index });
        while let Some(node) = open.pop() {
            let node_index = node.index as usize;
            if closed[node_index] {
                continue;
            }
            closed[node_index] = true;
            let current = self.cell_of_index(node_index);
            if node.index == goal_index {
                let mut cells = Vec::new();
                let mut cursor = goal_index;
                loop {
                    cells.push(self.cell_of_index(cursor as usize));
                    if cursor == start_index {
                        break;
                    }
                    let previous = came_from[cursor as usize];
                    if previous == u32::MAX {
                        return None;
                    }
                    cursor = previous;
                }
                cells.reverse();
                return Some(cells);
            }
            let current_g = g_score[node_index];
            for (next, step) in self.passable_neighbors(current, blocked) {
                let next_index = self.index_of(next);
                if closed[next_index] {
                    continue;
                }
                let candidate_g = current_g + step;
                if candidate_g + PATH_EPSILON < g_score[next_index] {
                    g_score[next_index] = candidate_g;
                    came_from[next_index] = node.index;
                    open.push(OpenNode { f: candidate_g + self.heuristic(next, goal), index: next_index as u32 });
                }
            }
        }
        None
    }

    fn reachable_from<F: Fn(u32, u32) -> bool>(&self, start: (u32, u32), blocked: &F) -> Vec<bool> {
        let area = self.width as usize * self.height as usize;
        let mut visited = vec![false; area];
        let start_index = self.index_of(start);
        visited[start_index] = true;
        let mut queue = VecDeque::new();
        queue.push_back(start);
        while let Some(cell) = queue.pop_front() {
            for (next, _) in self.passable_neighbors(cell, blocked) {
                let index = self.index_of(next);
                if !visited[index] {
                    visited[index] = true;
                    queue.push_back(next);
                }
            }
        }
        visited
    }

    fn build_planned<F: Fn(u32, u32) -> bool>(
        &self,
        border_width: f32,
        cell_world_size: f32,
        start_world: (f32, f32),
        requested_target: (f32, f32),
        cells: Vec<(u32, u32)>,
        adjusted_goal: bool,
        blocked: &F,
    ) -> PlannedPath {
        let goal_cell = *cells.last().expect("path contains at least the start cell");
        let destination = if adjusted_goal {
            self.cell_center_world(border_width, cell_world_size, goal_cell.0, goal_cell.1)
        }
        else {
            requested_target
        };
        let mut waypoints = Vec::new();
        // 起点到终点直连不会穿越不可通行格：相邻正交格共享整条边；相邻斜向格仅在两侧正交格均可通行时由 A* 放行。
        // 因此只保留中间格中心作为拐点，最后直接走向实际终点，避免在目标格内先到中心再折返。
        if cells.len() > 1 {
            for &cell in &cells[1..cells.len() - 1] {
                waypoints.push(self.cell_center_world(border_width, cell_world_size, cell.0, cell.1));
            }
        }
        waypoints.push(destination);
        let mut path_length = 0.0;
        let mut previous = start_world;
        for &waypoint in &waypoints {
            path_length += distance(previous, waypoint);
            previous = waypoint;
        }
        let blocked_entered_cells =
            cells.iter().skip(1).filter(|cell| self.blocked(**cell, blocked)).count() as u32;
        PlannedPath {
            waypoints,
            cells,
            goal_cell,
            target_world: destination,
            path_length,
            blocked_entered_cells,
            adjusted_goal,
        }
    }

    /// 在世界坐标之间规划路径；点击不可通行格时在有限半径内改选最近可达可通行格。
    pub fn plan_path(
        &self,
        border_width: f32,
        cell_world_size: f32,
        start_world: (f32, f32),
        target_world: (f32, f32),
    ) -> Result<PlannedPath, MovePathError> {
        self.plan_path_with_blocked(border_width, cell_world_size, start_world, target_world, |_, _| false)
    }

    /// 与 `plan_path` 相同，但额外把动态阻挡格（建筑占地、静止单位所在格）视为不可通行。
    pub fn plan_path_with_blocked<F: Fn(u32, u32) -> bool>(
        &self,
        border_width: f32,
        cell_world_size: f32,
        start_world: (f32, f32),
        target_world: (f32, f32),
        blocked: F,
    ) -> Result<PlannedPath, MovePathError> {
        let (start_gx, start_gy) = self
            .world_to_grid_f(border_width, cell_world_size, start_world.0, start_world.1)
            .ok_or(MovePathError::InvalidTarget)?;
        let (target_gx, target_gy) = self
            .world_to_grid_f(border_width, cell_world_size, target_world.0, target_world.1)
            .ok_or(MovePathError::InvalidTarget)?;
        let start_cell = (start_gx.floor() as u32, start_gy.floor() as u32);
        let target_cell = (target_gx.floor() as u32, target_gy.floor() as u32);
        if !self.blocked(target_cell, &blocked) {
            let cells = self.find_path_cells(start_cell, target_cell, &blocked).ok_or(MovePathError::Unreachable)?;
            return Ok(self.build_planned(border_width, cell_world_size, start_world, target_world, cells, false, &blocked));
        }
        let reachable = self.reachable_from(start_cell, &blocked);
        let mut best: Option<((u32, u32), f32)> = None;
        let min_x = target_cell.0.saturating_sub(MAX_GOAL_ADJUST_RADIUS);
        let max_x = target_cell.0.saturating_add(MAX_GOAL_ADJUST_RADIUS).min(self.width - 1);
        let min_y = target_cell.1.saturating_sub(MAX_GOAL_ADJUST_RADIUS);
        let max_y = target_cell.1.saturating_add(MAX_GOAL_ADJUST_RADIUS).min(self.height - 1);
        for cell_y in min_y..=max_y {
            for cell_x in min_x..=max_x {
                if self.blocked((cell_x, cell_y), &blocked) || !reachable[self.index_of((cell_x, cell_y))] {
                    continue;
                }
                let dx = cell_x as f32 + 0.5 - target_gx;
                let dy = cell_y as f32 + 0.5 - target_gy;
                let distance_squared = dx * dx + dy * dy;
                let replace = match best {
                    None => true,
                    Some(((best_x, best_y), best_distance)) => {
                        distance_squared < best_distance
                            || (distance_squared == best_distance && (cell_y, cell_x) < (best_y, best_x))
                    }
                };
                if replace {
                    best = Some(((cell_x, cell_y), distance_squared));
                }
            }
        }
        let goal = best.map(|(cell, _)| cell).ok_or(MovePathError::Unreachable)?;
        let cells = self.find_path_cells(start_cell, goal, &blocked).ok_or(MovePathError::Unreachable)?;
        Ok(self.build_planned(border_width, cell_world_size, start_world, target_world, cells, true, &blocked))
    }
}