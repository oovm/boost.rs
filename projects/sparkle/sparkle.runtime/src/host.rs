//! 无窗口宿主层：插件注册、按相位调度的 Rust 系统、2D 渲染准备与窗口泵适配。
//!
//! 本模块不依赖脚本 VM、GC、JIT 或任何窗口/GPU 实现；桌面入口必须在 Boost
//! `hardware.*`/UCF 上另行提供 `WindowPump2d` 后端。

use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    sync::{Arc, Mutex},
};

use sparkle_ecs::{Component, Entity, World};
use sparkle_input::{ButtonState, Input, Key, MouseBtn};
use sparkle_renderer::{Camera2d, DrawList, FrameCtx, UiRenderBatch, WindowPump2d};
use sparkle_types::Color;

use crate::{
    frame_loop::{FrameLoop, FrameLoopConfig},
    input::InputSnapshot,
    runtime::{Advance, FrameReport, Phase, Runtime, RuntimeError, StepTime},
};

/// Rust 原生游戏系统所属相位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RustPhase {
    /// 帧初：读输入快照、场景切换前置。
    PreUpdate,
    /// 固定步仿真（生产网络、战斗批处理）。
    FixedUpdate,
    /// 可变帧：输入解释、相机、动画表现。
    Update,
    /// 仿真收尾。
    LateUpdate,
    /// 从组件/资源生成绘制缓冲（不直接提交 GPU）。
    RenderPrepare,
    /// Widget 树与 HUD 批次准备。
    UiPrepare,
}

impl RustPhase {
    /// 每个逻辑步的 Rust 相位顺序。
    pub const SIM_ORDER: &'static [RustPhase] =
        &[Self::PreUpdate, Self::FixedUpdate, Self::Update, Self::LateUpdate];

    /// 每视觉帧的渲染相位顺序。
    pub const RENDER_ORDER: &'static [RustPhase] = &[Self::RenderPrepare, Self::UiPrepare];
}

/// 系统顺序与组件访问约束（组件逻辑名与脚本域共用命名空间）。
#[derive(Debug, Clone, Default)]
pub struct SystemOrder {
    /// 须排在目标之前（可写 `native/foo` 或脚本 `{mod}/{name}`）。
    pub before: Vec<&'static str>,
    /// 须排在目标之后。
    pub after: Vec<&'static str>,
    /// 只读触及的组件逻辑名。
    pub reads: Vec<&'static str>,
    /// 可写触及的组件逻辑名。
    pub writes: Vec<&'static str>,
}

/// 单相位内共享的结构变更队列，相位末统一提交。
#[derive(Default)]
pub struct RustCommands {
    pending: Vec<Box<dyn FnOnce(&mut World) + Send>>,
}

impl RustCommands {
    /// 空队列。
    pub fn new() -> Self {
        Self::default()
    }

    /// 是否尚无排队命令。
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// 排队销毁实体。
    pub fn despawn(&mut self, entity: Entity) {
        self.pending.push(Box::new(move |world| {
            world.despawn(entity);
        }));
    }

    /// 排队生成仅含单个组件 `T` 的实体。
    pub fn spawn<T: Component>(&mut self, value: T) {
        self.pending.push(Box::new(move |world| {
            let _ = world.spawn(value);
        }));
    }

    /// 排队插入或覆盖组件。
    pub fn insert<T: Component>(&mut self, entity: Entity, value: T) {
        self.pending.push(Box::new(move |world| {
            world.insert(entity, value);
        }));
    }

    /// 按登记顺序提交全部排队命令。
    pub fn apply(&mut self, world: &mut World) {
        let pending = std::mem::take(&mut self.pending);
        for command in pending {
            command(world);
        }
    }
}

