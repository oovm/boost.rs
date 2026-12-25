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
use serde::{Deserialize, Serialize};

use crate::mesh::VoxelGrid;

/// Preview width used when the host omits one. Absorbed from the binding.
pub const DEFAULT_WIDTH: u32 = 960;
/// Preview height used when the host omits one. Absorbed from the binding.
pub const DEFAULT_HEIGHT: u32 = 640;
/// Preview background used when the host omits one. Absorbed from the binding.
pub const DEFAULT_BACKGROUND: Rgba = Rgba([10, 14, 26, 255]);

/// What a scene's declared input amounts to once it has landed on the grid.
///
/// Three readings that must never be conflated:
/// - `input_entries`: how many voxel declarations the host sent, across the
///   top-level list and every instance (the historical `voxels` count);
/// - `occupied_cells`: how many distinct cells survived after instances,
///   overrides, scaling and edits — two overlapping instances may declare two
///   entries and still occupy one cell;
/// - `exposed_faces`: how many faces touch empty space, i.e. the quads the
///   preview and the OBJ actually draw. Two adjacent cells show 10, not 12.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct VoxelStats {
    /// Voxel declarations in the input, instances included.
    pub input_entries: usize,
    /// Distinct cells on the resolved grid.
    pub occupied_cells: usize,
    /// Faces touching empty space, the exported quad count.
    pub exposed_faces: usize,
}

/// A whole scene as the host sends it.
#[derive(Deserialize, Serialize, Debug, Clone)]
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
    /// 命名材质表；体素用 `material` 字段引用。
    #[serde(default)]
    pub materials: Vec<MaterialSpec>,
    /// 网格操作：体素与实例落格之后按声明顺序执行。
    #[serde(default)]
    pub edits: Vec<EditSpec>,
}

/// 一个体素实例：平移、绕原点的 90 度旋转（按 X→Y→Z 顺序）与每轴整数缩放。
///
/// 旋转只接受整 90 度，缩放只接受整数倍，因为体素必须始终落在整数格上；
/// 每格缩放会扩成 `N×N×N` 个实心格，而不是只把坐标拉开留出空洞。
#[derive(Deserialize, Serialize, Debug, Clone)]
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

/// 体素的着色来源：直接色或材质名，二选一。
///
/// 直接色不是自发光；材质按自己的 `emit` 决定预览是否跳过方向阴影。
fn paint(entry: &VoxelEntry, materials: &std::collections::BTreeMap<String, (Rgba, bool)>, context: &str) -> Result<(Rgba, bool), Error> {
    let at = format!("[{}, {}, {}]", entry.at[0], entry.at[1], entry.at[2]);
    paint_source(&entry.color, &entry.material, materials, &format!("voxel {context}at {at}"))
}

