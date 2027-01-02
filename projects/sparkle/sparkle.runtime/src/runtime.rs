//! 运行时：唯一时钟、相位管线、输入交付、脚本事件、命令提交与帧末刷新。

use std::{collections::VecDeque, fmt};

use sparkle_ecs::{Schedule, System, World};

use crate::{
    frame_loop::{FrameLoop, FrameLoopConfig, StepMode},
    input::{InputError, InputEventKind, InputQueue, InputSnapshot, InputState, KeyCode, ScheduledInput},
    time::{DropPolicy, FixedClock, FixedClockError},
};

/// 默认逻辑步频（Hz）。
pub const DEFAULT_STEP_HZ: u32 = 60;
/// 默认每帧最大追帧步数。
pub const DEFAULT_MAX_STEPS_PER_FRAME: u32 = 8;

/// 运行时相位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// 步前交付输入并生成沿快照。
    Input,
    /// 运行 ECS 系统。
    Systems,
    /// 处理脚本事件。
    ScriptEvents,
    /// 提交本步命令并提交逻辑步。
    CommandCommit,
    /// 视觉帧末：提交场景命令并刷新脚本查询（零步帧也会执行）。
    FrameEnd,
    /// 绘制准备（不创建窗口，不提交 GPU）。
    DrawPrepare,
}

impl Phase {
    /// 稳定字符串名称。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Systems => "systems",
            Self::ScriptEvents => "script_events",
            Self::CommandCommit => "command_commit",
            Self::FrameEnd => "frame_end",
            Self::DrawPrepare => "draw_prepare",
        }
    }

    /// 是否为某个逻辑步内的相位。
    pub const fn is_step_phase(self) -> bool {
        matches!(self, Self::Input | Self::Systems | Self::ScriptEvents | Self::CommandCommit)
    }
}

/// 产品命令：只能在 [`Phase::CommandCommit`] 生效。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeCommand {
    /// 请求退出运行时。
    Exit {
        /// 退出码。
        code: i32,
    },
    /// 产品自定义命令。
    Custom {
        /// 命令名。
        name: String,
        /// 命令负载。
        payload: String,
    },
}

impl RuntimeCommand {
    /// 稳定命令标签，用于观测与报告。
    pub fn label(&self) -> String {
        match self {
            Self::Exit { code } => format!("exit:{code}"),
            Self::Custom { name, payload } if payload.is_empty() => format!("custom:{name}"),
            Self::Custom { name, payload } => format!("custom:{name}={payload}"),
        }
    }
}

/// 脚本事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptEvent {
    /// 事件名。
    pub name: String,
    /// 事件负载。
    pub payload: String,
}

impl ScriptEvent {
    /// 构造脚本事件。
    pub fn new(name: impl Into<String>, payload: impl Into<String>) -> Self {
        Self { name: name.into(), payload: payload.into() }
    }
}

/// 本步系统与脚本可写入的邮箱；在 `ScriptEvents` 处理事件、在 `CommandCommit` 提交命令。
#[derive(Debug, Clone, Default)]
pub struct StepMailbox {
    /// 本步要处理的脚本事件。
    pub script_events: Vec<ScriptEvent>,
    /// 本步要提交的产品命令。
    pub commands: Vec<RuntimeCommand>,
}

/// 当前逻辑步上下文资源，在 `Input` 相位写入 `World`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepContext {
    /// 视觉帧序号（1 起始）。
    pub frame: u64,
    /// 逻辑步序号（1 起始）。
    pub step: u64,
}

/// 当前逻辑步时长资源（在 `Input` 相位写入 `World`，供核心直驱的无头产品系统读取）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StepTime {
    /// 逻辑步长（整数纳秒）。
    pub dt_ns: u64,
    /// 逻辑步长（秒）。
    pub dt: f32,
}

/// 脚本事件处理函数。
pub type ScriptHandler = Box<dyn FnMut(&mut World, &ScriptEvent) -> Result<(), String> + Send>;

