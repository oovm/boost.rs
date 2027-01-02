//! 无头驱动：在正式运行时相位推进路径上执行用例计划并采集观测。

use std::collections::VecDeque;

use sparkle_runtime::{Advance, Phase, Runtime};

use crate::{
    observe::{Inspectors, Observation, ProbeValue},
    replay::FirstDiff,
    report::{AssertionOutcome, FailureBundle, RunStatus, TestReport, evaluate_expectations, failure_bundle},
    scenario::{FramePlan, HarnessError, Need, Scenario, ScenarioSpec, TestMode},
};

/// 计划执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanExecution {
    /// 已执行视觉帧数。
    pub frames_run: u64,
    /// 已提交逻辑步数。
    pub committed_steps: u64,
    /// 运行时失败信息；无失败为 `None`。
    pub failure: Option<String>,
    /// 由命令产生的退出码。
    pub exit_code: Option<i32>,
    /// 采集到的观测条数。
    pub observations: usize,
}

/// 外部产品观察器：随无头驱动器走与窗口相同的 Runtime 相位，但不接管时钟或推进。
pub trait PhaseObserver {
    /// 一帧已开始规划（尚未执行任何相位）。
    fn on_frame_begin(&mut self, _info: &sparkle_runtime::FrameInfo) {}
    /// 一个相位已完成或帧已结束/失败。
    fn on_advance(&mut self, _advance: &Advance) {}
}

/// 无头驱动器：拥有运行时、探针集合与有界观测缓冲。
pub struct HeadlessDriver {
    runtime: Runtime,
    inspectors: Inspectors,
    observations: VecDeque<Observation>,
    observation_capacity: usize,
    dropped_observations: u64,
    observer: Option<Box<dyn PhaseObserver>>,
}

impl HeadlessDriver {
    /// 用默认观测容量（65536 条相位记录）构造驱动器。
    pub fn new(runtime: Runtime) -> Self {
        Self::with_observation_capacity(runtime, 65_536)
    }

    /// 指定观测容量；容量为 0 时不保存观测并计数丢弃。
    pub fn with_observation_capacity(runtime: Runtime, capacity: usize) -> Self {
        Self { runtime, inspectors: Inspectors::new(), observations: VecDeque::new(), observation_capacity: capacity, dropped_observations: 0, observer: None }
    }

    /// 挂接产品相位观察器（只读回调，不得直接推进另一套时钟）。
    pub fn set_observer(&mut self, observer: Box<dyn PhaseObserver>) {
        self.observer = Some(observer);
    }

    /// 运行时只读访问。
    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// 运行时可变访问（注册系统、脚本处理器与初始资源）。
    pub fn runtime_mut(&mut self) -> &mut Runtime {
        &mut self.runtime
    }

    /// 探针集合只读访问。
    pub fn inspectors(&self) -> &Inspectors {
        &self.inspectors
    }

    /// 探针集合可变访问。
    pub fn inspectors_mut(&mut self) -> &mut Inspectors {
        &mut self.inspectors
    }

    /// 已保存的观测记录（按时间顺序）。
    pub fn observations(&self) -> &VecDeque<Observation> {
        &self.observations
    }

    /// 最近一条观测。
    pub fn last_observation(&self) -> Option<&Observation> {
        self.observations.back()
    }

    /// 因容量限制被丢弃的观测条数。
    pub fn dropped_observations(&self) -> u64 {
        self.dropped_observations
    }

    /// 读出单个探针字段。
    pub fn inspect(&self, field: &str) -> Option<ProbeValue> {
        self.inspectors.evaluate(field, self.runtime.world())
    }

    /// 读出全部探针快照。
    pub fn snapshot_fields(&self) -> std::collections::BTreeMap<String, ProbeValue> {
        self.inspectors.snapshot(self.runtime.world())
    }

    /// 把用例输入排程进运行时；混用原始输入与产品命令时拒绝。
    pub fn prepare_inputs(&mut self, spec: &ScenarioSpec) -> Result<(), HarnessError> {
        spec.validate()?;
        if !self.runtime.delivered_inputs().is_empty() {
            return Err(HarnessError::InvalidSpec("inputs must be prepared on a fresh runtime".to_string()));
        }
        for (step, kind) in &spec.inputs {
            self.runtime.push_input_at_step(*step, kind.clone())?;
        }
        Ok(())
    }

    /// 开始一个视觉帧。
    pub fn begin_frame(&mut self, dt_nanos: u64) -> Result<sparkle_runtime::FrameInfo, HarnessError> {
        let info = self.runtime.begin_frame(dt_nanos)?;
        if let Some(observer) = self.observer.as_mut() {
            observer.on_frame_begin(&info);
        }
        Ok(info)
    }

