//! 用例身份、测试模式、能力声明与期望。

use std::fmt;

use sparkle_runtime::{InputEventKind, InputSource, Runtime};

use crate::observe::{Inspectors, ProbeValue};

/// 产品标识（产品登记 ID）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProductId(String);

impl ProductId {
    /// 构造产品标识。
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// 字符串视图。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProductId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 用例标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScenarioId(String);

impl ScenarioId {
    /// 构造用例标识。
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// 字符串视图。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ScenarioId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 测试模式分层。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TestMode {
    /// 逻辑、ECS、脚本、事件与状态转换（无窗口、无 GPU）。
    Sim,
    /// 绘制指令准备、Widget 布局与输入分发（无窗口、无 GPU）。
    Frame,
    /// 离线混音与音频测量（无窗口、无 GPU）。
    Audio,
    /// 真实设备离屏渲染与像素读回（无窗口、需 GPU）。
    Offscreen,
    /// 真实窗口、焦点与 DPI 专项（需要窗口）。
    Desktop,
    /// 声卡、手柄等真实设备专项。
    Device,
    /// 正版安装与发行包专项。
    Install,
}

impl TestMode {
    /// 稳定字符串名称。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sim => "sim",
            Self::Frame => "frame",
            Self::Audio => "audio",
            Self::Offscreen => "offscreen",
            Self::Desktop => "desktop",
            Self::Device => "device",
            Self::Install => "install",
        }
    }

    /// 是否属于默认的无头、无设备批处理模式。
    pub const fn default_batch(self) -> bool {
        matches!(self, Self::Sim | Self::Frame | Self::Audio)
    }

    /// 是否需要真实窗口。
    pub const fn needs_window(self) -> bool {
        matches!(self, Self::Desktop)
    }

    /// 是否需要 GPU 设备。
    pub const fn needs_gpu(self) -> bool {
        matches!(self, Self::Offscreen)
    }
}

/// 产品能力声明；未声明的操作必须返回明确原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// 可步进（按逻辑步/视觉帧推进）。
    pub steppable: bool,
    /// 可观测（读状态字段）。
    pub observable: bool,
    /// 可回放（输入与观测可复跑）。
    pub replayable: bool,
    /// 可保存/恢复检查点。
    pub checkpointable: bool,
    /// 可产生绘制准备数据。
    pub drawable: bool,
    /// 支持离屏渲染。
    pub offscreen: bool,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self { steppable: true, observable: true, replayable: true, checkpointable: false, drawable: false, offscreen: false }
    }
}

/// 能力需求项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// 步进。
    Step,
    /// 观测。
    Observe,
    /// 回放。
    Replay,
    /// 检查点。
    Checkpoint,
    /// 绘制数据。
    Draw,
    /// 离屏渲染。
    Offscreen,
}

impl Need {
    /// 稳定名称。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Step => "steppable",
            Self::Observe => "observable",
            Self::Replay => "replayable",
            Self::Checkpoint => "checkpointable",
            Self::Draw => "drawable",
            Self::Offscreen => "offscreen",
        }
    }
}

impl Capabilities {
    /// 检查能力；缺失时返回 [`HarnessError::Unsupported`]。
    pub fn require(&self, need: Need) -> Result<(), HarnessError> {
        let ok = match need {
            Need::Step => self.steppable,
            Need::Observe => self.observable,
            Need::Replay => self.replayable,
            Need::Checkpoint => self.checkpointable,
            Need::Draw => self.drawable,
            Need::Offscreen => self.offscreen,
        };
        if ok { Ok(()) } else { Err(HarnessError::Unsupported(format!("capability `{}` is not declared", need.as_str()))) }
    }
}

/// 输入通道：原始输入与产品命令只能选一种注入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputChannel {
    /// 原始输入（键鼠、手柄、触控）。
    RawInput,
    /// 产品命令。
    ProductCommand,
}

/// 帧组织计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FramePlan {
    /// 每次都按「一帧精确推进一步」的组织执行 N 步。
    Steps(u64),
    /// 显式逐帧纳秒时长（可含零步帧、多步帧与追帧上限场景）。
    Frames(Vec<u64>),
}

/// 浮点容差。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tolerance {
    /// 绝对误差上限。
    pub abs: f64,
    /// 相对误差上限（相对 `expected` 绝对值）。
    pub rel: f64,
}

impl Tolerance {
    /// 精确比较（只允许整数、布尔、文本与完全相等的浮点）。
    pub const fn exact() -> Self {
        Self { abs: 0.0, rel: 0.0 }
    }

    /// 构造绝对/相对容差。
    pub const fn new(abs: f64, rel: f64) -> Self {
        Self { abs, rel }
    }

    /// 两个浮点数是否在容差内；`NaN` 只与 `NaN` 相等。
    pub fn accepts(&self, expected: f64, actual: f64) -> bool {
        if expected.is_nan() || actual.is_nan() {
            return expected.is_nan() && actual.is_nan();
        }
        if expected == actual {
            return true;
        }
        let delta = (expected - actual).abs();
        delta <= self.abs || delta <= self.rel * expected.abs()
    }
}

/// 用例期望断言。
#[derive(Debug, Clone, PartialEq)]
pub enum Expectation {
    /// 在第 `step` 步提交（`CommandCommit`）后某个探针字段等于期望值。
    FieldAtStep {
        /// 逻辑步（1 起始）。
        step: u64,
        /// 稳定字段名。
        field: String,
        /// 期望值。
        expected: ProbeValue,
        /// 浮点容差；整数/布尔/文本忽略。
        tolerance: Tolerance,
    },
    /// 最后一次观测时某个探针字段等于期望值。
    FieldAtEnd {
        /// 稳定字段名。
        field: String,
        /// 期望值。
        expected: ProbeValue,
        /// 浮点容差。
        tolerance: Tolerance,
    },
    /// 运行时退出码等于期望值。
    ExitCode(i32),
    /// 运行时没有失败。
    NoRuntimeFailure,
}

