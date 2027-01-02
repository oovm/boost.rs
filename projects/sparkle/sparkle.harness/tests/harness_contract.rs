//! Harness 合同测试：报告、断言、首差、回放、调试断点、单步与能力边界。

mod common;

use common::*;
use sparkle_harness::{
    Breakpoint, DebugOutcome, DebugSession, Expectation, FramePlan, HarnessError, HeadlessDriver, HitReason, InputChannel, Inspectors,
    PendingView, ProbeValue, RunStatus, Scenario, ScenarioSpec, TestMode, Tolerance, debug_session_from_report, first_divergence,
    recording_from_report_json, replay::export_recording, replay_from_report_json, replay_recording, run_scenario,
};
use sparkle_runtime::{KEY_SPACE, Phase, Runtime};

#[test]
fn passed_scenario_reports_truth_with_zero_windows() {
    let mut scenario = CounterScenario::new("press-release");
    scenario.spec = press_release_spec("press-release");
    scenario.expectations = vec![
        field_at_step(10, "pressed_edges", ProbeValue::Int(1)),
        field_at_step(10, "held_steps", ProbeValue::Int(1)),
        field_at_step(13, "held_steps", ProbeValue::Int(3)),
        field_at_step(13, "released_edges", ProbeValue::Int(1)),
        field_at_end("pressed_edges", ProbeValue::Int(1)),
        field_at_end("held_steps", ProbeValue::Int(3)),
        field_at_end("released_edges", ProbeValue::Int(1)),
        Expectation::NoRuntimeFailure,
    ];
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::Passed, "{report:?}");
    assert!(report.assertions.iter().all(|a| a.passed));
    assert_eq!(report.steps_committed, 60);
    assert_eq!(report.frames_completed, 60);
    assert_eq!(report.windows_created, 0);
    assert_eq!(report.observations, 360, "six phase observations per one-step frame");
    assert_eq!(report.dropped_observations, 0);
    assert_eq!(report.pending_inputs, 0);
    assert!(report.first_diff.is_none());
    assert!(report.failure.is_none());
    assert!(report.summary().starts_with("passed counter/press-release"));
    let json = report.to_json();
    assert!(json.contains("\"schema\":\"sparkle.harness.report/v1\""), "{json}");
    assert!(json.contains("\"status\":\"passed\""), "{json}");
    assert!(json.contains("\"windows_created\":0"), "{json}");
    assert!(json.contains("\"steps_committed\":60"), "{json}");
    assert!(json.contains("\"failure\":null"), "{json}");
}

#[test]
fn assertion_failure_carries_first_diff_timeline_and_rerun_command() {
    let mut spec = press_release_spec("assertion-failure");
    spec.seed = 77;
    let mut scenario = CounterScenario::with_spec(spec);
    scenario.expectations = vec![field_at_step(11, "pressed_edges", ProbeValue::Int(2)), field_at_end("pressed_edges", ProbeValue::Int(1))];
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::AssertionFailed);
    assert_eq!(report.assertions.len(), 2);
    assert!(!report.assertions[0].passed);
    assert!(report.assertions[1].passed);
    let diff = report.first_diff.clone().expect("first diff");
    assert_eq!(diff.step, Some(11));
    assert_eq!(diff.phase, Phase::CommandCommit);
    assert_eq!(diff.field, "pressed_edges");
    assert_eq!(diff.expected, ProbeValue::Int(2));
    assert_eq!(diff.actual, ProbeValue::Int(1));
    let failure = report.failure.clone().expect("failure bundle");
    assert_eq!(failure.scenario, "counter/assertion-failure");
    assert_eq!(failure.seed, 77);
    assert_eq!(failure.last_committed_step, 60);
    assert_eq!(failure.last_phase, Some(Phase::DrawPrepare));
    assert!(!failure.timeline_tail.is_empty());
    assert_eq!(failure.rerun_command, "spark test --game counter --case assertion-failure --seed 77 --mode sim");
    assert_eq!(failure.spec, scenario.spec, "failure bundle carries the full scenario spec");
    assert_eq!(failure.inputs.len(), 2, "failure bundle carries delivered inputs for replay");
    assert_eq!(failure.inputs[0].step, 10);
    assert_eq!(failure.inputs[1].step, 13);
    let restored = ScenarioSpec::from_json(&failure.spec.to_json()).expect("spec round trip");
    assert_eq!(restored, scenario.spec);
    assert!(report.summary().contains("assertion_failed counter/assertion-failure"));
    let json = report.to_json();
    assert!(json.contains("\"schema\":\"sparkle.harness.report/v1\""), "{json}");
    assert!(json.contains("\"spec\":{\"product\":\"counter\""), "{json}");
    assert!(json.contains("\"inputs\":[{\"step\":10"), "{json}");
    assert!(json.contains("\"status\":\"assertion_failed\""), "{json}");
    assert!(json.contains("\"field\":\"pressed_edges\""), "{json}");
    assert!(json.contains("\"step\":11"), "{json}");
    assert!(json.contains("\"timeline_tail\":["), "{json}");
    assert!(json.contains(&format!("\"rerun_command\":{}", sparkle_json_escape(&failure.rerun_command))), "{json}");
}

