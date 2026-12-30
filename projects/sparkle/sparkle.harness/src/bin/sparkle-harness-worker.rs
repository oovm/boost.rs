//! 调度器用的内部 worker 入口：执行单个夹具用例并把结构化报告写入指定文件。
//!
//! 这不是用户入口；正式用户入口仍是现有 `spark test` 及其子命令。

use std::{env, fs, process::exit, thread::sleep, time::Duration};

use sparkle_ecs::World;
use sparkle_harness::{
    Expectation, FramePlan, HarnessError, Inspectors, PROTOCOL_VERSION, ProbeValue, RunStatus, Scenario, ScenarioSpec, TestMode, Tolerance,
    WorkerRequest, run_scenario,
};
use sparkle_runtime::{InputEventKind, InputSnapshot, KEY_SPACE, Runtime};

#[derive(Debug, Clone, Default)]
struct CounterState {
    pressed_edges: u64,
    held_steps: u64,
    released_edges: u64,
}

fn counter_of(world: &World) -> CounterState {
    world.resources.get::<CounterState>().cloned().unwrap_or_default()
}

fn counter_system(world: &mut World) {
    let snapshot = world.resources.get::<InputSnapshot>().cloned().unwrap_or_default();
    let state = world.resources.get_mut::<CounterState>().expect("counter state");
    if snapshot.pressed.contains(&KEY_SPACE) {
        state.pressed_edges += 1;
    }
    if snapshot.is_held(KEY_SPACE) {
        state.held_steps += 1;
    }
    if snapshot.released.contains(&KEY_SPACE) {
        state.released_edges += 1;
    }
}

struct WorkerScenario {
    spec: ScenarioSpec,
    expectations: Vec<Expectation>,
}

impl Scenario for WorkerScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        let mut runtime =
            Runtime::with_clock(self.spec.step_hz, self.spec.max_steps_per_frame).map_err(|err| HarnessError::Scenario(err.to_string()))?;
        runtime.world_mut().resources.insert(CounterState::default());
        runtime.add_system_fn("counter", counter_system);
        Ok(runtime)
    }

    fn register_probes(&self, inspectors: &mut Inspectors) {
        inspectors.insert("pressed_edges", |world| ProbeValue::Int(counter_of(world).pressed_edges as i64));
        inspectors.insert("held_steps", |world| ProbeValue::Int(counter_of(world).held_steps as i64));
        inspectors.insert("released_edges", |world| ProbeValue::Int(counter_of(world).released_edges as i64));
    }

    fn expectations(&self) -> Vec<Expectation> {
        self.expectations.clone()
    }
}

fn press() -> InputEventKind {
    InputEventKind::Key { code: KEY_SPACE, pressed: true }
}

fn release() -> InputEventKind {
    InputEventKind::Key { code: KEY_SPACE, pressed: false }
}

fn expect_end(field: &str, value: i64) -> Expectation {
    Expectation::FieldAtEnd { field: field.to_string(), expected: ProbeValue::Int(value), tolerance: Tolerance::exact() }
}

fn build_worker_scenario(case: &str, seed: u64) -> Option<WorkerScenario> {
    match case {
        "pass" | "window_leak" => {
            let case = if case == "pass" { "pass" } else { "window_leak" };
            let mut spec = ScenarioSpec::new("counter", case, TestMode::Sim);
            spec.seed = seed;
            spec.plan = FramePlan::Steps(20);
            spec.inputs = vec![(3, press()), (6, release())];
            Some(WorkerScenario {
                spec,
                expectations: vec![expect_end("pressed_edges", 1), expect_end("held_steps", 3), expect_end("released_edges", 1)],
            })
        }
        "requires_env" => {
            let mut spec = ScenarioSpec::new("counter", "requires_env", TestMode::Sim);
            spec.seed = seed;
            spec.plan = FramePlan::Steps(20);
            spec.inputs = vec![(3, press()), (6, release())];
            Some(WorkerScenario {
                spec,
                expectations: vec![expect_end("pressed_edges", 1), expect_end("held_steps", 3), expect_end("released_edges", 1)],
            })
        }
        "assertion_fail" => {
            let mut spec = ScenarioSpec::new("counter", "assertion_fail", TestMode::Sim);
            spec.seed = seed;
            spec.plan = FramePlan::Steps(20);
            spec.inputs = vec![(3, press()), (6, release())];
            Some(WorkerScenario { spec, expectations: vec![expect_end("pressed_edges", 99)] })
        }
        "blocked" => {
            let mut spec = ScenarioSpec::new("counter", "blocked", TestMode::Sim);
            spec.seed = seed;
            spec.plan = FramePlan::Steps(5);
            spec.inputs = vec![(1, press()), (2, InputEventKind::Command { name: "spawn".into(), payload: "unit".into() })];
            Some(WorkerScenario { spec, expectations: Vec::new() })
        }
        "unsupported" => {
            let mut spec = ScenarioSpec::new("counter", "unsupported", TestMode::Desktop);
            spec.seed = seed;
            Some(WorkerScenario { spec, expectations: Vec::new() })
        }
        _ => None,
    }
}

