//! Red Alert 3 只读场景适配层：消费产品导出的场景 JSON，接入 Sparkle 固定步长运行时与无头 harness。
//!
//! 本层维护输入、坐标、选择、实体命令/移动/伤害与退出状态，不另设计时器；暂停、单步、回放、输入注入与
//! 离屏取证全部使用 Sparkle 公共能力。场景 v5 带对象真实高度、朝向、初始玩法属性、真实地形不可通行位图与真实高程，
//! ECS 实体持有运行时生命、命令、位置、地形高程与寻路路径；移动按真实位图寻路并沿路径推进，按真实高程更新 `world_z`，
//! 支持拖拽框选多单位并编队寻路。原版完整数值平衡、建筑占地碰撞、模型网格、材质与 UI 仍未实现。

use std::collections::{BTreeSet, HashMap, HashSet};

use sparkle_ecs::{Entity, World};
use sparkle_harness::{
    Capabilities, Expectation, FramePlan, HarnessError, Inspectors, OffscreenQuad, OffscreenScene, ProbeValue, Scenario, ScenarioSpec, TestMode,
};
use sparkle_runtime::{InputSnapshot, KEY_ENTER, KEY_ESCAPE, Runtime, RuntimeCommand, StepContext, StepMailbox};

mod scene;
pub mod device;
pub mod prototype;
pub mod slice;
pub use scene::{
    MapExtent, Ra3Scene, SCENE_SCHEMA, SCENE_SCHEMA_V1, SCENE_SCHEMA_V2, SCENE_SCHEMA_V3, SCENE_SCHEMA_V4, SceneAxes, SceneGameplay, SceneObject,
};
pub use prototype::{
    FootprintShape, PROTOTYPE_CATALOG_SCHEMA, Prototype, PrototypeArmor, PrototypeCatalog, PrototypeWeapon,
};

pub mod terrain;
pub use terrain::{ELEVATION_ENCODING, MAX_GOAL_ADJUST_RADIUS, MovePathError, PlannedPath, TERRAIN_ENCODING, TerrainGrid};

pub mod logic;
pub use logic::{
    AutoAcquireRule, GameEntity, MOVE_ARRIVAL_EPSILON, MovePathSummary, ProductionEvent, ProductionQueue,
    ProductionState, Ra3EntityMap, Ra3GameRules, UnitOrder, apply_damage, default_player_owner,
    is_commandable_owner, spawn_gameplay_entities,
};
pub use slice::{CombatEvent, CombatLog, SLICE_REPORT_SCHEMA, SLICE_SPEC_SCHEMA, run_gameplay_slice};

pub mod gpu;
pub use gpu::{
    GPU_PROXY_SCHEMA, PROXY_COLOR, PROXY_FAR_DEPTH, PROXY_HALF_EXTENT, PROXY_NEAR_DEPTH, build_gpu_proxy_scene, proxy_depth, world_z_range,
};

pub mod view;
pub use view::{
    PointerRoute, UiPanel, VisualBlock, VisualCamera, VisualDrawOrder, VisualPick, VisualViewport, build_visual_scene, pick_visual,
};
pub use device::{
    AudioCycleCheck, DEVICE_CHAIN, DeviceError, DeviceGateCounters, FaultOutcome, HostEvent, HostFault, HostStatus, InstalledSelfCheck, NATIVE_ABI, SceneRunCheck,
    SparkleDeviceHost, VisualReadbackCheck, run_installed_audio_cycle, run_installed_self_check,
};

/// 光标移动键码（PC 常见扫描码兼容值，仅作为输入注入的键位）。
pub const RA3_KEY_LEFT: u32 = 37;
/// 向上移动光标。
pub const RA3_KEY_UP: u32 = 38;
/// 向右移动光标。
pub const RA3_KEY_RIGHT: u32 = 39;
/// 向下移动光标。
pub const RA3_KEY_DOWN: u32 = 40;
/// 停止当前命令键码（S）。
pub const RA3_KEY_STOP: u32 = 83;
/// 每次按住方向键移动的逻辑像素数（缩放 1 时与地图格同单位）。
pub const CURSOR_STEP: f32 = 1.0;
/// 拾取距离上限（图像格单位）。
pub const PICK_RADIUS: f32 = 1.5;
/// 左键按下后拖动超过该图像距离才视为框选；否则仍按单击处理。
pub const DRAG_SELECT_THRESHOLD_IMAGE: f32 = 3.0;

#[derive(Debug, Clone)]
struct SelectionRuntime {
    group: Vec<Entity>,
    pointer0_held: bool,
    pointer2_held: bool,
    drag_start_x: f32,
    drag_start_y: f32,
    drag_candidate: bool,
}

impl Default for SelectionRuntime {
    fn default() -> Self {
        Self {
            group: Vec::new(),
            pointer0_held: false,
            pointer2_held: false,
            drag_start_x: 0.0,
            drag_start_y: 0.0,
            drag_candidate: false,
        }
    }
}

impl Ra3Scene {
    /// 世界坐标到连续图像坐标，与产品坐标合同 `worldToImage` 同式。
    pub fn world_to_image(&self, world_x: f32, world_y: f32) -> (f32, f32) {
        let grid_x = world_x / self.map.cell_world_size + self.map.border_width as f32;
        let grid_y = world_y / self.map.cell_world_size + self.map.border_width as f32;
        (grid_x, self.map.height as f32 - grid_y)
    }

    /// 连续图像坐标到连续格坐标，与产品坐标合同 `imageToGrid` 同式。
    pub fn image_to_grid(&self, image_x: f32, image_y: f32) -> (f32, f32) {
        (image_x, self.map.height as f32 - image_y)
    }

    /// 连续图像坐标到地图世界坐标；图像范围被限制在地图内，因此目标不会越过地图边界。
    pub fn image_to_world_clamped(&self, image_x: f32, image_y: f32) -> (f32, f32) {
        let image_x = image_x.clamp(0.0, self.map.width as f32);
        let image_y = image_y.clamp(0.0, self.map.height as f32);
        let (grid_x, grid_y) = self.image_to_grid(image_x, image_y);
        let border = self.map.border_width as f32;
        let cell = self.map.cell_world_size;
        ((grid_x - border) * cell, (grid_y - border) * cell)
    }

    /// 图像坐标下的最近对象；超出拾取半径返回 `None`，等距取索引最小者。
    pub fn pick_at_image(&self, image_x: f32, image_y: f32) -> Option<usize> {
        let limit = PICK_RADIUS * PICK_RADIUS;
        let mut best: Option<(usize, f32)> = None;
        for (index, object) in self.objects.iter().enumerate() {
            let (px, py) = self.world_to_image(object.world_x, object.world_y);
            let distance = (px - image_x) * (px - image_x) + (py - image_y) * (py - image_y);
            if distance <= limit && best.is_none_or(|(_, current)| distance < current) {
                best = Some((index, distance));
            }
        }
        best.map(|(index, _)| index)
    }

    /// 构造该场景的只读 2D 离屏标记画面（不含地形纹理、深度或 UI）。
    pub fn offscreen_scene(&self) -> Result<OffscreenScene, HarnessError> {
        let width = self.map.width;
        let height = self.map.height;
        let mut quads = Vec::with_capacity(1 + self.objects.len());
        let background = [0.08, 0.10, 0.14, 1.0];
        quads.push(OffscreenQuad::new([0.0, 0.0], [width as f32, height as f32], background));
        for object in &self.objects {
            let (px, py) = self.world_to_image(object.world_x, object.world_y);
            let hash = object.type_name.bytes().fold(17u32, |acc, byte| acc.wrapping_mul(31).wrapping_add(u32::from(byte)));
            let color = [
                0.75 + f32::from((hash & 0x3F) as u8) / 255.0,
                0.65 + f32::from(((hash >> 6) & 0x3F) as u8) / 255.0,
                0.20 + f32::from(((hash >> 12) & 0x3F) as u8) / 255.0,
                1.0,
            ];
            let radius = 1.75;
            quads.push(OffscreenQuad::new([px - radius, py - radius], [px + radius, py + radius], color));
        }
        OffscreenScene::new(width, height, background, quads).map_err(|error| HarnessError::Scenario(error.to_string()))
    }
}