struct DriftingProbeScenario {
    spec: ScenarioSpec,
}

impl Scenario for DriftingProbeScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        counter_runtime(self.spec.step_hz, self.spec.max_steps_per_frame)
    }

    fn register_probes(&self, inspectors: &mut Inspectors) {
        register_counter_probes(inspectors);
        inspectors.insert("pressed_edges", |world| ProbeValue::Int(counter_of(world).pressed_edges as i64 + 1));
    }
}

#[test]
fn failure_report_round_trips_into_replay_and_debug() {
    let mut spec = press_release_spec("recoverable-failure");
    spec.seed = 77;
    let mut scenario = CounterScenario::with_spec(spec.clone());
    scenario.expectations = vec![field_at_step(11, "pressed_edges", ProbeValue::Int(2))];
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::AssertionFailed);
    let failure = report.failure.clone().expect("failure bundle");
    assert!(!failure.observations.is_empty(), "failure bundle keeps recorded observations");
    assert_eq!(failure.observations.len(), report.observations);

    let report_json = report.to_json();
    assert!(
        report_json.contains("\"observations\":[{\"frame\":1"),
        "failure JSON embeds observations: {}",
        &report_json[..report_json.len().min(120)]
    );
    let recording = recording_from_report_json(&report_json).expect("recover recording from report JSON");
    assert_eq!(recording.spec, spec);
    assert_eq!(recording.events.len(), 2, "both delivered inputs recovered");
    assert_eq!(recording.events[0].step, 10);
    assert_eq!(recording.events[1].step, 13);
    assert_eq!(recording.observations, failure.observations, "observations round trip exactly");

    let replayed = replay_from_report_json(&scenario, &report_json).expect("replay from report JSON");
    assert!(replayed.diff.is_none(), "same build replays without divergence: {:?}", replayed.diff);
    assert!(replayed.execution_error.is_none());
    assert_eq!(replayed.observations, recording.observations, "replayed observations match recorded ones");
    assert_eq!(replayed.report.status, RunStatus::Passed);

    let drift = DriftingProbeScenario { spec: spec.clone() };
    let drifted = replay_from_report_json(&drift, &report_json).expect("replay drifting build");
    let diff = drifted.diff.expect("drifting probe produces first diff");
    assert_eq!(diff.index, 0);
    assert_eq!(diff.frame, 1);
    assert_eq!(diff.phase, Phase::Input);
    assert_eq!(diff.field, "pressed_edges");
    assert_eq!(diff.expected, ProbeValue::Int(0));
    assert_eq!(diff.actual, ProbeValue::Int(1));

    let mut session = debug_session_from_report(&scenario, &report_json, vec![Breakpoint::Tick(13)]).expect("debug from failure report");
    match session.run_until_break(100).expect("run to tick 13") {
        DebugOutcome::Paused(hit) => {
            assert_eq!(hit.reason, HitReason::Tick(13));
            assert_eq!(hit.step, Some(13));
            assert_eq!(hit.phase, Some(Phase::Input));
            assert_eq!(hit.committed_step, 12);
        }
        other => panic!("expected paused at recovered tick 13, got {other:?}"),
    }
    assert_eq!(session.inspect("pressed_edges"), Some(ProbeValue::Int(1)));
    assert_eq!(session.inspect("held_steps"), Some(ProbeValue::Int(3)));
    assert_eq!(session.inspect("released_edges"), Some(ProbeValue::Int(0)));
    assert_eq!(session.driver().runtime().delivered_inputs().len(), 1);
    assert_eq!(session.driver().runtime().pending_inputs().len(), 1);
    match session.step_once().expect("step once from recovered tick 13") {
        DebugOutcome::StepDone { step, pending } => {
            assert_eq!(step, 13);
            assert_eq!(pending, Some(PendingView { frame: 13, step: None, phase: Phase::FrameEnd }));
        }
        other => panic!("expected step done, got {other:?}"),
    }
    assert_eq!(session.inspect("released_edges"), Some(ProbeValue::Int(1)));
    assert_eq!(session.driver().runtime().delivered_inputs().len(), 2, "recovered inputs delivered exactly once");
    assert_eq!(session.driver().runtime().pending_inputs().len(), 0);

    let other = CounterScenario::new("other-case");
    let replay_rejected = replay_from_report_json(&other, &report_json).expect("wrong identity still reports blocked");
    assert_eq!(replay_rejected.report.status, RunStatus::Blocked);
    assert!(replay_rejected.report.failure.as_ref().and_then(|bundle| bundle.reason.as_deref()).unwrap_or_default().contains("does not match"));
    let debug_rejected = debug_session_from_report(&other, &report_json, Vec::new());
    assert!(matches!(debug_rejected, Err(HarnessError::Scenario(_))), "wrong identity rejected before session");

    let missing_failure = report_json.replace("\"failure\":{", "\"failure\":null,\"ignored\":{");
    assert!(matches!(recording_from_report_json(&missing_failure), Err(HarnessError::InvalidSpec(_))));
    assert!(matches!(recording_from_report_json("{broken"), Err(HarnessError::InvalidSpec(_))));
}

