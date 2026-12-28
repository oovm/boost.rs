//! RA3 只读场景在 Sparkle 固定步长运行时、回放、调试与离屏管线上的合同测试。

use sparkle_harness::{
    Breakpoint, DebugOutcome, DebugSession, Dx12OffscreenRenderer, HeadlessDriver, OffscreenError, OffscreenStatus,
    Scenario, run_offscreen_scenario, run_scenario,
};
use sparkle_ra3::{
    RA3_KEY_RIGHT, Ra3AdapterScenario, Ra3Scene, build_runtime, register_probes,
};
use sparkle_runtime::{Advance, InputEventKind, KEY_ENTER, KEY_ESCAPE, Phase, Runtime, RuntimeStatus};

const SCENE_JSON: &str = r#"{
  "schema": "ra3.sparkle-scene/v2",
  "map": {
    "width": 4,
    "height": 4,
    "borderWidth": 1,
    "cellWorldSize": 10,
    "axes": {
      "gridX": "向右递增，0 为最左格边界",
      "gridY": "向上递增，0 为最下格边界",
      "imageX": "向右递增，0 为 PNG 左边缘",
      "imageY": "向下递增，0 为 PNG 上边缘",
      "verticalRule": "imageY = (gridHeight - gridY) * scale"
    }
  },
  "objects": [
    {"typeName": "TestTank", "worldX": 10, "worldY": 20, "worldZ": 12.5, "angle": 0.5},
    {"typeName": "PowerPlant", "worldX": -5, "worldY": -5, "worldZ": -3.25, "angle": -1.25}
  ]
}"#;

fn scene() -> Ra3Scene {
    Ra3Scene::from_json(SCENE_JSON).expect("valid scene")
}

fn inputs() -> Vec<(u64, InputEventKind)> {
    vec![
        (1, InputEventKind::PointerMove { x: 2.0, y: 1.0 }),
        (2, InputEventKind::Key { code: KEY_ENTER, pressed: true }),
        (3, InputEventKind::Key { code: KEY_ENTER, pressed: false }),
        (4, InputEventKind::PointerMove { x: 0.5, y: 3.5 }),
        (5, InputEventKind::Key { code: KEY_ENTER, pressed: true }),
        (6, InputEventKind::Key { code: KEY_ENTER, pressed: false }),
        (7, InputEventKind::Key { code: KEY_ESCAPE, pressed: true }),
        (8, InputEventKind::Key { code: KEY_ESCAPE, pressed: false }),
    ]
}

fn simulation(case: &str) -> Ra3AdapterScenario {
    Ra3AdapterScenario::simulation(case, scene(), 8).with_inputs(inputs())
}

