//! Red Alert 3 只读场景适配层：消费产品导出的场景 JSON，接入 Sparkle 固定步长运行时与无头 harness。
//!
//! 本层只维护输入、坐标、选择和退出状态，不另设计时器；暂停、单步、回放、输入注入与
//! 离屏取证全部使用 Sparkle 公共能力。场景 v2 保留对象真实高度与朝向，GPU 代理面片按
//! 真实高度决定深度顺序并按真实朝向旋转；原版模型网格、真实材质、真实 UI 与 DPI 仍未实现。

use sparkle_ecs::World;
use sparkle_harness::{
    Capabilities, Expectation, FramePlan, HarnessError, Inspectors, OffscreenScene, OffscreenVertex, ProbeValue, Scenario, ScenarioSpec,
    TestMode,
};
use sparkle_runtime::{
    InputSnapshot, KEY_ENTER, KEY_ESCAPE, Runtime, RuntimeCommand, StepContext, StepMailbox,
};

mod scene;
pub use scene::{MapExtent, Ra3Scene, SCENE_SCHEMA, SceneAxes, SceneObject};

pub mod gpu;
pub use gpu::{
    GPU_PROXY_SCHEMA, PROXY_COLOR, PROXY_FAR_DEPTH, PROXY_HALF_EXTENT, PROXY_NEAR_DEPTH, build_gpu_proxy_scene, proxy_depth,
    world_z_range,
};

/// 光标移动键码（PC 常见扫描码兼容值，仅作为输入注入的键位）。
pub const RA3_KEY_LEFT: u32 = 37;
/// 向上移动光标。
pub const RA3_KEY_UP: u32 = 38;
/// 向右移动光标。
pub const RA3_KEY_RIGHT: u32 = 39;
/// 向下移动光标。
pub const RA3_KEY_DOWN: u32 = 40;
/// 每次按住方向键移动的逻辑像素数（缩放 1 时与地图格同单位）。
pub const CURSOR_STEP: f32 = 1.0;
/// 拾取距离上限（图像格单位）。
pub const PICK_RADIUS: f32 = 1.5;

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
        let mut vertices = Vec::with_capacity(6 + self.objects.len() * 6);
        let background = [0.08, 0.10, 0.14, 1.0];
        let quad = |left: f32, top: f32, right: f32, bottom: f32, color: [f32; 4], out: &mut Vec<OffscreenVertex>| {
            out.push(OffscreenVertex::new([left, top], color));
            out.push(OffscreenVertex::new([right, top], color));
            out.push(OffscreenVertex::new([right, bottom], color));
            out.push(OffscreenVertex::new([left, top], color));
            out.push(OffscreenVertex::new([right, bottom], color));
            out.push(OffscreenVertex::new([left, bottom], color));
        };
        quad(0.0, 0.0, width as f32, height as f32, background, &mut vertices);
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
            quad(px - radius, py - radius, px + radius, py + radius, color, &mut vertices);
        }
        OffscreenScene::new(width, height, vertices).map_err(|error| HarnessError::Scenario(error.to_string()))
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
            exit_requested: false,
        }
    }
}

/// 读取当前状态副本，供探针和测试使用。
pub fn state_of(world: &World) -> Ra3State {
    world.resources.get::<Ra3State>().cloned().unwrap_or_default()
}

fn refresh_cursor(scene: &Ra3Scene, state: &mut Ra3State) {
    state.cursor_x = state.cursor_x.clamp(0.0, scene.map.width as f32);
    state.cursor_y = state.cursor_y.clamp(0.0, scene.map.height as f32);
    let (grid_x, grid_y) = scene.image_to_grid(state.cursor_x, state.cursor_y);
    state.cell_x = grid_x.floor() as i64;
    state.cell_y = grid_y.floor() as i64;
}