fn sparkle_json_escape(s: &str) -> String {
    format!("\"{s}\"")
}

#[test]
fn unsupported_modes_and_missing_capabilities_are_explicit_not_faked() {
    for mode in [TestMode::Audio, TestMode::Offscreen, TestMode::Desktop, TestMode::Device, TestMode::Install] {
        let mut spec = press_release_spec("mode-boundary");
        spec.mode = mode;
        let scenario = CounterScenario::with_spec(spec);
        let report = run_scenario(&scenario);
        assert_eq!(report.status, RunStatus::Unsupported, "mode {}", mode.as_str());
        assert_eq!(report.steps_committed, 0);
        assert_eq!(report.windows_created, 0);
        assert_eq!(report.observations, 0);
        let reason = report.failure.as_ref().and_then(|f| f.reason.clone()).unwrap_or_default();
        assert!(reason.contains("requires window/GPU/device services"), "{reason}");
        assert!(report.to_json().contains("\"status\":\"unsupported\""));
    }
    let mut scenario = CounterScenario::new("no-step-capability");
    scenario.spec = press_release_spec("no-step-capability");
    scenario.capabilities = sparkle_harness::Capabilities { steppable: false, ..sparkle_harness::Capabilities::default() };
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::Unsupported);
    let reason = report.failure.unwrap().reason.unwrap();
    assert!(reason.contains("steppable"), "{reason}");
}

#[test]
fn blocking_inputs_and_clock_mismatch_are_reported_as_blocked() {
    let mut mixed = press_release_spec("mixed-input");
    mixed.inputs.insert(2, (2, sparkle_runtime::InputEventKind::Command { name: "spawn".into(), payload: "x".into() }));
    let report = run_scenario(&CounterScenario::with_spec(mixed));
    assert_eq!(report.status, RunStatus::Blocked);
    assert!(report.failure.unwrap().reason.unwrap().contains("cannot be mixed"));

    let mut wrong_channel = press_release_spec("wrong-channel");
    wrong_channel.input_channel = InputChannel::ProductCommand;
    let report = run_scenario(&CounterScenario::with_spec(wrong_channel));
    assert_eq!(report.status, RunStatus::Blocked);

    let mut zero_step = press_release_spec("zero-step-input");
    zero_step.inputs = vec![(0, press(KEY_SPACE))];
    let report = run_scenario(&CounterScenario::with_spec(zero_step));
    assert_eq!(report.status, RunStatus::Blocked);
    assert!(report.failure.unwrap().reason.unwrap().contains("must be greater than zero"));

    let scenario = CounterScenario { clock_override: Some((30, 8)), ..CounterScenario::new("clock-mismatch") };
    let mut scenario = scenario;
    scenario.spec = press_release_spec("clock-mismatch");
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::Blocked);
    let reason = report.failure.unwrap().reason.unwrap();
    assert!(reason.contains("does not match spec"), "{reason}");
}

