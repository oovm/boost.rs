//! 录制、回放与首次差异定位。

use std::collections::BTreeSet;

use sparkle_runtime::{InputEventKind, Phase};

use crate::{
    driver::{HeadlessDriver, blocked_report, execute_plan, report_with_first_diff},
    json,
    observe::{Observation, ProbeValue},
    report::TestReport,
    scenario::{HarnessError, Scenario, ScenarioSpec, input_kind_from_value},
};

/// 录制的一条输入。
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedInput {
    /// 实际交付逻辑步。
    pub step: u64,
    /// 原始入队序号。
    pub seq: u64,
    /// 事件种类。
    pub kind: InputEventKind,
}

/// 一次会话录制：规格、实际交付输入与逐相位观测。
#[derive(Debug, Clone)]
pub struct SessionRecording {
    /// 会话规格（含种子、时钟与帧计划）。
    pub spec: ScenarioSpec,
    /// 实际交付的输入序列。
    pub events: Vec<RecordedInput>,
    /// 录制的逐相位观测。
    pub observations: Vec<Observation>,
}

/// 首次差异。
#[derive(Debug, Clone, PartialEq)]
pub struct FirstDiff {
    /// 在观测序列中的下标（0 起始）。
    pub index: usize,
    /// 观测所属视觉帧。
    pub frame: u64,
    /// 观测所属逻辑步。
    pub step: Option<u64>,
    /// 观测相位。
    pub phase: Phase,
    /// 首个不同字段或结构项。
    pub field: String,
    /// 左侧（基线/期望）值。
    pub expected: ProbeValue,
    /// 右侧（候选/实际）值。
    pub actual: ProbeValue,
}

impl FirstDiff {
    /// 单行文本描述。
    pub fn describe(&self) -> String {
        format!(
            "first diff at frame {} step {} phase {} field `{}`: expected {} actual {}",
            self.frame,
            self.step.map(|s| s.to_string()).unwrap_or_else(|| "-".to_string()),
            self.phase.as_str(),
            self.field,
            self.expected,
            self.actual
        )
    }
}

fn values_differ(left: &ProbeValue, right: &ProbeValue) -> bool {
    match (left, right) {
        (ProbeValue::Float(a), ProbeValue::Float(b)) if a.is_nan() && b.is_nan() => false,
        _ => left != right,
    }
}

fn list_text<T: std::fmt::Display>(items: &[T]) -> ProbeValue {
    let joined = items.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
    ProbeValue::Text(joined)
}