/// 适配层唯一的可观测游戏状态；所有字段由固定步长系统推进。
#[derive(Debug, Clone, PartialEq)]
pub struct Ra3State {
    /// 已推进逻辑步。
    pub step: u64,
    /// 光标逻辑图像横坐标。
    pub cursor_x: f32,
    /// 光标逻辑图像纵坐标。
    pub cursor_y: f32,
    /// 光标对应的地图格横坐标。
    pub cell_x: i64,
    /// 光标对应的地图格纵坐标。
    pub cell_y: i64,
    /// 当前选中对象索引；未选中为 -1。
    pub selected_index: i64,
    /// 当前选中对象类型名；未选中为空串。
    pub selected_type: String,
    /// 当前选中实体句柄。
    pub selected_entity: Option<Entity>,
    /// 当前选中实体剩余生命。
    pub selected_health: i64,
    /// 当前选中实体世界横坐标。
    pub selected_world_x: f32,
    /// 当前选中实体世界纵坐标。
    pub selected_world_y: f32,
    /// 当前选中实体世界高度。
    pub selected_world_z: f32,
    /// 当前选中实体位置对应的真实地形高度；无高程场景为 0。
    pub selected_terrain_z: f32,
    /// 当前选中实体朝向弧度。
    pub selected_angle: f32,
    /// 当前选中组内全部场景对象索引（按场景导出顺序）。
    pub selected_indices: Vec<i64>,
    /// 当前选中组数量。
    pub selected_count: i64,
    /// 当前选中实体命令名。
    pub selected_order: String,
    /// 最近一次移动路径长度（世界单位）。
    pub selected_path_length: f32,
    /// 最近一次移动路径点数量。
    pub selected_path_waypoints: i64,
    /// 最近一次移动实际目标格横坐标；无移动记录为 -1。
    pub selected_goal_cell_x: i64,
    /// 最近一次移动实际目标格纵坐标；无移动记录为 -1。
    pub selected_goal_cell_y: i64,
    /// 最近一次移动路径进入的不可通行格数量，必须为 0。
    pub selected_path_blocked_cells: i64,
    /// 最近一次选择/命令处理结果。
    pub last_command: String,
    /// 当前玩家控制的所有者名称。
    pub player_owner: String,
    /// 指针当前是否被 UI 面板消费。
    pub pointer_over_ui: bool,
    /// 是否已请求退出。
    pub exit_requested: bool,
    /// 当前选中主实体的攻击目标场景索引；无目标为 -1。
    pub selected_target_index: i64,
    /// 当前选中主实体攻击目标剩余生命；无目标为 0。
    pub selected_target_health: i64,
    /// 当前选中主实体攻击目标是否存活。
    pub selected_target_alive: bool,
    /// 玩家阵营存活机动单位数。
    pub alive_player_units: i64,
    /// 敌对阵营存活机动单位数。
    pub alive_hostile_units: i64,
    /// 已记录战斗事件数。
    pub combat_event_count: i64,
}

impl Default for Ra3State {
    fn default() -> Self {
        Self {
            step: 0,
            cursor_x: 0.0,
            cursor_y: 0.0,
            cell_x: 0,
            cell_y: 0,
            selected_index: -1,
            selected_type: String::new(),
            selected_entity: None,
            selected_health: 0,
            selected_world_x: 0.0,
            selected_world_y: 0.0,
            selected_world_z: 0.0,
            selected_terrain_z: 0.0,
            selected_angle: 0.0,
            selected_indices: Vec::new(),
            selected_count: 0,
            selected_order: String::new(),
            selected_path_length: 0.0,
            selected_path_waypoints: 0,
            selected_goal_cell_x: -1,
            selected_goal_cell_y: -1,
            selected_path_blocked_cells: 0,
            last_command: String::new(),
            player_owner: String::new(),
            pointer_over_ui: false,
            exit_requested: false,
            selected_target_index: -1,
            selected_target_health: 0,
            selected_target_alive: false,
            alive_player_units: 0,
            alive_hostile_units: 0,
            combat_event_count: 0,
        }
    }
}

/// 读取当前状态副本，供探针和测试使用。
pub fn state_of(world: &World) -> Ra3State {
    world.resources.get::<Ra3State>().cloned().unwrap_or_default()
}

fn pick_owned_entity(world: &World, scene: &Ra3Scene, owner: &str, image_x: f32, image_y: f32) -> Option<Entity> {
    let limit = PICK_RADIUS * PICK_RADIUS;
    let mut best: Option<(Entity, usize, f32)> = None;
    world.for_each::<GameEntity>(|entity, component| {
        if component.owner != owner || !component.alive || !component.enabled {
            return;
        }
        let (px, py) = scene.world_to_image(component.world_x, component.world_y);
        let distance = (px - image_x) * (px - image_x) + (py - image_y) * (py - image_y);
        if distance > limit {
            return;
        }
        let replace = match best {
            None => true,
            Some((_, index, current)) => distance < current || (distance == current && component.scene_index < index),
        };
        if replace {
            best = Some((entity, component.scene_index, distance));
        }
    });
    best.map(|(entity, _, _)| entity)
}

fn sync_world_z(scene: &Ra3Scene, component: &mut GameEntity) {
    if let Some(terrain) = &scene.terrain {
        let border = scene.map.border_width as f32;
        let cell = scene.map.cell_world_size;
        if let Some(z) = terrain.world_z(border, cell, component.world_x, component.world_y) {
            component.world_z = z + component.footprint_offset_z;
        }
    }
}

fn apply_planned_path(scene: &Ra3Scene, component: &mut GameEntity, planned: PlannedPath) {
    component.last_move = Some(MovePathSummary {
        target_world_x: planned.target_world.0,
        target_world_y: planned.target_world.1,
        goal_cell_x: planned.goal_cell.0,
        goal_cell_y: planned.goal_cell.1,
        waypoint_count: planned.waypoints.len(),
        path_length: planned.path_length,
        blocked_entered_cells: planned.blocked_entered_cells,
    });
    component.order = UnitOrder::Move { waypoints: planned.waypoints, next: 0 };
    component.attack_target = None;
    sync_world_z(scene, component);
}

fn pick_hostile_entity(world: &World, scene: &Ra3Scene, owner: &str, image_x: f32, image_y: f32) -> Option<Entity> {
    let limit = PICK_RADIUS * PICK_RADIUS;
    let mut best: Option<(Entity, usize, f32)> = None;
    world.for_each::<GameEntity>(|entity, component| {
        if component.owner == owner
            || !is_commandable_owner(&component.owner)
            || !component.alive
            || !component.enabled
            || component.indestructible
        {
            return;
        }
        let (px, py) = scene.world_to_image(component.world_x, component.world_y);
        let distance = (px - image_x) * (px - image_x) + (py - image_y) * (py - image_y);
        if distance > limit {
            return;
        }
        let replace = match best {
            None => true,
            Some((_, index, current)) => distance < current || (distance == current && component.scene_index < index),
        };
        if replace {
            best = Some((entity, component.scene_index, distance));
        }
    });
    best.map(|(entity, _, _)| entity)
}

fn is_hostile(a: &GameEntity, b: &GameEntity) -> bool {
    a.owner != b.owner && a.team != b.team && is_commandable_owner(&a.owner) && is_commandable_owner(&b.owner)
}

fn point_in_footprint(center_x: f32, center_y: f32, angle: f32, shapes: &[prototype::FootprintShape], x: f32, y: f32) -> bool {
    let dx = x - center_x;
    let dy = y - center_y;
    let (sin, cos) = angle.sin_cos();
    let local_x = dx * cos + dy * sin;
    let local_y = -dx * sin + dy * cos;
    shapes.iter().any(|shape| {
        let sx = local_x - shape.offset_x;
        let sy = local_y - shape.offset_y;
        match shape.shape_type.as_str() {
            "BOX" => sx.abs() <= shape.major_radius && sy.abs() <= shape.minor_radius,
            "CYLINDER" | "SPHERE" => sx * sx + sy * sy <= shape.major_radius * shape.major_radius,
            _ => true,
        }
    })
}

fn footprint_bounding_radius(shapes: &[prototype::FootprintShape]) -> f32 {
    shapes
        .iter()
        .map(|shape| {
            let rx = shape.offset_x.abs() + shape.major_radius.max(shape.minor_radius);
            let ry = shape.offset_y.abs() + shape.major_radius.max(shape.minor_radius);
            (rx * rx + ry * ry).sqrt()
        })
        .fold(0.0, f32::max)
}

