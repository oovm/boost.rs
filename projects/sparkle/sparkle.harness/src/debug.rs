//! 无头调试：断点、单步与只读检查。
//!
//! 调试会话只观察安全点（相位边界）并在安全点暂停；恢复运行时不重复交付同一步输入。

use std::collections::BTreeMap;

use sparkle_runtime::{Advance, Phase, RuntimeError, RuntimeStatus, ScriptEvent};

use crate::{
    driver::HeadlessDriver,
    observe::ProbeValue,
    replay::recording_from_report_json,
    scenario::{HarnessError, Scenario},
};

/// 断点条件。全部按相位边界判定；暂停在安全点，不抢占正在执行的系统。
#[derive(Debug, Clone, PartialEq)]
pub enum Breakpoint {
    /// 在逻辑步 `t` 的系统运行之前暂停（执行 `t` 的 `Input` 相位之前）。
    Tick(u64),
    /// 在指定相位执行之前暂停；`step` 为 `None` 匹配任意步（帧边界相位不带步）。
    Phase {
        /// 目标相位。
        phase: Phase,
        /// 限定逻辑步；`None` 匹配所有。
        step: Option<u64>,
    },
    /// 某个脚本事件被处理后暂停。
    Event(String),
    /// 探针字段发生变化后暂停；`from` 限定变化前的值。
    FieldChanged {
        /// 探针字段名。
        field: String,
        /// 变化前值；`None` 匹配任意变化。
        from: Option<ProbeValue>,
    },
    /// 运行时在脚本阶段失败时命中。
    ScriptError,
}

impl Breakpoint {
    /// 人类可读描述。
    pub fn describe(&self) -> String {
        match self {
            Self::Tick(t) => format!("tick {t}"),
            Self::Phase { phase, step } => match step {
                Some(s) => format!("phase {} at step {s}", phase.as_str()),
                None => format!("phase {}", phase.as_str()),
            },
            Self::Event(name) => format!("event `{name}`"),
            Self::FieldChanged { field, from } => match from {
                Some(v) => format!("field `{field}` changed from {v}"),
                None => format!("field `{field}` changed"),
            },
            Self::ScriptError => "script error".to_string(),
        }
    }
}

/// 断点命中原因。
#[derive(Debug, Clone, PartialEq)]
pub enum HitReason {
    /// 命中步断点（系统运行前）。
    Tick(u64),
    /// 命中相位断点（相位运行前）。
    Phase {
        /// 相位。
        phase: Phase,
        /// 逻辑步。
        step: Option<u64>,
    },
    /// 命中事件断点（处理后）。
    Event(String),
    /// 命中字段变化断点（相位后）。
    FieldChanged {
        /// 字段名。
        field: String,
        /// 变化前。
        before: ProbeValue,
        /// 变化后。
        after: ProbeValue,
    },
    /// 命中脚本错误断点。
    ScriptError(String),
    /// 单步完成。
    StepCompleted {
        /// 刚提交的逻辑步。
        step: u64,
    },
}

/// 一次断点命中。
#[derive(Debug, Clone, PartialEq)]
pub struct BreakHit {
    /// 命中的断点下标。
    pub breakpoint_index: usize,
    /// 命中原因。
    pub reason: HitReason,
    /// 所属视觉帧。
    pub frame: Option<u64>,
    /// 所属逻辑步。
    pub step: Option<u64>,
    /// 所处相位。
    pub phase: Option<Phase>,
    /// 当前已提交逻辑步。
    pub committed_step: u64,
    /// 可读说明。
    pub detail: String,
}

/// 待执行安全点的只读视图。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingView {
    /// 视觉帧。
    pub frame: u64,
    /// 逻辑步。
    pub step: Option<u64>,
    /// 下一个将执行的相位。
    pub phase: Phase,
}

