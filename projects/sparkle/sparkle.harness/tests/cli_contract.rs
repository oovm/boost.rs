//! `spark` 子命令解析与执行合同。

mod common;

use common::{CounterScenario, counter_of, field_at_end, press_release_spec, register_counter_probes};
use sparkle_harness::{
    CliCommand, CliContext, DebugCommand, Expectation, HarnessError, Inspectors, ProbeValue, Scenario, ScenarioResolver, ScenarioSpec,
    execute_cli, run_scenario,
};
use sparkle_runtime::Runtime;
use std::{
    fs,
    path::{Path, PathBuf},
};

struct CounterResolver;

impl ScenarioResolver for CounterResolver {
    fn resolve(&self, spec: &ScenarioSpec) -> Result<Box<dyn Scenario>, HarnessError> {
        if spec.product.as_str() != "counter" {
            return Err(HarnessError::Scenario(format!("unknown product `{}`", spec.product)));
        }
        let mut resolved = spec.clone();
        match spec.case.as_str() {
            "cli-direct-pass" | "cli-direct-fail" => {
                resolved.plan = sparkle_harness::FramePlan::Steps(20);
                resolved.inputs = press_release_spec("cli-direct-pass").inputs;
            }
            _ => {}
        }
        let expectations = match spec.case.as_str() {
            "cli-direct-pass" => vec![field_at_end("pressed_edges", ProbeValue::Int(1))],
            "cli-direct-fail" | "cli-fail" => vec![field_at_end("pressed_edges", ProbeValue::Int(99))],
            _ => Vec::new(),
        };
        Ok(Box::new(CounterScenario { spec: resolved, expectations, capabilities: Default::default(), clock_override: None }))
    }
}

struct DriftingCounterScenario {
    spec: ScenarioSpec,
    expectations: Vec<Expectation>,
}