/// 逐观测、逐相位、逐字段扫描首次差异；不会只比较末帧，也不会对非单调差异二分。
pub fn first_divergence(left: &[Observation], right: &[Observation]) -> Option<FirstDiff> {
    let common = left.len().min(right.len());
    for index in 0..common {
        let a = &left[index];
        let b = &right[index];
        if a.frame != b.frame {
            return Some(FirstDiff {
                index,
                frame: a.frame,
                step: a.step,
                phase: a.phase,
                field: "frame".to_string(),
                expected: ProbeValue::Int(a.frame as i64),
                actual: ProbeValue::Int(b.frame as i64),
            });
        }
        if a.step != b.step {
            return Some(FirstDiff {
                index,
                frame: a.frame,
                step: a.step,
                phase: a.phase,
                field: "step".to_string(),
                expected: a.step.map_or(ProbeValue::Null, |s| ProbeValue::Int(s as i64)),
                actual: b.step.map_or(ProbeValue::Null, |s| ProbeValue::Int(s as i64)),
            });
        }
        if a.phase != b.phase {
            return Some(FirstDiff {
                index,
                frame: a.frame,
                step: a.step,
                phase: a.phase,
                field: "phase".to_string(),
                expected: ProbeValue::Text(a.phase.as_str().to_string()),
                actual: ProbeValue::Text(b.phase.as_str().to_string()),
            });
        }
        let keys: BTreeSet<&String> = a.fields.keys().chain(b.fields.keys()).collect();
        for key in keys {
            let expected = a.fields.get(key).cloned().unwrap_or(ProbeValue::Absent);
            let actual = b.fields.get(key).cloned().unwrap_or(ProbeValue::Absent);
            if values_differ(&expected, &actual) {
                return Some(FirstDiff { index, frame: a.frame, step: a.step, phase: a.phase, field: key.clone(), expected, actual });
            }
        }
        if a.pressed != b.pressed {
            return Some(FirstDiff {
                index,
                frame: a.frame,
                step: a.step,
                phase: a.phase,
                field: "input.pressed".to_string(),
                expected: list_text(&a.pressed),
                actual: list_text(&b.pressed),
            });
        }
        if a.released != b.released {
            return Some(FirstDiff {
                index,
                frame: a.frame,
                step: a.step,
                phase: a.phase,
                field: "input.released".to_string(),
                expected: list_text(&a.released),
                actual: list_text(&b.released),
            });
        }
        if a.script_events != b.script_events {
            return Some(FirstDiff {
                index,
                frame: a.frame,
                step: a.step,
                phase: a.phase,
                field: "script_events".to_string(),
                expected: list_text(&a.script_events),
                actual: list_text(&b.script_events),
            });
        }
        if a.commands != b.commands {
            return Some(FirstDiff {
                index,
                frame: a.frame,
                step: a.step,
                phase: a.phase,
                field: "commands".to_string(),
                expected: list_text(&a.commands),
                actual: list_text(&b.commands),
            });
        }
        if a.frame_end_runs != b.frame_end_runs {
            return Some(FirstDiff {
                index,
                frame: a.frame,
                step: a.step,
                phase: a.phase,
                field: "frame_end_runs".to_string(),
                expected: ProbeValue::Int(a.frame_end_runs as i64),
                actual: ProbeValue::Int(b.frame_end_runs as i64),
            });
        }
        if a.script_query_refreshes != b.script_query_refreshes {
            return Some(FirstDiff {
                index,
                frame: a.frame,
                step: a.step,
                phase: a.phase,
                field: "script_query_refreshes".to_string(),
                expected: ProbeValue::Int(a.script_query_refreshes as i64),
                actual: ProbeValue::Int(b.script_query_refreshes as i64),
            });
        }
    }
    if left.len() != right.len() {
        let (frame, step, phase) = match (left.get(common), right.get(common)) {
            (Some(a), _) => (a.frame, a.step, a.phase),
            (None, Some(b)) => (b.frame, b.step, b.phase),
            (None, None) => (0, None, Phase::Input),
        };
        let (expected, actual) = if left.len() > right.len() {
            (ProbeValue::Text("present".to_string()), ProbeValue::Absent)
        }
        else {
            (ProbeValue::Absent, ProbeValue::Text("present".to_string()))
        };
        return Some(FirstDiff { index: common, frame, step, phase, field: "observation".to_string(), expected, actual });
    }
    None
}

/// 比较两次运行的观测序列。
pub fn diff_observations(left: &[Observation], right: &[Observation]) -> Option<FirstDiff> {
    first_divergence(left, right)
}

/// 回放结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayOutcome {
    /// 回放报告。
    pub report: TestReport,
    /// 与录制相比的首次差异；无差异为 `None`。
    pub diff: Option<FirstDiff>,
    /// 回放产生的观测。
    pub observations: Vec<Observation>,
    /// 回放期间的运行失败信息。
    pub execution_error: Option<String>,
}

/// 读回一个驱动器的录制快照。
pub fn export_recording(driver: &HeadlessDriver, spec: &ScenarioSpec) -> SessionRecording {
    SessionRecording {
        spec: spec.clone(),
        events: driver.runtime().delivered_inputs().iter().map(|e| RecordedInput { step: e.step, seq: e.seq, kind: e.kind.clone() }).collect(),
        observations: driver.observations().iter().cloned().collect(),
    }
}