/// 调试会话状态快照。
#[derive(Debug, Clone, PartialEq)]
pub struct DebugState {
    /// 已提交逻辑步数。
    pub committed_step: u64,
    /// 已完成视觉帧数。
    pub frames_completed: u64,
    /// 下一个待执行相位。
    pub pending: Option<PendingView>,
    /// 运行时是否仍在运行。
    pub running: bool,
    /// 运行时失败信息。
    pub failed: Option<String>,
    /// 最近一次断点命中。
    pub last_hit: Option<BreakHit>,
}

/// 调试推进结果。
#[derive(Debug, Clone, PartialEq)]
pub enum DebugOutcome {
    /// 命中断点，停在安全点。
    Paused(BreakHit),
    /// 单步提交了一个逻辑步。
    StepDone {
        /// 已提交的步。
        step: u64,
        /// 下一步待执行相位。
        pending: Option<PendingView>,
    },
    /// 运行时正常结束（退出或计划完成）。
    Completed {
        /// 已完成视觉帧数。
        frames_completed: u64,
        /// 已提交逻辑步数。
        steps_committed: u64,
    },
    /// 运行时失败。
    Failed {
        /// 失败信息。
        message: String,
        /// 命中的脚本错误断点。
        hit: Option<BreakHit>,
    },
    /// 预算内没有命中并仍在运行。
    BudgetExhausted {
        /// 本次推进完成的视觉帧数。
        frames: u64,
        /// 本次推进提交的逻辑步数。
        steps: u64,
    },
}

/// 调试会话：拥有驱动器、断点与上一相位字段快照。
pub struct DebugSession {
    driver: HeadlessDriver,
    breakpoints: Vec<Breakpoint>,
    previous_fields: BTreeMap<String, ProbeValue>,
    skip_point: Option<(u64, Option<u64>, Phase)>,
    last_hit: Option<BreakHit>,
}

/// 从失败报告 JSON 恢复现场并建立调试会话。
///
/// 使用报告中记录的规格与实际交付输入重建运行时，已交付输入不会重复注入。当前场景的产品或
/// 用例身份与报告不一致时返回 [`HarnessError::Scenario`]，不创建会话。
pub fn debug_session_from_report(
    scenario: &dyn Scenario,
    report_json: &str,
    breakpoints: Vec<Breakpoint>,
) -> Result<DebugSession, HarnessError> {
    let recording = recording_from_report_json(report_json)?;
    if scenario.spec().product != recording.spec.product || scenario.spec().case != recording.spec.case {
        return Err(HarnessError::Scenario(format!(
            "failure report identity {}/{} does not match current scenario {}/{}",
            recording.spec.product,
            recording.spec.case,
            scenario.spec().product,
            scenario.spec().case
        )));
    }
    let runtime = scenario.build()?;
    if runtime.clock().hz() != recording.spec.step_hz || runtime.clock().max_steps_per_frame() != recording.spec.max_steps_per_frame {
        return Err(HarnessError::Scenario(format!(
            "runtime clock ({} Hz, max {}) does not match failure report ({} Hz, max {})",
            runtime.clock().hz(),
            runtime.clock().max_steps_per_frame(),
            recording.spec.step_hz,
            recording.spec.max_steps_per_frame
        )));
    }
    let mut driver = HeadlessDriver::new(runtime);
    driver.runtime_mut().enable_trace(8192);
    scenario.register_probes(driver.inspectors_mut());
    for event in &recording.events {
        driver
            .runtime_mut()
            .push_input_at_step(event.step, event.kind.clone())
            .map_err(|err| HarnessError::Scenario(format!("recorded input rejected: {err}")))?;
    }
    let mut session = DebugSession::new(driver);
    for breakpoint in breakpoints {
        session.add_breakpoint(breakpoint);
    }
    Ok(session)
}

impl DebugSession {
    /// 用已配置探针的驱动器建立调试会话。
    pub fn new(driver: HeadlessDriver) -> Self {
        let previous_fields = driver.last_observation().map(|obs| obs.fields.clone()).unwrap_or_else(|| driver.snapshot_fields());
        Self { driver, breakpoints: Vec::new(), previous_fields, skip_point: None, last_hit: None }
    }