    /// 开始一个视觉帧：本帧逻辑步数由宿主权威时钟显式给出。
    pub fn begin_frame_with_steps(&mut self, steps: u32, dt_nanos: u64) -> Result<sparkle_runtime::FrameInfo, HarnessError> {
        let info = self.runtime.begin_frame_with_steps(steps, dt_nanos)?;
        if let Some(observer) = self.observer.as_mut() {
            observer.on_frame_begin(&info);
        }
        Ok(info)
    }

    /// 推进下一个相位，并在相位完成后采集观测。
    pub fn execute_next_phase(&mut self) -> Result<Advance, HarnessError> {
        let advance = self.runtime.run_next_phase();
        if let Some(observer) = self.observer.as_mut() {
            observer.on_advance(&advance);
        }
        match &advance {
            Advance::Phase { frame, step, phase } => {
                self.push_observation(*frame, *step, *phase);
            }
            Advance::FrameComplete { frame, .. } => {
                // DrawPrepare 是帧的最后一个相位，其完成以 FrameComplete 返回；仍记录其相位观测。
                self.push_observation(*frame, None, Phase::DrawPrepare);
            }
            Advance::Failed { frame, step, phase, .. } => {
                let frame = frame.unwrap_or_else(|| self.runtime.counters().frames_started.max(1));
                self.push_observation(frame, *step, *phase);
            }
            Advance::Idle => {}
        }
        Ok(advance)
    }

    fn push_observation(&mut self, frame: u64, step: Option<u64>, phase: Phase) {
        let fields = self.inspectors.snapshot(self.runtime.world());
        let record = self.runtime.last_phase_record();
        let pressed = record.map(|r| r.pressed.clone()).unwrap_or_default();
        let released = record.map(|r| r.released.clone()).unwrap_or_default();
        let script_events =
            if phase == Phase::ScriptEvents { self.runtime.last_script_events().iter().map(|e| e.name.clone()).collect() } else { Vec::new() };
        let commands =
            if phase == Phase::CommandCommit { self.runtime.last_committed_commands().iter().map(|c| c.label()).collect() } else { Vec::new() };
        let counters = self.runtime.counters();
        let observation = Observation {
            frame,
            step,
            phase,
            committed_step: counters.steps_committed,
            fields,
            pressed,
            released,
            script_events,
            commands,
            frame_end_runs: counters.frame_end_runs,
            script_query_refreshes: counters.script_query_refreshes,
        };
        if self.observation_capacity == 0 {
            self.dropped_observations += 1;
            return;
        }
        self.observations.push_back(observation);
        while self.observations.len() > self.observation_capacity {
            self.observations.pop_front();
            self.dropped_observations += 1;
        }
    }

    /// 按生产路径执行一帧并返回报告；失败时返回错误。
    pub fn frame(&mut self, dt_nanos: u64) -> Result<PlanExecution, HarnessError> {
        execute_plan_with(self, &[dt_nanos])
    }

    /// 按宿主权威时钟显式给出的逻辑步数执行一帧（相位、观测与计数同生产路径）。
    pub fn frame_with_steps(&mut self, steps: u32, dt_nanos: u64) -> Result<PlanExecution, HarnessError> {
        let mut execution = PlanExecution { frames_run: 0, committed_steps: 0, failure: None, exit_code: None, observations: 0 };
        if self.runtime.is_running() {
            let mut failure = None;
            match self.begin_frame_with_steps(steps, dt_nanos) {
                Ok(_) => {
                    let (completed, step_failure) = self.run_frame_phases()?;
                    if completed {
                        execution.frames_run += 1;
                    }
                    failure = step_failure;
                }
                Err(err) if !self.runtime.is_running() => {
                    let _ = err;
                }
                Err(err) => return Err(err),
            }
            execution.failure = failure;
        }
        let counters = self.runtime.counters().clone();
        execution.committed_steps = counters.steps_committed;
        execution.exit_code = self.runtime.exit_code();
        execution.observations = self.observations().len();
        Ok(execution)
    }

    /// 跑完当前帧的全部相位；返回（是否到达 FrameComplete，运行失败信息）。
    fn run_frame_phases(&mut self) -> Result<(bool, Option<String>), HarnessError> {
        loop {
            match self.execute_next_phase()? {
                Advance::Phase { .. } => {}
                Advance::FrameComplete { .. } => return Ok((true, None)),
                Advance::Failed { message, .. } => return Ok((false, Some(message))),
                Advance::Idle => return Ok((false, None)),
            }
        }
    }

    /// 按「一帧精确推进一步」执行 `n` 个逻辑步。
    pub fn step(&mut self, n: u64) -> Result<PlanExecution, HarnessError> {
        execute_plan(self, &FramePlan::Steps(n))
    }
}

