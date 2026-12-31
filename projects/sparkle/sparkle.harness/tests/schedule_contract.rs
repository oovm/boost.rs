//! 调度器合同测试：百任务容量验收、进程隔离、依赖与槽位边界。

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use sparkle_harness::{
    GameCatalogEntry, HarnessError, PROTOCOL_VERSION, RunStatus, ScheduleConfig, TaskSpec, TestMode, WorkerLauncher, run_schedule,
    select_affected,
};

struct ExeLauncher {
    exe: PathBuf,
}

impl WorkerLauncher for ExeLauncher {
    fn command(&self, task: &TaskSpec, _request_path: &Path, report_path: &Path) -> Command {
        let mut command = Command::new(&self.exe);
        command.arg(&task.case).arg(report_path).arg(task.seed.to_string());
        command.stdout(Stdio::null()).stderr(Stdio::null());
        command
    }
}

fn temp_work_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sparkle-harness-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp work dir");
    dir
}

fn task(id: &str, case: &str, mode: TestMode, seed: u64, timeout_ms: u64) -> TaskSpec {
    TaskSpec {
        id: id.to_string(),
        product: "counter".to_string(),
        case: case.to_string(),
        mode,
        seed,
        timeout_ms,
        depends_on: Vec::new(),
        build: "test-build".to_string(),
        protocol_version: PROTOCOL_VERSION,
        requires: Vec::new(),
    }
}