    /// 驱动器只读访问。
    pub fn driver(&self) -> &HeadlessDriver {
        &self.driver
    }

    /// 追加断点并返回其下标。
    pub fn add_breakpoint(&mut self, breakpoint: Breakpoint) -> usize {
        self.breakpoints.push(breakpoint);
        self.breakpoints.len() - 1
    }

    /// 清空断点。
    pub fn clear_breakpoints(&mut self) {
        self.breakpoints.clear();
        self.skip_point = None;
    }

    /// 当前断点列表。
    pub fn breakpoints(&self) -> &[Breakpoint] {
        &self.breakpoints
    }

    /// 读取当前探针字段。
    pub fn inspect(&self, field: &str) -> Option<ProbeValue> {
        self.driver.inspect(field)
    }

    /// 读取全部探针字段。
    pub fn snapshot(&self) -> BTreeMap<String, ProbeValue> {
        self.driver.snapshot_fields()
    }

    /// 调试状态快照。
    pub fn state(&self) -> DebugState {
        let runtime = self.driver.runtime();
        let counters = runtime.counters();
        DebugState {
            committed_step: counters.steps_committed,
            frames_completed: counters.frames_completed,
            pending: self.pending_view(),
            running: runtime.is_running(),
            failed: runtime.error_message().map(str::to_string),
            last_hit: self.last_hit.clone(),
        }
    }

    fn pending_view(&self) -> Option<PendingView> {
        self.driver.runtime().pending_point().map(|point| PendingView { frame: point.frame, step: point.step, phase: point.phase })
    }

    fn key(point: &sparkle_runtime::PendingPoint) -> (u64, Option<u64>, Phase) {
        (point.frame, point.step, point.phase)
    }

    fn begin_next_frame(&mut self) -> Result<bool, HarnessError> {
        if self.driver.runtime().pending_point().is_some() {
            return Ok(true);
        }
        let dt = self.driver.runtime().step_nanos_ceil();
        match self.driver.runtime_mut().begin_frame(dt) {
            Ok(_) => Ok(true),
            Err(RuntimeError::NotRunning) => Ok(false),
            Err(err) => Err(HarnessError::Runtime(err.to_string())),
        }
    }

    fn match_before(&self, point: &sparkle_runtime::PendingPoint) -> Option<(usize, HitReason, String)> {
        for (index, breakpoint) in self.breakpoints.iter().enumerate() {
            match breakpoint {
                Breakpoint::Tick(tick) if point.phase == Phase::Input && point.step == Some(*tick) => {
                    return Some((index, HitReason::Tick(*tick), format!("stopped before step {tick} input")));
                }
                Breakpoint::Phase { phase, step } if point.phase == *phase && (step.is_none() || *step == point.step) => {
                    return Some((
                        index,
                        HitReason::Phase { phase: *phase, step: point.step },
                        format!(
                            "stopped before phase {} at step {}",
                            phase.as_str(),
                            point.step.map(|s| s.to_string()).unwrap_or_else(|| "-".to_string())
                        ),
                    ));
                }
                _ => {}
            }
        }
        None
    }

    fn match_event(&self, events: &[ScriptEvent]) -> Option<(usize, HitReason, String)> {
        for (index, breakpoint) in self.breakpoints.iter().enumerate() {
            if let Breakpoint::Event(name) = breakpoint {
                if events.iter().any(|event| event.name == *name) {
                    return Some((index, HitReason::Event(name.clone()), format!("event `{name}` processed")));
                }
            }
        }
        None
    }

    fn match_field_change(
        &self,
        before: &BTreeMap<String, ProbeValue>,
        after: &BTreeMap<String, ProbeValue>,
    ) -> Option<(usize, HitReason, String)> {
        for (index, breakpoint) in self.breakpoints.iter().enumerate() {
            if let Breakpoint::FieldChanged { field, from } = breakpoint {
                let old = before.get(field).cloned().unwrap_or(ProbeValue::Absent);
                let new = after.get(field).cloned().unwrap_or(ProbeValue::Absent);
                if old == new {
                    continue;
                }
                if let Some(required) = from {
                    if !required.matches(&old, crate::scenario::Tolerance::exact()) {
                        continue;
                    }
                }
                return Some((
                    index,
                    HitReason::FieldChanged { field: field.clone(), before: old.clone(), after: new.clone() },
                    format!("field `{field}` changed from {old} to {new}"),
                ));
            }
        }
        None
    }