fn dynamic_blocked_cells(
    world: &World,
    scene: &Ra3Scene,
    catalog: &PrototypeCatalog,
    ignore: &HashSet<Entity>,
) -> BTreeSet<(u32, u32)> {
    let mut blocked = BTreeSet::new();
    let Some(terrain) = &scene.terrain else {
        return blocked;
    };
    let border = scene.map.border_width as f32;
    let cell_world = scene.map.cell_world_size;
    world.for_each::<GameEntity>(|entity, component| {
        if !component.alive || ignore.contains(&entity) {
            return;
        }
        if component.mobile {
            if let Some((cx, cy)) = terrain.world_to_cell(border, cell_world, component.world_x, component.world_y) {
                blocked.insert((cx, cy));
            }
            return;
        }
        let Some(prototype) = catalog.get(&component.type_name) else {
            return;
        };
        if prototype.shapes.is_empty() {
            return;
        }
        let Some((center_gx, center_gy)) = terrain.world_to_grid_f(border, cell_world, component.world_x, component.world_y) else {
            return;
        };
        let radius_cells = (footprint_bounding_radius(&prototype.shapes) / cell_world).ceil() as i32 + 1;
        let cx_i = center_gx.floor() as i32;
        let cy_i = center_gy.floor() as i32;
        for gy in (cy_i - radius_cells)..=(cy_i + radius_cells) {
            if gy < 0 || gy >= terrain.height as i32 {
                continue;
            }
            for gx in (cx_i - radius_cells)..=(cx_i + radius_cells) {
                if gx < 0 || gx >= terrain.width as i32 {
                    continue;
                }
                let (px, py) = terrain.cell_center_world(border, cell_world, gx as u32, gy as u32);
                if point_in_footprint(
                    component.world_x,
                    component.world_y,
                    component.angle,
                    &prototype.shapes,
                    px,
                    py,
                ) {
                    blocked.insert((gx as u32, gy as u32));
                }
            }
        }
    });
    blocked
}

fn position_blocked(
    world: &World,
    scene: &Ra3Scene,
    catalog: &PrototypeCatalog,
    x: f32,
    y: f32,
    self_entity: Entity,
) -> bool {
    let Some(terrain) = &scene.terrain else {
        return false;
    };
    let border = scene.map.border_width as f32;
    let cell_world = scene.map.cell_world_size;
    let Some((cx, cy)) = terrain.world_to_cell(border, cell_world, x, y) else {
        return true;
    };
    if terrain.is_blocked_cell(cx, cy) {
        return true;
    }
    let mut blocked = false;
    world.for_each::<GameEntity>(|entity, component| {
        if blocked || !component.alive || entity == self_entity || component.mobile {
            return;
        }
        let Some(prototype) = catalog.get(&component.type_name) else {
            return;
        };
        if point_in_footprint(
            component.world_x,
            component.world_y,
            component.angle,
            &prototype.shapes,
            x,
            y,
        ) {
            blocked = true;
        }
    });
    blocked
}

fn select_owned_in_box(
    world: &World,
    scene: &Ra3Scene,
    owner: &str,
    image_x0: f32,
    image_y0: f32,
    image_x1: f32,
    image_y1: f32,
) -> Vec<Entity> {
    let min_x = image_x0.min(image_x1);
    let max_x = image_x0.max(image_x1);
    let min_y = image_y0.min(image_y1);
    let max_y = image_y0.max(image_y1);
    let mut hits: Vec<(usize, Entity)> = Vec::new();
    world.for_each::<GameEntity>(|entity, component| {
        if component.owner != owner || !component.alive || !component.enabled || !component.mobile {
            return;
        }
        let (px, py) = scene.world_to_image(component.world_x, component.world_y);
        if px >= min_x && px <= max_x && py >= min_y && py <= max_y {
            hits.push((component.scene_index, entity));
        }
    });
    hits.sort_by_key(|(scene_index, _)| *scene_index);
    hits.into_iter().map(|(_, entity)| entity).collect()
}

fn formation_candidates(
    terrain: &TerrainGrid,
    target_gx: f32,
    target_gy: f32,
    dynamic_blocked: &BTreeSet<(u32, u32)>,
) -> Vec<(u32, u32)> {
    let target_cell = (target_gx.floor() as u32, target_gy.floor() as u32);
    let min_x = target_cell.0.saturating_sub(MAX_GOAL_ADJUST_RADIUS);
    let max_x = target_cell.0.saturating_add(MAX_GOAL_ADJUST_RADIUS).min(terrain.width - 1);
    let min_y = target_cell.1.saturating_sub(MAX_GOAL_ADJUST_RADIUS);
    let max_y = target_cell.1.saturating_add(MAX_GOAL_ADJUST_RADIUS).min(terrain.height - 1);
    let mut candidates: Vec<(f32, u32, u32)> = Vec::new();
    for cell_y in min_y..=max_y {
        for cell_x in min_x..=max_x {
            if terrain.is_blocked_cell(cell_x, cell_y) || dynamic_blocked.contains(&(cell_x, cell_y)) {
                continue;
            }
            let dx = cell_x as f32 + 0.5 - target_gx;
            let dy = cell_y as f32 + 0.5 - target_gy;
            candidates.push((dx * dx + dy * dy, cell_x, cell_y));
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)).then(a.1.cmp(&b.1)));
    candidates.into_iter().map(|(_, cell_x, cell_y)| (cell_x, cell_y)).collect()
}

fn issue_move_order(
    world: &mut World,
    scene: &Ra3Scene,
    catalog: &PrototypeCatalog,
    rules: &Ra3GameRules,
    selected: &[Entity],
    image_x: f32,
    image_y: f32,
) -> String {
    if selected.is_empty() {
        return "move_rejected:no_selection".to_string();
    }
    let mut commandable: Vec<(Entity, f32, f32)> = Vec::new();
    let mut first_rejection: Option<&'static str> = None;
    for &entity in selected {
        match world.get::<GameEntity>(entity) {
            None => {
                if first_rejection.is_none() {
                    first_rejection = Some("missing_entity");
                }
            }
            Some(component) => match component.move_rejection(&rules.player_owner) {
                Some(reason) => {
                    if first_rejection.is_none() {
                        first_rejection = Some(reason);
                    }
                }
                None => commandable.push((entity, component.world_x, component.world_y)),
            },
        }
    }
    if commandable.is_empty() {
        return format!("move_rejected:{}", first_rejection.unwrap_or("no_selection"));
    }
    let (target_world_x, target_world_y) = scene.image_to_world_clamped(image_x, image_y);
    if !target_world_x.is_finite() || !target_world_y.is_finite() {
        return "move_rejected:invalid_target".to_string();
    }
    let Some(terrain) = &scene.terrain
    else {
        return "move_rejected:no_terrain".to_string();
    };
    let border = scene.map.border_width as f32;
    let cell = scene.map.cell_world_size;
    let ignore: HashSet<Entity> = commandable.iter().map(|(entity, _, _)| *entity).collect();
    let dynamic_blocked = dynamic_blocked_cells(world, scene, catalog, &ignore);
    let blocked = |x: u32, y: u32| dynamic_blocked.contains(&(x, y));
    if commandable.len() == 1 {
        let (entity, start_x, start_y) = commandable[0];
        let planned = match terrain.plan_path_with_blocked(
            border,
            cell,
            (start_x, start_y),
            (target_world_x, target_world_y),
            blocked,
        ) {
            Ok(planned) => planned,
            Err(MovePathError::InvalidTarget) => return "move_rejected:invalid_target".to_string(),
            Err(MovePathError::Unreachable) => return "move_rejected:unreachable".to_string(),
        };
        if let Some(component) = world.get_mut::<GameEntity>(entity) {
            apply_planned_path(scene, component, planned);
        }
        return "move_accepted".to_string();
    }
    let Some((target_gx, target_gy)) = terrain.world_to_grid_f(border, cell, target_world_x, target_world_y)
    else {
        return "move_rejected:invalid_target".to_string();
    };
    let target_cell = (target_gx.floor() as u32, target_gy.floor() as u32);
    let candidates = formation_candidates(terrain, target_gx, target_gy, &dynamic_blocked);
    let mut used: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut accepted = 0usize;
    let total = commandable.len();
    for (index, (entity, start_x, start_y)) in commandable.into_iter().enumerate() {
        let mut chosen: Option<PlannedPath> = None;
        if index == 0 && !terrain.is_blocked_cell(target_cell.0, target_cell.1) && !dynamic_blocked.contains(&target_cell) {
            if let Ok(planned) = terrain.plan_path_with_blocked(
                border,
                cell,
                (start_x, start_y),
                (target_world_x, target_world_y),
                blocked,
            ) {
                if !used.contains(&planned.goal_cell) {
                    chosen = Some(planned);
                }
            }
        }
        if chosen.is_none() {
            for &(cell_x, cell_y) in &candidates {
                if used.contains(&(cell_x, cell_y)) {
                    continue;
                }
                let destination = terrain.cell_center_world(border, cell, cell_x, cell_y);
                if let Ok(planned) = terrain.plan_path_with_blocked(border, cell, (start_x, start_y), destination, blocked) {
                    if planned.goal_cell == (cell_x, cell_y) {
                        chosen = Some(planned);
                        break;
                    }
                }
            }
        }
        if let Some(planned) = chosen {
            used.insert(planned.goal_cell);
            if let Some(component) = world.get_mut::<GameEntity>(entity) {
                apply_planned_path(scene, component, planned);
                accepted += 1;
            }
        }
    }
    if accepted == 0 {
        "move_rejected:unreachable".to_string()
    }
    else if accepted < total {
        format!("move_partial:{accepted}/{total}")
    }
    else {
        "move_accepted".to_string()
    }
}