/// Rust 原生系统的单步执行上下文。
pub struct SystemContext<'a> {
    /// 本仿真步时长（秒）。
    pub dt: f32,
    /// 本步输入快照（与 `world` 可并存）。
    pub input: Input,
    /// 帧缓冲宽（物理像素）。
    pub screen_w: f32,
    /// 帧缓冲高（物理像素）。
    pub screen_h: f32,
    /// 窗口 DPI 缩放。
    pub dpi_scale: f32,
    /// 权威 ECS 世界。
    pub world: &'a mut World,
    /// 本相位共享的结构变更队列。
    pub commands: &'a mut RustCommands,
}

impl<'a> SystemContext<'a> {
    /// 从帧快照与命令队列构造上下文。
    pub fn from_snapshot(world: &'a mut World, commands: &'a mut RustCommands, snapshot: &FrameSnapshot) -> Self {
        Self {
            dt: snapshot.dt,
            input: snapshot.input.clone(),
            screen_w: snapshot.screen_w,
            screen_h: snapshot.screen_h,
            dpi_scale: snapshot.dpi_scale,
            world,
            commands,
        }
    }
}

/// 每帧写入 `World` 资源的帧快照（不含生命周期引用）。
#[derive(Debug, Clone)]
pub struct FrameSnapshot {
    /// 本仿真步 `dt`（秒；固定步时为固定值）。
    pub dt: f32,
    /// 本仿真步 `dt`（整数纳秒，与运行时逻辑步同源）。
    pub dt_ns: u64,
    /// 物理像素宽（与 `Input::mouse_pos` 同空间）。
    pub screen_w: f32,
    /// 物理像素高。
    pub screen_h: f32,
    /// 窗口 DPI 缩放。
    pub dpi_scale: f32,
    /// 本帧输入快照是否由宿主窗口/无头帧上下文直接提供。
    /// 为 false 时（核心直驱路径）由运行时按逻辑步输入快照构造。
    pub input_from_host: bool,
    /// 本帧输入快照。
    pub input: Input,
}

impl FrameSnapshot {
    /// 构造空输入、零尺寸与零步长的默认快照。
    pub fn empty() -> Self {
        Self {
            dt: 0.0,
            dt_ns: 0,
            screen_w: 0.0,
            screen_h: 0.0,
            dpi_scale: 1.0,
            input_from_host: false,
            input: Input::default(),
        }
    }
}

fn mouse_button(code: u8) -> Option<MouseBtn> {
    match code {
        0 => Some(MouseBtn::Left),
        1 => Some(MouseBtn::Right),
        2 => Some(MouseBtn::Middle),
        _ => None,
    }
}

/// 把运行时按步输入快照转换为产品框架使用的帧输入对象。
fn bridge_runtime_input(snapshot: &InputSnapshot) -> Input {    let pressed_keys: Vec<Key> = snapshot.pressed.iter().filter_map(|code| Key::from_code(*code as u16)).collect();
    let released_keys: Vec<Key> = snapshot.released.iter().filter_map(|code| Key::from_code(*code as u16)).collect();
    let held_keys: Vec<Key> = snapshot.held.iter().filter_map(|code| Key::from_code(*code as u16)).collect();
    let mut input = Input::default();

    for key in held_keys.iter().filter(|key| !pressed_keys.contains(key)) {
        input.on_key(*key, ButtonState::Pressed);
    }
    for key in released_keys.iter().filter(|key| !pressed_keys.contains(key)) {
        input.on_key(*key, ButtonState::Pressed);
    }
    for code in snapshot.pointer_down.iter().filter(|code| !snapshot.pointer_pressed.contains(code)) {
        if let Some(button) = mouse_button(*code) {
            input.on_mouse_button(button, ButtonState::Pressed);
        }
    }
    for code in snapshot.pointer_released.iter().filter(|code| !snapshot.pointer_pressed.contains(code)) {
        if let Some(button) = mouse_button(*code) {
            input.on_mouse_button(button, ButtonState::Pressed);
        }
    }
    input.begin_frame();
    for key in &pressed_keys {
        input.on_key(*key, ButtonState::Pressed);
    }
    for key in &released_keys {
        input.on_key(*key, ButtonState::Released);
    }
    for code in &snapshot.pointer_pressed {
        if let Some(button) = mouse_button(*code) {
            input.on_mouse_button(button, ButtonState::Pressed);
        }
    }
    for code in &snapshot.pointer_released {
        if let Some(button) = mouse_button(*code) {
            input.on_mouse_button(button, ButtonState::Released);
        }
    }
    input.on_cursor(snapshot.pointer_x, snapshot.pointer_y);
    input
}