/// 运行时状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeStatus {
    /// 正常运行。
    Running,
    /// 由命令请求退出。
    Exited {
        /// 退出码。
        code: i32,
    },
    /// 在某个相位失败。
    Failed {
        /// 失败相位。
        phase: Phase,
        /// 相关逻辑步。
        step: Option<u64>,
        /// 失败信息。
        message: String,
    },
}

/// 运行时错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    /// 时钟配置错误。
    Clock(FixedClockError),
    /// 输入排程错误。
    Input(InputError),
    /// 当前没有进行中的帧。
    NoPendingFrame,
    /// 已有进行中的帧，必须先推进完毕。
    PendingFrameExists,
    /// 不在运行状态。
    NotRunning,
    /// 运行期间失败。
    Failed(String),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clock(e) => write!(f, "{e}"),
            Self::Input(e) => write!(f, "{e}"),
            Self::NoPendingFrame => f.write_str("no pending frame"),
            Self::PendingFrameExists => f.write_str("a frame is already pending"),
            Self::NotRunning => f.write_str("runtime is not running"),
            Self::Failed(m) => write!(f, "runtime failed: {m}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl From<FixedClockError> for RuntimeError {
    fn from(value: FixedClockError) -> Self {
        Self::Clock(value)
    }
}

impl From<InputError> for RuntimeError {
    fn from(value: InputError) -> Self {
        Self::Input(value)
    }
}

/// 一帧规划信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    /// 视觉帧序号（1 起始）。
    pub frame: u64,
    /// 本帧输入的墙钟纳秒数。
    pub input_ns: u64,
    /// 未受追帧上限约束前的应执行逻辑步数。
    pub requested_steps: u64,
    /// 本帧计划的逻辑步数。
    pub planned_steps: u32,
    /// 运行时配置的每帧最大追帧步数。
    pub max_substeps: u32,
    /// 是否触达追帧上限。
    pub clamped: bool,
    /// 被追帧上限丢弃的整步数。
    pub dropped_steps: u64,
    /// 本帧亚步余量（纳秒）。
    pub remainder_ns: u64,
    /// 本帧亚步余量（以 `* hz` 缩放，用于无损诊断）。
    pub remainder_scaled: u128,
    /// 超限丢弃策略。
    pub drop_policy: DropPolicy,
}

/// 一帧执行结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameReport {
    /// 视觉帧序号。
    pub frame: u64,
    /// 本帧输入的墙钟纳秒数。
    pub input_ns: u64,
    /// 未受追帧上限约束前的应执行逻辑步数。
    pub requested_steps: u64,
    /// 计划逻辑步数。
    pub planned_steps: u32,
    /// 已提交逻辑步数。
    pub committed_steps: u32,
    /// 是否处于硬暂停（暂停或时间缩放为零）。
    pub paused: bool,
    /// 运行时配置的每帧最大追帧步数。
    pub max_substeps: u32,
    /// 是否触达追帧上限。
    pub clamped: bool,
    /// 丢弃步数。
    pub dropped_steps: u64,
    /// 本帧亚步余量（纳秒）。
    pub remainder_ns: u64,
    /// 本帧亚步余量（以 `* hz` 缩放，用于无损诊断）。
    pub remainder_scaled: u128,
    /// 超限丢弃策略。
    pub drop_policy: DropPolicy,
}

impl Default for FrameReport {
    fn default() -> Self {
        Self {
            frame: 0,
            input_ns: 0,
            requested_steps: 0,
            planned_steps: 0,
            committed_steps: 0,
            paused: false,
            max_substeps: 0,
            clamped: false,
            dropped_steps: 0,
            remainder_ns: 0,
            remainder_scaled: 0,
            drop_policy: DropPolicy::DropExcessWholeSteps,
        }
    }
}