fn issue_stop_order(world: &mut World, rules: &Ra3GameRules, selected: &[Entity]) -> String {
    if selected.is_empty() {
        return "stop_rejected:no_selection".to_string();
    }
    let mut accepted = 0usize;
    let mut first_rejection: Option<&'static str> = None;
    for &entity in selected {
        match world.get_mut::<GameEntity>(entity) {
            None => {
                if first_rejection.is_none() {
                    first_rejection = Some("missing_entity");
                }
            }
            Some(component) => match component.move_rejection(&rules.player_owner) {
                Some(reason) => {
                    if first_rejection.is_none() {
                        first_rejection = Some(reason);
                    }
                }
                None => {
                    component.order = UnitOrder::Idle;
                    accepted += 1;
                }
            },
        }
    }
    if accepted == 0 {
        format!("stop_rejected:{}", first_rejection.unwrap_or("no_selection"))
    }
    else {
        "stop_accepted".to_string()
    }
}

fn issue_attack_order(
    world: &mut World,
    rules: &Ra3GameRules,
    selected: &[Entity],
    target: Entity,
) -> String {
    if selected.is_empty() {
        return "attack_rejected:no_selection".to_string();
    }
    let target_snapshot = match world.get::<GameEntity>(target) {
        Some(component) if component.alive && component.enabled => component.clone(),
        _ => return "attack_rejected:invalid_target".to_string(),
    };
    let mut accepted = 0usize;
    let mut first_rejection: Option<&'static str> = None;
    let total = selected.len();
    for &entity in selected {
        let Some(component) = world.get::<GameEntity>(entity) else {
            if first_rejection.is_none() {
                first_rejection = Some("missing_entity");
            }
            continue;
        };
        if let Some(reason) = component.attack_rejection(&rules.player_owner) {
            if first_rejection.is_none() {
                first_rejection = Some(reason);
            }
            continue;
        }
        if !is_hostile(component, &target_snapshot) {
            if first_rejection.is_none() {
                first_rejection = Some("not_hostile");
            }
            continue;
        }
        if let Some(attacker) = world.get_mut::<GameEntity>(entity) {
            attacker.order = UnitOrder::Attack { target };
            attacker.attack_target = Some(target);
            accepted += 1;
        }
    }
    if accepted == 0 {
        format!("attack_rejected:{}", first_rejection.unwrap_or("no_selection"))
    }
    else if accepted < total {
        format!("attack_partial:{accepted}/{total}")
    }
    else {
        "attack_accepted".to_string()
    }
}

fn apply_chase_movement(world: &mut World, scene: &Ra3Scene, catalog: &PrototypeCatalog, dt: f32) {
    let mut chasers: Vec<(Entity, Entity)> = Vec::new();
    world.for_each::<GameEntity>(|entity, component| {
        if component.alive && component.enabled && component.mobile {
            if let UnitOrder::Attack { target } = component.order {
                chasers.push((entity, target));
            }
        }
    });
    chasers.sort_by_key(|(entity, _)| world.get::<GameEntity>(*entity).map(|component| component.scene_index).unwrap_or(usize::MAX));
    for (entity, target) in chasers {
        let Some(target_component) = world.get::<GameEntity>(target) else {
            continue;
        };
        if !target_component.alive || !target_component.enabled {
            continue;
        }
        let (target_x, target_y) = (target_component.world_x, target_component.world_y);
        let (old_x, old_y, proposed) = {
            let Some(attacker) = world.get_mut::<GameEntity>(entity) else {
                continue;
            };
            let old_x = attacker.world_x;
            let old_y = attacker.world_y;
            if attacker.advance_chase(target_x, target_y, dt) {
                (old_x, old_y, Some((attacker.world_x, attacker.world_y)))
            }
            else {
                (old_x, old_y, None)
            }
        };
        let Some((new_x, new_y)) = proposed else {
            continue;
        };
        if position_blocked(world, scene, catalog, new_x, new_y, entity) {
            if let Some(attacker) = world.get_mut::<GameEntity>(entity) {
                attacker.world_x = old_x;
                attacker.world_y = old_y;
            }
        }
        else if let Some(attacker) = world.get_mut::<GameEntity>(entity) {
            sync_world_z(scene, attacker);
        }
    }
}

fn resolve_unit_collisions(world: &mut World, scene: &Ra3Scene, catalog: &PrototypeCatalog) {
    for _ in 0..8 {
        let mut units: Vec<(Entity, f32, f32, f32, bool)> = Vec::new();
        world.for_each::<GameEntity>(|entity, component| {
            if component.alive && component.mobile && component.collision_radius > 0.0 {
                let moving = !matches!(component.order, UnitOrder::Idle);
                units.push((entity, component.world_x, component.world_y, component.collision_radius, moving));
            }
        });
        units.sort_by_key(|(entity, _, _, _, _)| world.get::<GameEntity>(*entity).map(|component| component.scene_index).unwrap_or(usize::MAX));
        let mut moves: HashMap<Entity, (f32, f32)> = HashMap::new();
        for i in 0..units.len() {
            for j in (i + 1)..units.len() {
                let (ea, ax, ay, ra, moving_a) = units[i];
                let (eb, bx, by, rb, moving_b) = units[j];
                // 双方都在执行移动/攻击命令时按各自的编队路径通行，不互相顶停；到达或停留的一方仍参与碰撞分离。
                if moving_a && moving_b {
                    continue;
                }
                let (ax, ay) = moves.get(&ea).copied().unwrap_or((ax, ay));
                let (bx, by) = moves.get(&eb).copied().unwrap_or((bx, by));
                let dx = bx - ax;
                let dy = by - ay;
                let distance = (dx * dx + dy * dy).sqrt();
                let minimum = ra + rb;
                if distance >= minimum - 1e-4 {
                    continue;
                }
                let (nx, ny) = if distance > 1e-5 {
                    (dx / distance, dy / distance)
                }
                else {
                    (1.0, 0.0)
                };
                let push = (minimum - distance) * 0.5 + 1e-4;
                moves.insert(ea, (ax - nx * push, ay - ny * push));
                moves.insert(eb, (bx + nx * push, by + ny * push));
            }
        }
        if moves.is_empty() {
            break;
        }
        let mut moved_any = false;
        for (entity, (proposed_x, proposed_y)) in moves {
            let (old_x, old_y) = match world.get::<GameEntity>(entity) {
                Some(component) => (component.world_x, component.world_y),
                None => continue,
            };
            if position_blocked(world, scene, catalog, proposed_x, proposed_y, entity) {
                continue;
            }
            if let Some(component) = world.get_mut::<GameEntity>(entity) {
                component.world_x = proposed_x;
                component.world_y = proposed_y;
                sync_world_z(scene, component);
                moved_any = true;
            }
            let _ = (old_x, old_y);
        }
        if !moved_any {
            break;
        }
    }
}

fn auto_acquire_targets(world: &mut World) {
    #[derive(Clone)]
    struct Snapshot {
        entity: Entity,
        scene_index: usize,
        owner: String,
        team: String,
        world_x: f32,
        world_y: f32,
        attack_range: Option<f32>,
        eligible_attacker: bool,
        eligible_target: bool,
    }
    let mut snapshots = Vec::new();
    world.for_each::<GameEntity>(|entity, component| {
        let attack_range = component.weapon.as_ref().map(|weapon| weapon.attack_range);
        let active = component.alive
            && component.enabled
            && component.powered
            && !component.sleeping
            && is_commandable_owner(&component.owner);
        snapshots.push(Snapshot {
            entity,
            scene_index: component.scene_index,
            owner: component.owner.clone(),
            team: component.team.clone(),
            world_x: component.world_x,
            world_y: component.world_y,
            attack_range,
            eligible_attacker: active
                && component.mobile
                && component.can_attack
                && attack_range.is_some()
                && matches!(component.order, UnitOrder::Idle),
            eligible_target: active && component.mobile,
        });
    });
    snapshots.sort_by_key(|snapshot| snapshot.scene_index);
    let mut assignments = Vec::new();
    for actor in snapshots.iter().filter(|snapshot| snapshot.eligible_attacker) {
        let Some(attack_range) = actor.attack_range else {
            continue;
        };
        let mut best: Option<(f32, usize, Entity)> = None;
        for target in snapshots.iter().filter(|snapshot| {
            snapshot.eligible_target
                && snapshot.owner != actor.owner
                && snapshot.team != actor.team
                && snapshot.entity != actor.entity
        }) {
            let dx = target.world_x - actor.world_x;
            let dy = target.world_y - actor.world_y;
            let distance = (dx * dx + dy * dy).sqrt();
            if !distance.is_finite() || distance > attack_range + 1e-4 {
                continue;
            }
            if best.is_none_or(|(best_distance, best_index, _)| {
                distance < best_distance - 1e-6 || ((distance - best_distance).abs() <= 1e-6 && target.scene_index < best_index)
            }) {
                best = Some((distance, target.scene_index, target.entity));
            }
        }
        if let Some((_, _, target_entity)) = best {
            assignments.push((actor.entity, target_entity));
        }
    }
    for (attacker, target) in assignments {
        if let Some(component) = world.get_mut::<GameEntity>(attacker) {
            component.order = UnitOrder::Attack { target };
            component.attack_target = Some(target);
        }
    }
}