/// 从失败报告 JSON 恢复会话录制（规格、实际交付输入与逐相位观测）。
///
/// 报告必须含非空失败现场包；缺字段或字段类型不符时返回 [`HarnessError::InvalidSpec`]。
pub fn recording_from_report_json(report_json: &str) -> Result<SessionRecording, HarnessError> {
    let value = json::parse(report_json).map_err(|err| HarnessError::InvalidSpec(format!("invalid report JSON: {err}")))?;
    let schema = value
        .get("schema")
        .and_then(json::Value::as_str)
        .ok_or_else(|| HarnessError::InvalidSpec("report schema version is missing".to_string()))?;
    if schema != "sparkle.harness.report/v1" {
        return Err(HarnessError::InvalidSpec(format!("unsupported report schema `{schema}`")));
    }
    let failure = value
        .get("failure")
        .filter(|failure| !failure.is_null())
        .ok_or_else(|| HarnessError::InvalidSpec("report has no failure bundle to replay".to_string()))?;
    let spec_value = failure.get("spec").ok_or_else(|| HarnessError::InvalidSpec("failure bundle has no scenario spec".to_string()))?;
    let spec = ScenarioSpec::from_value(spec_value)?;
    let inputs_value = failure
        .get("inputs")
        .and_then(json::Value::as_array)
        .ok_or_else(|| HarnessError::InvalidSpec("failure bundle `inputs` must be an array".to_string()))?;
    let mut events = Vec::with_capacity(inputs_value.len());
    for input in inputs_value {
        let step = input
            .get("step")
            .and_then(json::Value::as_u64)
            .ok_or_else(|| HarnessError::InvalidSpec("failure input `step` must be an unsigned integer".to_string()))?;
        let seq = input
            .get("seq")
            .and_then(json::Value::as_u64)
            .ok_or_else(|| HarnessError::InvalidSpec("failure input `seq` must be an unsigned integer".to_string()))?;
        let kind_value = input.get("kind").ok_or_else(|| HarnessError::InvalidSpec("failure input `kind` missing".to_string()))?;
        events.push(RecordedInput { step, seq, kind: input_kind_from_value(kind_value)? });
    }
    let observations_value = failure
        .get("observations")
        .and_then(json::Value::as_array)
        .ok_or_else(|| HarnessError::InvalidSpec("failure bundle `observations` must be an array".to_string()))?;
    let mut observations = Vec::with_capacity(observations_value.len());
    for item in observations_value {
        observations
            .push(Observation::from_value(item).map_err(|err| HarnessError::InvalidSpec(format!("invalid failure observation: {err}")))?);
    }
    let version = failure
        .get("recording_version")
        .and_then(json::Value::as_u64)
        .ok_or_else(|| HarnessError::InvalidSpec("failure bundle `recording_version` is missing".to_string()))?;
    if version != u64::from(crate::report::RECORDING_VERSION) {
        return Err(HarnessError::InvalidSpec(format!(
            "unsupported recording version `{version}` (expected {})",
            crate::report::RECORDING_VERSION
        )));
    }
    let dependency = failure
        .get("dependency_identity")
        .and_then(json::Value::as_str)
        .ok_or_else(|| HarnessError::InvalidSpec("failure bundle `dependency_identity` is missing".to_string()))?;
    let expected_dependency = crate::report::recording_dependency_identity();
    if dependency != expected_dependency.as_str() {
        return Err(HarnessError::InvalidSpec(format!(
            "recording dependency identity `{dependency}` does not match current `{expected_dependency}`"
        )));
    }
    let fingerprint = failure
        .get("fixture_fingerprint")
        .and_then(json::Value::as_str)
        .ok_or_else(|| HarnessError::InvalidSpec("failure bundle `fixture_fingerprint` is missing".to_string()))?;
    let expected_fingerprint = crate::report::fixture_fingerprint(&spec, &events, &observations);
    if fingerprint != expected_fingerprint {
        return Err(HarnessError::InvalidSpec(format!(
            "fixture fingerprint `{fingerprint}` does not match recomputed `{expected_fingerprint}`"
        )));
    }
    Ok(SessionRecording { spec, events, observations })
}