struct RequirementFailureScenario {
    spec: ScenarioSpec,
    missing: String,
}

impl Scenario for RequirementFailureScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        Err(HarnessError::Scenario(format!("missing required input `{}`", self.missing)))
    }
}

fn requirement_met(requirement: &str) -> bool {
    if let Some(name) = requirement.strip_prefix("env:") {
        return env::var_os(name).is_some_and(|value| !value.is_empty());
    }
    if let Some(path) = requirement.strip_prefix("file:") {
        return std::path::Path::new(path).exists();
    }
    // 未知前置要求由用例自行判定，不在通用入口猜测。
    true
}

fn finish(scenario: &dyn Scenario, report_path: &str) -> ! {
    let report = run_scenario(scenario);
    if let Err(err) = fs::write(report_path, report.to_json()) {
        eprintln!("cannot write report `{report_path}`: {err}");
        exit(5);
    }
    let code = match report.status {
        RunStatus::Passed => 0,
        RunStatus::AssertionFailed => 1,
        RunStatus::Blocked => 3,
        RunStatus::Unsupported => 4,
        _ => 2,
    };
    exit(code);
}

fn worker_scenario(case: &str, seed: u64) -> Option<WorkerScenario> {
    build_worker_scenario(case, seed)
}

/// 故意创建一个不显示的顶层窗口，用于验证调度器不采信 worker 自报的零窗口。
#[cfg(windows)]
fn create_hidden_probe_window() {
    use std::{ffi::c_void, ptr};
    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: isize,
            menu: isize,
            instance: isize,
            param: *mut c_void,
        ) -> isize;
        fn DestroyWindow(hwnd: isize) -> i32;
    }
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let title: Vec<u16> = "sparkle-harness-window-leak-probe\0".encode_utf16().collect();
    // WS_POPUP：即使未调用 ShowWindow，WinEvent CREATE 仍应被外部观察器捕获。
    let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), title.as_ptr(), 0x8000_0000, 0, 0, 32, 32, 0, 0, 0, ptr::null_mut()) };
    if hwnd != 0 {
        std::thread::sleep(Duration::from_millis(120));
        unsafe { DestroyWindow(hwnd) };
    }
}

#[cfg(not(windows))]
fn create_hidden_probe_window() {
    // B03 的真实窗口外部观测只在 Windows 有后端；其他平台由 observer 显式 Unsupported。
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("--request") {
        let Some(request_path) = args.get(2)
        else {
            eprintln!("usage: sparkle-harness-worker --request <request-path>");
            exit(64);
        };
        let text = match fs::read_to_string(request_path) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("cannot read request `{request_path}`: {err}");
                exit(64);
            }
        };
        let request = match WorkerRequest::from_json(&text) {
            Ok(request) => request,
            Err(err) => {
                eprintln!("rejected worker request: {err}");
                exit(if matches!(err, HarnessError::Unsupported(_)) { 4 } else { 64 });
            }
        };
        if request.protocol_version != PROTOCOL_VERSION || request.product != "counter" {
            eprintln!("rejected worker request for product `{}` protocol {}", request.product, request.protocol_version);
            exit(64);
        }
        match request.case.as_str() {
            "crash" => std::process::abort(),
            "timeout" => {
                sleep(Duration::from_secs(60));
                exit(0);
            }
            "window_leak" => {
                // 留出时间让调度器的进程外 WinEvent 钩子先安装，再创建一个隐藏顶层窗口。
                sleep(Duration::from_millis(250));
                create_hidden_probe_window();
            }
            _ => {}
        }
        if let Some(missing) = request.requires.iter().find(|requirement| !requirement_met(requirement)) {
            let mut spec = ScenarioSpec::new(request.product, request.case, request.mode);
            spec.seed = request.seed;
            let scenario = RequirementFailureScenario { spec, missing: missing.clone() };
            finish(&scenario, &request.report_path);
        }
        let Some(scenario) = worker_scenario(&request.case, request.seed)
        else {
            eprintln!("unknown worker case `{}`", request.case);
            exit(64);
        };
        finish(&scenario, &request.report_path);
    }
    if args.len() < 4 {
        eprintln!("usage: sparkle-harness-worker <case> <report-path> <seed>");
        exit(64);
    }
    let case = args[1].as_str();
    let report_path = args[2].as_str();
    let seed = args[3].parse::<u64>().unwrap_or(0);
    match case {
        "crash" => {
            // 模拟进程级崩溃：不写报告直接终止，由调度器合成失败现场。
            std::process::abort();
        }
        "timeout" => {
            // 模拟卡死：由调度器超时杀死。
            sleep(Duration::from_secs(60));
            exit(0);
        }
        _ => {}
    }
    let Some(scenario) = worker_scenario(case, seed)
    else {
        eprintln!("unknown worker case `{case}`");
        exit(64);
    };
    finish(&scenario, report_path);
}