/// 合并窗口输入：零步视觉帧的边沿、滚轮、鼠标增量与文本保留到下一个有效逻辑步，
/// 同一视觉帧的多个逻辑子步只让第一个子步看到瞬时沿。
fn merge_host_input(pending: &mut Option<Input>, frame_input: &Input) -> Input {
    let Some(acc) = pending.as_mut() else {
        return frame_input.clone();
    };
    for key in frame_input.keys_pressed() {
        acc.on_key(key, ButtonState::Pressed);
    }
    for key in frame_input.keys_released() {
        acc.on_key(key, ButtonState::Released);
    }
    for button in frame_input.mouse_buttons_pressed() {
        acc.on_mouse_button(button, ButtonState::Pressed);
    }
    for button in frame_input.mouse_buttons_released() {
        acc.on_mouse_button(button, ButtonState::Released);
    }
    acc.on_cursor(frame_input.mouse_pos().0, frame_input.mouse_pos().1);
    let (dx, dy) = frame_input.mouse_delta();
    if dx != 0.0 || dy != 0.0 {
        acc.on_mouse_delta(dx, dy);
    }
    if frame_input.wheel() != 0.0 {
        acc.on_wheel(frame_input.wheel());
    }
    if !frame_input.text().is_empty() {
        acc.on_text(frame_input.text());
    }
    *acc.gamepad_mut() = frame_input.gamepad().clone();
    acc.on_ime_preedit(frame_input.composition(), frame_input.composition_cursor());
    acc.clone()
}

/// 进程退出请求（游戏系统写入，窗口泵在 `should_exit` 读取）。
#[derive(Debug, Default, Clone, Copy)]
pub struct AppExit {
    /// 为 true 时窗口泵应结束。
    pub requested: bool,
}

impl AppExit {
    /// 标记请求退出。
    pub fn request(&mut self) {
        self.requested = true;
    }
}

/// 运行时最后一次不可恢复失败的稳定诊断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeFailure {
    /// 稳定错误码。
    pub code: String,
    /// 面向日志和诊断面板的错误文本。
    pub message: String,
}

/// 操作系统光标可见性。
#[derive(Debug, Clone, Copy)]
pub struct OsCursorVisible(
    /// `true` = 显示 OS 光标。
    pub bool,
);

impl Default for OsCursorVisible {
    fn default() -> Self {
        Self(true)
    }
}

/// 窗口泵指针抓取偏好。
#[derive(Debug, Default, Clone, Copy)]
pub struct CursorGrabPref(
    /// `true` = 请求指针锁定。
    pub bool,
);

/// 由游戏/渲染系统填充的 2D 绘制缓冲。
#[derive(Default)]
pub struct DrawBuffer2d {
    /// 整帧 `DrawList`；窗口泵取走后置 `None`。
    pub list: Option<DrawList>,
}

/// 由游戏/UI 系统填充的 HUD 批次。
#[derive(Default)]
pub struct UiBuffer2d {
    /// 本帧 UI 批次；窗口泵取走后置 `None`。
    pub batch: Option<UiRenderBatch>,
}

/// 本帧绘制上下文（从帧快照整理，不含输入生命周期）。
#[derive(Debug, Clone, Copy)]
pub struct RenderFrame2d {
    /// 物理像素宽。
    pub screen_w: f32,
    /// 物理像素高。
    pub screen_h: f32,
    /// 本帧清屏色（通常来自 `DrawList::clear`）。
    pub clear: Color,
}

/// 一个 2D 绘制系统。
pub trait RenderSystem2d: Send {
    /// 调试/日志用短名。
    fn name(&self) -> &str {
        "render"
    }