impl Expectation {
    /// 人类可读描述。
    pub fn describe(&self) -> String {
        match self {
            Self::FieldAtStep { step, field, expected, .. } => format!("field `{field}` at step {step} == {expected}"),
            Self::FieldAtEnd { field, expected, .. } => format!("field `{field}` at end == {expected}"),
            Self::ExitCode(code) => format!("exit code == {code}"),
            Self::NoRuntimeFailure => "no runtime failure".to_string(),
        }
    }

    /// 字段名与期望值（若该断言针对字段）。
    pub fn field_target(&self) -> Option<(Option<u64>, &str, &ProbeValue, Tolerance)> {
        match self {
            Self::FieldAtStep { step, field, expected, tolerance } => Some((Some(*step), field, expected, *tolerance)),
            Self::FieldAtEnd { field, expected, tolerance } => Some((None, field, expected, *tolerance)),
            _ => None,
        }
    }
}

/// 用例规格：身份、模式、种子、时钟、输入、计划与预算。
#[derive(Debug, Clone, PartialEq)]
pub struct ScenarioSpec {
    /// 产品标识。
    pub product: ProductId,
    /// 用例标识。
    pub case: ScenarioId,
    /// 测试模式。
    pub mode: TestMode,
    /// 随机种子（产品初始化与回放共用）。
    pub seed: u64,
    /// 逻辑步频（Hz），必须与运行时时钟一致。
    pub step_hz: u32,
    /// 每帧最大追帧步数，必须与运行时时钟一致。
    pub max_steps_per_frame: u32,
    /// 帧组织计划。
    pub plan: FramePlan,
    /// 输入事件（逻辑步 1 起始，系统运行前交付），保持列表顺序。
    pub inputs: Vec<(u64, InputEventKind)>,
    /// 输入通道声明。
    pub input_channel: InputChannel,
    /// 整例墙钟预算（毫秒，报告与调度器使用）。
    pub wall_timeout_ms: u64,
    /// 单步预算（毫秒）。
    pub step_timeout_ms: u64,
}

impl ScenarioSpec {
    /// 构造默认 60 Hz、无输入、按步执行的用例规格。
    pub fn new(product: impl Into<String>, case: impl Into<String>, mode: TestMode) -> Self {
        Self {
            product: ProductId::new(product),
            case: ScenarioId::new(case),
            mode,
            seed: 0,
            step_hz: sparkle_runtime::DEFAULT_STEP_HZ,
            max_steps_per_frame: sparkle_runtime::DEFAULT_MAX_STEPS_PER_FRAME,
            plan: FramePlan::Steps(0),
            inputs: Vec::new(),
            input_channel: InputChannel::RawInput,
            wall_timeout_ms: 30_000,
            step_timeout_ms: 5_000,
        }
    }

    /// 校验输入通道与输入事件来源一致。
    pub fn validate(&self) -> Result<(), HarnessError> {
        let mut seen: Option<InputSource> = None;
        for (_, kind) in &self.inputs {
            let source = kind.source();
            if let Some(previous) = seen {
                if previous != source {
                    return Err(HarnessError::MixedInputSource);
                }
            }
            else {
                seen = Some(source);
            }
            let expected = match self.input_channel {
                InputChannel::RawInput => InputSource::RawInput,
                InputChannel::ProductCommand => InputSource::ProductCommand,
            };
            if source != expected {
                return Err(HarnessError::MixedInputSource);
            }
        }
        Ok(())
    }
}

/// 场景适配器：产品用公开入口构造运行时、注册探针与声明期望。
pub trait Scenario {
    /// 用例规格。
    fn spec(&self) -> &ScenarioSpec;

    /// 构造一份全新的运行时（与产品初始化一致）。
    fn build(&self) -> Result<Runtime, HarnessError>;

    /// 注册只读探针；默认不注册。
    fn register_probes(&self, _inspectors: &mut Inspectors) {}

    /// 声明期望；默认无期望。
    fn expectations(&self) -> Vec<Expectation> {
        Vec::new()
    }

    /// 声明能力；默认支持步进、观测、回放。
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
}

/// Harness 错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessError {
    /// 操作未声明或当前不可用。
    Unsupported(String),
    /// 混用原始输入与产品命令。
    MixedInputSource,
    /// 用例规格非法。
    InvalidSpec(String),
    /// 运行时调用失败。
    Runtime(String),
    /// 场景构造失败。
    Scenario(String),
    /// 观察器缺少必需的探针。
    MissingProbe(String),
}

impl fmt::Display for HarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(m) => write!(f, "unsupported: {m}"),
            Self::MixedInputSource => f.write_str("raw input and product command cannot be mixed"),
            Self::InvalidSpec(m) => write!(f, "invalid spec: {m}"),
            Self::Runtime(m) => write!(f, "runtime error: {m}"),
            Self::Scenario(m) => write!(f, "scenario error: {m}"),
            Self::MissingProbe(name) => write!(f, "missing probe: {name}"),
        }
    }
}

impl std::error::Error for HarnessError {}

impl From<sparkle_runtime::RuntimeError> for HarnessError {
    fn from(value: sparkle_runtime::RuntimeError) -> Self {
        Self::Runtime(value.to_string())
    }
}