pub fn issue_production_order(world: &mut World, catalog: &PrototypeCatalog, structure_scene_index: usize, unit_id: &str) -> Result<(), String> {
    let structure_entity = world
        .resources
        .get::<Ra3EntityMap>()
        .and_then(|map| map.entities.get(structure_scene_index).copied())
        .ok_or_else(|| format!("production.unknown_structure_scene_index:{structure_scene_index}"))?;
    let step = state_of(world).step + 1;
    let structure = world
        .get::<GameEntity>(structure_entity)
        .cloned()
        .ok_or_else(|| format!("production.missing_structure_entity:{structure_scene_index}"))?;
    let prototype = catalog.require(&structure.type_name)?;
    let Some(production) = &prototype.production else {
        return Err(format!("production.structure_not_producer:{}", structure.type_name));
    };
    let Some(buildable) = production.units.iter().find(|item| item.unit_id == unit_id) else {
        let ore_after = world.resources.get::<ProductionState>().and_then(|state| state.ore.get(&structure.owner).copied()).unwrap_or(0);
        if let Some(state) = world.resources.get_mut::<ProductionState>() {
            state.events.push(ProductionEvent {
                step,
                structure_scene_index,
                owner: structure.owner.clone(),
                unit_type: unit_id.to_string(),
                kind: "rejected_unit_not_buildable".to_string(),
                ore_after,
                spawned_scene_index: None,
            });
        }
        return Ok(());
    };
    if catalog.get(unit_id).is_none() {
        return Err(format!("production.missing_unit_prototype:{unit_id}"));
    }
    let queue_busy = world.resources.get::<ProductionState>().is_some_and(|state| state.queues.contains_key(&structure_scene_index));
    if !structure.alive || !structure.enabled || !structure.powered {
        let ore_after = world.resources.get::<ProductionState>().and_then(|state| state.ore.get(&structure.owner).copied()).unwrap_or(0);
        if let Some(state) = world.resources.get_mut::<ProductionState>() {
            state.events.push(ProductionEvent {
                step,
                structure_scene_index,
                owner: structure.owner.clone(),
                unit_type: unit_id.to_string(),
                kind: "rejected_structure_inactive".to_string(),
                ore_after,
                spawned_scene_index: None,
            });
        }
        return Ok(());
    }
    let rejection: Option<(&str, i64)>;
    {
        let Some(state) = world.resources.get_mut::<ProductionState>() else {
            return Err("production.state_missing".to_string());
        };
        let ore = state.ore.entry(structure.owner.clone()).or_insert(0);
        if queue_busy {
            rejection = Some(("rejected_queue_busy", *ore));
        }
        else if *ore < i64::from(buildable.cost_ore) {
            rejection = Some(("rejected_insufficient_ore", *ore));
        }
        else {
            *ore -= i64::from(buildable.cost_ore);
            let ore_after = *ore;
            state.queues.insert(
                structure_scene_index,
                ProductionQueue {
                    owner: structure.owner.clone(),
                    unit_type: unit_id.to_string(),
                    total_seconds: buildable.build_time_seconds,
                    remaining_seconds: buildable.build_time_seconds,
                    cost_ore: buildable.cost_ore,
                },
            );
            state.events.push(ProductionEvent {
                step,
                structure_scene_index,
                owner: structure.owner.clone(),
                unit_type: unit_id.to_string(),
                kind: "started".to_string(),
                ore_after,
                spawned_scene_index: None,
            });
            return Ok(());
        }
    }
    if let Some((kind, ore_after)) = rejection {
        if let Some(state) = world.resources.get_mut::<ProductionState>() {
            state.events.push(ProductionEvent {
                step,
                structure_scene_index,
                owner: structure.owner.clone(),
                unit_type: unit_id.to_string(),
                kind: kind.to_string(),
                ore_after,
                spawned_scene_index: None,
            });
        }
    }
    Ok(())
}

fn production_spawn_point(scene: &Ra3Scene, bx: f32, by: f32, angle: f32, ox: f32, oy: f32) -> (f32, f32) {
    let (sin, cos) = angle.sin_cos();
    let x = bx + ox * cos - oy * sin;
    let y = by + ox * sin + oy * cos;
    let Some(terrain) = scene.terrain.as_ref() else {
        return (x, y);
    };
    let border = scene.map.border_width as f32;
    let cell = scene.map.cell_world_size;
    if let Some((cx, cy)) = terrain.world_to_cell(border, cell, x, y) {
        if !terrain.is_blocked_cell(cx, cy) {
            return (x, y);
        }
    }
    // 出口点不可通行或被边界占用时，按格距离由近到远选择可通过格中心，结果确定可复现。
    if let Some((cx, cy)) = terrain.world_to_cell(border, cell, x, y) {
        let cx = cx as i32;
        let cy = cy as i32;
        let mut best: Option<(u32, i32, i32)> = None;
        for radius in 1..=6i32 {
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    if dx.abs().max(dy.abs()) != radius {
                        continue;
                    }
                    let nx = cx + dx;
                    let ny = cy + dy;
                    if nx < 0 || ny < 0 || nx as u32 >= terrain.width || ny as u32 >= terrain.height {
                        continue;
                    }
                    if terrain.is_blocked_cell(nx as u32, ny as u32) {
                        continue;
                    }
                    let distance = dx * dx + dy * dy;
                    let candidate = (distance as u32, ny, nx);
                    if best.is_none_or(|current| candidate < current) {
                        best = Some(candidate);
                    }
                }
            }
            if best.is_some() {
                break;
            }
        }
        if let Some((_, ny, nx)) = best {
            return terrain.cell_center_world(border, cell, nx as u32, ny as u32);
        }
    }
    (x, y)
}

fn tick_production(world: &mut World, scene: &Ra3Scene, catalog: &PrototypeCatalog, dt: f32, step: u64) {
    let mut completed: Vec<(usize, String, String)> = Vec::new();
    if let Some(state) = world.resources.get_mut::<ProductionState>() {
        for (&structure_scene_index, queue) in state.queues.iter_mut() {
            queue.remaining_seconds -= dt;
            if queue.remaining_seconds <= 1e-6 {
                queue.remaining_seconds = 0.0;
                completed.push((structure_scene_index, queue.owner.clone(), queue.unit_type.clone()));
            }
        }
    }
    completed.sort_by_key(|(structure_scene_index, _, _)| *structure_scene_index);
    for (structure_scene_index, owner, unit_type) in completed {
        let structure_entity = world
            .resources
            .get::<Ra3EntityMap>()
            .and_then(|map| map.entities.get(structure_scene_index).copied());
        let Some(structure) = structure_entity.and_then(|entity| world.get::<GameEntity>(entity)).cloned() else {
            continue;
        };
        if !structure.alive || !structure.enabled {
            if let Some(state) = world.resources.get_mut::<ProductionState>() {
                state.queues.remove(&structure.scene_index);
                state.events.push(ProductionEvent {
                    step,
                    structure_scene_index: structure.scene_index,
                    owner,
                    unit_type,
                    kind: "cancelled_structure_lost".to_string(),
                    ore_after: state.ore.get(&structure.owner).copied().unwrap_or(0),
                    spawned_scene_index: None,
                });
            }
            continue;
        }
        let Ok(unit_prototype) = catalog.require(&unit_type) else {
            continue;
        };
        let exit = catalog
            .require(&structure.type_name)
            .ok()
            .and_then(|prototype| prototype.production.as_ref())
            .map(|production| (production.exit_offset_x, production.exit_offset_y))
            .unwrap_or((0.0, 0.0));
        let (spawn_x, spawn_y) = production_spawn_point(scene, structure.world_x, structure.world_y, structure.angle, exit.0, exit.1);
        let terrain_z = scene
            .terrain
            .as_ref()
            .and_then(|terrain| terrain.world_z(scene.map.border_width as f32, scene.map.cell_world_size, spawn_x, spawn_y))
            .unwrap_or(0.0);
        let spawned_scene_index = world.resources.get::<Ra3EntityMap>().map(|map| map.entities.len()).unwrap_or(0);
        let component = GameEntity::from_production(
            spawned_scene_index,
            unit_prototype,
            structure.owner.clone(),
            structure.team.clone(),
            format!("produced:{}:{spawned_scene_index}", structure.scene_index),
            spawn_x,
            spawn_y,
            terrain_z + unit_prototype.footprint_offset_z,
            structure.angle,
        );
        let spawned_entity = world.spawn(component);
        if let Some(map) = world.resources.get_mut::<Ra3EntityMap>() {
            map.entities.push(spawned_entity);
        }
        if let Some(state) = world.resources.get_mut::<ProductionState>() {
            state.queues.remove(&structure.scene_index);
            let ore_after = state.ore.get(&structure.owner).copied().unwrap_or(0);
            state.events.push(ProductionEvent {
                step,
                structure_scene_index: structure.scene_index,
                owner: structure.owner.clone(),
                unit_type,
                kind: "completed".to_string(),
                ore_after,
                spawned_scene_index: Some(spawned_scene_index),
            });
        }
    }
}