    /// 把本系统可见的状态写入 `draw`。
    fn draw(&mut self, world: &mut World, frame: &RenderFrame2d, draw: &mut DrawList);
}

struct FnRender2d<F> {
    name: &'static str,
    f: F,
}

impl<F> RenderSystem2d for FnRender2d<F>
where
    F: FnMut(&mut World, &RenderFrame2d, &mut DrawList) + Send,
{
    fn name(&self) -> &str {
        self.name
    }

    fn draw(&mut self, world: &mut World, frame: &RenderFrame2d, draw: &mut DrawList) {
        (self.f)(world, frame, draw);
    }
}

/// 有序 2D 绘制系统表。
#[derive(Default)]
pub struct RenderSchedule2d {
    systems: Vec<Box<dyn RenderSystem2d>>,
}

impl RenderSchedule2d {
    /// 空调度。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加绘制系统（登记顺序即执行顺序）。
    pub fn add_system(&mut self, system: impl RenderSystem2d + 'static) -> &mut Self {
        self.systems.push(Box::new(system));
        self
    }

    /// 以命名闭包追加绘制系统。
    pub fn add_fn(
        &mut self,
        name: &'static str,
        f: impl FnMut(&mut World, &RenderFrame2d, &mut DrawList) + Send + 'static,
    ) -> &mut Self {
        self.add_system(FnRender2d { name, f })
    }

    /// 是否尚未登记任何系统。
    pub fn is_empty(&self) -> bool {
        self.systems.is_empty()
    }

    /// 已登记系统数。
    pub fn len(&self) -> usize {
        self.systems.len()
    }

    /// 按登记顺序绘制到同一张 `DrawList`。
    pub fn draw(&mut self, world: &mut World, frame: &RenderFrame2d, draw: &mut DrawList) {
        for system in &mut self.systems {
            system.draw(world, frame, draw);
        }
    }
}

struct SystemEntry {
    name: &'static str,
    order: SystemOrder,
    func: Box<dyn FnMut(&mut SystemContext<'_>) + Send>,
}

#[derive(Default)]
struct PhaseSchedule {
    entries: Vec<SystemEntry>,
}

impl PhaseSchedule {
    fn add(
        &mut self,
        name: &'static str,
        order: SystemOrder,
        func: impl FnMut(&mut SystemContext<'_>) + Send + 'static,
    ) {
        self.entries.push(SystemEntry { name, order, func: Box::new(func) });
    }

    fn ordered_indices(&self) -> Vec<usize> {
        let count = self.entries.len();
        let mut by_name = HashMap::new();
        for (index, entry) in self.entries.iter().enumerate() {
            by_name.insert(entry.name, index);
        }
        let resolve = |target: &str| -> Option<usize> {
            by_name
                .get(target)
                .copied()
                .or_else(|| target.strip_prefix("native/").and_then(|name| by_name.get(name).copied()))
        };
        let mut edges: HashSet<(usize, usize)> = HashSet::new();
        for (index, entry) in self.entries.iter().enumerate() {
            for target in &entry.order.after {
                if let Some(other) = resolve(target) {
                    if other != index {
                        edges.insert((other, index));
                    }
                }
            }
            for target in &entry.order.before {
                if let Some(other) = resolve(target) {
                    if other != index {
                        edges.insert((index, other));
                    }
                }
            }
        }
        let mut indegree = vec![0usize; count];
        let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); count];
        for &(from, to) in &edges {
            indegree[to] += 1;
            outgoing[from].push(to);
        }
        for list in &mut outgoing {
            list.sort_unstable();
        }
        let mut ready: BinaryHeap<Reverse<usize>> =
            (0..count).filter(|&index| indegree[index] == 0).map(Reverse).collect();
        let mut order = Vec::with_capacity(count);
        while let Some(Reverse(index)) = ready.pop() {
            order.push(index);
            for &next in &outgoing[index] {
                indegree[next] -= 1;
                if indegree[next] == 0 {
                    ready.push(Reverse(next));
                }
            }
        }
        if order.len() != count {
            // 环依赖不阻塞运行时：未排出的系统按登记顺序追加，保持确定性。
            for index in 0..count {
                if !order.contains(&index) {
                    order.push(index);
                }
            }
        }
        order
    }