/// 按帧计划执行。
pub fn execute_plan(driver: &mut HeadlessDriver, plan: &FramePlan) -> Result<PlanExecution, HarnessError> {
    match plan {
        FramePlan::Steps(n) => {
            let dt = driver.runtime().step_nanos_ceil();
            let dts = vec![dt; *n as usize];
            execute_plan_with(driver, &dts)
        }
        FramePlan::Frames(dts) => execute_plan_with(driver, dts),
    }
}

fn execute_plan_with(driver: &mut HeadlessDriver, dts: &[u64]) -> Result<PlanExecution, HarnessError> {
    let mut frames_run = 0u64;
    let mut failure: Option<String> = None;
    for dt in dts {
        if !driver.runtime().is_running() {
            break;
        }
        match driver.begin_frame(*dt) {
            Ok(_) => {}
            Err(err) if !driver.runtime().is_running() => {
                let _ = err;
                break;
            }
            Err(err) => return Err(err),
        }
        loop {
            match driver.execute_next_phase()? {
                Advance::Phase { .. } => {}
                Advance::FrameComplete { .. } => {
                    frames_run += 1;
                    break;
                }
                Advance::Failed { message, .. } => {
                    failure = Some(message);
                    break;
                }
                Advance::Idle => break,
            }
        }
        if failure.is_some() {
            break;
        }
    }
    let counters = driver.runtime().counters().clone();
    Ok(PlanExecution {
        frames_run,
        committed_steps: counters.steps_committed,
        failure,
        exit_code: driver.runtime().exit_code(),
        observations: driver.observations().len(),
    })
}

/// 运行一个完整场景并产生结构化报告；不创建窗口、不初始化 GPU。
pub fn run_scenario(scenario: &dyn Scenario) -> TestReport {
    let spec = scenario.spec().clone();
    let rerun = rerun_command(&spec);
    if !matches!(spec.mode, TestMode::Sim | TestMode::Frame) {
        return unsupported_report(
            &spec,
            &rerun,
            format!("mode `{}` requires window/GPU/device services not available in headless crate", spec.mode.as_str()),
        );
    }
    let capabilities = scenario.capabilities();
    for need in [Need::Step, Need::Observe] {
        if let Err(HarnessError::Unsupported(reason)) = capabilities.require(need) {
            return unsupported_report(&spec, &rerun, reason);
        }
    }
    if let Err(err) = spec.validate() {
        return blocked_report(&spec, &rerun, err.to_string());
    }
    let runtime = match scenario.build() {
        Ok(r) => r,
        Err(HarnessError::Unsupported(reason)) => return unsupported_report(&spec, &rerun, reason),
        Err(err) => return blocked_report(&spec, &rerun, err.to_string()),
    };
    if runtime.clock().hz() != spec.step_hz || runtime.clock().max_steps_per_frame() != spec.max_steps_per_frame {
        return blocked_report(
            &spec,
            &rerun,
            format!(
                "runtime clock ({} Hz, max {}) does not match spec ({} Hz, max {})",
                runtime.clock().hz(),
                runtime.clock().max_steps_per_frame(),
                spec.step_hz,
                spec.max_steps_per_frame
            ),
        );
    }
    let mut driver = HeadlessDriver::new(runtime);
    driver.runtime_mut().enable_trace(8192);
    scenario.register_probes(driver.inspectors_mut());
    if let Err(err) = driver.prepare_inputs(&spec) {
        return blocked_report(&spec, &rerun, err.to_string());
    }
    let execution = match execute_plan(&mut driver, &spec.plan) {
        Ok(e) => e,
        Err(err) => return blocked_report(&spec, &rerun, err.to_string()),
    };
    let expectations = scenario.expectations();
    let mut assertions: Vec<AssertionOutcome> = evaluate_expectations(&expectations, &driver);
    if assertions.is_empty() {
        assertions.push(AssertionOutcome {
            expectation: "scenario must declare at least one expectation".to_string(),
            passed: false,
            detail: Some("空断言不计通过".to_string()),
            first_diff: None,
        });
    }
    let mut runtime_error = execution.failure.clone();
    if let Some(error) = driver.runtime().error_message() {
        runtime_error = Some(error.to_string());
    }
    let runtime_failed = runtime_error.is_some();
    if runtime_failed {
        assertions.push(AssertionOutcome {
            expectation: "runtime completes without failure".to_string(),
            passed: false,
            detail: Some(runtime_error.clone().unwrap_or_default()),
            first_diff: None,
        });
    }
    let first_failed = assertions.iter().find(|a| !a.passed).cloned();
    let first_diff = first_failed.as_ref().and_then(|a| a.first_diff.clone());
    let status = if runtime_failed {
        RunStatus::Crashed
    }
    else if first_failed.is_some() {
        RunStatus::AssertionFailed
    }
    else {
        RunStatus::Passed
    };
    let failure = if status == RunStatus::Passed {
        None
    }
    else {
        Some(failure_bundle(&spec, &rerun, &driver, first_diff.clone(), runtime_error.clone()))
    };
    let counters = driver.runtime().counters().clone();
    TestReport {
        product: spec.product.clone(),
        case: spec.case.clone(),
        mode: spec.mode,
        seed: spec.seed,
        status,
        assertions,
        steps_committed: counters.steps_committed,
        frames_completed: counters.frames_completed,
        first_diff,
        failure,
        rerun_command: rerun,
        windows_created: 0,
        observations: driver.observations().len(),
        dropped_observations: driver.dropped_observations(),
        pending_inputs: driver.runtime().pending_inputs().len(),
        runtime_error,
    }
}