    fn script_error_breakpoint(&self) -> Option<usize> {
        self.breakpoints.iter().position(|bp| matches!(bp, Breakpoint::ScriptError))
    }

    fn paused(&mut self, hit: BreakHit) -> DebugOutcome {
        self.last_hit = Some(hit.clone());
        DebugOutcome::Paused(hit)
    }

    fn completed(&self) -> DebugOutcome {
        let counters = self.driver.runtime().counters();
        DebugOutcome::Completed { frames_completed: counters.frames_completed, steps_committed: counters.steps_committed }
    }

    /// 运行直到命中断点、正常结束、失败或完成 `max_frames` 个视觉帧。
    ///
    /// 若上次暂停在某个安全点，本次调用会先放行该安全点一次，不会重复消费输入。
    pub fn run_until_break(&mut self, max_frames: u64) -> Result<DebugOutcome, HarnessError> {
        let start_frames = self.driver.runtime().counters().frames_completed;
        let start_steps = self.driver.runtime().counters().steps_committed;
        let mut guard = 0u64;
        loop {
            guard += 1;
            if guard > 5_000_000 {
                return Err(HarnessError::Runtime("debug loop guard exceeded".to_string()));
            }
            if self.driver.runtime().pending_point().is_none() {
                if !self.driver.runtime().is_running() {
                    if let Some(message) = self.driver.runtime().error_message() {
                        let hit = match self.script_error_breakpoint() {
                            Some(index) => {
                                let hit = BreakHit {
                                    breakpoint_index: index,
                                    reason: HitReason::ScriptError(message.to_string()),
                                    frame: self.pending_view().map(|p| p.frame),
                                    step: self.pending_view().and_then(|p| p.step),
                                    phase: self.pending_view().map(|p| p.phase),
                                    committed_step: self.driver.runtime().counters().steps_committed,
                                    detail: message.to_string(),
                                };
                                self.last_hit = Some(hit.clone());
                                Some(hit)
                            }
                            None => None,
                        };
                        return Ok(DebugOutcome::Failed { message: message.to_string(), hit });
                    }
                    return Ok(self.completed());
                }
                let done = self.driver.runtime().counters().frames_completed - start_frames;
                if done >= max_frames {
                    return Ok(DebugOutcome::BudgetExhausted {
                        frames: done,
                        steps: self.driver.runtime().counters().steps_committed - start_steps,
                    });
                }
                if !self.begin_next_frame()? {
                    if let Some(message) = self.driver.runtime().error_message() {
                        return Ok(DebugOutcome::Failed { message: message.to_string(), hit: None });
                    }
                    return Ok(self.completed());
                }
            }
            let Some(point) = self.driver.runtime().pending_point()
            else {
                continue;
            };
            let view = PendingView { frame: point.frame, step: point.step, phase: point.phase };
            let key = Self::key(&point);
            if let Some((index, reason, detail)) = self.match_before(&point) {
                if self.skip_point == Some(key) {
                    self.skip_point = None;
                }
                else {
                    self.skip_point = Some(key);
                    let hit = BreakHit {
                        breakpoint_index: index,
                        reason,
                        frame: Some(view.frame),
                        step: view.step,
                        phase: Some(view.phase),
                        committed_step: self.driver.runtime().counters().steps_committed,
                        detail,
                    };
                    return Ok(self.paused(hit));
                }
            }
            match self.driver.execute_next_phase()? {
                Advance::Phase { frame, step, phase } => {
                    let current_fields = self.driver.snapshot_fields();
                    if phase == Phase::ScriptEvents {
                        let events: Vec<ScriptEvent> = self.driver.runtime().last_script_events().to_vec();
                        if let Some((index, reason, detail)) = self.match_event(&events) {
                            self.previous_fields = current_fields;
                            let hit = BreakHit {
                                breakpoint_index: index,
                                reason,
                                frame: Some(frame),
                                step,
                                phase: Some(phase),
                                committed_step: self.driver.runtime().counters().steps_committed,
                                detail,
                            };
                            return Ok(self.paused(hit));
                        }
                    }
                    if let Some((index, reason, detail)) = self.match_field_change(&self.previous_fields, &current_fields) {
                        self.previous_fields = current_fields;
                        let hit = BreakHit {
                            breakpoint_index: index,
                            reason,
                            frame: Some(frame),
                            step,
                            phase: Some(phase),
                            committed_step: self.driver.runtime().counters().steps_committed,
                            detail,
                        };
                        return Ok(self.paused(hit));
                    }
                    self.previous_fields = current_fields;
                }
                Advance::FrameComplete { .. } => {}
                Advance::Failed { message, frame, step, phase } => {
                    self.previous_fields = self.driver.snapshot_fields();
                    let hit = match self.script_error_breakpoint() {
                        Some(index) => {
                            let hit = BreakHit {
                                breakpoint_index: index,
                                reason: HitReason::ScriptError(message.clone()),
                                frame,
                                step,
                                phase: Some(phase),
                                committed_step: self.driver.runtime().counters().steps_committed,
                                detail: message.clone(),
                            };
                            self.last_hit = Some(hit.clone());
                            Some(hit)
                        }
                        None => None,
                    };
                    return Ok(DebugOutcome::Failed { message, hit });
                }
                Advance::Idle => return Ok(self.completed()),
            }
        }
    }