impl Scenario for DriftingCounterScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        common::counter_runtime(self.spec.step_hz, self.spec.max_steps_per_frame)
    }

    fn register_probes(&self, inspectors: &mut Inspectors) {
        register_counter_probes(inspectors);
        inspectors.insert("pressed_edges", |world| ProbeValue::Int(counter_of(world).pressed_edges as i64 + 1));
    }

    fn expectations(&self) -> Vec<Expectation> {
        self.expectations.clone()
    }
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sparkle-cli-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn failure_report(dir: &Path, name: &str, scenario: &dyn Scenario) -> PathBuf {
    let report = run_scenario(scenario);
    assert!(!report.status.is_success(), "fixture must fail: {}", report.summary());
    let path = dir.join(name);
    fs::write(&path, report.to_json()).expect("write report");
    path
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn parses_commands_and_rejects_invalid_flags() {
    let test =
        CliCommand::parse(&args(&["test", "--catalog", "games.json", "--all", "--jobs", "4", "--report", "run.json"])).expect("parse test");
    match test {
        CliCommand::Test(command) => {
            assert_eq!(command.catalog, Some(PathBuf::from("games.json")));
            assert!(command.all);
            assert_eq!(command.jobs, Some(4));
            assert_eq!(command.report, Some(PathBuf::from("run.json")));
        }
        other => panic!("unexpected command: {other:?}"),
    }

    let debug =
        CliCommand::parse(&args(&["debug", "--from", "failure.json", "--break-tick", "1371", "--steps", "2", "--inspect", "x", "--json"]))
            .expect("parse debug");
    match debug {
        CliCommand::Debug(DebugCommand { from, break_tick, steps, inspect, json, .. }) => {
            assert_eq!(from, PathBuf::from("failure.json"));
            assert_eq!(break_tick, Some(1371));
            assert_eq!(steps, 2);
            assert_eq!(inspect, vec!["x".to_string()]);
            assert!(json);
        }
        other => panic!("unexpected command: {other:?}"),
    }

    let replay = CliCommand::parse(&args(&["replay", "--from=failure.json", "--until-tick=38"])).expect("parse replay");
    match replay {
        CliCommand::Replay(command) => assert_eq!(command.until_tick, Some(38)),
        other => panic!("unexpected command: {other:?}"),
    }

    let diff = CliCommand::parse(&args(&["diff", "--left", "a.json", "--right", "b.json", "--first"])).expect("parse diff");
    match diff {
        CliCommand::Diff(command) => {
            assert!(command.first);
            assert_eq!(command.left, PathBuf::from("a.json"));
        }
        other => panic!("unexpected command: {other:?}"),
    }

    assert!(CliCommand::parse(&[]).is_err());
    assert!(CliCommand::parse(&args(&["unknown"])).is_err());
    assert!(CliCommand::parse(&args(&["test"])).is_err());
    assert!(CliCommand::parse(&args(&["test", "--all", "--game", "counter", "--case", "x"])).is_err());
    assert!(CliCommand::parse(&args(&["test", "--catalog", "games.json", "--jobs", "0"])).is_err());
    assert!(CliCommand::parse(&args(&["test", "--catalog", "games.json", "--mode", "bogus"])).is_err());
    assert!(CliCommand::parse(&args(&["debug", "--from", "f.json", "--break-phase", "bogus"])).is_err());
    assert!(CliCommand::parse(&args(&["debug", "--break-tick", "1"])).is_err());
    assert!(CliCommand::parse(&args(&["replay"])).is_err());
    assert!(CliCommand::parse(&args(&["diff", "--left", "a.json"])).is_err());
    assert!(CliCommand::parse(&args(&["test", "--catalog", "games.json", "--unknown"])).is_err());
}

#[test]
fn direct_test_reports_pass_and_failure() {
    let dir = scratch_dir("direct");
    let resolver = CounterResolver;
    let context = CliContext { resolver: Some(&resolver), launcher: None, work_dir: &dir };

    let pass = execute_cli(
        CliCommand::parse(&args(&["test", "--game", "counter", "--case", "cli-direct-pass", "--seed", "7", "--json"])).expect("parse"),
        &context,
    )
    .expect("run pass");
    assert_eq!(pass.exit_code, 0, "{}", pass.output);
    assert!(pass.output.contains("\"status\":\"passed\""), "{}", pass.output);
    assert!(pass.output.contains("\"seed\":7"), "{}", pass.output);

    let report_path = dir.join("direct-report.json");
    let fail = execute_cli(
        CliCommand::parse(&args(&["test", "--game", "counter", "--case", "cli-direct-fail", "--report", report_path.to_str().expect("utf8")]))
            .expect("parse"),
        &context,
    )
    .expect("run fail");
    assert_eq!(fail.exit_code, 1);
    assert!(fail.output.contains("assertion_failed"), "{}", fail.output);
    assert!(report_path.exists());
    assert!(fs::read_to_string(report_path).expect("read report").contains("\"status\":\"assertion_failed\""));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn debug_replay_and_diff_from_failure_reports() {
    let dir = scratch_dir("recover");
    let mut spec = press_release_spec("cli-fail");
    spec.step_hz = 60;
    let baseline_scenario = CounterScenario {
        spec: spec.clone(),
        expectations: vec![field_at_end("pressed_edges", ProbeValue::Int(99))],
        capabilities: Default::default(),
        clock_override: None,
    };
    let baseline = failure_report(&dir, "baseline.json", &baseline_scenario);
    let raw_report = fs::read_to_string(&baseline).expect("read baseline report");
    assert!(raw_report.contains("\"recording_version\":2"), "report must record schema version");
    assert!(raw_report.contains("\"dependency_identity\":"), "report must record dependency identity");
    assert!(raw_report.contains("\"fixture_fingerprint\":\"fnv1a64:"), "report must record fixture fingerprint");
    let fingerprint_marker = "\"fixture_fingerprint\":\"fnv1a64:";
    let start = raw_report.find(fingerprint_marker).expect("fingerprint offset") + fingerprint_marker.len();
    let mut tampered = raw_report.clone();
    let original = tampered.as_bytes()[start] as char;
    let replacement = if original == '0' { '1' } else { '0' };
    tampered.replace_range(start..start + 1, &replacement.to_string());
    let tampered_path = dir.join("tampered.json");
    fs::write(&tampered_path, tampered).expect("write tampered report");
    let tampered_resolver = CounterResolver;
    let tampered_context = CliContext { resolver: Some(&tampered_resolver), launcher: None, work_dir: &dir };
    let tampered_result = execute_cli(
        CliCommand::parse(&args(&["replay", "--from", tampered_path.to_str().expect("utf8"), "--json"])).expect("parse tampered replay"),
        &tampered_context,
    );
    assert!(
        matches!(tampered_result, Err(HarnessError::InvalidSpec(ref message)) if message.contains("fingerprint")),
        "tampered fixture must be rejected: {tampered_result:?}"
    );
    let drift_spec = press_release_spec("cli-drift");
    let drift_scenario =
        DriftingCounterScenario { spec: drift_spec.clone(), expectations: vec![field_at_end("pressed_edges", ProbeValue::Int(99))] };
    let drift = failure_report(&dir, "drift.json", &drift_scenario);

    let resolver = CounterResolver;
    let context = CliContext { resolver: Some(&resolver), launcher: None, work_dir: &dir };

    let replay = execute_cli(
        CliCommand::parse(&args(&["replay", "--from", baseline.to_str().expect("utf8"), "--json"])).expect("parse replay"),
        &context,
    )
    .expect("replay");
    assert_eq!(replay.exit_code, 0, "{}", replay.output);
    assert!(replay.output.contains("\"diff\":null"), "{}", replay.output);
    assert!(replay.output.contains("\"status\":\"passed\""), "{}", replay.output);

    let partial = execute_cli(
        CliCommand::parse(&args(&["replay", "--from", baseline.to_str().expect("utf8"), "--until-tick", "12", "--json"]))
            .expect("parse partial replay"),
        &context,
    )
    .expect("partial replay");
    assert_eq!(partial.exit_code, 0, "{}", partial.output);
    assert!(partial.output.contains("\"steps_committed\":12"), "{}", partial.output);

    let debug_command = CliCommand::parse(&args(&[
        "debug",
        "--from",
        baseline.to_str().expect("utf8"),
        "--break-tick",
        "13",
        "--steps",
        "1",
        "--inspect",
        "pressed_edges",
        "--inspect",
        "held_steps",
        "--json",
    ]))
    .expect("parse debug");
    let debug = execute_cli(debug_command, &context).expect("debug");
    assert_eq!(debug.exit_code, 0, "{}", debug.output);
    assert!(debug.output.contains("\"kind\":\"paused\""), "{}", debug.output);
    assert!(debug.output.contains("\"kind\":\"step_done\""), "{}", debug.output);
    assert!(debug.output.contains("\"committed_step\":13"), "{}", debug.output);
    assert!(debug.output.contains("\"pressed_edges\":1"), "{}", debug.output);
    assert!(debug.output.contains("\"held_steps\":3"), "{}", debug.output);

    let missing = execute_cli(
        CliCommand::parse(&args(&[
            "debug",
            "--from",
            baseline.to_str().expect("utf8"),
            "--break-tick",
            "5",
            "--inspect",
            "no_such_field",
            "--json",
        ]))
        .expect("parse debug missing"),
        &context,
    );
    assert!(matches!(missing, Err(HarnessError::MissingProbe(name)) if name == "no_such_field"));

    let same = execute_cli(
        CliCommand::parse(&args(&[
            "diff",
            "--left",
            baseline.to_str().expect("utf8"),
            "--right",
            baseline.to_str().expect("utf8"),
            "--first",
            "--json",
        ]))
        .expect("parse diff"),
        &context,
    )
    .expect("diff same");
    assert_eq!(same.exit_code, 0, "{}", same.output);
    assert!(same.output.contains("\"equal\":true"), "{}", same.output);

    let different = execute_cli(
        CliCommand::parse(&args(&[
            "diff",
            "--left",
            baseline.to_str().expect("utf8"),
            "--right",
            drift.to_str().expect("utf8"),
            "--first",
            "--json",
        ]))
        .expect("parse diff"),
        &context,
    )
    .expect("diff different");
    assert_eq!(different.exit_code, 1, "{}", different.output);
    assert!(different.output.contains("\"equal\":false"), "{}", different.output);
    assert!(different.output.contains("\"field\":\"pressed_edges\""), "{}", different.output);

    let mut non_failure = baseline_scenario.spec.clone();
    non_failure.case = sparkle_harness::ScenarioId::new("cli-pass");
    let passing = CounterScenario {
        spec: non_failure,
        expectations: vec![field_at_end("pressed_edges", ProbeValue::Int(1))],
        capabilities: Default::default(),
        clock_override: None,
    };
    let passing_report = run_scenario(&passing);
    assert!(passing_report.status.is_success());
    let passing_path = dir.join("passing.json");
    fs::write(&passing_path, passing_report.to_json()).expect("write passing");
    let replay_passing =
        execute_cli(CliCommand::parse(&args(&["replay", "--from", passing_path.to_str().expect("utf8"), "--json"])).expect("parse"), &context);
    assert!(matches!(replay_passing, Err(HarnessError::InvalidSpec(message)) if message.contains("no failure bundle")));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn catalog_test_runs_workers_and_reports_failure_exit_code() {
    let dir = scratch_dir("catalog");
    let worker = Path::new(env!("CARGO_BIN_EXE_sparkle-harness-worker"));
    let escaped = worker.display().to_string().replace('\\', "\\\\");
    let catalog_json = format!(
        "{{\"schema\":\"sparkle.harness.catalog/v1\",\"products\":[{{\"product\":\"counter\",\"build\":\"build-counter\",\"protocol_version\":1,\"entry\":\"{escaped}\",\"modes\":[\"sim\"],\"timeout_ms\":20000,\"cases\":[{{\"case\":\"pass\",\"modes\":[\"sim\"],\"seed\":42}},{{\"case\":\"assertion_fail\",\"modes\":[\"sim\"]}}]}}]}}"
    );
    let catalog_path = dir.join("games.json");
    fs::write(&catalog_path, &catalog_json).expect("write catalog");
    let report_path = dir.join("run.json");
    let catalog = sparkle_harness::Catalog::from_json(&catalog_json).expect("catalog");
    let launcher = sparkle_harness::CatalogLauncher::new(&catalog);
    let context = CliContext { resolver: None, launcher: Some(&launcher), work_dir: &dir };
    let outcome = execute_cli(
        CliCommand::parse(&args(&[
            "test",
            "--catalog",
            catalog_path.to_str().expect("utf8"),
            "--all",
            "--jobs",
            "2",
            "--report",
            report_path.to_str().expect("utf8"),
            "--json",
        ]))
        .expect("parse catalog test"),
        &context,
    )
    .expect("run catalog test");
    assert_eq!(outcome.exit_code, 1, "{}", outcome.output);
    assert!(outcome.output.contains("\"total\":2"), "{}", outcome.output);
    assert!(outcome.output.contains("\"passed\":1"), "{}", outcome.output);
    assert!(outcome.output.contains("\"assertion_failed\":1"), "{}", outcome.output);
    assert!(outcome.output.contains("\"lost_reports\":0"), "{}", outcome.output);
    assert!(outcome.output.contains("\"leftover_child_processes\":0"), "{}", outcome.output);
    let saved = fs::read_to_string(&report_path).expect("read schedule report");
    assert_eq!(saved, outcome.output);
    let _ = fs::remove_dir_all(&dir);
}