#[test]
fn scene_parser_accepts_product_schema_and_rejects_bad_contracts() {
    let parsed = scene();
    assert_eq!(parsed.map.width, 4);
    assert_eq!(parsed.map.height, 4);
    assert_eq!(parsed.map.border_width, 1);
    assert_eq!(parsed.objects.len(), 2);
    assert_eq!(parsed.objects[0].type_name, "TestTank");
    assert_eq!(parsed.objects[0].world_z, 12.5);
    assert_eq!(parsed.objects[0].angle, 0.5);
    assert_eq!(parsed.objects[1].world_z, -3.25);
    assert_eq!(parsed.objects[1].angle, -1.25);
    assert!(parsed.world_to_image(10.0, 20.0) == (2.0, 1.0));
    assert!(Ra3Scene::from_json(&SCENE_JSON.replace("ra3.sparkle-scene/v2", "wrong/v9")).is_err());
    assert!(Ra3Scene::from_json(r#"{"schema":"ra3.sparkle-scene/v2","map":{},"objects":[]}"#).is_err());
    let missing_height = SCENE_JSON.replace(",\n \"worldZ\": 12.5", "").replace("\"worldZ\": 12.5, ", "");
    assert!(Ra3Scene::from_json(&missing_height).is_err(), "v2 缺少 worldZ 必须拒绝");
    let legacy = r#"{"schema":"ra3.sparkle-scene/v1","map":{"width":4,"height":4,"borderWidth":0,"cellWorldSize":10,"axes":{"gridX":"x","gridY":"y","imageX":"ix","imageY":"iy","verticalRule":"r"}},"objects":[{"typeName":"Legacy","worldX":1,"worldY":2}]}"#;
    let old = Ra3Scene::from_json(legacy).expect("v1 兼容读取");
    assert_eq!(old.objects[0].world_z, 0.0);
    assert_eq!(old.objects[0].angle, 0.0);
}

#[test]
fn coordinate_inversion_and_tie_free_pick_stay_in_one_contract() {
    let parsed = scene();
    assert_eq!(parsed.image_to_grid(2.0, 1.0), (2.0, 3.0));
    assert_eq!(parsed.pick_at_image(2.0, 1.0), Some(0));
    assert_eq!(parsed.pick_at_image(0.5, 3.5), Some(1));
    assert_eq!(parsed.pick_at_image(4.0, 4.0), None);
}

#[test]
fn fixed_step_system_drives_pointer_pick_exit_and_harness_expectations() {
    use sparkle_harness::{Expectation, ProbeValue, Tolerance};

    let case = simulation("sim-contract").with_expectations(vec![
        Expectation::FieldAtStep { step: 1, field: "cell_x".to_string(), expected: ProbeValue::Int(2), tolerance: Tolerance::exact() },
        Expectation::FieldAtStep { step: 1, field: "cell_y".to_string(), expected: ProbeValue::Int(3), tolerance: Tolerance::exact() },
        Expectation::FieldAtStep { step: 2, field: "selected_index".to_string(), expected: ProbeValue::Int(0), tolerance: Tolerance::exact() },
        Expectation::FieldAtStep {
            step: 2,
            field: "selected_type".to_string(),
            expected: ProbeValue::Text("TestTank".to_string()),
            tolerance: Tolerance::exact(),
        },
        Expectation::FieldAtStep { step: 5, field: "selected_index".to_string(), expected: ProbeValue::Int(1), tolerance: Tolerance::exact() },
        Expectation::FieldAtStep {
            step: 5,
            field: "selected_type".to_string(),
            expected: ProbeValue::Text("PowerPlant".to_string()),
            tolerance: Tolerance::exact(),
        },
        Expectation::ExitCode(0),
        Expectation::NoRuntimeFailure,
    ]);
    let report = run_scenario(&case);
    assert!(report.status.is_success(), "{}", report.to_json());
    assert_eq!(report.windows_created, 0);
    assert_eq!(report.frames_completed, 7);
    assert_eq!(report.steps_committed, 7, "ESCAPE exits at the end of step 7");
    assert!(report.observations >= 7);
}

#[test]
fn held_direction_moves_cursor_by_exactly_one_logical_pixel_per_step() {
    let mut parsed = scene();
    parsed.objects.clear();
    let mut inputs = vec![
        (1, InputEventKind::Key { code: RA3_KEY_RIGHT, pressed: true }),
        (4, InputEventKind::Key { code: RA3_KEY_RIGHT, pressed: false }),
    ];
    inputs.push((5, InputEventKind::PointerMove { x: 3.0, y: 2.0 }));
    let case = Ra3AdapterScenario::simulation("cursor-held", parsed, 5).with_inputs(inputs);
    let report = run_scenario(&case);
    assert!(report.status.is_success(), "{}", report.to_json());
}

#[test]
fn same_inputs_record_export_and_replay_have_zero_first_diff() {
    let case = simulation("replay-contract");
    let spec = case.spec().clone();
    let runtime = case.build().expect("runtime");
    let mut driver = HeadlessDriver::new(runtime);
    driver.runtime_mut().enable_trace(8192);
    register_probes(driver.inspectors_mut());
    driver.prepare_inputs(&spec).expect("prepare inputs");
    let execution = sparkle_harness::driver::execute_plan(&mut driver, &spec.plan);
    assert!(execution.is_ok(), "{execution:?}");
    assert_eq!(driver.runtime().exit_code(), Some(0));
    let recording = sparkle_harness::replay::export_recording(&driver, &spec);
    assert!(!recording.observations.is_empty());
    let outcome = sparkle_harness::replay_recording(&case, &recording);
    assert_eq!(outcome.diff, None, "recorded input replay must not diverge");
    assert!(outcome.report.status.is_success(), "{}", outcome.report.to_json());
    assert_eq!(outcome.report.steps_committed, 7);
    assert_eq!(outcome.observations, recording.observations);
}

#[test]
fn debug_breakpoint_pauses_before_step_then_single_step_advances_one_step() {
    let case = simulation("debug-contract");
    let spec = case.spec().clone();
    let runtime = case.build().expect("runtime");
    let mut driver = HeadlessDriver::new(runtime);
    driver.runtime_mut().enable_trace(8192);
    register_probes(driver.inspectors_mut());
    driver.prepare_inputs(&spec).expect("prepare inputs");
    let mut session = DebugSession::new(driver);
    session.add_breakpoint(Breakpoint::Tick(2));
    match session.run_until_break(8).expect("run") {
        DebugOutcome::Paused(hit) => assert_eq!(hit.committed_step, 1),
        other => panic!("expected tick-2 pause, got {other:?}"),
    }
    assert_eq!(session.state().committed_step, 1);
    assert_eq!(session.inspect("cell_x"), Some(sparkle_harness::ProbeValue::Int(2)));
    assert_eq!(session.inspect("cell_y"), Some(sparkle_harness::ProbeValue::Int(3)));
    assert_eq!(session.inspect("selected_index"), Some(sparkle_harness::ProbeValue::Int(-1)));
    match session.step_once().expect("step once") {
        DebugOutcome::StepDone { step, .. } => assert_eq!(step, 2),
        other => panic!("expected one committed step, got {other:?}"),
    }
    assert_eq!(session.inspect("selected_index"), Some(sparkle_harness::ProbeValue::Int(0)));
    assert_eq!(session.inspect("selected_type"), Some(sparkle_harness::ProbeValue::Text("TestTank".to_string())));
    assert!(session.state().running);
}

#[test]
fn exit_is_committed_only_through_command_commit_phase() {
    let parsed = scene();
    let mut runtime: Runtime = build_runtime(&parsed, 60, 8).expect("runtime");
    assert!(matches!(runtime.status(), RuntimeStatus::Running));
    runtime.push_input_at_step(1, InputEventKind::Key { code: KEY_ESCAPE, pressed: true }).expect("schedule escape");
    let frame = runtime.begin_frame(16_666_667).expect("begin frame");
    assert_eq!(frame.planned_steps, 1);
    let mut saw_system = false;
    loop {
        match runtime.run_next_phase() {
            Advance::Phase { phase: Phase::Systems, .. } => {
                saw_system = true;
                assert_eq!(runtime.exit_code(), None, "system phase must not set exit status directly");
                let state = sparkle_ra3::state_of(runtime.world());
                assert!(state.exit_requested);
            }
            Advance::Phase { phase: Phase::CommandCommit, .. } => {
                assert_eq!(runtime.exit_code(), Some(0));
                break;
            }
            Advance::Phase { .. } => {}
            Advance::FrameComplete { .. } => break,
            other => panic!("unexpected advance before command commit: {other:?}"),
        }
    }
    assert!(saw_system);
    assert_eq!(runtime.exit_code(), Some(0));
}

#[test]
fn dx12_offscreen_reads_back_marker_frame_without_window() {
    let mut renderer = match Dx12OffscreenRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            eprintln!("skip RA3 dx12 offscreen test: no adapter ({reason})");
            return;
        }
        Err(error) => panic!("unexpected renderer init error: {error}"),
    };
    let case = Ra3AdapterScenario::offscreen("offscreen-contract", scene(), 1);
    let dir = std::env::temp_dir().join(format!("sparkle-ra3-offscreen-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }
    let run = run_offscreen_scenario(&case, &mut renderer, Some(&dir)).expect("offscreen run");
    assert_eq!(run.status, OffscreenStatus::Passed, "{run:?}");
    assert_eq!(run.backend, "hardware-backend-dx12");
    assert_eq!(run.frames_run, 1);
    assert_eq!(run.frames[0].width, 4);
    assert_eq!(run.frames[0].height, 4);
    assert!(std::path::Path::new(run.frames[0].png_path.as_deref().expect("png path")).is_file());
    let _ = std::fs::remove_dir_all(&dir);
}