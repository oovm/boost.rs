//! `sparkle-runtime`：Sparkle 正式运行时内核。
//!
//! 时钟、步数、追帧上限、相位顺序、脚本调度与退出语义只在这里定义；桌面后端与无头驱动
//! 共用 [`Runtime::frame`] 与 [`Runtime::run_next_phase`]。本 crate 不创建窗口、不初始化 GPU。

#![forbid(missing_docs)]

pub mod frame_loop;
pub mod host;
pub mod input;
pub mod runtime;
pub mod time;
#[cfg(feature = "dx12")]
pub mod window;

pub use frame_loop::{FrameLoop, FrameLoopConfig, StepMode};
pub use host::{
    AppExit, CursorGrabPref, DrawBuffer2d, FrameSnapshot, NativeGamePlugin, OsCursorVisible, RenderFrame2d,
    RenderSchedule2d, RenderSystem2d, RuntimeFailure, RuntimeHost2d, RustCommands, RustPhase, SparkRuntime,
    SystemContext, SystemOrder, UiBuffer2d,
};
pub use input::{
    InputError, InputEventKind, InputQueue, InputSnapshot, InputSource, InputState, KEY_ENTER, KEY_ESCAPE, KEY_SPACE, KeyCode, ScheduledInput,
};
pub use runtime::{
    Advance, DEFAULT_MAX_STEPS_PER_FRAME, DEFAULT_STEP_HZ, DeliveredInput, FrameInfo, FrameReport, PendingPoint, Phase, PhaseRecord, Runtime,
    RuntimeCommand, RuntimeCounters, RuntimeError, RuntimeStatus, ScriptEvent, ScriptHandler, StepContext, StepMailbox, StepTime,
};
pub use time::{DropPolicy, FixedClock, FixedClockError, FramePlan, NANOS_PER_SECOND};
#[cfg(feature = "dx12")]
pub use window::{run_runtime_with, run_window_2d};