#[test]
fn observation_log_preserves_phase_order_and_values() {
    let mut spec = ScenarioSpec::new("counter", "phase-order", TestMode::Sim);
    spec.plan = FramePlan::Steps(1);
    spec.inputs = vec![(1, press(KEY_SPACE))];
    let driver = debug_driver(&spec);
    let mut driver = driver;
    let execution = driver.step(1).unwrap();
    assert_eq!(execution.committed_steps, 1);
    let observations: Vec<_> = driver.observations().iter().collect();
    let phases: Vec<Phase> = observations.iter().map(|o| o.phase).collect();
    assert_eq!(phases, vec![Phase::Input, Phase::Systems, Phase::ScriptEvents, Phase::CommandCommit, Phase::FrameEnd, Phase::DrawPrepare]);
    assert_eq!(observations[0].step, Some(1));
    assert_eq!(observations[0].committed_step, 0);
    assert_eq!(observations[0].fields.get("pressed_edges"), Some(&ProbeValue::Int(0)));
    assert_eq!(observations[1].step, Some(1));
    assert_eq!(observations[1].pressed, vec![KEY_SPACE]);
    assert_eq!(observations[1].fields.get("pressed_edges"), Some(&ProbeValue::Int(1)));
    assert_eq!(observations[1].committed_step, 0);
    assert_eq!(observations[3].committed_step, 1);
    assert_eq!(observations[4].step, None);
    assert_eq!(observations[5].phase, Phase::DrawPrepare);
    assert_eq!(observations[5].frame, 1);
    assert_eq!(driver.last_observation().unwrap().phase, Phase::DrawPrepare);
}

#[test]
fn observation_capacity_drops_oldest_and_counts_dropped() {
    let mut spec = ScenarioSpec::new("counter", "capacity", TestMode::Sim);
    spec.plan = FramePlan::Steps(2);
    let runtime = counter_runtime(spec.step_hz, spec.max_steps_per_frame).unwrap();
    let mut driver = HeadlessDriver::with_observation_capacity(runtime, 4);
    register_counter_probes(driver.inspectors_mut());
    driver.prepare_inputs(&spec).unwrap();
    let execution = driver.step(2).unwrap();
    assert_eq!(execution.committed_steps, 2);
    assert_eq!(driver.observations().len(), 4);
    assert_eq!(driver.dropped_observations(), 8);
    let phases: Vec<Phase> = driver.observations().iter().map(|o| o.phase).collect();
    assert_eq!(phases, vec![Phase::ScriptEvents, Phase::CommandCommit, Phase::FrameEnd, Phase::DrawPrepare]);
    assert_eq!(driver.last_observation().unwrap().phase, Phase::DrawPrepare);
}

#[test]
fn recording_and_replay_match_and_first_diff_is_linear_not_monotonic() {
    let spec = press_release_spec("replay");
    let scenario = CounterScenario::with_spec(spec.clone());
    let runtime = counter_runtime(60, 8).unwrap();
    let mut driver = HeadlessDriver::new(runtime);
    driver.runtime_mut().enable_trace(8192);
    register_counter_probes(driver.inspectors_mut());
    driver.prepare_inputs(&spec).unwrap();
    let execution = driver.step(60).unwrap();
    assert_eq!(execution.committed_steps, 60);
    let recording = export_recording(&driver, &spec);
    assert_eq!(recording.events.len(), 2);
    assert_eq!(recording.events[0].step, 10);
    assert_eq!(recording.events[1].step, 13);

    let outcome = replay_recording(&scenario, &recording);
    assert!(outcome.diff.is_none(), "{:?}", outcome.diff);
    assert_eq!(outcome.report.status, RunStatus::Passed);
    assert_eq!(outcome.report.steps_committed, 60);
    assert_eq!(outcome.observations, recording.observations);

    // 第 37 步出现差异，第 38 步收敛回基线；线性扫描必须报第 37 步而不是只比末帧。
    let mut candidate = recording.observations.clone();
    let pos = candidate.iter().position(|obs| obs.phase == Phase::CommandCommit && obs.step == Some(37)).expect("step 37 commit observation");
    candidate[pos].fields.insert("held_steps".to_string(), ProbeValue::Int(999));
    let after = candidate.iter().position(|obs| obs.phase == Phase::CommandCommit && obs.step == Some(38)).expect("step 38 commit observation");
    assert_eq!(candidate[after].fields.get("held_steps"), Some(&ProbeValue::Int(3)), "state converges by step 38");
    let diff = first_divergence(&recording.observations, &candidate).expect("diff");
    assert_eq!(diff.index, pos);
    assert_eq!(diff.step, Some(37));
    assert_eq!(diff.phase, Phase::CommandCommit);
    assert_eq!(diff.field, "held_steps");
    assert_eq!(diff.expected, ProbeValue::Int(3));
    assert_eq!(diff.actual, ProbeValue::Int(999));
    assert!(diff.describe().contains("step 37"));

    // 观测序列长度不同也报告首个缺失项。
    let shorter = candidate[..pos].to_vec();
    let trunc = first_divergence(&recording.observations, &shorter).expect("truncation diff");
    assert_eq!(trunc.index, pos);
    assert_eq!(trunc.field, "observation");

    // 产品/用例身份不符时拒绝回放。
    let other = CounterScenario::new("other-case");
    let rejected = replay_recording(&other, &recording);
    assert_eq!(rejected.report.status, RunStatus::Blocked);
    assert!(rejected.report.failure.unwrap().reason.unwrap().contains("does not match current scenario"));
}

