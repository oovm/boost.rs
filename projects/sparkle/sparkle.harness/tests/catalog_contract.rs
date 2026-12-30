//! 产品清单、协议版本与清单启动器合同测试。

use std::{
    fs,
    path::{Path, PathBuf},
};

use sparkle_harness::{
    CATALOG_SCHEMA, Catalog, CatalogLauncher, HarnessError, PROTOCOL_SCHEMA, PROTOCOL_VERSION, PlanRequest, RunStatus, ScheduleConfig,
    TestMode, WorkerRequest, run_schedule, task_id,
};

fn temp_work_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sparkle-harness-catalog-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp work dir");
    dir
}

fn escaped_path(path: &Path) -> String {
    path.display().to_string().replace('\\', "\\\\")
}

fn worker_entry() -> String {
    escaped_path(Path::new(env!("CARGO_BIN_EXE_sparkle-harness-worker")))
}

fn product_json(id: &str, protocol_version: u32, modes: &str, cases: &str) -> String {
    format!(
        "{{\"product\":\"{id}\",\"build\":\"build-{id}\",\"protocol_version\":{protocol_version},\"entry\":\"{}\",\"modes\":[{modes}],\"timeout_ms\":20000,\"cases\":[{cases}]}}",
        worker_entry()
    )
}

fn catalog_json(products: &str) -> String {
    format!("{{\"schema\":\"{CATALOG_SCHEMA}\",\"products\":[{products}]}}")
}

#[test]
fn catalog_rejects_broken_identity_and_empty_suites() {
    let valid_case = "{\"case\":\"pass\",\"modes\":[\"sim\"],\"seed\":42}";
    let valid = catalog_json(&product_json("counter", 1, "\"sim\"", valid_case));
    let catalog = Catalog::from_json(&valid).expect("valid catalog");
    assert_eq!(catalog.products.len(), 1);

    let bad_schema = valid.replace(CATALOG_SCHEMA, "sparkle.harness.catalog/v0");
    assert!(matches!(Catalog::from_json(&bad_schema), Err(HarnessError::InvalidSpec(_))));

    let duplicate_product =
        catalog_json(&format!("{},{}", product_json("counter", 1, "\"sim\"", valid_case), product_json("counter", 1, "\"sim\"", valid_case)));
    let err = Catalog::from_json(&duplicate_product).expect_err("duplicate product rejected");
    assert!(err.to_string().contains("duplicate product id"), "{err}");

    let empty_suite = catalog_json(&product_json("counter", 1, "\"sim\"", ""));
    let err = Catalog::from_json(&empty_suite).expect_err("empty suite rejected");
    assert!(err.to_string().contains("empty test suite"), "{err}");

    let duplicate_case = catalog_json(&product_json("counter", 1, "\"sim\"", &format!("{valid_case},{valid_case}")));
    let err = Catalog::from_json(&duplicate_case).expect_err("duplicate case rejected");
    assert!(err.to_string().contains("duplicate case"), "{err}");

    let undeclared_mode = catalog_json(&product_json("counter", 1, "\"sim\"", "{\"case\":\"pass\",\"modes\":[\"offscreen\"]}"));
    let err = Catalog::from_json(&undeclared_mode).expect_err("undeclared case mode rejected");
    assert!(err.to_string().contains("does not declare"), "{err}");

    let missing_dependency = catalog_json(&product_json("counter", 1, "\"sim\"", "{\"case\":\"pass\",\"depends_on\":[\"missing\"]}"));
    let err = Catalog::from_json(&missing_dependency).expect_err("unknown dependency rejected");
    assert!(err.to_string().contains("unknown case"), "{err}");

    let malformed = "{not json";
    assert!(matches!(Catalog::from_json(malformed), Err(HarnessError::InvalidSpec(_))));
}