/// 用新会话重放失败报告并对照其录制观测扫描首次差异。
///
/// 当前场景的产品或用例身份与报告不一致时由 [`replay_recording`] 返回 `blocked`，不尝试回放。
pub fn replay_from_report_json(scenario: &dyn Scenario, report_json: &str) -> Result<ReplayOutcome, HarnessError> {
    let recording = recording_from_report_json(report_json)?;
    Ok(replay_recording(scenario, &recording))
}

/// 用同一份输入在新的运行时里回放，并扫描与录制的首次差异。
///
/// 产品或用例身份不一致时返回 `blocked`，不尝试回放。
pub fn replay_recording(scenario: &dyn Scenario, recording: &SessionRecording) -> ReplayOutcome {
    let spec = recording.spec.clone();
    if scenario.spec().product != spec.product || scenario.spec().case != spec.case {
        let report = blocked_report(
            &spec,
            &format!("spark replay --game {} --case {}", spec.product, spec.case),
            format!(
                "recording identity {}/{} does not match current scenario {}/{}",
                spec.product,
                spec.case,
                scenario.spec().product,
                scenario.spec().case
            ),
        );
        return ReplayOutcome { report, diff: None, observations: Vec::new(), execution_error: None };
    }
    let runtime = match scenario.build() {
        Ok(runtime) => runtime,
        Err(HarnessError::Unsupported(reason)) => {
            let report = blocked_report(&spec, "", format!("unsupported: {reason}"));
            return ReplayOutcome { report, diff: None, observations: Vec::new(), execution_error: None };
        }
        Err(err) => {
            let report = blocked_report(&spec, "", err.to_string());
            return ReplayOutcome { report, diff: None, observations: Vec::new(), execution_error: Some(err.to_string()) };
        }
    };
    if runtime.clock().hz() != spec.step_hz || runtime.clock().max_steps_per_frame() != spec.max_steps_per_frame {
        let report = blocked_report(
            &spec,
            "",
            format!(
                "runtime clock ({} Hz, max {}) does not match recording ({} Hz, max {})",
                runtime.clock().hz(),
                runtime.clock().max_steps_per_frame(),
                spec.step_hz,
                spec.max_steps_per_frame
            ),
        );
        return ReplayOutcome { report, diff: None, observations: Vec::new(), execution_error: None };
    }
    let mut driver = HeadlessDriver::new(runtime);
    driver.runtime_mut().enable_trace(8192);
    scenario.register_probes(driver.inspectors_mut());
    for event in &recording.events {
        if let Err(err) = driver.runtime_mut().push_input_at_step(event.step, event.kind.clone()) {
            let report = blocked_report(&spec, "", format!("recorded input rejected: {err}"));
            return ReplayOutcome { report, diff: None, observations: Vec::new(), execution_error: None };
        }
    }
    let execution = match execute_plan(&mut driver, &spec.plan) {
        Ok(execution) => execution,
        Err(err) => {
            let report = blocked_report(&spec, "", err.to_string());
            return ReplayOutcome { report, diff: None, observations: Vec::new(), execution_error: Some(err.to_string()) };
        }
    };
    let observations: Vec<Observation> = driver.observations().iter().cloned().collect();
    let runtime_error = driver.runtime().error_message().map(str::to_string).or(execution.failure);
    let diff = first_divergence(&recording.observations, &observations);
    let report = report_with_first_diff(&spec, &driver, diff.clone(), runtime_error.clone());
    ReplayOutcome { report, diff, observations, execution_error: runtime_error }
}
