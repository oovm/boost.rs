//! Red Alert 3 只读场景适配层：消费产品导出的场景 JSON，接入 Sparkle 固定步长运行时与无头 harness。
//!
//! 本层维护输入、坐标、选择、实体命令/移动/伤害与退出状态，不另设计时器；暂停、单步、回放、输入注入与
//! 离屏取证全部使用 Sparkle 公共能力。场景 v5 带对象真实高度、朝向、初始玩法属性、真实地形不可通行位图与真实高程，
//! ECS 实体持有运行时生命、命令、位置、地形高程与寻路路径；移动按真实位图寻路并沿路径推进，按真实高程更新 `world_z`，
//! 支持拖拽框选多单位并编队寻路。原版完整数值平衡、建筑占地碰撞、模型网格、材质与 UI 仍未实现。

use std::collections::BTreeSet;

use sparkle_ecs::{Entity, World};
use sparkle_harness::{
    Capabilities, Expectation, FramePlan, HarnessError, Inspectors, OffscreenQuad, OffscreenScene, ProbeValue, Scenario, ScenarioSpec, TestMode,
};
use sparkle_runtime::{InputSnapshot, KEY_ENTER, KEY_ESCAPE, Runtime, RuntimeCommand, StepContext, StepMailbox};

mod scene;
pub mod device;
pub use scene::{
    MapExtent, Ra3Scene, SCENE_SCHEMA, SCENE_SCHEMA_V1, SCENE_SCHEMA_V2, SCENE_SCHEMA_V3, SCENE_SCHEMA_V4, SceneAxes, SceneGameplay, SceneObject,
};

pub mod terrain;
pub use terrain::{ELEVATION_ENCODING, MAX_GOAL_ADJUST_RADIUS, MovePathError, PlannedPath, TERRAIN_ENCODING, TerrainGrid};

pub mod logic;
pub use logic::{
    DEFAULT_MOVE_SPEED_WORLD_PER_TICK, GameEntity, MOVE_ARRIVAL_EPSILON, MovePathSummary, Ra3EntityMap, Ra3GameRules, UnitOrder, apply_damage,
    default_player_owner, is_commandable_owner, is_mobile_type_name, spawn_gameplay_entities,
};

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
    drag_start_x: f32,
    drag_start_y: f32,
    drag_candidate: bool,
}