fn resolve_combat(world: &mut World, scene: &Ra3Scene, catalog: &PrototypeCatalog, rules: &Ra3GameRules, step: u64) {
    let mut attackers: Vec<(Entity, Entity, Option<PrototypeWeapon>)> = Vec::new();
    world.for_each::<GameEntity>(|entity, component| {
        if !component.alive || !component.enabled || !component.mobile {
            return;
        }
        if let UnitOrder::Attack { target } = component.order {
            attackers.push((entity, target, component.weapon.clone()));
        }
    });
    attackers.sort_by_key(|(entity, _, _)| world.get::<GameEntity>(*entity).map(|component| component.scene_index).unwrap_or(usize::MAX));
    for (attacker_entity, target_entity, weapon_option) in attackers {
        let Some(weapon) = weapon_option else {
            continue;
        };
        let attacker_snapshot = match world.get::<GameEntity>(attacker_entity) {
            Some(component) if component.alive && component.enabled => component.clone(),
            _ => continue,
        };
        if !matches!(attacker_snapshot.order, UnitOrder::Attack { target } if target == target_entity) {
            continue;
        }
        if attacker_snapshot.weapon_timer > 0.0 {
            continue;
        }
        let target_snapshot = match world.get::<GameEntity>(target_entity) {
            Some(component) if component.alive && component.enabled && is_hostile(&attacker_snapshot, component) => component.clone(),
            _ => {
                if let Some(attacker) = world.get_mut::<GameEntity>(attacker_entity) {
                    attacker.order = UnitOrder::Idle;
                    attacker.attack_target = None;
                }
                continue;
            }
        };
        let dx = target_snapshot.world_x - attacker_snapshot.world_x;
        let dy = target_snapshot.world_y - attacker_snapshot.world_y;
        let distance = (dx * dx + dy * dy).sqrt();
        if !distance.is_finite() || distance > weapon.attack_range + 1e-4 {
            continue;
        }
        let Some(target_prototype) = catalog.get(&target_snapshot.type_name) else {
            continue;
        };
        let percent = target_prototype.armor.percent_for(&weapon.damage_type);
        let damage = (weapon.damage * percent / 100.0).round().max(0.0) as u32;
        let health_before = target_snapshot.health;
        let mut health_after = health_before;
        let mut killed = false;
        if let Some(target) = world.get_mut::<GameEntity>(target_entity) {
            if !target.indestructible && target.alive {
                target.health = target.health.saturating_sub(damage);
                health_after = target.health;
                if target.health == 0 {
                    target.alive = false;
                    target.order = UnitOrder::Idle;
                    target.attack_target = None;
                    killed = true;
                }
            }
        }
        if let Some(attacker) = world.get_mut::<GameEntity>(attacker_entity) {
            if attacker.clip_remaining > 0 {
                attacker.clip_remaining -= 1;
            }
            if attacker.clip_remaining == 0 {
                attacker.clip_remaining = weapon.clip_size;
                attacker.weapon_timer = weapon.reload_min_seconds;
            }
            else {
                attacker.weapon_timer = weapon.firing_seconds;
            }
            if killed {
                attacker.order = UnitOrder::Idle;
                attacker.attack_target = None;
            }
        }
        let event = CombatEvent {
            step,
            attacker_scene_index: attacker_snapshot.scene_index,
            target_scene_index: target_snapshot.scene_index,
            weapon_template_id: weapon.template_id.clone(),
            damage_type: weapon.damage_type.clone(),
            armor_percent: percent,
            raw_damage: weapon.damage,
            damage: health_before.saturating_sub(health_after),
            health_before,
            health_after,
            killed,
        };
        if let Some(log) = world.resources.get_mut::<CombatLog>() {
            log.events.push(event);
        }
    }
    let _ = (scene, rules);
}