#[test]
fn plan_expands_default_batch_and_respects_filters_and_dependencies() {
    let cases = "{\"case\":\"pass\",\"modes\":[\"sim\",\"offscreen\"],\"seed\":42,\"requires\":[\"env:AUDIO_OK\"]},\
{\"case\":\"fail\",\"modes\":[\"sim\"],\"depends_on\":[\"pass\"]}";
    let catalog =
        Catalog::from_json(&catalog_json(&product_json("counter", 1, "\"sim\",\"offscreen\",\"desktop\"", cases))).expect("valid catalog");
    assert!(catalog.product("counter").is_some());
    assert!(catalog.product("missing").is_none());

    let tasks = catalog.plan(&PlanRequest::all()).expect("default batch plan");
    assert_eq!(tasks.len(), 2, "offscreen and desktop modes are excluded from default batch");
    assert_eq!(tasks[0].id, task_id("counter", "pass", TestMode::Sim));
    assert_eq!(tasks[0].product, "counter");
    assert_eq!(tasks[0].case, "pass");
    assert_eq!(tasks[0].mode, TestMode::Sim);
    assert_eq!(tasks[0].seed, 42);
    assert_eq!(tasks[0].timeout_ms, 20_000);
    assert_eq!(tasks[0].build, "build-counter");
    assert_eq!(tasks[0].protocol_version, 1);
    assert_eq!(tasks[0].requires, vec!["env:AUDIO_OK".to_string()]);
    assert!(tasks[0].depends_on.is_empty());
    assert_eq!(tasks[1].id, task_id("counter", "fail", TestMode::Sim));
    assert_eq!(tasks[1].depends_on, vec![tasks[0].id.clone()]);

    let mut all_modes = PlanRequest::all();
    all_modes.include_special_modes = true;
    let tasks = catalog.plan(&all_modes).expect("all modes plan");
    assert_eq!(tasks.len(), 3);
    assert!(tasks.iter().any(|task| task.mode == TestMode::Offscreen));

    let explicit = PlanRequest {
        product: Some("counter".to_string()),
        case: Some("pass".to_string()),
        mode: Some(TestMode::Offscreen),
        seed: Some(99),
        include_special_modes: false,
    };
    let tasks = catalog.plan(&explicit).expect("explicit special mode plan");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].mode, TestMode::Offscreen);
    assert_eq!(tasks[0].seed, 99);

    let wrong_product = PlanRequest { product: Some("missing".to_string()), ..PlanRequest::all() };
    let err = catalog.plan(&wrong_product).expect_err("unknown product");
    assert!(err.to_string().contains("unknown product"), "{err}");

    let wrong_case = PlanRequest { case: Some("missing".to_string()), ..PlanRequest::all() };
    let err = catalog.plan(&wrong_case).expect_err("unknown case");
    assert!(err.to_string().contains("has no case"), "{err}");

    let unoffered = PlanRequest { mode: Some(TestMode::Desktop), ..PlanRequest::all() };
    let err = catalog.plan(&unoffered).expect_err("no matched tasks");
    assert!(err.to_string().contains("no tasks matched"), "{err}");

    let unplanned_dep_cases =
        "{\"case\":\"pass\",\"modes\":[\"sim\",\"offscreen\"]},{\"case\":\"fail\",\"modes\":[\"sim\"],\"depends_on\":[\"pass@offscreen\"]}";
    let catalog =
        Catalog::from_json(&catalog_json(&product_json("counter", 1, "\"sim\",\"offscreen\"", unplanned_dep_cases))).expect("valid catalog");
    let err = catalog.plan(&PlanRequest::all()).expect_err("unplanned dependency rejected");
    assert!(err.to_string().contains("unplanned task"), "{err}");
}