    /// 推进一个逻辑步并在 `CommandCommit` 后暂停；不命中普通断点。
    pub fn step_once(&mut self) -> Result<DebugOutcome, HarnessError> {
        let target = self.driver.runtime().counters().steps_committed + 1;
        let mut guard = 0u64;
        loop {
            guard += 1;
            if guard > 5_000_000 {
                return Err(HarnessError::Runtime("step_once guard exceeded".to_string()));
            }
            if self.driver.runtime().pending_point().is_none() {
                if !self.driver.runtime().is_running() {
                    if let Some(message) = self.driver.runtime().error_message() {
                        return Ok(DebugOutcome::Failed { message: message.to_string(), hit: None });
                    }
                    return Ok(self.completed());
                }
                if !self.begin_next_frame()? {
                    if let Some(message) = self.driver.runtime().error_message() {
                        return Ok(DebugOutcome::Failed { message: message.to_string(), hit: None });
                    }
                    return Ok(self.completed());
                }
            }
            match self.driver.execute_next_phase()? {
                Advance::Phase { phase, .. } => {
                    self.previous_fields = self.driver.snapshot_fields();
                    if phase == Phase::CommandCommit && self.driver.runtime().counters().steps_committed >= target {
                        let step = self.driver.runtime().counters().steps_committed;
                        let hit = BreakHit {
                            breakpoint_index: 0,
                            reason: HitReason::StepCompleted { step },
                            frame: self.pending_view().map(|p| p.frame),
                            step: Some(step),
                            phase: Some(phase),
                            committed_step: step,
                            detail: format!("step {step} committed"),
                        };
                        self.last_hit = Some(hit);
                        self.skip_point = None;
                        return Ok(DebugOutcome::StepDone { step, pending: self.pending_view() });
                    }
                }
                Advance::FrameComplete { .. } => {}
                Advance::Failed { message, .. } => {
                    self.previous_fields = self.driver.snapshot_fields();
                    return Ok(DebugOutcome::Failed { message, hit: None });
                }
                Advance::Idle => return Ok(self.completed()),
            }
        }
    }

    /// 运行时状态文本（便于诊断）。
    pub fn status(&self) -> RuntimeStatus {
        self.driver.runtime().status().clone()
    }
}