#[test]
fn product_command_channel_commits_command_at_step_2() {
    let scenario = ProductCommandScenario::new();
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::Passed, "{report:?}");
    assert_eq!(report.steps_committed, 4);

    let runtime = counter_runtime(60, 8).unwrap();
    let mut driver = HeadlessDriver::new(runtime);
    register_counter_probes(driver.inspectors_mut());
    driver.prepare_inputs(&scenario.spec).unwrap();
    driver.step(4).unwrap();
    let commit_step2 =
        driver.observations().iter().find(|obs| obs.phase == Phase::CommandCommit && obs.step == Some(2)).expect("step 2 commit");
    assert_eq!(commit_step2.commands, vec!["custom:spawn=unit".to_string()]);
    assert_eq!(commit_step2.fields.get("commands_seen"), Some(&ProbeValue::Int(1)));
    let commit_step1 =
        driver.observations().iter().find(|obs| obs.phase == Phase::CommandCommit && obs.step == Some(1)).expect("step 1 commit");
    assert!(commit_step1.commands.is_empty());
}

#[test]
fn exit_command_stops_planned_frames_and_counts_pending_inputs() {
    let scenario = ExitScenario::new();
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::Passed, "{report:?}");
    assert_eq!(report.steps_committed, 3);
    assert_eq!(report.frames_completed, 3);
    assert_eq!(report.pending_inputs, 1);
    assert_eq!(report.windows_created, 0);
    assert_eq!(report.assertions.len(), 2);
    assert!(report.assertions.iter().all(|a| a.passed));
}

#[test]
fn debug_tick_breakpoint_and_step_once_do_not_duplicate_input() {
    let spec = press_release_spec("debug-tick");
    let driver = debug_driver(&spec);
    let mut session = DebugSession::new(driver);
    let tick13 = session.add_breakpoint(Breakpoint::Tick(13));
    let outcome = session.run_until_break(100).unwrap();
    let hit = match outcome {
        DebugOutcome::Paused(hit) => hit,
        other => panic!("expected paused, got {other:?}"),
    };
    assert_eq!(hit.breakpoint_index, tick13);
    assert_eq!(hit.reason, HitReason::Tick(13));
    assert_eq!(hit.frame, Some(13));
    assert_eq!(hit.step, Some(13));
    assert_eq!(hit.phase, Some(Phase::Input));
    assert_eq!(hit.committed_step, 12);
    let state = session.state();
    assert_eq!(state.committed_step, 12);
    assert_eq!(state.frames_completed, 12);
    assert_eq!(state.pending, Some(PendingView { frame: 13, step: Some(13), phase: Phase::Input }));
    assert_eq!(session.inspect("pressed_edges"), Some(ProbeValue::Int(1)));
    assert_eq!(session.inspect("held_steps"), Some(ProbeValue::Int(3)));
    assert_eq!(session.inspect("released_edges"), Some(ProbeValue::Int(0)));
    assert_eq!(session.driver().runtime().delivered_inputs().len(), 1, "only the press was delivered");
    assert_eq!(session.driver().runtime().pending_inputs().len(), 1, "release is still pending");

    let step_outcome = session.step_once().unwrap();
    match step_outcome {
        DebugOutcome::StepDone { step, pending } => {
            assert_eq!(step, 13);
            assert_eq!(pending, Some(PendingView { frame: 13, step: None, phase: Phase::FrameEnd }));
        }
        other => panic!("expected step done, got {other:?}"),
    }
    assert_eq!(session.inspect("pressed_edges"), Some(ProbeValue::Int(1)));
    assert_eq!(session.inspect("held_steps"), Some(ProbeValue::Int(3)));
    assert_eq!(session.inspect("released_edges"), Some(ProbeValue::Int(1)));
    assert_eq!(session.driver().runtime().delivered_inputs().len(), 2);
    assert_eq!(session.driver().runtime().pending_inputs().len(), 0);

    session.add_breakpoint(Breakpoint::Tick(14));
    let next = session.run_until_break(100).unwrap();
    match next {
        DebugOutcome::Paused(hit) => {
            assert_eq!(hit.reason, HitReason::Tick(14));
            assert_eq!(hit.step, Some(14));
            assert_eq!(hit.committed_step, 13);
            assert_eq!(hit.phase, Some(Phase::Input));
        }
        other => panic!("expected tick 14, got {other:?}"),
    }
    assert_eq!(session.driver().runtime().delivered_inputs().len(), 2, "input remains delivered exactly once");
    assert_eq!(session.driver().runtime().delivered_inputs()[0].step, 10);
    assert_eq!(session.driver().runtime().delivered_inputs()[1].step, 13);
    assert_eq!(session.inspect("pressed_edges"), Some(ProbeValue::Int(1)));
    assert_eq!(session.inspect("released_edges"), Some(ProbeValue::Int(1)));
}