/// 固定步长系统：读取输入快照，推进光标、选择、命令与实体移动，并按需提交退出命令。
pub fn ra3_system(world: &mut World) {
    let snapshot = world.resources.get::<InputSnapshot>().cloned().unwrap_or_default();
    let scene = world.resources.get::<Ra3Scene>().cloned().expect("RA3 场景资源");
    let rules = world.resources.get::<Ra3GameRules>().cloned().unwrap_or_default();
    let catalog = world.resources.get::<PrototypeCatalog>().cloned().expect("RA3 原型目录资源");
    let context = world.resources.get::<StepContext>().copied();
    let (prior_step, mut cursor_x, mut cursor_y, mut selected_entity, mut last_command) = {
        let state = world.resources.get::<Ra3State>().expect("RA3 状态资源");
        (state.step, state.cursor_x, state.cursor_y, state.selected_entity, state.last_command.clone())
    };
    let mut selection = world.resources.get::<SelectionRuntime>().cloned().unwrap_or_default();
    let step = context.map(|ctx| ctx.step).unwrap_or(prior_step.saturating_add(1));
    let delta = CURSOR_STEP;
    if snapshot.is_held(RA3_KEY_LEFT) {
        cursor_x -= delta;
    }
    if snapshot.is_held(RA3_KEY_RIGHT) {
        cursor_x += delta;
    }
    if snapshot.is_held(RA3_KEY_UP) {
        cursor_y -= delta;
    }
    if snapshot.is_held(RA3_KEY_DOWN) {
        cursor_y += delta;
    }
    let viewport = world.resources.get::<VisualViewport>().cloned();
    let pointer_finite = snapshot.pointer_x.is_finite() && snapshot.pointer_y.is_finite();
    let pointer_route = if pointer_finite {
        viewport.as_ref().map(|viewport| viewport.pointer_route(snapshot.pointer_x, snapshot.pointer_y))
    }
    else {
        None
    };
    let pointer_over_ui = matches!(pointer_route, Some(PointerRoute::Ui));
    if snapshot.pointer_moved && pointer_finite {
        match pointer_route {
            Some(PointerRoute::Ui) => {}
            Some(PointerRoute::World { image_x, image_y }) => {
                cursor_x = image_x;
                cursor_y = image_y;
            }
            Some(PointerRoute::Invalid) | None => {
                cursor_x = snapshot.pointer_x;
                cursor_y = snapshot.pointer_y;
            }
        }
    }
    cursor_x = cursor_x.clamp(0.0, scene.map.width as f32);
    cursor_y = cursor_y.clamp(0.0, scene.map.height as f32);

    if pointer_over_ui {
        if selection.pointer0_held {
            selection.pointer0_held = false;
            selection.drag_candidate = false;
        }
        selection.pointer2_held = false;
        if snapshot.pointer_down.contains(&0)
            || snapshot.pointer_down.contains(&2)
            || snapshot.pressed.contains(&KEY_ENTER)
        {
            last_command = "ui_consumed".to_string();
        }
    }
    let left_down = !pointer_over_ui && snapshot.pointer_down.contains(&0);
    let drag_started = left_down && !selection.pointer0_held;
    if drag_started {
        selection.pointer0_held = true;
        selection.drag_start_x = cursor_x;
        selection.drag_start_y = cursor_y;
        selection.drag_candidate = true;
    }
    let drag_released = !left_down && selection.pointer0_held;
    if !pointer_over_ui && (drag_started || snapshot.pressed.contains(&KEY_ENTER)) {
        match pick_owned_entity(world, &scene, &rules.player_owner, cursor_x, cursor_y) {
            Some(entity) => {
                selected_entity = Some(entity);
                selection.group = vec![entity];
                last_command = "select_owned".to_string();
            }
            None => {
                selected_entity = None;
                selection.group.clear();
                last_command = "select_empty".to_string();
            }
        }
    }
    if drag_released {
        let dx = cursor_x - selection.drag_start_x;
        let dy = cursor_y - selection.drag_start_y;
        if selection.drag_candidate && dx * dx + dy * dy > DRAG_SELECT_THRESHOLD_IMAGE * DRAG_SELECT_THRESHOLD_IMAGE {
            let hits = select_owned_in_box(
                world,
                &scene,
                &rules.player_owner,
                selection.drag_start_x,
                selection.drag_start_y,
                cursor_x,
                cursor_y,
            );
            if hits.is_empty() {
                selected_entity = None;
                selection.group.clear();
                last_command = "select_empty".to_string();
            }
            else {
                selected_entity = hits.first().copied();
                selection.group = hits;
                last_command = "select_group".to_string();
            }
        }
        selection.pointer0_held = false;
        selection.drag_candidate = false;
    }
    let right_down = !pointer_over_ui && snapshot.pointer_down.contains(&2);
    let right_started = right_down && !selection.pointer2_held;
    if right_started {
        selection.pointer2_held = true;
        if let Some(target) = pick_hostile_entity(world, &scene, &rules.player_owner, cursor_x, cursor_y) {
            last_command = issue_attack_order(world, &rules, &selection.group, target);
        }
        else {
            last_command = issue_move_order(world, &scene, &catalog, &rules, &selection.group, cursor_x, cursor_y);
        }
    }
    else if !right_down {
        selection.pointer2_held = false;
    }
    if snapshot.pressed.contains(&RA3_KEY_STOP) {
        last_command = issue_stop_order(world, &rules, &selection.group);
    }
    let request_exit = snapshot.pressed.contains(&KEY_ESCAPE);
    let dt = 1.0 / rules.step_hz.max(1) as f32;
    let auto_acquire_enabled = world.resources.get::<AutoAcquireRule>().is_some_and(|rule| rule.enabled);
    if auto_acquire_enabled {
        auto_acquire_targets(world);
    }
    world.for_each_mut::<GameEntity>(|_entity, component| {
        component.tick(dt);
    });
    apply_chase_movement(world, &scene, &catalog, dt);
    resolve_unit_collisions(world, &scene, &catalog);
    tick_production(world, &scene, &catalog, dt, step);
    world.for_each_mut::<GameEntity>(|_entity, component| {
        sync_world_z(&scene, component);
    });
    resolve_combat(world, &scene, &catalog, &rules, step);
    selection.group.retain(|&entity| {
        world.get::<GameEntity>(entity).is_some_and(|component| component.alive && component.owner == rules.player_owner)
    });
    if let Some(primary) = selected_entity {
        let primary_alive = world.get::<GameEntity>(primary).is_some_and(|component| component.alive && component.owner == rules.player_owner);
        if !primary_alive {
            selected_entity = selection.group.first().copied();
        }
    }
    let selected_indices: Vec<i64> = selection
        .group
        .iter()
        .filter_map(|&entity| world.get::<GameEntity>(entity).map(|component| component.scene_index as i64))
        .collect();
    let selected_count = selected_indices.len() as i64;
    let border = scene.map.border_width as f32;
    let cell_world = scene.map.cell_world_size;
    let selected = selected_entity.and_then(|entity| {
        world.get::<GameEntity>(entity).map(|component| {
            let terrain_z = scene
                .terrain
                .as_ref()
                .and_then(|terrain| terrain.world_z(border, cell_world, component.world_x, component.world_y))
                .unwrap_or(0.0);
            (
                component.scene_index as i64,
                component.type_name.clone(),
                component.health as i64,
                component.world_x,
                component.world_y,
                component.world_z,
                terrain_z,
                component.angle,
                component.order_name().to_string(),
                component.last_move.clone(),
            )
        })
    });
    if selected.is_none() {
        selected_entity = None;
    }
    let selected_target = selected_entity
        .and_then(|entity| world.get::<GameEntity>(entity))
        .and_then(|component| component.attack_target)
        .and_then(|target| world.get::<GameEntity>(target))
        .map(|target| (target.scene_index as i64, target.health as i64, target.alive));
    let player_team = world.resources.get::<Ra3EntityMap>().and_then(|map| {
        map.entities
            .iter()
            .filter_map(|entity| world.get::<GameEntity>(*entity))
            .find(|component| component.owner == rules.player_owner)
            .map(|component| component.team.clone())
    });
    let mut alive_player_units = 0i64;
    let mut alive_hostile_units = 0i64;
    world.for_each::<GameEntity>(|_entity, component| {
        if !component.alive || !component.mobile || !is_commandable_owner(&component.owner) {
            return;
        }
        if component.owner == rules.player_owner {
            alive_player_units += 1;
        }
        else if player_team.as_deref().is_none_or(|team| component.team != team) {
            alive_hostile_units += 1;
        }
    });
    let combat_event_count = world.resources.get::<CombatLog>().map_or(0, |log| log.events.len() as i64);
    let (grid_x, grid_y) = scene.image_to_grid(cursor_x, cursor_y);
    {
        let state = world.resources.get_mut::<Ra3State>().expect("RA3 状态资源");
        state.step = step;
        state.cursor_x = cursor_x;
        state.cursor_y = cursor_y;
        state.cell_x = grid_x.floor() as i64;
        state.cell_y = grid_y.floor() as i64;
        state.selected_entity = selected_entity;
        state.selected_indices = selected_indices;
        state.selected_count = selected_count;
        match selected {
            Some((index, ref type_name, health, world_x, world_y, world_z, terrain_z, angle, ref order, ref last_move)) => {
                state.selected_index = index;
                state.selected_type = type_name.clone();
                state.selected_health = health;
                state.selected_world_x = world_x;
                state.selected_world_y = world_y;
                state.selected_world_z = world_z;
                state.selected_terrain_z = terrain_z;
                state.selected_angle = angle;
                state.selected_order = order.clone();
                match last_move {
                    Some(summary) => {
                        state.selected_path_length = summary.path_length;
                        state.selected_path_waypoints = summary.waypoint_count as i64;
                        state.selected_goal_cell_x = i64::from(summary.goal_cell_x);
                        state.selected_goal_cell_y = i64::from(summary.goal_cell_y);
                        state.selected_path_blocked_cells = i64::from(summary.blocked_entered_cells);
                    }
                    None => {
                        state.selected_path_length = 0.0;
                        state.selected_path_waypoints = 0;
                        state.selected_goal_cell_x = -1;
                        state.selected_goal_cell_y = -1;
                        state.selected_path_blocked_cells = 0;
                    }
                }
            }
            None => {
                state.selected_index = -1;
                state.selected_type.clear();
                state.selected_health = 0;
                state.selected_world_x = 0.0;
                state.selected_world_y = 0.0;
                state.selected_world_z = 0.0;
                state.selected_terrain_z = 0.0;
                state.selected_angle = 0.0;
                state.selected_order.clear();
                state.selected_path_length = 0.0;
                state.selected_path_waypoints = 0;
                state.selected_goal_cell_x = -1;
                state.selected_goal_cell_y = -1;
                state.selected_path_blocked_cells = 0;
            }
        }
        state.last_command = last_command;
        state.player_owner = rules.player_owner.clone();
        state.pointer_over_ui = pointer_over_ui;
        state.exit_requested = request_exit;
        match selected_target {
            Some((index, health, alive)) => {
                state.selected_target_index = index;
                state.selected_target_health = health;
                state.selected_target_alive = alive;
            }
            None => {
                state.selected_target_index = -1;
                state.selected_target_health = 0;
                state.selected_target_alive = false;
            }
        }
        state.alive_player_units = alive_player_units;
        state.alive_hostile_units = alive_hostile_units;
        state.combat_event_count = combat_event_count;
    }
    if let Some(resource) = world.resources.get_mut::<SelectionRuntime>() {
        *resource = selection;
    }
    if request_exit {
        if let Some(mailbox) = world.resources.get_mut::<StepMailbox>() {
            mailbox.commands.push(RuntimeCommand::Exit { code: 0 });
        }
    }
}

