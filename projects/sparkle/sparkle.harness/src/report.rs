//! 结构化测试报告与断言求值。

use std::fmt;

use sparkle_runtime::Phase;

use crate::{
    driver::HeadlessDriver,
    json,
    observe::{Observation, ProbeValue},
    replay::{FirstDiff, RecordedInput},
    scenario::{Expectation, ScenarioSpec},
};

/// 测试结论；各状态互斥。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    /// 全部断言通过且正常运行。
    Passed,
    /// 断言失败或运行时脚本失败。
    AssertionFailed,
    /// 运行期失败（产品脚本错误、内部 panic 等）。
    Crashed,
    /// 超时（由外部调度器判定并写入）。
    TimedOut,
    /// 缺少必要输入或前置条件。
    Blocked,
    /// 当前平台/模式未支持。
    Unsupported,
    /// 显式跳过。
    Skipped,
    /// 被取消。
    Cancelled,
}

impl RunStatus {
    /// 稳定小写名称。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::AssertionFailed => "assertion_failed",
            Self::Crashed => "crashed",
            Self::TimedOut => "timed_out",
            Self::Blocked => "blocked",
            Self::Unsupported => "unsupported",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }

    /// 是否属于通过。
    pub const fn is_success(self) -> bool {
        matches!(self, Self::Passed)
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 单条断言的求值结果。
#[derive(Debug, Clone, PartialEq)]
pub struct AssertionOutcome {
    /// 断言文本。
    pub expectation: String,
    /// 是否通过。
    pub passed: bool,
    /// 失败细节。
    pub detail: Option<String>,
    /// 字段断言失败时的结构化首次差异。
    pub first_diff: Option<FirstDiff>,
}

/// 失败现场包：最小复现、定位与重跑命令。
#[derive(Debug, Clone, PartialEq)]
pub struct FailureBundle {
    /// 失败时的完整用例规格（含时钟、帧计划与输入通道）。
    pub spec: ScenarioSpec,
    /// 失败前实际交付的输入序列，可直接用于复跑与调试。
    pub inputs: Vec<RecordedInput>,
    /// 失败前保留的逐相位观测；用于回放首差比较与调试现场检查。
    pub observations: Vec<Observation>,
    /// `product/case`。
    pub scenario: String,
    /// 随机种子。
    pub seed: u64,
    /// 失败时已提交逻辑步数。
    pub last_committed_step: u64,
    /// 最后观测相位。
    pub last_phase: Option<Phase>,
    /// 首次差异。
    pub first_diff: Option<FirstDiff>,
    /// 最近若干条观测摘要。
    pub timeline_tail: Vec<String>,
    /// 重跑命令文本。
    pub rerun_command: String,
    /// 失败原因（阻塞/不支持/运行时错误）。
    pub reason: Option<String>,
}

/// 单个用例的结构化报告。
#[derive(Debug, Clone, PartialEq)]
pub struct TestReport {
    /// 产品标识。
    pub product: crate::scenario::ProductId,
    /// 用例标识。
    pub case: crate::scenario::ScenarioId,
    /// 测试模式。
    pub mode: crate::scenario::TestMode,
    /// 随机种子。
    pub seed: u64,
    /// 结论状态。
    pub status: RunStatus,
    /// 断言结果。
    pub assertions: Vec<AssertionOutcome>,
    /// 已提交逻辑步数。
    pub steps_committed: u64,
    /// 已完成视觉帧数。
    pub frames_completed: u64,
    /// 首次差异。
    pub first_diff: Option<FirstDiff>,
    /// 失败现场包；通过时为 `None`。
    pub failure: Option<FailureBundle>,
    /// 重跑命令文本。
    pub rerun_command: String,
    /// 本用例创建的窗口数（无头模式恒为 0）。
    pub windows_created: u32,
    /// 保留的观测条数。
    pub observations: usize,
    /// 因容量丢弃的观测条数。
    pub dropped_observations: u64,
    /// 未交付的输入条数（提前退出或阻塞时可见）。
    pub pending_inputs: usize,
    /// 运行时失败信息。
    pub runtime_error: Option<String>,
}

impl TestReport {
    /// 人类可读单行摘要。
    pub fn summary(&self) -> String {
        format!(
            "{} {}/{} mode={} seed={} steps={} frames={} windows={}",
            self.status,
            self.product,
            self.case,
            self.mode.as_str(),
            self.seed,
            self.steps_committed,
            self.frames_completed,
            self.windows_created
        )
    }

    /// 机器可读 JSON（单行紧凑格式，零第三方依赖）。
    pub fn to_json(&self) -> String {
        let assertions = self
            .assertions
            .iter()
            .map(|a| {
                format!(
                    "{{\"expectation\":{},\"passed\":{},\"detail\":{},\"first_diff\":{}}}",
                    json::escape(&a.expectation),
                    json::bool_str(a.passed),
                    json::opt_string(a.detail.as_deref()),
                    a.first_diff.as_ref().map_or_else(|| "null".to_string(), first_diff_json)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let failure = match &self.failure {
            Some(f) => format!(
                "{{\"spec\":{},\"inputs\":{},\"observations\":{},\"scenario\":{},\"seed\":{},\"last_committed_step\":{},\"last_phase\":{},\"first_diff\":{},\"timeline_tail\":{},\"rerun_command\":{},\"reason\":{},\"recording_version\":{},\"dependency_identity\":{},\"fixture_fingerprint\":{}}}",
                f.spec.to_json(),
                recorded_inputs_json(&f.inputs),
                observations_json(&f.observations),
                json::escape(&f.scenario),
                f.seed,
                f.last_committed_step,
                json::opt_string(f.last_phase.map(Phase::as_str)),
                f.first_diff.as_ref().map_or_else(|| "null".to_string(), first_diff_json),
                json::string_array(&f.timeline_tail),
                json::escape(&f.rerun_command),
                json::opt_string(f.reason.as_deref()),
                RECORDING_VERSION,
                json::escape(&recording_dependency_identity()),
                json::escape(&fixture_fingerprint(&f.spec, &f.inputs, &f.observations))
            ),
            None => "null".to_string(),
        };
        format!(
            "{{\"schema\":\"sparkle.harness.report/v1\",\"product\":{},\"case\":{},\"mode\":{},\"seed\":{},\"status\":{},\"assertions\":[{}],\"steps_committed\":{},\"frames_completed\":{},\"first_diff\":{},\"failure\":{},\"rerun_command\":{},\"windows_created\":{},\"observations\":{},\"dropped_observations\":{},\"pending_inputs\":{},\"runtime_error\":{}}}",
            json::escape(self.product.as_str()),
            json::escape(self.case.as_str()),
            json::escape(self.mode.as_str()),
            self.seed,
            json::escape(self.status.as_str()),
            assertions,
            self.steps_committed,
            self.frames_completed,
            self.first_diff.as_ref().map_or_else(|| "null".to_string(), first_diff_json),
            failure,
            json::escape(&self.rerun_command),
            self.windows_created,
            self.observations,
            self.dropped_observations,
            self.pending_inputs,
            json::opt_string(self.runtime_error.as_deref())
        )
    }
}

/// 失败现场录制格式版本；`replay` 只接受完全一致版本。
pub const RECORDING_VERSION: u32 = 2;

/// 录制所依赖的 Harness 包版本与目标平台身份。
pub fn recording_dependency_identity() -> String {
    format!(
        "{}/{} {}/{}",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

/// 对完整用例规格、实际输入和录制观测计算 FNV-1a 指纹，回放前用于发现夹具被改写。
pub fn fixture_fingerprint(spec: &ScenarioSpec, inputs: &[RecordedInput], observations: &[Observation]) -> String {
    let material = format!("{}\n{}\n{}", spec.to_json(), recorded_inputs_json(inputs), observations_json(observations));
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in material.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("fnv1a64:{hash:016x}")
}

fn recorded_inputs_json(inputs: &[RecordedInput]) -> String {
    let items = inputs
        .iter()
        .map(|input| format!("{{\"step\":{},\"seq\":{},\"kind\":{}}}", input.step, input.seq, crate::scenario::input_kind_to_json(&input.kind)))
        .collect::<Vec<_>>()
        .join(",");
    format!("[{items}]")
}

fn observations_json(observations: &[Observation]) -> String {
    let items = observations.iter().map(Observation::to_json).collect::<Vec<_>>().join(",");
    format!("[{items}]")
}

fn first_diff_json(diff: &FirstDiff) -> String {
    format!(
        "{{\"index\":{},\"frame\":{},\"step\":{},\"phase\":{},\"field\":{},\"expected\":{},\"actual\":{}}}",
        diff.index,
        diff.frame,
        json::opt_u64(diff.step),
        json::escape(diff.phase.as_str()),
        json::escape(&diff.field),
        diff.expected.to_json(),
        diff.actual.to_json()
    )
}

/// 对声明的期望逐条求值。
pub fn evaluate_expectations(expectations: &[Expectation], driver: &HeadlessDriver) -> Vec<AssertionOutcome> {
    let observations = driver.observations();
    let mut outcomes = Vec::with_capacity(expectations.len());
    for expectation in expectations {
        let text = expectation.describe();
        match expectation {
            Expectation::FieldAtStep { step, field, expected, tolerance } => {
                let found = observations.iter().enumerate().find(|(_, obs)| obs.phase == Phase::CommandCommit && obs.step == Some(*step));
                match found {
                    Some((index, obs)) => {
                        let actual = obs.fields.get(field).cloned().unwrap_or(ProbeValue::Absent);
                        if expected.matches(&actual, *tolerance) {
                            outcomes.push(AssertionOutcome { expectation: text, passed: true, detail: None, first_diff: None });
                        }
                        else {
                            let diff = FirstDiff {
                                index,
                                frame: obs.frame,
                                step: obs.step,
                                phase: obs.phase,
                                field: field.clone(),
                                expected: expected.clone(),
                                actual: actual.clone(),
                            };
                            outcomes.push(AssertionOutcome {
                                expectation: text,
                                passed: false,
                                detail: Some(format!("expected {expected}, got {actual}")),
                                first_diff: Some(diff),
                            });
                        }
                    }
                    None => outcomes.push(AssertionOutcome {
                        expectation: text,
                        passed: false,
                        detail: Some(format!("no CommandCommit observation for step {step}")),
                        first_diff: None,
                    }),
                }
            }
            Expectation::FieldAtEnd { field, expected, tolerance } => {
                match observations.len().checked_sub(1).and_then(|i| observations.get(i).map(|o| (i, o))) {
                    Some((index, obs)) => {
                        let actual = obs.fields.get(field).cloned().unwrap_or(ProbeValue::Absent);
                        if expected.matches(&actual, *tolerance) {
                            outcomes.push(AssertionOutcome { expectation: text, passed: true, detail: None, first_diff: None });
                        }
                        else {
                            let diff = FirstDiff {
                                index,
                                frame: obs.frame,
                                step: obs.step,
                                phase: obs.phase,
                                field: field.clone(),
                                expected: expected.clone(),
                                actual: actual.clone(),
                            };
                            outcomes.push(AssertionOutcome {
                                expectation: text,
                                passed: false,
                                detail: Some(format!("expected {expected}, got {actual}")),
                                first_diff: Some(diff),
                            });
                        }
                    }
                    None => outcomes.push(AssertionOutcome {
                        expectation: text,
                        passed: false,
                        detail: Some("no observation recorded".to_string()),
                        first_diff: None,
                    }),
                }
            }
            Expectation::ExitCode(code) => {
                let actual = driver.runtime().exit_code();
                if actual == Some(*code) {
                    outcomes.push(AssertionOutcome { expectation: text, passed: true, detail: None, first_diff: None });
                }
                else {
                    outcomes.push(AssertionOutcome {
                        expectation: text,
                        passed: false,
                        detail: Some(format!("expected exit code {code}, got {actual:?}")),
                        first_diff: None,
                    });
                }
            }
            Expectation::NoRuntimeFailure => {
                let error = driver.runtime().error_message();
                if error.is_none() {
                    outcomes.push(AssertionOutcome { expectation: text, passed: true, detail: None, first_diff: None });
                }
                else {
                    outcomes.push(AssertionOutcome {
                        expectation: text,
                        passed: false,
                        detail: Some(error.map(str::to_string).unwrap_or_default()),
                        first_diff: None,
                    });
                }
            }
        }
    }
    outcomes
}

/// 构造失败现场包。
pub fn failure_bundle(
    spec: &ScenarioSpec,
    rerun_command: &str,
    driver: &HeadlessDriver,
    first_diff: Option<FirstDiff>,
    reason: Option<String>,
) -> FailureBundle {
    let observations = driver.observations();
    let tail_len = observations.len().min(12);
    let timeline_tail = observations.iter().skip(observations.len() - tail_len).map(|o| o.summary_line()).collect::<Vec<_>>();
    FailureBundle {
        spec: spec.clone(),
        inputs: driver
            .runtime()
            .delivered_inputs()
            .iter()
            .map(|event| RecordedInput { step: event.step, seq: event.seq, kind: event.kind.clone() })
            .collect(),
        scenario: format!("{}/{}", spec.product, spec.case),
        observations: driver.observations().iter().cloned().collect(),
        seed: spec.seed,
        last_committed_step: driver.runtime().counters().steps_committed,
        last_phase: observations.back().map(|o| o.phase),
        first_diff,
        timeline_tail,
        rerun_command: rerun_command.to_string(),
        reason,
    }
}