#[test]
fn debug_phase_breakpoint_stops_before_systems_phase() {
    let spec = press_release_spec("debug-phase");
    let driver = debug_driver(&spec);
    let mut session = DebugSession::new(driver);
    session.add_breakpoint(Breakpoint::Phase { phase: Phase::Systems, step: Some(20) });
    let outcome = session.run_until_break(100).unwrap();
    let hit = match outcome {
        DebugOutcome::Paused(hit) => hit,
        other => panic!("expected paused, got {other:?}"),
    };
    assert_eq!(hit.reason, HitReason::Phase { phase: Phase::Systems, step: Some(20) });
    assert_eq!(hit.step, Some(20));
    assert_eq!(hit.phase, Some(Phase::Systems));
    assert_eq!(session.state().committed_step, 19);
    assert_eq!(session.state().pending, Some(PendingView { frame: 20, step: Some(20), phase: Phase::Systems }));
    assert_eq!(session.inspect("pressed_edges"), Some(ProbeValue::Int(1)));
    assert_eq!(session.inspect("held_steps"), Some(ProbeValue::Int(3)));
}

#[test]
fn debug_field_change_breakpoint_pauses_after_changed_phase_and_resumes() {
    let spec = press_release_spec("debug-field");
    let driver = debug_driver(&spec);
    let mut session = DebugSession::new(driver);
    session.add_breakpoint(Breakpoint::FieldChanged { field: "pressed_edges".into(), from: Some(ProbeValue::Int(0)) });
    let outcome = session.run_until_break(100).unwrap();
    let hit = match outcome {
        DebugOutcome::Paused(hit) => hit,
        other => panic!("expected paused, got {other:?}"),
    };
    assert_eq!(hit.reason, HitReason::FieldChanged { field: "pressed_edges".into(), before: ProbeValue::Int(0), after: ProbeValue::Int(1) });
    assert_eq!(hit.step, Some(10));
    assert_eq!(hit.phase, Some(Phase::Systems));
    assert_eq!(hit.committed_step, 9);
    assert_eq!(session.state().pending, Some(PendingView { frame: 10, step: Some(10), phase: Phase::ScriptEvents }));
    assert_eq!(session.inspect("pressed_edges"), Some(ProbeValue::Int(1)));

    let resumed = session.run_until_break(51).unwrap();
    assert!(matches!(resumed, DebugOutcome::BudgetExhausted { frames: 51, steps: 51 }), "{resumed:?}");
    assert_eq!(session.state().frames_completed, 60);
    assert_eq!(session.state().committed_step, 60);
    assert_eq!(session.inspect("pressed_edges"), Some(ProbeValue::Int(1)));
    assert_eq!(session.inspect("held_steps"), Some(ProbeValue::Int(3)));
    assert_eq!(session.inspect("released_edges"), Some(ProbeValue::Int(1)));
}