#[test]
fn headless_worker_that_opens_hidden_window_is_rejected_by_external_observer() {
    let catalog =
        Catalog::from_json(&catalog_json(&product_json("counter", 1, "\"sim\"", "{\"case\":\"window_leak\",\"modes\":[\"sim\"],\"seed\":42}")))
            .expect("valid catalog");
    let tasks = catalog.plan(&PlanRequest::all()).expect("plan");
    let work = temp_work_dir("window-leak");
    let config = ScheduleConfig { cpu_slots: 1, gpu_slots_per_device: 0, device_slots: 0, poll_interval_ms: 5 };
    let outcome = run_schedule(tasks, &config, &CatalogLauncher::new(&catalog), &work).expect("schedule window leak");
    assert_eq!(outcome.results.len(), 1, "{}", outcome.summary());
    let result = &outcome.results[0];
    if cfg!(windows) {
        assert_eq!(result.status, RunStatus::AssertionFailed, "{}", result.report_json);
        assert!(result.synthetic);
        let detail = result.detail.as_deref().unwrap_or_default();
        assert!(detail.contains("externally observed:"), "{detail}");
        assert!(detail.contains("self-reported: 0"), "{detail}");
    }
    else {
        assert_eq!(result.status, RunStatus::Passed, "non-Windows has no external observer: {}", result.report_json);
    }
}