fn rerun_command(spec: &ScenarioSpec) -> String {
    format!("spark test --game {} --case {} --seed {} --mode {}", spec.product, spec.case, spec.seed, spec.mode.as_str())
}

fn unsupported_report(spec: &ScenarioSpec, rerun: &str, reason: String) -> TestReport {
    TestReport {
        product: spec.product.clone(),
        case: spec.case.clone(),
        mode: spec.mode,
        seed: spec.seed,
        status: RunStatus::Unsupported,
        assertions: vec![AssertionOutcome {
            expectation: "supported execution mode".to_string(),
            passed: false,
            detail: Some(reason.clone()),
            first_diff: None,
        }],
        steps_committed: 0,
        frames_completed: 0,
        first_diff: None,
        failure: Some(FailureBundle {
            spec: spec.clone(),
            inputs: Vec::new(),
            observations: Vec::new(),
            scenario: format!("{}/{}", spec.product, spec.case),
            seed: spec.seed,
            last_committed_step: 0,
            last_phase: None,
            first_diff: None,
            timeline_tail: Vec::new(),
            rerun_command: rerun.to_string(),
            reason: Some(reason),
        }),
        rerun_command: rerun.to_string(),
        windows_created: 0,
        observations: 0,
        dropped_observations: 0,
        pending_inputs: 0,
        runtime_error: None,
    }
}

pub(crate) fn blocked_report(spec: &ScenarioSpec, rerun: &str, reason: String) -> TestReport {
    TestReport {
        product: spec.product.clone(),
        case: spec.case.clone(),
        mode: spec.mode,
        seed: spec.seed,
        status: RunStatus::Blocked,
        assertions: vec![AssertionOutcome {
            expectation: "required inputs and runtime preconditions".to_string(),
            passed: false,
            detail: Some(reason.clone()),
            first_diff: None,
        }],
        steps_committed: 0,
        frames_completed: 0,
        first_diff: None,
        failure: Some(FailureBundle {
            spec: spec.clone(),
            inputs: Vec::new(),
            observations: Vec::new(),
            scenario: format!("{}/{}", spec.product, spec.case),
            seed: spec.seed,
            last_committed_step: 0,
            last_phase: None,
            first_diff: None,
            timeline_tail: Vec::new(),
            rerun_command: rerun.to_string(),
            reason: Some(reason),
        }),
        rerun_command: rerun.to_string(),
        windows_created: 0,
        observations: 0,
        dropped_observations: 0,
        pending_inputs: 0,
        runtime_error: None,
    }
}

/// 把 `FirstDiff` 并入报告（供回放复用）。
pub fn report_with_first_diff(
    spec: &ScenarioSpec,
    driver: &HeadlessDriver,
    first_diff: Option<FirstDiff>,
    runtime_error: Option<String>,
) -> TestReport {
    let rerun = rerun_command(spec);
    let status = if runtime_error.is_some() {
        RunStatus::Crashed
    }
    else if first_diff.is_some() {
        RunStatus::AssertionFailed
    }
    else {
        RunStatus::Passed
    };
    let failure =
        if status == RunStatus::Passed { None } else { Some(failure_bundle(spec, &rerun, driver, first_diff.clone(), runtime_error.clone())) };
    let counters = driver.runtime().counters().clone();
    TestReport {
        product: spec.product.clone(),
        case: spec.case.clone(),
        mode: spec.mode,
        seed: spec.seed,
        status,
        assertions: Vec::new(),
        steps_committed: counters.steps_committed,
        frames_completed: counters.frames_completed,
        first_diff,
        failure,
        rerun_command: rerun,
        windows_created: 0,
        observations: driver.observations().len(),
        dropped_observations: driver.dropped_observations(),
        pending_inputs: driver.runtime().pending_inputs().len(),
        runtime_error,
    }
}
