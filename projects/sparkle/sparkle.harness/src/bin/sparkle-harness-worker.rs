//! 调度器用的内部 worker 入口：执行单个夹具用例并把结构化报告写入指定文件。
//!
//! 这不是用户入口；正式用户入口仍是现有 `spark test` 及其子命令。

use std::{env, fs, process::exit, thread::sleep, time::Duration};

use sparkle_ecs::World;
use sparkle_harness::{
    Expectation, FramePlan, HarnessError, Inspectors, ProbeValue, RunStatus, Scenario, ScenarioSpec, TestMode, Tolerance, run_scenario,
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
        "pass" => {
            let mut spec = ScenarioSpec::new("counter", "pass", TestMode::Sim);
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

fn main() {
    let args: Vec<String> = env::args().collect();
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
    let Some(scenario) = build_worker_scenario(case, seed)
    else {
        eprintln!("unknown worker case `{case}`");
        exit(64);
    };
    let report = run_scenario(&scenario);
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