#[test]
fn catalog_launcher_runs_real_worker_over_versioned_protocol() {
    let required_env = format!("SPARKLE_HARNESS_REQUIRED_MISSING_{}", std::process::id());
    let cases = format!(
        "{{\"case\":\"pass\",\"modes\":[\"sim\"],\"seed\":42}},\
{{\"case\":\"assertion_fail\",\"modes\":[\"sim\"],\"seed\":7}},\
{{\"case\":\"crash\",\"modes\":[\"sim\"]}},\
{{\"case\":\"requires_env\",\"modes\":[\"sim\"],\"seed\":5,\"requires\":[\"env:{required_env}\"]}}"
    );
    let catalog = Catalog::from_json(&catalog_json(&product_json("counter", 1, "\"sim\"", &cases))).expect("valid catalog");
    let tasks = catalog.plan(&PlanRequest::all()).expect("plan");
    assert_eq!(tasks.len(), 4);
    assert_eq!(tasks[3].requires, vec![format!("env:{required_env}")]);

    let work = temp_work_dir("protocol");
    let config = ScheduleConfig { cpu_slots: 4, gpu_slots_per_device: 1, device_slots: 0, poll_interval_ms: 5 };
    let outcome = run_schedule(tasks, &config, &CatalogLauncher::new(&catalog), &work).expect("schedule catalog");

    assert_eq!(outcome.results.len(), 4, "{}", outcome.summary());
    assert_eq!(outcome.count(RunStatus::Passed), 1, "{}", outcome.summary());
    assert_eq!(outcome.count(RunStatus::AssertionFailed), 1, "{}", outcome.summary());
    assert_eq!(outcome.count(RunStatus::Crashed), 1, "{}", outcome.summary());
    assert_eq!(outcome.count(RunStatus::Blocked), 1, "{}", outcome.summary());
    assert_eq!(outcome.windows_created, 0);
    assert_eq!(outcome.leftover_child_processes, 0);
    assert_eq!(outcome.lost_reports, 0);
    assert_eq!(outcome.failure_artifacts, 3);

    let pass = outcome.results.iter().find(|result| result.case == "pass").expect("pass result");
    assert!(!pass.synthetic, "real worker report");
    assert!(pass.report_json.contains("\"status\":\"passed\""), "{}", pass.report_json);
    assert!(pass.report_json.contains("\"seed\":42"), "{}", pass.report_json);

    let blocked = outcome.results.iter().find(|result| result.case == "requires_env").expect("blocked result");
    assert_eq!(blocked.status, RunStatus::Blocked);
    assert!(!blocked.synthetic, "worker itself reported blocked for missing prerequisite");
    assert!(blocked.report_json.contains("\"status\":\"blocked\""), "{}", blocked.report_json);
    assert!(blocked.report_json.contains("missing required input"), "{}", blocked.report_json);
    assert!(blocked.report_json.contains(&required_env), "{}", blocked.report_json);

    let reports: Vec<_> = fs::read_dir(work.join("reports")).expect("reports dir").collect();
    assert!(reports.is_empty(), "successful reports trimmed and failures moved");
    let failures: Vec<_> = fs::read_dir(work.join("failures")).expect("failures dir").collect();
    assert_eq!(failures.len(), 3);

    let requests: Vec<PathBuf> = fs::read_dir(work.join("requests")).expect("requests dir").map(|entry| entry.unwrap().path()).collect();
    assert_eq!(requests.len(), 4, "one versioned request per spawned task");
    for path in requests {
        let request = WorkerRequest::from_json(&fs::read_to_string(&path).expect("request text")).expect("valid request");
        assert_eq!(request.schema, PROTOCOL_SCHEMA);
        assert_eq!(request.protocol_version, PROTOCOL_VERSION);
        assert_eq!(request.product, "counter");
        assert_eq!(request.build, "build-counter");
        assert!(request.task_id.starts_with("counter::"));
        assert!(request.report_path.ends_with(".json"));
    }
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn incompatible_protocol_is_rejected_before_spawn() {
    let cases = "{\"case\":\"pass\",\"modes\":[\"sim\"]}";
    let catalog = Catalog::from_json(&catalog_json(&product_json("counter", 2, "\"sim\"", cases))).expect("valid catalog");
    let tasks = catalog.plan(&PlanRequest::all()).expect("plan");
    assert_eq!(tasks[0].protocol_version, 2);

    let work = temp_work_dir("incompatible");
    let config = ScheduleConfig { cpu_slots: 4, gpu_slots_per_device: 1, device_slots: 0, poll_interval_ms: 5 };
    let outcome = run_schedule(tasks, &config, &CatalogLauncher::new(&catalog), &work).expect("schedule mismatched protocol");

    assert_eq!(outcome.results.len(), 1);
    assert_eq!(outcome.count(RunStatus::Unsupported), 1, "{}", outcome.summary());
    let result = &outcome.results[0];
    assert!(result.synthetic, "rejected before spawning any worker");
    assert_eq!(result.exit_code, None);
    assert!(result.detail.as_deref().unwrap_or_default().contains("protocol version 2 is incompatible"), "{:?}", result.detail);
    assert!(result.report_json.contains("\"status\":\"unsupported\""));
    let requests: Vec<_> = fs::read_dir(work.join("requests")).expect("requests dir").collect();
    assert!(requests.is_empty(), "no request is written when protocol is incompatible");
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn worker_request_round_trip_and_protocol_validation() {
    let request = WorkerRequest {
        schema: PROTOCOL_SCHEMA.to_string(),
        protocol_version: PROTOCOL_VERSION,
        task_id: "counter::pass::sim".to_string(),
        product: "counter".to_string(),
        build: "build-counter".to_string(),
        case: "pass".to_string(),
        mode: TestMode::Sim,
        seed: 42,
        timeout_ms: 20_000,
        requires: vec!["env:A".to_string()],
        report_path: "work/reports/000.json".to_string(),
    };
    let text = request.to_json();
    let parsed = WorkerRequest::from_json(&text).expect("round trip");
    assert_eq!(parsed, request);

    let incompatible = text.replace("\"protocol_version\":1", "\"protocol_version\":2");
    let err = WorkerRequest::from_json(&incompatible).expect_err("incompatible protocol rejected");
    assert!(matches!(err, HarnessError::Unsupported(_)), "unexpected error: {err}");
    assert!(err.to_string().contains("protocol version 2 is incompatible"), "{err}");

    let bad_schema = text.replace(PROTOCOL_SCHEMA, "sparkle.harness.protocol/v0");
    let err = WorkerRequest::from_json(&bad_schema).expect_err("unknown schema rejected");
    assert!(matches!(err, HarnessError::Unsupported(_)), "unexpected error: {err}");

    let malformed = text.replace("\"seed\":42", "\"seed\":\"42\"");
    let err = WorkerRequest::from_json(&malformed).expect_err("wrong field type rejected");
    assert!(matches!(err, HarnessError::InvalidSpec(_)), "unexpected error: {err}");
}