    fn run(&mut self, world: &mut World, snapshot: &FrameSnapshot) {
        let order = self.ordered_indices();
        let mut commands = RustCommands::new();
        for index in order {
            let entry = &mut self.entries[index];
            let mut ctx = SystemContext::from_snapshot(world, &mut commands, snapshot);
            (entry.func)(&mut ctx);
        }
        commands.apply(world);
    }
}

/// 可注册到 [`SparkRuntime`] 的原生玩法插件。
pub trait NativeGamePlugin {
    /// 向运行时登记资源、Rust 系统、渲染相位。
    fn build(&self, runtime: &mut SparkRuntime);
}

struct HostSchedules {
    phases: HashMap<RustPhase, PhaseSchedule>,
}

impl Default for HostSchedules {
    fn default() -> Self {
        Self { phases: HashMap::new() }
    }
}

impl HostSchedules {
    fn phase_mut(&mut self, phase: RustPhase) -> &mut PhaseSchedule {
        self.phases.entry(phase).or_default()
    }

    fn run_phase(&mut self, phase: RustPhase, world: &mut World, snapshot: &FrameSnapshot) {
        if let Some(schedule) = self.phases.get_mut(&phase) {
            schedule.run(world, snapshot);
        }
    }
}

/// 「原生」：`SparkRuntime` 是无脚本 VM/GC/JIT 依赖的宿主运行时。
pub struct SparkRuntime {
    core: Runtime,
    schedules: Arc<Mutex<HostSchedules>>,
    renderer: RenderSchedule2d,
    loop_config: FrameLoopConfig,
    host_exit: bool,
    cursor_grab: bool,
    failure: Option<RuntimeFailure>,
    /// 零步视觉帧保留的窗口输入，供下一个有效逻辑步消费。
    pending_host_input: Option<Input>,
}

impl Default for SparkRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl SparkRuntime {
    /// 构造运行时，并安装 `AppExit`、`DrawBuffer2d`、`UiBuffer2d` 资源。
    pub fn new() -> Self {
        let loop_config = FrameLoopConfig::default();
        let mut core = Runtime::with_loop_config(loop_config.clone()).expect("默认时钟有效");
        core.world_mut().resources.insert(AppExit::default());
        core.world_mut().resources.insert(DrawBuffer2d::default());
        core.world_mut().resources.insert(UiBuffer2d::default());
        let schedules = Arc::new(Mutex::new(HostSchedules::default()));
        let adapter = Arc::clone(&schedules);
        core.add_system_fn("sparkle_host_native_phases", move |world| {
            let mut snapshot = world.resources.get::<FrameSnapshot>().cloned().unwrap_or_else(FrameSnapshot::empty);
            if let Some(step_time) = world.resources.get::<StepTime>().copied() {
                snapshot.dt = step_time.dt;
                snapshot.dt_ns = step_time.dt_ns;
            }
            if !snapshot.input_from_host {
                let runtime_input = world.resources.get::<InputSnapshot>().cloned().unwrap_or_default();
                snapshot.input = bridge_runtime_input(&runtime_input);
            }
            world.resources.insert(snapshot.clone());
            let mut guard = match adapter.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            for phase in RustPhase::SIM_ORDER {
                guard.run_phase(*phase, world, &snapshot);
            }
        });
        Self {
            core,
            schedules,
            renderer: RenderSchedule2d::new(),
            loop_config,
            host_exit: false,
            cursor_grab: false,
            failure: None,
            pending_host_input: None,
        }
    }

    /// 设置帧循环配置并返回自身（启动前调用；时钟与运行时共用同一份配置）。
    pub fn with_loop_config(mut self, config: FrameLoopConfig) -> Self {
        self.loop_config = config.clone();
        self.core.clock_mut().replace_config(&config);
        self
    }