#[test]
fn debug_event_and_script_error_breakpoints() {
    let mut spec = ScenarioSpec::new("counter", "debug-event", TestMode::Sim);
    spec.plan = FramePlan::Steps(2);
    let mut driver = debug_driver(&spec);
    driver.runtime_mut().queue_script_event("ping", "payload");
    let mut session = DebugSession::new(driver);
    session.add_breakpoint(Breakpoint::Event("ping".into()));
    let outcome = session.run_until_break(10).unwrap();
    let hit = match outcome {
        DebugOutcome::Paused(hit) => hit,
        other => panic!("expected paused, got {other:?}"),
    };
    assert_eq!(hit.reason, HitReason::Event("ping".into()));
    assert_eq!(hit.step, Some(1));
    assert_eq!(hit.phase, Some(Phase::ScriptEvents));
    assert_eq!(hit.committed_step, 0);
    assert_eq!(session.inspect("ping_count"), Some(ProbeValue::Int(1)));
    let resumed = session.run_until_break(2).unwrap();
    assert!(matches!(resumed, DebugOutcome::BudgetExhausted { frames: 2, steps: 2 }), "{resumed:?}");
    assert_eq!(session.state().frames_completed, 2);
    assert_eq!(session.state().committed_step, 2);
    assert_eq!(session.inspect("ping_count"), Some(ProbeValue::Int(1)), "event handled once");

    let mut error_driver = debug_driver(&spec);
    error_driver.runtime_mut().queue_script_event("boom", "");
    let mut error_session = DebugSession::new(error_driver);
    error_session.add_breakpoint(Breakpoint::ScriptError);
    let outcome = error_session.run_until_break(10).unwrap();
    match outcome {
        DebugOutcome::Failed { message, hit } => {
            assert!(message.contains("kaboom"), "{message}");
            let hit = hit.expect("script error hit");
            assert_eq!(hit.phase, Some(Phase::ScriptEvents));
            assert_eq!(hit.step, Some(1));
            assert_eq!(hit.committed_step, 0);
            match hit.reason {
                HitReason::ScriptError(detail) => assert!(detail.contains("kaboom"), "{detail}"),
                other => panic!("unexpected reason: {other:?}"),
            }
        }
        other => panic!("expected failed, got {other:?}"),
    }
    assert!(!error_session.state().running);
    assert!(error_session.state().failed.unwrap().contains("kaboom"));

    let mut plain_driver = debug_driver(&spec);
    plain_driver.runtime_mut().queue_script_event("boom", "");
    let mut plain_session = DebugSession::new(plain_driver);
    let outcome = plain_session.run_until_break(10).unwrap();
    assert!(matches!(outcome, DebugOutcome::Failed { hit: None, .. }), "{outcome:?}");
}

#[test]
fn debug_step_once_advances_exactly_one_step_per_call() {
    let mut spec = ScenarioSpec::new("counter", "debug-step", TestMode::Sim);
    spec.plan = FramePlan::Steps(3);
    spec.inputs = vec![(2, press(KEY_SPACE))];
    let driver = debug_driver(&spec);
    let mut session = DebugSession::new(driver);
    let first = session.step_once().unwrap();
    match first {
        DebugOutcome::StepDone { step, pending } => {
            assert_eq!(step, 1);
            assert_eq!(pending, Some(PendingView { frame: 1, step: None, phase: Phase::FrameEnd }));
        }
        other => panic!("expected step done, got {other:?}"),
    }
    assert_eq!(session.state().committed_step, 1);
    assert_eq!(session.state().frames_completed, 0);
    assert_eq!(session.inspect("pressed_edges"), Some(ProbeValue::Int(0)));

    let second = session.step_once().unwrap();
    assert!(matches!(second, DebugOutcome::StepDone { step: 2, .. }), "{second:?}");
    assert_eq!(session.state().committed_step, 2);
    assert_eq!(session.state().frames_completed, 1);
    assert_eq!(session.inspect("pressed_edges"), Some(ProbeValue::Int(1)));
    assert_eq!(session.inspect("held_steps"), Some(ProbeValue::Int(1)));
    assert_eq!(session.driver().runtime().delivered_inputs().len(), 1);

    let third = session.step_once().unwrap();
    assert!(matches!(third, DebugOutcome::StepDone { step: 3, .. }), "{third:?}");
    assert_eq!(session.state().committed_step, 3);
    assert_eq!(session.state().frames_completed, 2);
    let budgeted = session.run_until_break(1).unwrap();
    match budgeted {
        DebugOutcome::BudgetExhausted { frames, steps } => {
            assert_eq!(frames, 1);
            assert_eq!(steps, 0);
        }
        other => panic!("expected budget exhausted, got {other:?}"),
    }
    assert_eq!(session.state().committed_step, 3);
    assert_eq!(session.state().frames_completed, 3);
    assert_eq!(session.state().pending, None);
    assert!(session.state().running);
}