/// 相位推进结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Advance {
    /// 完成一个相位。
    Phase {
        /// 视觉帧序号。
        frame: u64,
        /// 相关逻辑步（帧级相位为 `None`）。
        step: Option<u64>,
        /// 已完成相位。
        phase: Phase,
    },
    /// 当前帧完成（包含零步帧的 `FrameEnd` 与 `DrawPrepare`）。
    FrameComplete {
        /// 视觉帧序号。
        frame: u64,
        /// 计划逻辑步数。
        planned_steps: u32,
        /// 已提交逻辑步数。
        committed_steps: u32,
    },
    /// 在某相位失败，当前帧终止。
    Failed {
        /// 失败所属帧（若已进入帧）。
        frame: Option<u64>,
        /// 失败相位。
        phase: Phase,
        /// 相关逻辑步。
        step: Option<u64>,
        /// 失败信息。
        message: String,
    },
    /// 当前没有待推进相位。
    Idle,
}

/// 每个相位完成后的只读观测记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhaseRecord {
    /// 视觉帧序号。
    pub frame: u64,
    /// 本相位所属逻辑步（输入相位为即将执行的步，命令提交相位为刚提交的步）。
    pub step: Option<u64>,
    /// 已完成相位。
    pub phase: Phase,
    /// 记录时已提交逻辑步数。
    pub committed_step: u64,
    /// 记录时已完成帧数。
    pub frames_completed: u64,
    /// 本步按下沿。
    pub pressed: Vec<KeyCode>,
    /// 本步释放沿。
    pub released: Vec<KeyCode>,
    /// 本相位处理的脚本事件数。
    pub script_events: usize,
    /// 本相位提交的命令数。
    pub commands: usize,
    /// 当前存活实体数。
    pub entity_count: usize,
    /// 帧末刷新累计次数。
    pub script_query_refreshes: u64,
    /// 帧末累计执行次数。
    pub frame_end_runs: u64,
}

/// 运行时累计计数。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimeCounters {
    /// 已开始帧数。
    pub frames_started: u64,
    /// 已完成帧数。
    pub frames_completed: u64,
    /// 已提交逻辑步数。
    pub steps_committed: u64,
    /// 零步视觉帧数。
    pub zero_step_frames: u64,
    /// 触达追帧上限的帧数。
    pub clamped_frames: u64,
    /// 因追帧上限被丢弃的步数。
    pub dropped_steps_total: u64,
    /// 单帧最大计划步数。
    pub max_steps_in_frame: u32,
    /// 已交付输入事件数。
    pub inputs_delivered: u64,
    /// 晚于计划步交付的输入数。
    pub late_inputs: u64,
    /// 已处理脚本事件数。
    pub script_events_committed: u64,
    /// 脚本处理函数执行次数。
    pub script_handler_runs: u64,
    /// 已提交产品命令数。
    pub commands_committed: u64,
    /// 帧末脚本查询刷新次数。
    pub script_query_refreshes: u64,
    /// 帧末提交场景命令数。
    pub frame_end_scene_commands: u64,
    /// 帧末相位执行次数（含零步帧）。
    pub frame_end_runs: u64,
    /// 绘制准备相位执行次数。
    pub draw_prepares: u64,
}

/// 已交付输入记录，供录制回放使用。
#[derive(Debug, Clone, PartialEq)]
pub struct DeliveredInput {
    /// 原始序号。
    pub seq: u64,
    /// 事件计划步。
    pub step: u64,
    /// 事件种类。
    pub kind: InputEventKind,
}

/// 当前待执行相位的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingPoint {
    /// 帧序号。
    pub frame: u64,
    /// 下一个相位。
    pub phase: Phase,
    /// 下一个相位所属逻辑步。
    pub step: Option<u64>,
}

struct PendingFrame {
    frame: u64,
    planned_steps: u32,
    steps_remaining: u32,
    committed_steps: u32,
    next_phase: Phase,
    current_step: Option<u64>,
    scene_commands_pending: usize,
}

