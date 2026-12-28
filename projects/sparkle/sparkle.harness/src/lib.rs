//! `sparkle-harness`：无头测试、观察、回放、调试与报告。
//!
//! 执行与时钟由 `sparkle-runtime` 唯一拥有；本 crate 通过正式相位推进路径驱动实验。
//! 默认无头模式不创建窗口、不初始化 GPU；`TestMode::Offscreen` 通过 [`OffscreenRenderer`]
//! 在无窗口离屏目标上执行真实 GPU 绘制与像素读回。

#![forbid(missing_docs)]

pub mod catalog;
pub mod cli;
pub mod debug;
pub mod driver;
pub mod observe;
pub mod offscreen;
pub mod offscreen3d;
pub mod protocol;
pub mod replay;
pub mod report;
pub mod scenario;
pub mod schedule;
pub mod window;

mod json;

pub use catalog::{CATALOG_SCHEMA, CURRENT_PROTOCOL_VERSION, CaseManifest, Catalog, CatalogLauncher, PlanRequest, ProductManifest, task_id};
pub use cli::{
    CliCommand, CliContext, CliOutcome, DebugCommand, DiffCommand, ReplayCommand, ScenarioResolver, TestCommand, execute_cli, report_status,
};
pub use debug::{BreakHit, Breakpoint, DebugOutcome, DebugSession, DebugState, HitReason, PendingView, debug_session_from_report};
pub use driver::{HeadlessDriver, PlanExecution};
pub use observe::{Inspectors, Observation, ProbeValue};
pub use offscreen::{
    OffscreenError, OffscreenFrame, OffscreenRecord, OffscreenRenderer, OffscreenRun, OffscreenScene, OffscreenStatus, OffscreenVertex,
    run_offscreen_scenario,
};
#[cfg(feature = "dx12")]
pub use offscreen::{Dx12OffscreenRenderer, default_offscreen_renderer};
pub use offscreen3d::{Offscreen3dFrame, Offscreen3dScene, OffscreenVertex3d};
#[cfg(feature = "dx12")]
pub use offscreen3d::Dx12Offscreen3dRenderer;
pub use protocol::{PROTOCOL_SCHEMA, PROTOCOL_VERSION, WorkerRequest};
pub use replay::{
    FirstDiff, RecordedInput, ReplayOutcome, SessionRecording, diff_observations, first_divergence, recording_from_report_json,
    replay_from_report_json, replay_recording,
};
pub use report::{AssertionOutcome, FailureBundle, RunStatus, TestReport};
pub use scenario::{
    Capabilities, Expectation, FramePlan, HarnessError, InputChannel, Need, ProductId, Scenario, ScenarioId, ScenarioSpec, TestMode, Tolerance,
};
pub use schedule::{
    GameCatalogEntry, QueueClass, ScheduleConfig, ScheduleOutcome, TaskResult, TaskSpec, WorkerLauncher, queue_class, run_schedule,
    select_affected,
};
pub use window::{WindowEvent, WindowEventKind, WindowObserver};

pub use driver::run_scenario;