#[test]
fn hundred_task_capacity_acceptance() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_sparkle-harness-worker"));
    let work = temp_work_dir("hundred");
    let mut tasks = Vec::new();
    for index in 0..96u64 {
        tasks.push(task(&format!("game-{index:03}"), "pass", TestMode::Sim, 1000 + index, 20_000));
    }
    tasks.push(task("game-096", "assertion_fail", TestMode::Sim, 96, 20_000));
    tasks.push(task("game-097", "crash", TestMode::Sim, 97, 20_000));
    tasks.push(task("game-098", "timeout", TestMode::Sim, 98, 400));
    tasks.push(task("game-099", "blocked", TestMode::Sim, 99, 20_000));

    let config = ScheduleConfig { cpu_slots: 4, gpu_slots_per_device: 1, device_slots: 0, poll_interval_ms: 5 };
    let outcome = run_schedule(tasks, &config, &ExeLauncher { exe }, &work).expect("schedule 100 tasks");
    assert_eq!(outcome.results.len(), 100);
    assert_eq!(outcome.count(RunStatus::Passed), 96, "{}", outcome.summary());
    assert_eq!(outcome.count(RunStatus::AssertionFailed), 1, "{}", outcome.summary());
    assert_eq!(outcome.count(RunStatus::Crashed), 1, "{}", outcome.summary());
    assert_eq!(outcome.count(RunStatus::TimedOut), 1, "{}", outcome.summary());
    assert_eq!(outcome.count(RunStatus::Blocked), 1, "{}", outcome.summary());
    assert_eq!(outcome.count(RunStatus::Skipped), 0, "{}", outcome.summary());
    assert_eq!(outcome.failed(), 4);
    assert_eq!(outcome.windows_created, 0);
    assert_eq!(outcome.leftover_child_processes, 0);
    assert_eq!(outcome.lost_reports, 0);
    assert!(outcome.peak_concurrency <= 4, "peak {}", outcome.peak_concurrency);
    assert_eq!(outcome.peak_cpu_concurrency, 4, "four slots should saturate");
    assert_eq!(outcome.peak_gpu_concurrency, 0);
    assert_eq!(outcome.peak_device_concurrency, 0);
    assert_eq!(outcome.failure_artifacts, 4);

    let crash = outcome.results.iter().find(|result| result.task_id == "game-097").unwrap();
    assert_eq!(crash.status, RunStatus::Crashed);
    assert!(crash.synthetic, "crash has no worker report and is synthesized by the scheduler");
    // Unix 上 abort 以信号终止时没有退出码；Windows 上为异常码。两种都必须合成崩溃现场并留下诊断。
    assert!(
        crash.exit_code.is_some() || crash.detail.as_deref().is_some_and(|detail| detail.contains("without report")),
        "abnormal exit not recorded: {:?} {:?}",
        crash.exit_code,
        crash.detail
    );
    assert!(crash.report_json.contains("\"status\":\"crashed\""));
    assert!(crash.detail.as_deref().unwrap_or_default().contains("without report"));

    let timeout = outcome.results.iter().find(|result| result.task_id == "game-098").unwrap();
    assert_eq!(timeout.status, RunStatus::TimedOut);
    assert!(timeout.synthetic);
    assert!(timeout.timed_out);
    assert!(timeout.killed);
    assert!(timeout.report_json.contains("\"status\":\"timed_out\""));

    let assertion = outcome.results.iter().find(|result| result.task_id == "game-096").unwrap();
    assert_eq!(assertion.status, RunStatus::AssertionFailed);
    assert!(!assertion.synthetic);
    assert!(assertion.report_json.contains("\"status\":\"assertion_failed\""));
    assert_eq!(assertion.exit_code, Some(1));

    let blocked = outcome.results.iter().find(|result| result.task_id == "game-099").unwrap();
    assert_eq!(blocked.status, RunStatus::Blocked);
    assert!(!blocked.synthetic);
    assert_eq!(blocked.exit_code, Some(3));

    for result in &outcome.results {
        assert!(!result.report_json.trim().is_empty(), "task {} must have a report", result.task_id);
        assert!(
            result.report_json.contains(&format!("\"status\":\"{}\"", result.status.as_str())),
            "task {} report status: {}",
            result.task_id,
            result.report_json
        );
        assert!(result.report_json.contains("\"windows_created\":0"), "task {}", result.task_id);
    }
    let failure_files: Vec<_> = fs::read_dir(work.join("failures")).unwrap().collect();
    assert_eq!(failure_files.len(), 4, "failure bundle kept for assertion/crash/timeout/blocked");
    let report_files: Vec<_> = fs::read_dir(work.join("reports")).unwrap().collect();
    assert_eq!(report_files.len(), 0, "successful reports are trimmed");

    let json = outcome.report_json();
    assert!(json.contains("\"schema\":\"sparkle.harness.schedule/v1\""), "{json}");
    for expected in [
        "\"total\":100",
        "\"passed\":96",
        "\"assertion_failed\":1",
        "\"crashed\":1",
        "\"timed_out\":1",
        "\"blocked\":1",
        "\"windows_created\":0",
        "\"leftover_child_processes\":0",
        "\"lost_reports\":0",
        "\"other\":0",
    ] {
        assert!(json.contains(expected), "missing {expected} in {json}");
    }
    assert!(outcome.summary().contains("passed=96"), "{}", outcome.summary());
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn dependencies_skip_downstream_and_single_slot_order_is_respected() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_sparkle-harness-worker"));
    let work = temp_work_dir("deps");
    let mut a = task("a", "pass", TestMode::Sim, 1, 20_000);
    a.id = "a".into();
    let b = TaskSpec { depends_on: vec!["a".into()], ..task("b", "pass", TestMode::Sim, 2, 20_000) };
    let c = TaskSpec { depends_on: vec!["b".into()], ..task("c", "assertion_fail", TestMode::Sim, 3, 20_000) };
    let d = TaskSpec { depends_on: vec!["c".into()], ..task("d", "pass", TestMode::Sim, 4, 20_000) };
    let config = ScheduleConfig { cpu_slots: 1, ..ScheduleConfig::default() };
    let outcome = run_schedule(vec![a, b, c, d], &config, &ExeLauncher { exe }, &work).expect("schedule deps");
    let by_id = |id: &str| outcome.results.iter().find(|result| result.task_id == id).unwrap();
    let a = by_id("a");
    let b = by_id("b");
    let c = by_id("c");
    let d = by_id("d");
    assert_eq!(a.status, RunStatus::Passed);
    assert_eq!(b.status, RunStatus::Passed);
    assert_eq!(c.status, RunStatus::AssertionFailed);
    assert_eq!(d.status, RunStatus::Skipped);
    assert!(d.synthetic);
    assert!(d.detail.as_deref().unwrap_or_default().contains("prerequisite task did not pass"));
    assert!(b.started_ms >= a.finished_ms, "b {} starts after a {} finishes", b.started_ms, a.finished_ms);
    assert!(c.started_ms >= b.finished_ms, "c {} starts after b {} finishes", c.started_ms, b.finished_ms);
    assert_eq!(outcome.peak_concurrency, 1);
    assert_eq!(outcome.failure_artifacts, 2, "assertion failure and skipped prerequisite keep failure bundles");
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn disabled_device_queue_never_spawns_and_reports_skipped() {
    let work = temp_work_dir("device-disabled");
    let launcher = ExeLauncher { exe: PathBuf::from("definitely-not-a-real-worker.exe") };
    let desktop = task("desktop-case", "pass", TestMode::Desktop, 7, 1000);
    let outcome = run_schedule(vec![desktop], &ScheduleConfig::default(), &launcher, &work).expect("schedule");
    assert_eq!(outcome.results.len(), 1);
    let result = &outcome.results[0];
    assert_eq!(result.status, RunStatus::Skipped);
    assert!(result.synthetic);
    assert!(result.detail.as_deref().unwrap_or_default().contains("queue disabled by config"));
    assert_eq!(outcome.peak_concurrency, 0);
    assert_eq!(outcome.peak_device_concurrency, 0);
    assert_eq!(outcome.windows_created, 0);
    assert_eq!(outcome.leftover_child_processes, 0);
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn unknown_and_cyclic_dependencies_are_reported() {
    let work = temp_work_dir("cycles");
    let launcher = ExeLauncher { exe: PathBuf::from("unused.exe") };
    let bad = TaskSpec { depends_on: vec!["missing".into()], ..task("a", "pass", TestMode::Sim, 1, 1000) };
    let err = run_schedule(vec![bad], &ScheduleConfig::default(), &launcher, &work).expect_err("unknown dep");
    assert!(matches!(err, HarnessError::InvalidSpec(ref message) if message.contains("unknown task")), "{err:?}");

    let cycle_a = TaskSpec { depends_on: vec!["b".into()], ..task("a", "pass", TestMode::Sim, 1, 1000) };
    let cycle_b = TaskSpec { depends_on: vec!["a".into()], ..task("b", "pass", TestMode::Sim, 2, 1000) };
    let outcome = run_schedule(vec![cycle_a, cycle_b], &ScheduleConfig::default(), &launcher, &work).expect("cycle detected at runtime");
    assert_eq!(outcome.count(RunStatus::Skipped), 2);
    for result in &outcome.results {
        assert_eq!(result.status, RunStatus::Skipped);
        assert!(result.detail.as_deref().unwrap_or_default().contains("dependency cycle"));
    }
    assert_eq!(outcome.peak_concurrency, 0);
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn catalog_selection_uses_components_and_full_regression_on_shared_runtime_change() {
    let entries = vec![
        GameCatalogEntry {
            game: "ra2".into(),
            product: "ra2".into(),
            components: vec!["sparkle-runtime".into(), "ra2-rules".into()],
            cases: vec!["sim".into()],
        },
        GameCatalogEntry {
            game: "terraria".into(),
            product: "terraria".into(),
            components: vec!["sparkle-runtime".into(), "terraria-world".into()],
            cases: vec!["sim".into()],
        },
        GameCatalogEntry {
            game: "factorio".into(),
            product: "factorio".into(),
            components: vec!["sparkle-runtime".into(), "factorio-prototypes".into()],
            cases: vec!["sim".into()],
        },
    ];
    let changed = vec!["factorio-prototypes".to_string()];
    let selected: Vec<&str> = select_affected(&entries, &changed, false).iter().map(|entry| entry.game.as_str()).collect();
    assert_eq!(selected, vec!["factorio"]);
    let all: Vec<&str> = select_affected(&entries, &[], true).iter().map(|entry| entry.game.as_str()).collect();
    assert_eq!(all, vec!["ra2", "terraria", "factorio"]);
    assert!(select_affected(&entries, &[], false).is_empty());
}