    /// 当前帧循环配置。
    pub fn loop_config(&self) -> &FrameLoopConfig {
        &self.loop_config
    }

    /// 只读访问唯一运行时核心。
    pub fn core_runtime(&self) -> &Runtime {
        &self.core
    }

    /// 可变访问唯一运行时核心（输入排程与宿主配置用）。
    pub fn core_runtime_mut(&mut self) -> &mut Runtime {
        &mut self.core
    }

    /// 取出内部唯一 [`Runtime`] 核心供 Harness 无头驱动直接推进。
    ///
    /// 已登记的原生相位适配器随核心保留；窗口渲染表被丢弃。
    pub fn into_core_runtime(self) -> Runtime {
        self.core
    }

    /// 只读访问权威 ECS 世界。
    pub fn world(&self) -> &World {
        self.core.world()
    }

    /// 可变访问权威 ECS 世界（装配期使用；运行期优先走系统）。
    pub fn world_mut(&mut self) -> &mut World {
        self.core.world_mut()
    }

    /// 插入资源。
    pub fn insert_resource<T: Send + Sync + 'static>(&mut self, value: T) -> &mut Self {
        self.core.world_mut().resources.insert(value);
        self
    }

    /// 登记原生插件。
    pub fn register_native<P: NativeGamePlugin + ?Sized>(&mut self, plugin: &P) -> &mut Self {
        plugin.build(self);
        self
    }

    /// 向 Rust 相位追加 `&mut World` 闭包系统。
    pub fn add_system(
        &mut self,
        phase: RustPhase,
        name: &'static str,
        mut f: impl FnMut(&mut World) + Send + 'static,
    ) -> &mut Self {
        self.add_system_ctx(phase, name, move |ctx| f(ctx.world))
    }

    /// 向 Rust 相位追加基于 [`SystemContext`] 的系统。
    pub fn add_system_ctx(
        &mut self,
        phase: RustPhase,
        name: &'static str,
        f: impl FnMut(&mut SystemContext<'_>) + Send + 'static,
    ) -> &mut Self {
        self.add_system_ctx_with_order(phase, name, SystemOrder::default(), f)
    }

    /// 向 Rust 相位追加带顺序约束的 [`SystemContext`] 系统。
    pub fn add_system_ctx_with_order(
        &mut self,
        phase: RustPhase,
        name: &'static str,
        order: SystemOrder,
        f: impl FnMut(&mut SystemContext<'_>) + Send + 'static,
    ) -> &mut Self {
        self.schedules
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .phase_mut(phase)
            .add(name, order, f);
        self
    }

    /// 可变访问 2D 渲染系统表。
    pub fn renderer_mut(&mut self) -> &mut RenderSchedule2d {
        &mut self.renderer
    }

    /// 向 2D 渲染准备相位追加绘制系统。
    pub fn add_render_fn(
        &mut self,
        name: &'static str,
        f: impl FnMut(&mut World, &RenderFrame2d, &mut DrawList) + Send + 'static,
    ) -> &mut Self {
        self.renderer.add_fn(name, f);
        self
    }

    /// 写入本步帧快照（运行时系统与渲染读取的唯一帧上下文）。
    fn insert_frame_snapshot(&mut self, dt: f32, dt_ns: u64, frame: &FrameCtx<'_>, input: Input) {
        self.core.world_mut().resources.insert(FrameSnapshot {
            dt,
            dt_ns,
            screen_w: frame.screen_w,
            screen_h: frame.screen_h,
            dpi_scale: frame.dpi_scale,
            input_from_host: true,
            input,
        });
    }

    /// 通过唯一 [`Runtime`] 内核推进一个视觉帧，返回共享帧报告。
    ///
    /// 每个逻辑步的 `Input` 后写入该步的 `FrameSnapshot`，`FrameEnd` 后恢复为整帧
    /// 原始快照供渲染读取；所有仿真系统都经 `Runtime::Systems` 相位调用。
    pub fn advance_frame(&mut self, frame: &FrameCtx<'_>) -> Result<FrameReport, RuntimeError> {
        let info = self.core.begin_frame(frame.dt_ns)?;
        let hard_paused = self.core.clock().paused() || self.core.clock().time_scale() == 0.0;
        let step_input = if hard_paused {
            // 暂停/时间缩放为零时丢弃未消费的旧事件，恢复后不得重放。
            self.pending_host_input = None;
            frame.input.clone()
        }
        else {
            let merged = merge_host_input(&mut self.pending_host_input, frame.input);
            if info.planned_steps == 0 {
                // 零步视觉帧（例如 144Hz 下尚未积累到一个逻辑步）：保留边沿与瞬时输入。
                self.pending_host_input = Some(merged.clone());
            }
            else {
                self.pending_host_input = None;
            }
            merged
        };
        let mut held_only = step_input.clone();
        held_only.begin_frame();
        let mut step_index = 0u32;
        self.insert_frame_snapshot(frame.dt, frame.dt_ns, frame, frame.input.clone());
        loop {
            match self.core.run_next_phase() {
                Advance::Phase { phase: Phase::Input, .. } => {
                    let dt = self.core.clock().step_seconds();
                    let dt_ns = self.core.clock().step_nanos();
                    let input = if step_index == 0 { step_input.clone() } else { held_only.clone() };
                    step_index = step_index.saturating_add(1);
                    self.insert_frame_snapshot(dt, dt_ns, frame, input);
                }
                Advance::Phase { phase: Phase::FrameEnd, .. } => {
                    self.insert_frame_snapshot(frame.dt, frame.dt_ns, frame, frame.input.clone());
                }
                Advance::FrameComplete { committed_steps, .. } => {
                    self.core.clock_mut().record_committed_steps(committed_steps);
                    let report = self.core.clock().last_report();
                    self.core.world_mut().resources.insert(report);
                    return Ok(report);
                }
                Advance::Failed { message, .. } => return Err(RuntimeError::Failed(message)),
                Advance::Idle => return Err(RuntimeError::NoPendingFrame),
                Advance::Phase { .. } => {}
            }
        }
    }

    /// 兼容旧调用：经唯一内核推进一个逻辑子步（记录失败而非绕过内核）。
    pub fn tick_sim(&mut self, frame: &FrameCtx<'_>) {
        if let Err(error) = self.advance_frame(frame) {
            self.record_failure("RUNTIME_STEP_FAILED", error.to_string());
        }
    }

    /// 视觉帧末尾：刷新帧快照，供下一帧的渲染与只读访问使用。
    pub fn tick_frame_end(&mut self, frame: &FrameCtx<'_>) {
        self.insert_frame_snapshot(frame.dt, frame.dt_ns, frame, frame.input.clone());
    }

    /// 渲染 2D 世界层：运行渲染相位，取出 `DrawBuffer2d` 或执行 `RenderSchedule2d`。
    pub fn render_world(&mut self, draw: &mut DrawList) {
        let snapshot = self
            .core
            .world()
            .resources
            .get::<FrameSnapshot>()
            .cloned()
            .unwrap_or_else(FrameSnapshot::empty);
        {
            let mut schedules = self.schedules.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let world = self.core.world_mut();
            for phase in RustPhase::RENDER_ORDER {
                schedules.run_phase(*phase, world, &snapshot);
            }
        }

        if let Some(buffer) = self.core.world_mut().resources.get_mut::<DrawBuffer2d>() {
            if let Some(list) = buffer.list.take() {
                *draw = list;
                return;
            }
        }
        if let Some(camera) = self.core.world().resources.get::<Camera2d>().copied() {
            draw.set_camera(camera);
        }
        if !self.renderer.is_empty() {
            let frame = RenderFrame2d { screen_w: snapshot.screen_w, screen_h: snapshot.screen_h, clear: draw.clear };
            self.renderer.draw(self.core.world_mut(), &frame, draw);
        }
    }

    /// 渲染 UI 层：取出 `UiBuffer2d` 批次。
    pub fn render_ui(&mut self, ui: &mut UiRenderBatch) {
        if let Some(buffer) = self.core.world_mut().resources.get_mut::<UiBuffer2d>() {
            if let Some(batch) = buffer.batch.take() {
                *ui = batch;
            }
        }
    }

    /// 记录宿主无法向 `WindowPump2d` 返回的运行时失败，并请求退出。
    pub fn record_failure(&mut self, code: impl Into<String>, message: impl Into<String>) {
        let code = code.into();
        let message = message.into();
        self.failure = Some(RuntimeFailure { code: code.clone(), message });
        if let Some(exit) = self.core.world_mut().resources.get_mut::<AppExit>() {
            exit.request();
        }
        self.host_exit = true;
    }

    /// 最近一次运行时失败诊断。
    pub fn last_failure(&self) -> Option<&RuntimeFailure> {
        self.failure.as_ref()
    }

    /// 是否请求退出。
    pub fn should_exit(&self) -> bool {
        self.host_exit || self.core.world().resources.get::<AppExit>().is_some_and(|exit| exit.requested)
    }

    /// 请求退出。
    pub fn request_exit(&mut self) {
        if let Some(exit) = self.core.world_mut().resources.get_mut::<AppExit>() {
            exit.request();
        }
        self.host_exit = true;
    }

    /// 操作系统光标是否可见。
    pub fn cursor_visible(&self) -> bool {
        self.core.world().resources.get::<OsCursorVisible>().map(|visible| visible.0).unwrap_or(true)
    }

    /// 是否抓取指针。
    pub fn cursor_grab(&self) -> bool {
        if let Some(preference) = self.core.world().resources.get::<CursorGrabPref>() {
            return preference.0;
        }
        self.cursor_grab
    }

    /// 设置指针抓取偏好。
    pub fn set_cursor_grab(&mut self, grab: bool) -> &mut Self {
        self.cursor_grab = grab;
        self
    }

    /// 收成 [`RuntimeHost2d`]，供无窗口驱动或后续窗口泵使用。
    pub fn into_host(self) -> RuntimeHost2d {
        let loop_config = self.loop_config.clone();
        RuntimeHost2d::new(self, loop_config)
    }
}

/// 持有 [`SparkRuntime`] 的 2D 窗口泵适配器；窗口与无头宿主共用运行时内部时钟。
pub struct RuntimeHost2d {
    /// 权威运行时（其内部 [`Runtime`] 内核持有唯一帧循环）。
    pub runtime: SparkRuntime,
}

impl RuntimeHost2d {
    /// 用帧循环配置包装运行时；配置写入运行时内部唯一内核。
    pub fn new(mut runtime: SparkRuntime, loop_config: FrameLoopConfig) -> Self {
        runtime.loop_config = loop_config.clone();
        runtime.core_runtime_mut().clock_mut().replace_config(&loop_config);
        Self { runtime }
    }

    /// 只读访问运行时内核的帧编排器。
    pub fn frame_loop(&self) -> &FrameLoop {
        self.runtime.core_runtime().clock()
    }

    /// 可变访问运行时内核的帧编排器。
    pub fn frame_loop_mut(&mut self) -> &mut FrameLoop {
        self.runtime.core_runtime_mut().clock_mut()
    }
}

impl WindowPump2d for RuntimeHost2d {
    fn simulate(&mut self, frame: &FrameCtx<'_>) {
        if let Err(error) = self.runtime.advance_frame(frame) {
            self.runtime.record_failure("RUNTIME_STEP_FAILED", error.to_string());
        }
    }

    fn present_world(&mut self, draw: &mut DrawList) {
        self.runtime.render_world(draw);
    }

    fn present_ui(&mut self, ui: &mut UiRenderBatch) {
        self.runtime.render_ui(ui);
    }

    fn should_exit(&self) -> bool {
        self.runtime.should_exit()
    }

    fn cursor_visible(&self) -> bool {
        self.runtime.cursor_visible()
    }

    fn cursor_grab(&self) -> bool {
        self.runtime.cursor_grab()
    }
}