impl Default for SelectionRuntime {
    fn default() -> Self {
        Self { group: Vec::new(), pointer0_held: false, drag_start_x: 0.0, drag_start_y: 0.0, drag_candidate: false }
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
            component.world_z = z;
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
    sync_world_z(scene, component);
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

fn formation_candidates(terrain: &TerrainGrid, target_gx: f32, target_gy: f32) -> Vec<(u32, u32)> {
    let target_cell = (target_gx.floor() as u32, target_gy.floor() as u32);
    let min_x = target_cell.0.saturating_sub(MAX_GOAL_ADJUST_RADIUS);
    let max_x = target_cell.0.saturating_add(MAX_GOAL_ADJUST_RADIUS).min(terrain.width - 1);
    let min_y = target_cell.1.saturating_sub(MAX_GOAL_ADJUST_RADIUS);
    let max_y = target_cell.1.saturating_add(MAX_GOAL_ADJUST_RADIUS).min(terrain.height - 1);
    let mut candidates: Vec<(f32, u32, u32)> = Vec::new();
    for cell_y in min_y..=max_y {
        for cell_x in min_x..=max_x {
            if terrain.is_blocked_cell(cell_x, cell_y) {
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
    if commandable.len() == 1 {
        let (entity, start_x, start_y) = commandable[0];
        let planned = match terrain.plan_path(border, cell, (start_x, start_y), (target_world_x, target_world_y)) {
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
    let candidates = formation_candidates(terrain, target_gx, target_gy);
    let mut used: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut accepted = 0usize;
    let total = commandable.len();
    for (index, (entity, start_x, start_y)) in commandable.into_iter().enumerate() {
        let mut chosen: Option<PlannedPath> = None;
        if index == 0 && !terrain.is_blocked_cell(target_cell.0, target_cell.1) {
            if let Ok(planned) = terrain.plan_path(border, cell, (start_x, start_y), (target_world_x, target_world_y)) {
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
                if let Ok(planned) = terrain.plan_path(border, cell, (start_x, start_y), destination) {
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

/// 固定步长系统：读取输入快照，推进光标、选择、命令与实体移动，并按需提交退出命令。
pub fn ra3_system(world: &mut World) {
    let snapshot = world.resources.get::<InputSnapshot>().cloned().unwrap_or_default();
    let scene = world.resources.get::<Ra3Scene>().cloned().expect("RA3 场景资源");
    let rules = world.resources.get::<Ra3GameRules>().cloned().unwrap_or_default();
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
    if !pointer_over_ui && snapshot.pointer_down.contains(&2) {
        last_command = issue_move_order(world, &scene, &rules, &selection.group, cursor_x, cursor_y);
    }
    if snapshot.pressed.contains(&RA3_KEY_STOP) {
        last_command = issue_stop_order(world, &rules, &selection.group);
    }
    let request_exit = snapshot.pressed.contains(&KEY_ESCAPE);
    world.for_each_mut::<GameEntity>(|_entity, component| {
        component.tick(rules.move_speed_world_per_tick);
        if component.last_move.is_some() {
            sync_world_z(&scene, component);
        }
    });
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

/// 构造带场景、实体组件和规则资源的 Sparkle 运行时，固定步长由调用方规格决定。
pub fn build_runtime_with_rules(
    scene: &Ra3Scene,
    step_hz: u32,
    max_steps_per_frame: u32,
    rules: Ra3GameRules,
) -> Result<Runtime, HarnessError> {
    let mut runtime = Runtime::with_clock(step_hz, max_steps_per_frame).map_err(|error| HarnessError::Scenario(error.to_string()))?;
    let entity_map = spawn_gameplay_entities(runtime.world_mut(), scene);
    let state = Ra3State { player_owner: rules.player_owner.clone(), ..Ra3State::default() };
    runtime.world_mut().resources.insert(scene.clone());
    runtime.world_mut().resources.insert(rules);
    runtime.world_mut().resources.insert(entity_map);
    runtime.world_mut().resources.insert(state);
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

/// 使用默认规则构造运行时：受控阵营取场景中首个可指挥所有者，移动速度取默认常量。
pub fn build_runtime(scene: &Ra3Scene, step_hz: u32, max_steps_per_frame: u32) -> Result<Runtime, HarnessError> {
    let rules = Ra3GameRules { player_owner: default_player_owner(scene), ..Ra3GameRules::default() };
    build_runtime_with_rules(scene, step_hz, max_steps_per_frame, rules)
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
}

/// 可交给统一 harness 入口执行的场景用例。
#[derive(Debug, Clone)]
pub struct Ra3AdapterScenario {
    spec: ScenarioSpec,
    scene: Ra3Scene,
    rules: Option<Ra3GameRules>,
    expectations: Vec<Expectation>,
}

impl Ra3AdapterScenario {
    /// 构造仿真用例；`steps` 为逻辑步数。
    pub fn simulation(case: &str, scene: Ra3Scene, steps: u64) -> Self {
        let mut spec = ScenarioSpec::new("ra3", case, TestMode::Sim);
        spec.plan = FramePlan::Steps(steps);
        Self { spec, scene, rules: None, expectations: Vec::new() }
    }

    /// 构造离屏 GPU 用例；`frames` 为视觉帧数。
    pub fn offscreen(case: &str, scene: Ra3Scene, frames: u64) -> Self {
        let mut spec = ScenarioSpec::new("ra3", case, TestMode::Offscreen);
        spec.plan = FramePlan::Frames((1..=frames.max(1)).collect());
        Self { spec, scene, rules: None, expectations: Vec::new() }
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
        match &self.rules {
            Some(rules) => build_runtime_with_rules(&self.scene, self.spec.step_hz, self.spec.max_steps_per_frame, rules.clone()),
            None => build_runtime(&self.scene, self.spec.step_hz, self.spec.max_steps_per_frame),
        }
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