/// Sparkle 运行时核心。桌面后端与无头驱动都调用同一 `frame` / 相位推进路径。
pub struct Runtime {
    world: World,
    schedule: Schedule,
    clock: FrameLoop,
    input_queue: InputQueue,
    input_state: InputState,
    script_handlers: Vec<(String, ScriptHandler)>,
    external_events: Vec<ScriptEvent>,
    external_commands: Vec<RuntimeCommand>,
    status: RuntimeStatus,
    pending: Option<PendingFrame>,
    counters: RuntimeCounters,
    trace_enabled: bool,
    trace_capacity: usize,
    trace: VecDeque<PhaseRecord>,
    last_record: Option<PhaseRecord>,
    committed_commands: Vec<RuntimeCommand>,
    committed_events: Vec<ScriptEvent>,
    delivered_inputs: Vec<DeliveredInput>,
    last_edges: (Vec<KeyCode>, Vec<KeyCode>),
    last_events: Vec<ScriptEvent>,
    last_commands: Vec<RuntimeCommand>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    /// 用默认 60 Hz 时钟构造运行时。
    pub fn new() -> Self {
        Self::with_clock(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME).expect("默认时钟有效")
    }

    /// 构造指定步频与最大追帧步数的运行时。
    pub fn with_clock(hz: u32, max_steps_per_frame: u32) -> Result<Self, FixedClockError> {
        FixedClock::new(hz, max_steps_per_frame)?;
        Ok(Self::from_frame_loop(FrameLoop::new(&FrameLoopConfig::fixed_hz(hz, max_steps_per_frame))))
    }

    /// 使用与窗口/Harness 共用的帧循环配置构造运行时。
    pub fn with_loop_config(config: FrameLoopConfig) -> Result<Self, FixedClockError> {
        if let StepMode::FixedHz { hz, max_substeps } = config.step {
            FixedClock::new(hz, max_substeps)?;
        }
        Ok(Self::from_frame_loop(FrameLoop::new(&config)))
    }

    fn from_frame_loop(clock: FrameLoop) -> Self {
        Self {
            world: World::new(),
            schedule: Schedule::new(),
            clock,
            input_queue: InputQueue::new(),
            input_state: InputState::new(),
            script_handlers: Vec::new(),
            external_events: Vec::new(),
            external_commands: Vec::new(),
            status: RuntimeStatus::Running,
            pending: None,
            counters: RuntimeCounters::default(),
            trace_enabled: false,
            trace_capacity: 0,
            trace: VecDeque::new(),
            last_record: None,
            committed_commands: Vec::new(),
            committed_events: Vec::new(),
            delivered_inputs: Vec::new(),
            last_edges: (Vec::new(), Vec::new()),
            last_events: Vec::new(),
            last_commands: Vec::new(),
        }
    }

    /// 权威世界（只读）。
    pub fn world(&self) -> &World {
        &self.world
    }