/// 固定步长系统：读取输入快照，更新光标与选择，并按需提交退出命令。
pub fn ra3_system(world: &mut World) {
    let snapshot = world.resources.get::<InputSnapshot>().cloned().unwrap_or_default();
    let scene = world.resources.get::<Ra3Scene>().cloned().expect("RA3 场景资源");
    let context = world.resources.get::<StepContext>().copied();
    let mut request_exit = false;
    {
        let state = world.resources.get_mut::<Ra3State>().expect("RA3 状态资源");
        state.step = context.map(|ctx| ctx.step).unwrap_or(state.step.saturating_add(1));
        let delta = CURSOR_STEP;
        if snapshot.is_held(RA3_KEY_LEFT) {
            state.cursor_x -= delta;
        }
        if snapshot.is_held(RA3_KEY_RIGHT) {
            state.cursor_x += delta;
        }
        if snapshot.is_held(RA3_KEY_UP) {
            state.cursor_y -= delta;
        }
        if snapshot.is_held(RA3_KEY_DOWN) {
            state.cursor_y += delta;
        }
        if snapshot.pointer_x.is_finite() && snapshot.pointer_y.is_finite() {
            state.cursor_x = snapshot.pointer_x;
            state.cursor_y = snapshot.pointer_y;
        }
        refresh_cursor(&scene, state);
        let select_pressed = snapshot.pressed.contains(&KEY_ENTER) || snapshot.pointer_down.contains(&0);
        if select_pressed {
            match scene.pick_at_image(state.cursor_x, state.cursor_y) {
                Some(index) => {
                    state.selected_index = index as i64;
                    state.selected_type = scene.objects[index].type_name.clone();
                }
                None => {
                    state.selected_index = -1;
                    state.selected_type.clear();
                }
            }
        }
        if snapshot.pressed.contains(&KEY_ESCAPE) {
            state.exit_requested = true;
            request_exit = true;
        }
    }
    if request_exit {
        if let Some(mailbox) = world.resources.get_mut::<StepMailbox>() {
            mailbox.commands.push(RuntimeCommand::Exit { code: 0 });
        }
    }
}

/// 构造带场景与状态资源的 Sparkle 运行时，固定步长由调用方规格决定。
pub fn build_runtime(scene: &Ra3Scene, step_hz: u32, max_steps_per_frame: u32) -> Result<Runtime, HarnessError> {
    let mut runtime = Runtime::with_clock(step_hz, max_steps_per_frame).map_err(|error| HarnessError::Scenario(error.to_string()))?;
    runtime.world_mut().resources.insert(scene.clone());
    runtime.world_mut().resources.insert(Ra3State::default());
    runtime.add_system_fn("ra3-scene", ra3_system);
    Ok(runtime)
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
    inspectors.insert("exit_requested", |world| ProbeValue::Bool(state_of(world).exit_requested));
}

/// 可交给统一 harness 入口执行的场景用例。
#[derive(Debug, Clone)]
pub struct Ra3AdapterScenario {
    spec: ScenarioSpec,
    scene: Ra3Scene,
    expectations: Vec<Expectation>,
}

impl Ra3AdapterScenario {
    /// 构造仿真用例；`steps` 为逻辑步数。
    pub fn simulation(case: &str, scene: Ra3Scene, steps: u64) -> Self {
        let mut spec = ScenarioSpec::new("ra3", case, TestMode::Sim);
        spec.plan = FramePlan::Steps(steps);
        Self { spec, scene, expectations: Vec::new() }
    }

    /// 构造离屏 GPU 用例；`frames` 为视觉帧数。
    pub fn offscreen(case: &str, scene: Ra3Scene, frames: u64) -> Self {
        let mut spec = ScenarioSpec::new("ra3", case, TestMode::Offscreen);
        spec.plan = FramePlan::Frames((1..=frames.max(1)).collect());
        Self { spec, scene, expectations: Vec::new() }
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
        build_runtime(&self.scene, self.spec.step_hz, self.spec.max_steps_per_frame)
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