#[test]
fn debug_reports_completed_when_runtime_exits() {
    use sparkle_harness::Scenario;
    let scenario = ExitScenario::new();
    let runtime = scenario.build().expect("exit runtime");
    let mut driver = HeadlessDriver::new(runtime);
    register_counter_probes(driver.inspectors_mut());
    driver.prepare_inputs(&scenario.spec).unwrap();
    let mut session = DebugSession::new(driver);
    session.add_breakpoint(Breakpoint::Tick(3));
    let paused = session.run_until_break(100).unwrap();
    match paused {
        DebugOutcome::Paused(hit) => {
            assert_eq!(hit.reason, HitReason::Tick(3));
            assert_eq!(hit.committed_step, 2);
        }
        other => panic!("expected tick 3, got {other:?}"),
    }
    assert_eq!(session.driver().runtime().delivered_inputs().len(), 0);
    let outcome = session.run_until_break(100).unwrap();
    assert!(matches!(outcome, DebugOutcome::Completed { frames_completed: 3, steps_committed: 3 }), "{outcome:?}");
    assert!(!session.state().running);
    assert_eq!(session.driver().runtime().exit_code(), Some(7));
}

#[test]
fn tolerance_accepts_float_within_abs_or_rel() {
    let mut spec = press_release_spec("tolerance");
    spec.inputs.clear();
    let mut scenario = CounterScenario::with_spec(spec);
    scenario.expectations = vec![Expectation::FieldAtStep {
        step: 1,
        field: "pressed_edges".into(),
        expected: ProbeValue::Float(0.0004),
        tolerance: Tolerance::new(0.001, 0.0),
    }];
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::Passed, "{report:?}");
}

#[test]
fn empty_expectations_do_not_count_as_pass() {
    let scenario = CounterScenario::with_spec(press_release_spec("empty-assertions"));
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::AssertionFailed);
    assert_eq!(report.assertions.len(), 1);
    assert!(!report.assertions[0].passed);
    assert!(report.assertions[0].expectation.contains("at least one expectation"));
    assert!(report.failure.is_some(), "空断言失败必须保留现场包");
}

#[test]
fn replay_rejects_missing_report_version_and_bad_recorded_input() {
    let mut scenario = CounterScenario::with_spec(press_release_spec("replay-validation"));
    scenario.expectations = vec![field_at_end("pressed_edges", ProbeValue::Int(2))];
    let report = run_scenario(&scenario);
    assert_eq!(report.status, RunStatus::AssertionFailed);
    let report_json = report.to_json();
    let no_schema = report_json.replace("\"schema\":\"sparkle.harness.report/v1\",", "");
    assert!(matches!(recording_from_report_json(&no_schema), Err(HarnessError::InvalidSpec(_))));
    let wrong_schema = report_json.replace("sparkle.harness.report/v1", "sparkle.harness.report/v999");
    assert!(matches!(recording_from_report_json(&wrong_schema), Err(HarnessError::InvalidSpec(_))));
    let mut recording = recording_from_report_json(&report_json).expect("valid report recovers");
    recording.events.push(sparkle_harness::RecordedInput { step: 0, seq: 99, kind: press(KEY_SPACE) });
    let rejected = replay_recording(&scenario, &recording);
    assert_eq!(rejected.report.status, RunStatus::Blocked);
    assert!(rejected.report.failure.as_ref().and_then(|b| b.reason.as_deref()).unwrap_or_default().contains("recorded input rejected"));
    assert!(rejected.diff.is_none());
}

#[test]
fn explicit_step_plan_frame_runs_host_decided_steps_through_the_driver() {
    let runtime = sparkle_runtime::Runtime::with_clock(60, 2).expect("clock");
    let mut driver = HeadlessDriver::new(runtime);
    let execution = driver.frame_with_steps(3, 50_000_000).expect("explicit frame");
    assert_eq!(execution.frames_run, 1);
    assert_eq!(execution.committed_steps, 3, "host-decided steps are executed even above max_substeps");
    assert!(execution.failure.is_none());
    assert!(!driver.observations().is_empty(), "phases still observed");
    let zero = driver.frame_with_steps(0, 16_000_000).expect("zero-step frame");
    assert_eq!(zero.frames_run, 1);
    assert_eq!(zero.committed_steps, 3);
    assert_eq!(driver.runtime().counters().zero_step_frames, 1);
}