/// 二选一的着色来源，体素与填充盒共用。
///
/// `where_` 是报错前缀里描述这一处的位置，直接拼进消息，宿主据此定位。
pub(crate) fn paint_source(
    color: &Option<String>,
    material: &Option<String>,
    materials: &std::collections::BTreeMap<String, (Rgba, bool)>,
    where_: &str,
) -> Result<(Rgba, bool), Error> {
    match (color, material) {
        (Some(hex), None) => {
            let color = parse(hex).ok_or_else(|| Error::invalid_input(format!("{where_}: invalid color '{hex}'")))?;
            Ok((color, false))
        }
        (None, Some(name)) => materials
            .get(name)
            .copied()
            .ok_or_else(|| Error::invalid_input(format!("{where_}: unknown material '{name}'"))),
        _ => Err(Error::invalid_input(format!("{where_}: needs exactly one of color or material"))),
    }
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

/// One voxel as the host sends it: a position and exactly one paint source.
///
/// `color` is a direct hex colour and `material` names an entry of
/// [`VoxelSpec::materials`]. Both together or neither is an explicit error.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
pub struct VoxelEntry {
    pub at: [i32; 3],
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub material: Option<String>,
}

/// 一个命名材质：颜色加可选的自发光。
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MaterialSpec {
    /// 材质名，体素按它引用。
    pub name: String,
    /// `#rgb`、`#rgba`、`#rrggbb` 或 `#rrggbbaa`。
    pub color: String,
    /// 预览按原色绘制，不做方向阴影；缺省为否。
    #[serde(default)]
    pub emit: bool,
}

/// 一条网格操作，按声明顺序在体素与实例落格之后执行。
///
/// 盒操作两端都含，颜色来源与体素同一套二选一规则；镜像与旋转作用在整个
/// 已建模型上，映到它自己的包围盒里，所以摆位不漂。
///
/// `at` 是生效时刻（秒），缺省立即生效。取值不看声明顺序，只按 `<= 时刻`
/// 过滤，所以后续操作是否参与仍由声明顺序决定。
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct EditSpec {
    /// 生效时刻（秒），必须有限且非负。
    #[serde(default)]
    pub at: f32,
    #[serde(flatten)]
    pub op: EditOp,
}

/// 一条网格操作本身，拼写与合同一致。
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EditOp {
    /// 填充闭区间盒。
    Fill {
        min: [i32; 3],
        max: [i32; 3],
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        material: Option<String>,
    },
    /// 挖掉闭区间盒。
    Carve { min: [i32; 3], max: [i32; 3] },
    /// 沿一条轴镜像整个模型。
    Mirror { axis: MirrorAxis },
    /// 绕 Y 轴旋转整 90 度圈。
    Rotate { turns: u32 },
}

/// 镜像轴，拼写与坐标轴一致。
#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MirrorAxis {
    X,
    Y,
    Z,
}

impl From<MirrorAxis> for crate::mesh::Axis {
    fn from(value: MirrorAxis) -> Self {
        match value {
            MirrorAxis::X => Self::X,
            MirrorAxis::Y => Self::Y,
            MirrorAxis::Z => Self::Z,
        }
    }
}

impl VoxelSpec {
    /// Builds the grid. A malformed hex colour is an explicit error,
    /// replacing the binding's silent light-grey fallback.
    ///
    /// 按声明顺序叠加：后声明的体素覆盖同一位置的先前颜色，与单格
    /// `grid.set` 的语义一致。整份输入仍是确定性的顺序回放。材质带自发光时
    /// 用 `grid.set_emissive` 落格，预览据此跳过方向阴影。网格操作全部生效，
    /// 等价于时刻为正无穷的 [`VoxelSpec::grid_at`]。
    ///
    /// # Errors
    /// 与 [`VoxelSpec::grid_at`] 相同。
    pub fn grid(&self) -> Result<VoxelGrid, Error> {
        self.grid_at(f32::INFINITY)
    }