    /// 权威世界（初始化配置用可变访问）。
    pub fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    /// 注册系统。
    pub fn add_system<S: System + 'static>(&mut self, system: S) -> &mut Self {
        self.schedule.add_system(system);
        self
    }

    /// 以闭包注册系统。
    pub fn add_system_fn(&mut self, name: &'static str, f: impl FnMut(&mut World) + Send + 'static) -> &mut Self {
        self.schedule.add_fn(name, f);
        self
    }

    /// 注册脚本事件处理函数；同名事件按注册顺序全部执行。
    pub fn register_script_handler(
        &mut self,
        name: impl Into<String>,
        handler: impl FnMut(&mut World, &ScriptEvent) -> Result<(), String> + Send + 'static,
    ) {
        self.script_handlers.push((name.into(), Box::new(handler)));
    }

    /// 排程一个原始输入事件在指定逻辑步（1 起始）的 `Input` 相位交付。
    pub fn push_input_at_step(&mut self, step: u64, kind: InputEventKind) -> Result<u64, RuntimeError> {
        Ok(self.input_queue.push(step, kind)?)
    }

    /// 排程一个输入事件在当前下一个逻辑步交付。
    pub fn push_input_next_step(&mut self, kind: InputEventKind) -> Result<u64, RuntimeError> {
        let step = self.counters.steps_committed + 1;
        self.push_input_at_step(step, kind)
    }

    /// 排队一个脚本事件，在下一个 `ScriptEvents` 相位处理。
    pub fn queue_script_event(&mut self, name: impl Into<String>, payload: impl Into<String>) {
        self.external_events.push(ScriptEvent::new(name, payload));
    }

    /// 排队一个外部产品命令；只能在系统/脚本之外调用，仍在下一个 `CommandCommit` 生效。
    pub fn queue_command(&mut self, command: RuntimeCommand) {
        self.external_commands.push(command);
    }

    /// 当前待合并的外部命令队列。
    fn drain_external_commands(&mut self) -> Vec<RuntimeCommand> {
        std::mem::take(&mut self.external_commands)
    }

    /// 当前运行时状态。
    pub fn status(&self) -> &RuntimeStatus {
        &self.status
    }

    /// 是否仍在正常运行。
    pub fn is_running(&self) -> bool {
        self.status == RuntimeStatus::Running
    }

    /// 退出码（由命令退出时）。
    pub fn exit_code(&self) -> Option<i32> {
        match self.status {
            RuntimeStatus::Exited { code } => Some(code),
            _ => None,
        }
    }

    /// 失败信息（若已失败）。
    pub fn error_message(&self) -> Option<&str> {
        match &self.status {
            RuntimeStatus::Failed { message, .. } => Some(message),
            _ => None,
        }
    }

    /// 时钟与帧循环（只读；比独立 FixedClock 多暂停/时间缩放/帧报告）。
    pub fn clock(&self) -> &FrameLoop {
        &self.clock
    }

    /// 时钟与帧循环（可变；宿主设置暂停或时间缩放）。
    pub fn clock_mut(&mut self) -> &mut FrameLoop {
        &mut self.clock
    }

    /// 单步纳秒数（向上取整）。
    pub fn step_nanos_ceil(&self) -> u64 {
        self.clock.step_nanos_ceil()
    }

    /// 开启按相位追踪，并设置环形缓冲容量。
    pub fn enable_trace(&mut self, capacity: usize) {
        self.trace_enabled = true;
        self.trace_capacity = capacity.max(1);
        while self.trace.len() > self.trace_capacity {
            self.trace.pop_front();
        }
    }

    /// 关闭相位追踪（不清空已经收集的记录）。
    pub fn disable_trace(&mut self) {
        self.trace_enabled = false;
    }

    /// 已收集的相位记录（有界环形缓冲）。
    pub fn trace(&self) -> &VecDeque<PhaseRecord> {
        &self.trace
    }

    /// 最近一次完成的相位记录。
    pub fn last_phase_record(&self) -> Option<&PhaseRecord> {
        self.last_record.as_ref()
    }

    /// 最近一次 `ScriptEvents` 相位处理的事件。
    pub fn last_script_events(&self) -> &[ScriptEvent] {
        &self.last_events
    }

    /// 最近一次 `CommandCommit` 相位提交的命令。
    pub fn last_committed_commands(&self) -> &[RuntimeCommand] {
        &self.last_commands
    }

    /// 全部已提交命令日志。
    pub fn committed_commands(&self) -> &[RuntimeCommand] {
        &self.committed_commands
    }

    /// 全部已处理脚本事件日志。
    pub fn committed_events(&self) -> &[ScriptEvent] {
        &self.committed_events
    }

    /// 已交付输入日志。
    pub fn delivered_inputs(&self) -> &[DeliveredInput] {
        &self.delivered_inputs
    }

    /// 尚未交付的输入。
    pub fn pending_inputs(&self) -> Vec<ScheduledInput> {
        self.input_queue.pending()
    }

    /// 当前输入状态快照。
    pub fn input_snapshot(&self) -> &InputSnapshot {
        self.input_state.snapshot()
    }

    /// 当前累计计数。
    pub fn counters(&self) -> &RuntimeCounters {
        &self.counters
    }

    /// 待推进相位位置；无进行中帧时为 `None`。
    pub fn pending_point(&self) -> Option<PendingPoint> {
        let p = self.pending.as_ref()?;
        let step = if p.next_phase.is_step_phase() { p.current_step.or(Some(self.counters.steps_committed + 1)) } else { None };
        Some(PendingPoint { frame: p.frame, phase: p.next_phase, step })
    }

    /// 当前帧的计划步数与剩余步数。
    pub fn pending_progress(&self) -> Option<(u64, u32, u32)> {
        self.pending.as_ref().map(|p| (p.frame, p.planned_steps, p.steps_remaining))
    }

    /// 开始一个视觉帧：按固定时钟规划子步，但暂不执行任何相位。
    pub fn begin_frame(&mut self, dt_nanos: u64) -> Result<FrameInfo, RuntimeError> {
        if self.pending.is_some() {
            return Err(RuntimeError::PendingFrameExists);
        }
        if self.status != RuntimeStatus::Running {
            return Err(RuntimeError::NotRunning);
        }
        let report = self.clock.plan_input(dt_nanos);
        Ok(self.start_frame(report))
    }

    /// 开始一个视觉帧：本帧逻辑步数由宿主权威时钟显式给出，运行时不参与步数决策。
    ///
    /// 供逻辑时间由产品自身时钟（可变步长、逐帧追帧上限）决定的宿主使用：相位顺序、计数与
    /// 帧末刷新仍与 [`Runtime::begin_frame`] 完全相同，只是 `planned_steps` 不再取自内部固定时钟。
    pub fn begin_frame_with_steps(&mut self, steps: u32, dt_nanos: u64) -> Result<FrameInfo, RuntimeError> {
        if self.pending.is_some() {
            return Err(RuntimeError::PendingFrameExists);
        }
        if self.status != RuntimeStatus::Running {
            return Err(RuntimeError::NotRunning);
        }
        let report = self.clock.plan_explicit_steps(steps, dt_nanos);
        Ok(self.start_frame(report))
    }

    fn start_frame(&mut self, plan: FrameReport) -> FrameInfo {
        self.counters.frames_started += 1;
        if plan.clamped {
            self.counters.clamped_frames += 1;
        }
        self.counters.dropped_steps_total += plan.dropped_steps;
        self.counters.max_steps_in_frame = self.counters.max_steps_in_frame.max(plan.planned_steps);
        let frame = self.counters.frames_started;
        let next_phase = if plan.planned_steps == 0 { Phase::FrameEnd } else { Phase::Input };
        self.pending = Some(PendingFrame {
            frame,
            planned_steps: plan.planned_steps,
            steps_remaining: plan.planned_steps,
            committed_steps: 0,
            next_phase,
            current_step: None,
            scene_commands_pending: 0,
        });
        FrameInfo {
            frame,
            input_ns: plan.input_ns,
            requested_steps: plan.requested_steps,
            planned_steps: plan.planned_steps,
            max_substeps: plan.max_substeps,
            clamped: plan.clamped,
            dropped_steps: plan.dropped_steps,
            remainder_ns: plan.remainder_ns,
            remainder_scaled: plan.remainder_scaled,
            drop_policy: plan.drop_policy,
        }
    }

    /// 推进当前帧的下一个相位。
    pub fn run_next_phase(&mut self) -> Advance {
        let Some((frame, phase, current_step, steps_remaining, planned_steps, committed_steps)) =
            self.pending.as_ref().map(|p| (p.frame, p.next_phase, p.current_step, p.steps_remaining, p.planned_steps, p.committed_steps))
        else {
            return Advance::Idle;
        };
        match phase {
            Phase::Input => self.phase_input(frame),
            Phase::Systems => self.phase_systems(frame, current_step),
            Phase::ScriptEvents => self.phase_script_events(frame, current_step),
            Phase::CommandCommit => self.phase_command_commit(frame, current_step),
            Phase::FrameEnd => self.phase_frame_end(frame),
            Phase::DrawPrepare => self.phase_draw_prepare(frame, planned_steps, committed_steps, steps_remaining),
        }
    }

    fn phase_input(&mut self, frame: u64) -> Advance {
        let step = self.counters.steps_committed + 1;
        let (events, late) = self.input_queue.take_until(step);
        self.counters.late_inputs += late;
        self.input_state.apply(&events);
        self.counters.inputs_delivered += events.len() as u64;
        for event in &events {
            self.delivered_inputs.push(DeliveredInput { seq: event.seq, step: event.step, kind: event.kind.clone() });
        }
        let snapshot = self.input_state.snapshot().clone();
        self.last_edges = (snapshot.pressed.clone(), snapshot.released.clone());

        let mut mailbox = StepMailbox::default();
        for (name, payload) in &snapshot.commands {
            mailbox.commands.push(RuntimeCommand::Custom { name: name.clone(), payload: payload.clone() });
        }
        let mut external = std::mem::take(&mut self.external_events);
        mailbox.script_events.append(&mut external);
        let mut external_commands = self.drain_external_commands();
        mailbox.commands.append(&mut external_commands);

        self.world.resources.insert(snapshot);
        self.world.resources.insert(StepContext { frame, step });
        self.world.resources.insert(StepTime { dt_ns: self.clock.step_nanos(), dt: self.clock.step_seconds() });
        self.world.resources.insert(mailbox);

        if let Some(p) = self.pending.as_mut() {
            p.current_step = Some(step);
            p.next_phase = Phase::Systems;
        }
        self.record_phase(frame, Some(step), Phase::Input, 0, 0);
        Advance::Phase { frame, step: Some(step), phase: Phase::Input }
    }

    fn phase_systems(&mut self, frame: u64, current_step: Option<u64>) -> Advance {
        self.schedule.run(&mut self.world);
        if let Some(p) = self.pending.as_mut() {
            p.next_phase = Phase::ScriptEvents;
        }
        let step = current_step.or(Some(self.counters.steps_committed + 1));
        self.record_phase(frame, step, Phase::Systems, 0, 0);
        Advance::Phase { frame, step, phase: Phase::Systems }
    }

    fn phase_script_events(&mut self, frame: u64, current_step: Option<u64>) -> Advance {
        let step = current_step.or(Some(self.counters.steps_committed + 1));
        let events = match self.world.resources.get_mut::<StepMailbox>() {
            Some(mailbox) => std::mem::take(&mut mailbox.script_events),
            None => Vec::new(),
        };
        let mut processed = Vec::new();
        let mut failure: Option<String> = None;
        for event in events {
            let handlers: Vec<usize> =
                self.script_handlers.iter().enumerate().filter(|(_, (name, _))| name == &event.name).map(|(i, _)| i).collect();
            if handlers.is_empty() {
                failure = Some(format!("no script handler for event `{}`", event.name));
                processed.push(event);
                break;
            }
            for index in handlers {
                let world = &mut self.world;
                let handler = &mut self.script_handlers[index].1;
                self.counters.script_handler_runs += 1;
                if let Err(err) = handler(world, &event) {
                    failure = Some(format!("script event `{}` failed: {err}", event.name));
                    break;
                }
            }
            processed.push(event);
            if failure.is_some() {
                break;
            }
        }
        self.counters.script_events_committed += processed.len() as u64;
        self.committed_events.extend(processed.clone());
        self.last_events = processed.clone();
        if let Some(message) = failure {
            self.status = RuntimeStatus::Failed { phase: Phase::ScriptEvents, step, message: message.clone() };
            self.pending = None;
            self.record_phase(frame, step, Phase::ScriptEvents, processed.len(), 0);
            return Advance::Failed { frame: Some(frame), phase: Phase::ScriptEvents, step, message };
        }
        if let Some(p) = self.pending.as_mut() {
            p.next_phase = Phase::CommandCommit;
        }
        self.record_phase(frame, step, Phase::ScriptEvents, processed.len(), 0);
        Advance::Phase { frame, step, phase: Phase::ScriptEvents }
    }

    fn phase_command_commit(&mut self, frame: u64, current_step: Option<u64>) -> Advance {
        let mailbox = self.world.resources.remove::<StepMailbox>().unwrap_or_default();
        let commands = mailbox.commands;
        let count = commands.len();
        self.last_commands = commands.clone();
        for command in commands {
            if let RuntimeCommand::Exit { code } = command {
                self.status = RuntimeStatus::Exited { code };
            }
            self.committed_commands.push(command);
        }
        self.counters.commands_committed += count as u64;
        self.counters.steps_committed += 1;
        let committed_step = self.counters.steps_committed;
        let exited = matches!(self.status, RuntimeStatus::Exited { .. });
        if let Some(p) = self.pending.as_mut() {
            p.current_step = None;
            p.steps_remaining = p.steps_remaining.saturating_sub(1);
            p.committed_steps = p.committed_steps.saturating_add(1);
            p.scene_commands_pending += count;
            if exited {
                p.steps_remaining = 0;
            }
            p.next_phase = if p.steps_remaining > 0 { Phase::Input } else { Phase::FrameEnd };
        }
        let _ = current_step;
        self.world.resources.remove::<StepContext>();
        self.record_phase(frame, Some(committed_step), Phase::CommandCommit, 0, count);
        Advance::Phase { frame, step: Some(committed_step), phase: Phase::CommandCommit }
    }

    fn phase_frame_end(&mut self, frame: u64) -> Advance {
        self.counters.frame_end_runs += 1;
        self.counters.script_query_refreshes += 1;
        let pending_commands = self.pending.as_ref().map(|p| p.scene_commands_pending).unwrap_or(0);
        self.counters.frame_end_scene_commands += pending_commands as u64;
        if let Some(p) = self.pending.as_mut() {
            p.scene_commands_pending = 0;
            p.next_phase = Phase::DrawPrepare;
        }
        self.record_phase(frame, None, Phase::FrameEnd, 0, 0);
        Advance::Phase { frame, step: None, phase: Phase::FrameEnd }
    }

    fn phase_draw_prepare(&mut self, frame: u64, planned_steps: u32, committed_steps: u32, _steps_remaining: u32) -> Advance {
        self.counters.draw_prepares += 1;
        self.counters.frames_completed += 1;
        if planned_steps == 0 {
            self.counters.zero_step_frames += 1;
        }
        self.pending = None;
        self.record_phase(frame, None, Phase::DrawPrepare, 0, 0);
        Advance::FrameComplete { frame, planned_steps, committed_steps }
    }

    /// 生产帧路径：规划一帧并执行到帧完成。任何桌面后端与无头驱动都走这条路径。
    pub fn frame(&mut self, dt_nanos: u64) -> Result<FrameReport, RuntimeError> {
        self.begin_frame(dt_nanos)?;
        loop {
            match self.run_next_phase() {
                Advance::FrameComplete { committed_steps, .. } => {
                    self.clock.record_committed_steps(committed_steps);
                    return Ok(self.clock.last_report());
                }
                Advance::Failed { message, .. } => return Err(RuntimeError::Failed(message)),
                Advance::Phase { .. } => {}
                Advance::Idle => return Err(RuntimeError::NoPendingFrame),
            }
        }
    }

    fn record_phase(&mut self, frame: u64, step: Option<u64>, phase: Phase, script_events: usize, commands: usize) {
        let record = PhaseRecord {
            frame,
            step,
            phase,
            committed_step: self.counters.steps_committed,
            frames_completed: self.counters.frames_completed,
            pressed: self.last_edges.0.clone(),
            released: self.last_edges.1.clone(),
            script_events,
            commands,
            entity_count: self.world.entity_count(),
            script_query_refreshes: self.counters.script_query_refreshes,
            frame_end_runs: self.counters.frame_end_runs,
        };
        self.last_record = Some(record.clone());
        if self.trace_enabled {
            self.trace.push_back(record);
            while self.trace.len() > self.trace_capacity {
                self.trace.pop_front();
            }
        }
    }
}