/// 构造带场景、原型目录、实体组件和规则资源的 Sparkle 运行时，固定步长由调用方规格决定。
pub fn build_runtime_with_rules(
    scene: &Ra3Scene,
    catalog: &PrototypeCatalog,
    step_hz: u32,
    max_steps_per_frame: u32,
    mut rules: Ra3GameRules,
) -> Result<Runtime, HarnessError> {
    let mut runtime = Runtime::with_clock(step_hz, max_steps_per_frame).map_err(|error| HarnessError::Scenario(error.to_string()))?;
    let entity_map = spawn_gameplay_entities(runtime.world_mut(), scene, catalog).map_err(HarnessError::Scenario)?;
    rules.step_hz = step_hz;
    let state = Ra3State { player_owner: rules.player_owner.clone(), ..Ra3State::default() };
    runtime.world_mut().resources.insert(scene.clone());
    runtime.world_mut().resources.insert(catalog.clone());
    runtime.world_mut().resources.insert(rules);
    runtime.world_mut().resources.insert(AutoAcquireRule::default());
    runtime.world_mut().resources.insert(ProductionState::default());
    runtime.world_mut().resources.insert(entity_map);
    runtime.world_mut().resources.insert(state);
    runtime.world_mut().resources.insert(CombatLog::default());
    runtime.world_mut().resources.insert(SelectionRuntime::default());
    let viewport = VisualViewport::new(
        scene.map.width,
        scene.map.height,
        1.0,
        scene.map.width as f32,
        scene.map.height as f32,
    )
    .expect("scene map dimensions must be positive");
    runtime.world_mut().resources.insert(viewport);
    runtime.add_system_fn("ra3-scene", ra3_system);
    Ok(runtime)
}

/// 使用默认受控阵营构造运行时；移动速度、生命、武器与护甲全部来自原型目录。
pub fn build_runtime(
    scene: &Ra3Scene,
    catalog: &PrototypeCatalog,
    step_hz: u32,
    max_steps_per_frame: u32,
) -> Result<Runtime, HarnessError> {
    let rules = Ra3GameRules { player_owner: default_player_owner(scene), ..Ra3GameRules::default() };
    build_runtime_with_rules(scene, catalog, step_hz, max_steps_per_frame, rules)
}

/// 注册只读探针。
pub fn register_probes(inspectors: &mut Inspectors) {
    inspectors.insert("step", |world| ProbeValue::Int(state_of(world).step as i64));
    inspectors.insert("cursor_x", |world| ProbeValue::Float(f64::from(state_of(world).cursor_x)));
    inspectors.insert("cursor_y", |world| ProbeValue::Float(f64::from(state_of(world).cursor_y)));
    inspectors.insert("cell_x", |world| ProbeValue::Int(state_of(world).cell_x));
    inspectors.insert("cell_y", |world| ProbeValue::Int(state_of(world).cell_y));
    inspectors.insert("selected_index", |world| ProbeValue::Int(state_of(world).selected_index));
    inspectors.insert("selected_type", |world| ProbeValue::Text(state_of(world).selected_type));
    inspectors.insert("selected_health", |world| ProbeValue::Int(state_of(world).selected_health));
    inspectors.insert("selected_world_x", |world| ProbeValue::Float(f64::from(state_of(world).selected_world_x)));
    inspectors.insert("selected_world_y", |world| ProbeValue::Float(f64::from(state_of(world).selected_world_y)));
    inspectors.insert("selected_world_z", |world| ProbeValue::Float(f64::from(state_of(world).selected_world_z)));
    inspectors.insert("selected_terrain_z", |world| ProbeValue::Float(f64::from(state_of(world).selected_terrain_z)));
    inspectors.insert("selected_count", |world| ProbeValue::Int(state_of(world).selected_count));
    inspectors.insert("selected_angle", |world| ProbeValue::Float(f64::from(state_of(world).selected_angle)));
    inspectors.insert("selected_order", |world| ProbeValue::Text(state_of(world).selected_order));
    inspectors.insert("selected_path_length", |world| ProbeValue::Float(f64::from(state_of(world).selected_path_length)));
    inspectors.insert("selected_path_waypoints", |world| ProbeValue::Int(state_of(world).selected_path_waypoints));
    inspectors.insert("selected_goal_cell_x", |world| ProbeValue::Int(state_of(world).selected_goal_cell_x));
    inspectors.insert("selected_goal_cell_y", |world| ProbeValue::Int(state_of(world).selected_goal_cell_y));
    inspectors.insert("selected_path_blocked_cells", |world| ProbeValue::Int(state_of(world).selected_path_blocked_cells));
    inspectors.insert("last_command", |world| ProbeValue::Text(state_of(world).last_command));
    inspectors.insert("player_owner", |world| ProbeValue::Text(state_of(world).player_owner));
    inspectors.insert("pointer_over_ui", |world| ProbeValue::Bool(state_of(world).pointer_over_ui));
    inspectors.insert("exit_requested", |world| ProbeValue::Bool(state_of(world).exit_requested));
    inspectors.insert("selected_target_index", |world| ProbeValue::Int(state_of(world).selected_target_index));
    inspectors.insert("selected_target_health", |world| ProbeValue::Int(state_of(world).selected_target_health));
    inspectors.insert("selected_target_alive", |world| ProbeValue::Bool(state_of(world).selected_target_alive));
    inspectors.insert("alive_player_units", |world| ProbeValue::Int(state_of(world).alive_player_units));
    inspectors.insert("alive_hostile_units", |world| ProbeValue::Int(state_of(world).alive_hostile_units));
    inspectors.insert("combat_event_count", |world| ProbeValue::Int(state_of(world).combat_event_count));
}

/// 可交给统一 harness 入口执行的场景用例。
#[derive(Debug, Clone)]
pub struct Ra3AdapterScenario {
    spec: ScenarioSpec,
    scene: Ra3Scene,
    catalog: Option<PrototypeCatalog>,
    rules: Option<Ra3GameRules>,
    expectations: Vec<Expectation>,
}

impl Ra3AdapterScenario {
    /// 构造仿真用例；`steps` 为逻辑步数。
    pub fn simulation(case: &str, scene: Ra3Scene, steps: u64) -> Self {
        let mut spec = ScenarioSpec::new("ra3", case, TestMode::Sim);
        spec.plan = FramePlan::Steps(steps);
        Self { spec, scene, catalog: None, rules: None, expectations: Vec::new() }
    }

    /// 构造离屏 GPU 用例；`frames` 为视觉帧数。
    pub fn offscreen(case: &str, scene: Ra3Scene, frames: u64) -> Self {
        let mut spec = ScenarioSpec::new("ra3", case, TestMode::Offscreen);
        spec.plan = FramePlan::Frames((1..=frames.max(1)).collect());
        Self { spec, scene, catalog: None, rules: None, expectations: Vec::new() }
    }

    /// 指定场景消费的原型目录；未指定时 `build` 返回显式错误。
    pub fn with_catalog(mut self, catalog: PrototypeCatalog) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// 指定玩家控制的所有者；未指定时使用场景首个可指挥阵营。
    pub fn with_player_owner(mut self, player_owner: impl Into<String>) -> Self {
        let mut rules = self.rules.unwrap_or_default();
        rules.player_owner = player_owner.into();
        self.rules = Some(rules);
        self
    }

    /// 指定完整规则参数。
    pub fn with_rules(mut self, rules: Ra3GameRules) -> Self {
        self.rules = Some(rules);
        self
    }

    /// 注入按逻辑步记录的原始输入。
    pub fn with_inputs(mut self, inputs: Vec<(u64, sparkle_runtime::InputEventKind)>) -> Self {
        self.spec.inputs = inputs;
        self
    }

    /// 追加并保持期望。
    pub fn with_expectations(mut self, expectations: Vec<Expectation>) -> Self {
        self.expectations = expectations;
        self
    }

    /// 原场景引用。
    pub fn scene(&self) -> &Ra3Scene {
        &self.scene
    }
}

impl Scenario for Ra3AdapterScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        let Some(catalog) = &self.catalog else {
            return Err(HarnessError::Scenario("prototype.catalog_required".to_string()));
        };
        let rules = self.rules.clone().unwrap_or_else(|| Ra3GameRules {
            player_owner: default_player_owner(&self.scene),
            ..Ra3GameRules::default()
        });
        build_runtime_with_rules(&self.scene, catalog, self.spec.step_hz, self.spec.max_steps_per_frame, rules)
    }

    fn register_probes(&self, inspectors: &mut Inspectors) {
        register_probes(inspectors);
    }

    fn expectations(&self) -> Vec<Expectation> {
        self.expectations.clone()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { offscreen: true, ..Capabilities::default() }
    }

    fn offscreen_scene(&self, _frame: u64) -> Result<Option<OffscreenScene>, HarnessError> {
        self.scene.offscreen_scene().map(Some)
    }
}