    /// 只让 `at <= seconds` 的网格操作生效；体素与实例始终全部落格。
    ///
    /// 所有操作的 `at` 都会先校验，所以尚未生效的坏操作也会提前报错，而不是
    /// 播到那一刻才失败。
    ///
    /// # Errors
    /// 任一条操作的 `at` 非有限/为负、或操作本身非法，都是 `invalid_input`。
    pub fn grid_at(&self, seconds: f32) -> Result<VoxelGrid, Error> {
        if seconds.is_nan() || seconds < 0.0 {
            return Err(Error::invalid_input(format!("voxel time {seconds} must be non-negative")));
        }
        for (index, edit) in self.edits.iter().enumerate() {
            if !edit.at.is_finite() || edit.at < 0.0 {
                return Err(Error::invalid_input(format!("voxel edit {index} time {} must be finite and non-negative", edit.at)));
            }
        }
        let materials = self.resolve_materials()?;
        let mut grid = VoxelGrid::new();
        for entry in &self.voxels {
            let (color, emit) = paint(entry, &materials, "")?;
            if emit {
                grid.set_emissive(entry.at, color);
            }
            else {
                grid.set(entry.at, color);
            }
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
                let (color, emit) = paint(entry, &materials, &format!("instance {index} "))?;
                let point = rotated([i64::from(entry.at[0]), i64::from(entry.at[1]), i64::from(entry.at[2])], instance.turns);
                for step_x in 0..instance.scale[0] {
                    for step_y in 0..instance.scale[1] {
                        for step_z in 0..instance.scale[2] {
                            let mut at = [0_i32; 3];
                            let offset = [step_x, step_y, step_z];
                            for axis in 0..3 {
                                let value =
                                    point[axis] * i64::from(instance.scale[axis]) + i64::from(offset[axis]) + i64::from(instance.at[axis]);
                                at[axis] = i32::try_from(value).map_err(|_| {
                                    Error::invalid_input(format!(
                                        "voxel instance {index} at [{}, {}, {}] overflows on axis {axis}",
                                        entry.at[0], entry.at[1], entry.at[2]
                                    ))
                                })?;
                            }
                            if emit {
                                grid.set_emissive(at, color);
                            }
                            else {
                                grid.set(at, color);
                            }
                        }
                    }
                }
            }
        }
        for (index, edit) in self.edits.iter().enumerate() {
            if edit.at > seconds {
                continue;
            }
            match &edit.op {
                EditOp::Fill { min, max, color, material } => {
                    let (paint, emit) = paint_source(color, material, &materials, &format!("edit {index} box"))?;
                    grid.fill_box(*min, *max, paint, emit)
                        .map_err(|error| Error::invalid_input(format!("edit {index}: {}", error.message)))?;
                }
                EditOp::Carve { min, max } => {
                    grid.carve_box(*min, *max).map_err(|error| Error::invalid_input(format!("edit {index}: {}", error.message)))?;
                }
                EditOp::Mirror { axis } => grid.mirror((*axis).into()),
                EditOp::Rotate { turns } => {
                    grid.rotate_y(*turns).map_err(|error| Error::invalid_input(format!("edit {index}: {}", error.message)))?;
                }
            }
        }
        Ok(grid)
    }

    /// 场声明里的材质表：名字到颜色与自发光的映射，重名与空名都是显式错误。
    ///
    /// # Errors
    /// 空名、重名与不可读颜色都是 `invalid_input`。
    pub(crate) fn resolve_materials(&self) -> Result<std::collections::BTreeMap<String, (Rgba, bool)>, Error> {
        let mut materials = std::collections::BTreeMap::new();
        for (index, material) in self.materials.iter().enumerate() {
            if material.name.trim().is_empty() {
                return Err(Error::invalid_input(format!("material {index} needs a non-empty name")));
            }
            let color = parse(&material.color)
                .ok_or_else(|| Error::invalid_input(format!("material `{}` color '{}' is invalid", material.name, material.color)))?;
            if materials.insert(material.name.clone(), (color, material.emit)).is_some() {
                return Err(Error::invalid_input(format!("material `{}` is declared twice", material.name)));
            }
        }
        Ok(materials)
    }

    /// 场景声明的体素总数，含实例；供报告使用。
    #[must_use]
    pub fn voxel_count(&self) -> usize {
        self.voxels.len() + self.instances.iter().map(|instance| instance.voxels.len()).sum::<usize>()
    }

    /// Resolves the grid at `seconds` and reports input entries, occupied
    /// cells and exposed faces as three separate readings.
    ///
    /// # Errors
    /// Same as [`VoxelSpec::grid_at`].
    pub fn stats_at(&self, seconds: f32) -> Result<VoxelStats, Error> {
        let grid = self.grid_at(seconds)?;
        Ok(VoxelStats {
            input_entries: self.voxel_count(),
            occupied_cells: grid.len(),
            exposed_faces: crate::mesh::faces(&grid).len(),
        })
    }

    /// [`VoxelSpec::stats_at`] for the fully assembled model.
    ///
    /// # Errors
    /// Same as [`VoxelSpec::grid`].
    pub fn stats(&self) -> Result<VoxelStats, Error> {
        self.stats_at(f32::INFINITY)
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
        VoxelEntry { at, color: Some(color.to_string()), material: None }
    }

    fn spec(voxels: Vec<VoxelEntry>, instances: Vec<VoxelInstance>) -> VoxelSpec {
        VoxelSpec { width: None, height: None, background: None, voxels, instances, materials: Vec::new(), edits: Vec::new() }
    }

    fn instance(at: [i32; 3], voxels: Vec<VoxelEntry>) -> VoxelInstance {
        VoxelInstance { at, turns: [0, 0, 0], scale: [1, 1, 1], voxels }
    }

    #[test]
    fn an_instance_lands_at_its_offset() {
        let scene = spec(vec![entry([0, 0, 0], "#ff0000")], vec![instance([10, 2, -1], vec![entry([0, 0, 0], "#0000ff")])]);
        let grid = scene.grid().unwrap();
        assert_eq!(grid.get([0, 0, 0]), parse("#ff0000"));
        assert_eq!(grid.get([10, 2, -1]), parse("#0000ff"));
        assert_eq!(scene.voxel_count(), 2);
    }

    #[test]
    fn later_instances_override_the_same_cell() {
        let scene = spec(
            vec![entry([1, 1, 1], "#ff0000")],
            vec![instance([0, 0, 0], vec![entry([1, 1, 1], "#00ff00")]), instance([0, 0, 0], vec![entry([1, 1, 1], "#0000ff")])],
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
        let placed = VoxelInstance { turns: [0, 1, 0], scale: [2, 1, 1], ..instance([5, 0, 0], vec![entry([1, 0, 0], "#ffffff")]) };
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

    #[test]
    fn material_paint_sources_and_glow() {
        let parsed: VoxelSpec = serde_json::from_str(
            r##"{
                "materials": [
                    {"name": "lamp", "color": "#ffd27f", "emit": true},
                    {"name": "stone", "color": "#808080"}
                ],
                "voxels": [
                    {"at": [0, 0, 0], "material": "lamp"},
                    {"at": [1, 0, 0], "material": "stone"},
                    {"at": [2, 0, 0], "color": "#00ff00"}
                ],
                "instances": [{"at": [0, 10, 0], "voxels": [{"at": [0, 0, 0], "material": "lamp"}]}]
            }"##,
        )
        .expect("input parses");
        let grid = parsed.grid().expect("grid builds");
        assert_eq!(grid.get([0, 0, 0]), parse("#ffd27f"));
        assert!(grid.is_emissive([0, 0, 0]));
        assert!(!grid.is_emissive([1, 0, 0]), "普通材质不自发光");
        assert!(!grid.is_emissive([2, 0, 0]), "直接色不是自发光");
        assert!(grid.is_emissive([0, 10, 0]), "实例里的材质同样生效");

        let quads = crate::mesh::faces(&grid);
        let lamp = quads.iter().find(|face| face.color == parse("#ffd27f").unwrap()).expect("lamp faces");
        assert!(lamp.emit);
        assert_eq!(crate::preview::paint_face(lamp, crate::Shading::default()).0, [255, 210, 127, 255], "自发光面按原色绘制");
        let stone =
            quads.iter().find(|face| face.color == parse("#808080").unwrap() && face.direction == crate::Direction::NegY).expect("stone faces");
        assert!(!stone.emit);
        let shaded = crate::preview::paint_face(stone, crate::Shading::default()).0;
        assert!(shaded[0] < 128, "普通面被方向阴影调光：{shaded:?}");

        let neither: VoxelSpec = serde_json::from_str(r#"{"voxels":[{"at":[0,0,0]}]}"#).expect("parses");
        assert!(neither.grid().unwrap_err().message.contains("exactly one"), "缺着色来源");
        let both: VoxelSpec = serde_json::from_str(r##"{"voxels":[{"at":[0,0,0],"color":"#fff","material":"stone"}]}"##).expect("parses");
        assert!(both.grid().unwrap_err().message.contains("exactly one"), "两个着色来源");
        assert!(serde_json::from_str::<VoxelSpec>(r##"{"voxels":[{"color":"#fff"}]}"##).is_err(), "缺位置");
    }

    #[test]
    fn material_errors_are_explicit() {
        let unknown: VoxelSpec =
            serde_json::from_str(r##"{"materials":[{"name":"stone","color":"#808080"}],"voxels":[{"at":[1,2,3],"material":"gold"}]}"##)
                .expect("parses");
        let error = unknown.grid().unwrap_err();
        assert!(error.message.contains("unknown material 'gold'"), "{error}");
        assert!(error.message.contains("[1, 2, 3]"), "{error}");

        let duplicate: VoxelSpec =
            serde_json::from_str(r##"{"materials":[{"name":"stone","color":"#808080"},{"name":"stone","color":"#ffffff"}]}"##).expect("parses");
        assert!(duplicate.grid().unwrap_err().message.contains("declared twice"));

        let unnamed: VoxelSpec = serde_json::from_str(r##"{"materials":[{"name":" ","color":"#808080"}]}"##).expect("parses");
        assert!(unnamed.grid().unwrap_err().message.contains("non-empty name"));

        let bad: VoxelSpec = serde_json::from_str(r##"{"materials":[{"name":"stone","color":"nope"}]}"##).expect("parses");
        let error = bad.grid().unwrap_err();
        assert!(error.message.contains("material `stone`"), "{error}");
    }

    #[test]
    fn scene_edits_apply_in_declaration_order() {
        let parsed: VoxelSpec = serde_json::from_str(
            r##"{
                "materials": [{"name": "lamp", "color": "#ffd27f", "emit": true}],
                "voxels": [{"at": [0, 0, 0], "color": "#ff0000"}],
                "edits": [
                    {"kind": "fill", "min": [0, 0, 0], "max": [2, 0, 0], "material": "lamp"},
                    {"kind": "carve", "min": [1, 0, 0], "max": [1, 0, 0]},
                    {"kind": "fill", "min": [2, 0, 0], "max": [2, 0, 0], "color": "#00ff00"},
                    {"kind": "mirror", "axis": "x"}
                ]
            }"##,
        )
        .expect("input parses");
        let grid = parsed.grid().expect("grid builds");
        assert_eq!(grid.get([1, 0, 0]), None, "先填充再挖掉中间那一格");
        assert_eq!(grid.get([0, 0, 0]), parse("#00ff00"), "镜像把右端的绿格送到左端");
        assert_eq!(grid.get([2, 0, 0]), parse("#ffd27f"), "左端的发光材质到了右端");
        assert!(grid.is_emissive([2, 0, 0]));
        assert!(!grid.is_emissive([0, 0, 0]), "直接色不发光");
        assert_eq!(grid.bounds(), Some(([0, 0, 0], [2, 0, 0])));
    }

    #[test]
    fn a_broken_edit_is_explicit_and_names_its_index() {
        let reversed: VoxelSpec = serde_json::from_str(
            r##"{"voxels":[],"edits":[{"kind":"carve","min":[2,0,0],"max":[0,0,0]}]}"##,
        )
        .expect("parses");
        let error = reversed.grid().unwrap_err();
        assert!(error.message.contains("edit 0"), "{error}");
        assert!(error.message.contains("minimum must not exceed"), "{error}");

        let unpainted: VoxelSpec = serde_json::from_str(r##"{"voxels":[],"edits":[{"kind":"fill","min":[0,0,0],"max":[0,0,0]}]}"##)
            .expect("parses");
        assert!(unpainted.grid().unwrap_err().message.contains("exactly one"), "填充同样要二选一");

        let turned: VoxelSpec = serde_json::from_str(
            r##"{"voxels":[{"at":[0,0,0],"color":"#fff"}],"edits":[{"kind":"rotate","turns":1}]}"##,
        )
        .expect("parses");
        assert_eq!(turned.grid().unwrap().get([0, 0, 0]), parse("#ffffff"), "单格旋转仍在原处");

        assert!(serde_json::from_str::<VoxelSpec>(r##"{"voxels":[],"edits":[{"kind":"skew"}]}"##).is_err(), "未知操作");
    }

    #[test]
    fn edits_apply_only_from_their_time_on() {
        let spec: VoxelSpec = serde_json::from_str(
            r##"{
                "voxels": [],
                "edits": [
                    {"kind": "fill", "min": [0, 0, 0], "max": [0, 0, 0], "color": "#ff0000", "at": 1.0},
                    {"kind": "fill", "min": [1, 0, 0], "max": [1, 0, 0], "color": "#00ff00", "at": 2.5}
                ]
            }"##,
        )
        .expect("parses");
        assert!(spec.grid_at(0.5).unwrap().is_empty(), "还没到时刻");
        let first = spec.grid_at(1.0).unwrap();
        assert_eq!(first.len(), 1, "边界归生效");
        assert_eq!(first.get([0, 0, 0]), parse("#ff0000"));
        assert_eq!(first.get([1, 0, 0]), None);
        assert_eq!(spec.grid_at(3.0).unwrap().len(), 2);
        assert_eq!(spec.grid().unwrap().len(), 2, "grid 等于全部生效");
    }

    #[test]
    fn a_broken_edit_time_fails_before_playback() {
        let negative: VoxelSpec =
            serde_json::from_str(r##"{"voxels":[],"edits":[{"kind":"carve","min":[0,0,0],"max":[0,0,0],"at":-1.0}]}"##).expect("parses");
        let error = negative.grid_at(0.0).unwrap_err();
        assert!(error.message.contains("edit 0 time"), "{error}");

        let future: VoxelSpec =
            serde_json::from_str(r##"{"voxels":[],"edits":[{"kind":"carve","min":[0,0,0],"max":[0,0,0],"at":5.0}]}"##).expect("parses");
        assert!(future.grid_at(0.0).is_ok(), "尚未生效的合法操作不阻塞当前时刻");
        assert!(future.grid_at(-1.0).unwrap_err().message.contains("non-negative"));
    }

    #[test]
    fn a_plain_write_clears_the_glow() {
        let mut grid = VoxelGrid::new();
        grid.set_emissive([0, 0, 0], parse("#ffd27f").unwrap());
        assert!(grid.is_emissive([0, 0, 0]));
        grid.set([0, 0, 0], parse("#808080").unwrap());
        assert!(!grid.is_emissive([0, 0, 0]), "覆盖语义清掉自发光");
        grid.set_emissive([0, 0, 0], parse("#ffd27f").unwrap());
        assert_eq!(grid.remove([0, 0, 0]), parse("#ffd27f"));
        assert!(!grid.is_emissive([0, 0, 0]));
    }

    #[test]
    fn stats_keep_entries_occupied_cells_and_exposed_faces_apart() {
        let cell = || vec![entry([0, 0, 0], "#ff0000")];
        // Two single-cell instances on the same cell: two entries, one cell.
        let overlap = spec(Vec::new(), vec![instance([0, 0, 0], cell()), instance([0, 0, 0], cell())]);
        assert_eq!(overlap.stats().unwrap(), VoxelStats { input_entries: 2, occupied_cells: 1, exposed_faces: 6 });
        // Side by side: two entries, two cells, the shared wall is not exposed.
        let adjacent = spec(Vec::new(), vec![instance([0, 0, 0], cell()), instance([1, 0, 0], cell())]);
        assert_eq!(adjacent.stats().unwrap(), VoxelStats { input_entries: 2, occupied_cells: 2, exposed_faces: 10 });

        // Carving one of the two leaves the neighbour's six faces.
        let carved: VoxelSpec = serde_json::from_str(
            r##"{"voxels":[{"at":[0,0,0],"color":"#ff0000"},{"at":[1,0,0],"color":"#00ff00"}],
                "edits":[{"kind":"carve","min":[1,0,0],"max":[1,0,0]}]}"##,
        )
        .expect("parses");
        let stats = carved.stats().unwrap();
        assert_eq!(stats.input_entries, 2, "输入条目数保持声明数");
        assert_eq!(stats.occupied_cells, 1, "被挖去的那一格不再占用");
        assert_eq!(stats.exposed_faces, 6);

        // An edit time before the carve keeps both cells.
        let timed: VoxelSpec = serde_json::from_str(
            r##"{"voxels":[{"at":[0,0,0],"color":"#ff0000"},{"at":[1,0,0],"color":"#00ff00"}],
                "edits":[{"kind":"carve","min":[1,0,0],"max":[1,0,0],"at":2.0}]}"##,
        )
        .expect("parses");
        assert_eq!(timed.stats_at(1.0).unwrap(), VoxelStats { input_entries: 2, occupied_cells: 2, exposed_faces: 10 });
        assert_eq!(timed.stats_at(2.0).unwrap(), VoxelStats { input_entries: 2, occupied_cells: 1, exposed_faces: 6 });
        assert!(timed.stats_at(-1.0).unwrap_err().message.contains("non-negative"));
    }
}

