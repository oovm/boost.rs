//! RA3 只读场景在 Sparkle 固定步长运行时、回放、调试与离屏管线上的合同测试。

use sparkle_harness::{
    Breakpoint, DebugOutcome, DebugSession, Dx12OffscreenRenderer, HeadlessDriver, OffscreenError, OffscreenStatus, Scenario,
    run_offscreen_scenario, run_scenario,
};
use sparkle_ra3::{
    GameEntity, MovePathError, PrototypeCatalog, RA3_KEY_RIGHT, RA3_KEY_STOP, Ra3AdapterScenario, Ra3EntityMap, Ra3Scene, TerrainGrid, UnitOrder,
    apply_damage, build_runtime, register_probes, state_of,
};
use sparkle_runtime::{Advance, InputEventKind, KEY_ENTER, KEY_ESCAPE, Phase, Runtime, RuntimeStatus};

const SCENE_JSON: &str = r#"{
  "schema": "ra3.sparkle-scene/v4",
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
  "terrain": {"encoding": "hex-rows-lsb", "width": 4, "height": 4, "rowStride": 1, "impassability": "00000000", "trueCount": 0},
  "objects": [
    {"typeName": "TestTank", "worldX": 10, "worldY": 20, "worldZ": 12.5, "angle": 0.5, "gameplay": {"owner": "Allied01", "team": "teamAllied01", "uniqueId": "TestTank 1", "initialHealth": 120, "enabled": true, "powered": true, "targetable": true, "sleeping": false, "recruitableAI": true, "indestructible": false, "unsellable": false, "basePriority": 40, "basePhase": 1}},
    {"typeName": "PowerPlant", "worldX": -5, "worldY": -5, "worldZ": -3.25, "angle": -1.25, "gameplay": {"owner": "Allied01", "team": "teamAllied01", "uniqueId": "PowerPlant 1", "initialHealth": 100, "enabled": true, "powered": true, "targetable": false, "sleeping": false, "recruitableAI": true, "indestructible": false, "unsellable": false, "basePriority": 40, "basePhase": 1}}
  ]
}"#;

fn scene() -> Ra3Scene {
    Ra3Scene::from_json(SCENE_JSON).expect("valid scene")
}

fn catalog() -> PrototypeCatalog {
    PrototypeCatalog::from_json(include_str!("fixtures/test-catalog.json")).expect("valid test catalog")
}

const V5_TERRAIN_LINE: &str = r#"  "terrain": {"encoding": "hex-rows-lsb", "width": 4, "height": 4, "rowStride": 1, "impassability": "00000000", "trueCount": 0, "elevationEncoding": "u16le-hex-rows", "elevationHex": "0100020003000400050006000700080009000a000b000c000d000e000f001000", "elevationVerticalScale": 0.0390625, "elevationWorldHeightOffset": 256, "minElevation": 1, "maxElevation": 16},
"#;
const V4_TERRAIN_LINE: &str = r#"  "terrain": {"encoding": "hex-rows-lsb", "width": 4, "height": 4, "rowStride": 1, "impassability": "00000000", "trueCount": 0},
"#;

fn scene_v5_json() -> String {
    SCENE_JSON.replace("ra3.sparkle-scene/v4", "ra3.sparkle-scene/v5").replace(V4_TERRAIN_LINE, V5_TERRAIN_LINE)
}

fn scene_v5() -> Ra3Scene {
    Ra3Scene::from_json(&scene_v5_json()).expect("valid v5 scene")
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
    Ra3AdapterScenario::simulation(case, scene(), 8).with_catalog(catalog()).with_inputs(inputs())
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
    assert_eq!(parsed.objects[0].gameplay.owner, "Allied01");
    assert_eq!(parsed.objects[0].gameplay.team, "teamAllied01");
    assert_eq!(parsed.objects[0].gameplay.unique_id, "TestTank 1");
    assert_eq!(parsed.objects[0].gameplay.initial_health, 120);
    assert!(parsed.objects[0].gameplay.enabled && parsed.objects[0].gameplay.powered);
    assert_eq!(parsed.objects[1].world_z, -3.25);
    assert_eq!(parsed.objects[1].angle, -1.25);
    assert_eq!(parsed.objects[1].gameplay.initial_health, 100);
    let terrain = parsed.terrain.as_ref().expect("v4 必须带真实地形位图");
    assert_eq!((terrain.width, terrain.height, terrain.row_stride, terrain.true_count), (4, 4, 1, 0));
    assert!(terrain.elevations.is_none(), "v4 场景没有高程");
    let parsed_v5 = scene_v5();
    let terrain_v5 = parsed_v5.terrain.as_ref().expect("v5 必须带真实地形与高程");
    assert_eq!(terrain_v5.elevations.as_deref(), Some([1u16, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16].as_slice()));
    assert!((terrain_v5.vertical_scale - 0.0390625).abs() < 1e-7);
    assert!((terrain_v5.world_height_offset - 256.0).abs() < 1e-6);
    assert_eq!(
        terrain_v5.world_z(1.0, 10.0, 5.0, 15.0),
        Some(10.0 * 0.0390625 - 256.0),
        "格 (1,2) 中心必须精确命中高程 10"
    );
    let midpoint = terrain_v5.world_z(1.0, 10.0, 0.0, -5.0).expect("two-cell midpoint");
    assert!((midpoint - (1.5 * 0.0390625 - 256.0)).abs() < 1e-4, "两格中心中点应双线性插值为 1.5，得到 {midpoint}");
    assert_eq!(terrain_v5.world_z(1.0, 10.0, -10.0, -10.0), terrain_v5.world_z(1.0, 10.0, -5.0, -5.0), "地图边缘应夹取到第一格中心");
    assert!(terrain_v5.world_z(1.0, 10.0, 100.0, 100.0).is_none(), "越界不得采样");
    assert!(parsed.world_to_image(10.0, 20.0) == (2.0, 1.0));
    assert!(Ra3Scene::from_json(&SCENE_JSON.replace("ra3.sparkle-scene/v4", "wrong/v9")).is_err());
    assert!(Ra3Scene::from_json(r#"{"schema":"ra3.sparkle-scene/v4","map":{},"objects":[]}"#).is_err());
    let terrain_line = r#"  "terrain": {"encoding": "hex-rows-lsb", "width": 4, "height": 4, "rowStride": 1, "impassability": "00000000", "trueCount": 0},
"#;
    assert!(Ra3Scene::from_json(&SCENE_JSON.replace(terrain_line, "")).is_err(), "v4 缺少 terrain 必须拒绝");
    assert!(Ra3Scene::from_json(&SCENE_JSON.replace("hex-rows-lsb", "raw-bits")).is_err(), "未知 terrain 编码必须拒绝");
    assert!(Ra3Scene::from_json(&SCENE_JSON.replace("\"rowStride\": 1", "\"rowStride\": 2")).is_err(), "行跨度不符必须拒绝");
    assert!(Ra3Scene::from_json(&SCENE_JSON.replace("\"trueCount\": 0", "\"trueCount\": 1")).is_err(), "置位计数不符必须拒绝");
    assert!(Ra3Scene::from_json(&SCENE_JSON.replace("\"impassability\": \"00000000\"", "\"impassability\": \"000000\"")).is_err(), "位图截断必须拒绝");
    assert!(Ra3Scene::from_json(&SCENE_JSON.replace("\"width\": 4, \"height\": 4, \"rowStride\": 1", "\"width\": 3, \"height\": 4, \"rowStride\": 1")).is_err(), "地形尺寸与地图不符必须拒绝");
    let v5_json = scene_v5_json();
    assert!(Ra3Scene::from_json(&v5_json.replace("\"elevationEncoding\": \"u16le-hex-rows\"", "\"elevationEncoding\": \"raw\"" )).is_err(), "未知高程编码必须拒绝");
    assert!(Ra3Scene::from_json(&v5_json.replace("\"elevationHex\": \"0100020003000400050006000700080009000a000b000c000d000e000f001000\"", "\"elevationHex\": \"0100\"")).is_err(), "高程截断必须拒绝");
    assert!(Ra3Scene::from_json(&v5_json.replace("\"minElevation\": 1", "\"minElevation\": 2")).is_err(), "高程最小声明不符必须拒绝");
    assert!(Ra3Scene::from_json(&v5_json.replace("\"elevationVerticalScale\": 0.0390625", "\"elevationVerticalScale\": 0")).is_err(), "高程比例为零必须拒绝");
    assert!(Ra3Scene::from_json(&v5_json.replace(", \"elevationEncoding\": \"u16le-hex-rows\", \"elevationHex\": \"0100020003000400050006000700080009000a000b000c000d000e000f001000\", \"elevationVerticalScale\": 0.0390625, \"elevationWorldHeightOffset\": 256, \"minElevation\": 1, \"maxElevation\": 16", "")).is_err(), "v5 缺少高程字段必须拒绝");
    let missing_height = SCENE_JSON.replace("\"worldZ\": 12.5, ", "");
    assert!(Ra3Scene::from_json(&missing_height).is_err(), "缺少 worldZ 必须拒绝");
    let missing_gameplay = SCENE_JSON.replace(
        ", \"gameplay\": {\"owner\": \"Allied01\", \"team\": \"teamAllied01\", \"uniqueId\": \"TestTank 1\", \"initialHealth\": 120, \"enabled\": true, \"powered\": true, \"targetable\": true, \"sleeping\": false, \"recruitableAI\": true, \"indestructible\": false, \"unsellable\": false, \"basePriority\": 40, \"basePhase\": 1}",
        "",
    );
    assert!(Ra3Scene::from_json(&missing_gameplay).is_err(), "v3 缺少 gameplay 必须拒绝");
    let legacy = r#"{"schema":"ra3.sparkle-scene/v1","map":{"width":4,"height":4,"borderWidth":0,"cellWorldSize":10,"axes":{"gridX":"x","gridY":"y","imageX":"ix","imageY":"iy","verticalRule":"r"}},"objects":[{"typeName":"Legacy","worldX":1,"worldY":2}]}"#;
    let old = Ra3Scene::from_json(legacy).expect("v1 兼容读取");
    assert_eq!(old.objects[0].world_z, 0.0);
    assert_eq!(old.objects[0].angle, 0.0);
    assert_eq!(old.objects[0].gameplay.initial_health, 0);
    let legacy_v2 = r#"{"schema":"ra3.sparkle-scene/v2","map":{"width":4,"height":4,"borderWidth":0,"cellWorldSize":10,"axes":{"gridX":"x","gridY":"y","imageX":"ix","imageY":"iy","verticalRule":"r"}},"objects":[{"typeName":"LegacyV2","worldX":1,"worldY":2,"worldZ":3,"angle":4}]}"#;
    let v2 = Ra3Scene::from_json(legacy_v2).expect("v2 兼容读取");
    assert_eq!(v2.objects[0].gameplay.owner, "");
    assert_eq!(v2.objects[0].gameplay.initial_health, 0);
    let legacy_v3 = r#"{"schema":"ra3.sparkle-scene/v3","map":{"width":4,"height":4,"borderWidth":0,"cellWorldSize":10,"axes":{"gridX":"x","gridY":"y","imageX":"ix","imageY":"iy","verticalRule":"r"}},"objects":[]}"#;
    let v3 = Ra3Scene::from_json(legacy_v3).expect("v3 兼容读取");
    assert!(v3.terrain.is_none(), "v3 不带地形位图");
}

#[test]
fn coordinate_inversion_and_tie_free_pick_stay_in_one_contract() {
    let parsed = scene();
    assert_eq!(parsed.image_to_grid(2.0, 1.0), (2.0, 3.0));
    assert_eq!(parsed.pick_at_image(2.0, 1.0), Some(0));
    assert_eq!(parsed.pick_at_image(0.5, 3.5), Some(1));
    assert_eq!(parsed.pick_at_image(4.0, 4.0), None);
    assert_eq!(parsed.image_to_world_clamped(3.0, 1.0), (20.0, 20.0));
    assert_eq!(parsed.image_to_world_clamped(-100.0, 999.0), (-10.0, -10.0));
    assert_eq!(parsed.image_to_world_clamped(999.0, -100.0), (30.0, 30.0));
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
    let mut inputs =
        vec![(1, InputEventKind::Key { code: RA3_KEY_RIGHT, pressed: true }), (4, InputEventKind::Key { code: RA3_KEY_RIGHT, pressed: false })];
    inputs.push((5, InputEventKind::PointerMove { x: 3.0, y: 2.0 }));
    use sparkle_harness::{Expectation, ProbeValue, Tolerance};
    let case = Ra3AdapterScenario::simulation("cursor-held", parsed, 5)
        .with_catalog(catalog())
        .with_inputs(inputs)
        .with_expectations(vec![
            Expectation::FieldAtStep { step: 1, field: "cursor_x".to_string(), expected: ProbeValue::Float(1.0), tolerance: Tolerance::exact() },
            Expectation::FieldAtStep { step: 2, field: "cursor_x".to_string(), expected: ProbeValue::Float(2.0), tolerance: Tolerance::exact() },
            Expectation::FieldAtStep { step: 3, field: "cursor_x".to_string(), expected: ProbeValue::Float(3.0), tolerance: Tolerance::exact() },
            Expectation::FieldAtStep { step: 4, field: "cursor_x".to_string(), expected: ProbeValue::Float(3.0), tolerance: Tolerance::exact() },
            Expectation::FieldAtStep { step: 5, field: "cursor_x".to_string(), expected: ProbeValue::Float(3.0), tolerance: Tolerance::exact() },
            Expectation::FieldAtStep { step: 5, field: "cursor_y".to_string(), expected: ProbeValue::Float(2.0), tolerance: Tolerance::exact() },
            Expectation::NoRuntimeFailure,
        ]);
    let report = run_scenario(&case);
    assert!(report.status.is_success(), "{}", report.to_json());
    assert_eq!(report.steps_committed, 5);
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
    let mut runtime: Runtime = build_runtime(&parsed, &catalog(), 60, 8).expect("runtime");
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
    let case = Ra3AdapterScenario::offscreen("offscreen-contract", scene(), 1).with_catalog(catalog());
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

fn run_driver_case(parsed: Ra3Scene, player_owner: &str, steps: u64, inputs: Vec<(u64, InputEventKind)>) -> sparkle_ra3::Ra3State {
    let case = Ra3AdapterScenario::simulation("gameplay-contract", parsed, steps)
        .with_catalog(catalog())
        .with_inputs(inputs)
        .with_player_owner(player_owner);
    let spec = case.spec().clone();
    let runtime = case.build().expect("runtime");
    let mut driver = HeadlessDriver::new(runtime);
    register_probes(driver.inspectors_mut());
    driver.prepare_inputs(&spec).expect("prepare inputs");
    sparkle_harness::driver::execute_plan(&mut driver, &spec.plan).expect("execute plan");
    assert_eq!(driver.runtime().exit_code(), None);
    state_of(driver.runtime().world())
}

fn pointer_move(step: u64, x: f32, y: f32) -> (u64, InputEventKind) {
    (step, InputEventKind::PointerMove { x, y })
}

fn pointer_button(step: u64, button: u8, pressed: bool) -> (u64, InputEventKind) {
    (step, InputEventKind::PointerButton { button, pressed })
}

#[test]
fn real_terrain_pathfinding_detours_around_wall_and_never_enters_blocked_cells() {
    // 7×5，x=4 整列不可通行，仅 y=4 留缺口；起点格 (1,2) 与目标格 (5,2) 同行但必须绕路。
    let terrain = TerrainGrid::from_hex(7, 5, 1, "1010101000", 4).expect("valid wall terrain");
    assert!(terrain.is_blocked_cell(4, 0) && terrain.is_blocked_cell(4, 3));
    assert!(!terrain.is_blocked_cell(4, 4));
    let planned = terrain.plan_path(1.0, 10.0, (5.0, 15.0), (45.0, 15.0)).expect("path around wall");
    assert!(!planned.adjusted_goal);
    assert_eq!(planned.goal_cell, (5, 2));
    assert_eq!(planned.blocked_entered_cells, 0);
    assert!(planned.path_length > 40.0 + 1e-3, "直线 40 被墙阻挡，实际路径 {}", planned.path_length);
    assert!(planned.cells.iter().skip(1).all(|&(x, y)| !terrain.is_blocked_cell(x, y)));
    assert!(planned.cells.iter().any(|&(_, y)| y == 4), "路径必须经过缺口行 y=4");

    let base = scene();
    let fixture_catalog = catalog();
    let mut entity = GameEntity::from_scene_object(0, &base.objects[0], fixture_catalog.get("TestTank").expect("TestTank prototype"))
        .expect("entity");
    entity.world_x = 5.0;
    entity.world_y = 15.0;
    entity.order = UnitOrder::Move { waypoints: planned.waypoints.clone(), next: 0 };
    for _ in 0..2000 {
        entity.tick(1.0 / 60.0);
        if entity.order == UnitOrder::Idle {
            break;
        }
        let cell = terrain.world_to_cell(1.0, 10.0, entity.world_x, entity.world_y).expect("unit stays on map");
        assert!(!terrain.is_blocked_cell(cell.0, cell.1), "移动中进入不可通行格 {cell:?}");
    }
    assert_eq!(entity.order, UnitOrder::Idle);
    assert!((entity.world_x - 45.0).abs() < 1e-3 && (entity.world_y - 15.0).abs() < 1e-3);
}

#[test]
fn gameplay_move_order_follows_real_terrain_path_and_reports_clearance() {
    let mut custom = scene();
    custom.map.width = 7;
    custom.map.height = 5;
    custom.terrain = Some(TerrainGrid::from_hex(7, 5, 1, "1010101000", 4).expect("valid wall terrain"));
    let mut tank = custom.objects[0].clone();
    tank.world_x = 5.0;
    tank.world_y = 15.0;
    tank.angle = 0.0;
    custom.objects = vec![tank];
    let (start_x, start_y) = custom.world_to_image(5.0, 15.0);
    let (target_x, target_y) = custom.world_to_image(45.0, 15.0);
    let state = run_driver_case(
        custom,
        "Allied01",
        300,
        vec![
            pointer_move(1, start_x, start_y),
            pointer_button(2, 0, true),
            pointer_button(3, 0, false),
            pointer_move(4, target_x, target_y),
            pointer_button(5, 2, true),
            pointer_button(6, 2, false),
        ],
    );
    assert_eq!(state.last_command, "move_accepted");
    assert_eq!(state.selected_order, "idle");
    assert_eq!(state.selected_index, 0);
    assert_eq!(state.selected_path_blocked_cells, 0);
    assert_eq!((state.selected_goal_cell_x, state.selected_goal_cell_y), (5, 2));
    assert!(state.selected_path_waypoints > 4, "绕墙路径应包含多个路径点");
    assert!(state.selected_path_length > 40.0 + 1e-3);
    assert!((state.selected_world_x - 45.0).abs() < 1e-2, "x={}", state.selected_world_x);
    assert!((state.selected_world_y - 15.0).abs() < 1e-2, "y={}", state.selected_world_y);
}

#[test]
fn blocked_click_adjusts_to_nearest_reachable_passable_cell() {
    // 7×7，仅 (3,3) 不可通行；点击其中心应改选相邻可达可通行格。
    let terrain = TerrainGrid::from_hex(7, 7, 1, "00000008000000", 1).expect("valid single blocked cell");
    let planned = terrain.plan_path(1.0, 10.0, (5.0, 25.0), (25.0, 25.0)).expect("adjust blocked click");
    assert!(planned.adjusted_goal);
    assert_ne!(planned.goal_cell, (3, 3));
    assert!(!terrain.is_blocked_cell(planned.goal_cell.0, planned.goal_cell.1));
    assert_eq!(planned.blocked_entered_cells, 0);
    let expected_center = terrain.cell_center_world(1.0, 10.0, planned.goal_cell.0, planned.goal_cell.1);
    assert_eq!(planned.target_world, expected_center);
}

#[test]
fn diagonal_corner_cut_is_forbidden_and_surrounded_goal_is_unreachable() {
    // 3×3，(1,0) 与 (0,1) 不可通行；从 (0,0) 到 (1,1) 不得穿角，必须判为不可达。
    let corner = TerrainGrid::from_hex(3, 3, 1, "020100", 2).expect("valid corner terrain");
    assert_eq!(corner.plan_path(0.0, 10.0, (5.0, 5.0), (15.0, 15.0)), Err(MovePathError::Unreachable));

    // 5×5，目标格 (3,2) 可通行但四邻均不可通行；点击该格必须拒绝移动且不改变位置。
    let mut custom = scene();
    custom.map.width = 5;
    custom.map.height = 5;
    custom.terrain = Some(TerrainGrid::from_hex(5, 5, 1, "0008140800", 4).expect("valid enclosed target terrain"));
    let mut tank = custom.objects[0].clone();
    tank.world_x = 5.0;
    tank.world_y = 15.0;
    tank.angle = 0.0;
    custom.objects = vec![tank];
    let (start_x, start_y) = custom.world_to_image(5.0, 15.0);
    let (target_x, target_y) = custom.world_to_image(25.0, 15.0);
    let state = run_driver_case(
        custom,
        "Allied01",
        10,
        vec![
            pointer_move(1, start_x, start_y),
            pointer_button(2, 0, true),
            pointer_button(3, 0, false),
            pointer_move(4, target_x, target_y),
            pointer_button(5, 2, true),
            pointer_button(6, 2, false),
        ],
    );
    assert_eq!(state.last_command, "move_rejected:unreachable");
    assert_eq!(state.selected_order, "idle");
    assert!((state.selected_world_x - 5.0).abs() < 1e-4);
    assert!((state.selected_world_y - 15.0).abs() < 1e-4);
}

#[test]
fn v3_scene_without_terrain_rejects_movement_commands() {
    let mut legacy = scene();
    legacy.terrain = None;
    let state = run_driver_case(
        legacy,
        "Allied01",
        8,
        vec![
            pointer_move(1, 2.0, 1.0),
            pointer_button(2, 0, true),
            pointer_button(3, 0, false),
            pointer_move(4, 3.0, 1.0),
            pointer_button(5, 2, true),
            pointer_button(6, 2, false),
        ],
    );
    assert_eq!(state.selected_index, 0);
    assert_eq!(state.selected_order, "idle");
    assert_eq!(state.last_command, "move_rejected:no_terrain");
    assert!((state.selected_world_x - 10.0).abs() < 1e-4);
    assert!((state.selected_world_y - 20.0).abs() < 1e-4);
}

#[test]
fn owned_selection_move_order_turns_heading_and_arrives_without_leaving_map() {
    let state = run_driver_case(
        scene(),
        "Allied01",
        30,
        vec![
            pointer_move(1, 2.0, 1.0),
            pointer_button(2, 0, true),
            pointer_button(3, 0, false),
            pointer_move(4, 3.0, 1.0),
            pointer_button(5, 2, true),
            pointer_button(6, 2, false),
        ],
    );
    assert_eq!(state.player_owner, "Allied01");
    assert_eq!(state.selected_index, 0);
    assert_eq!(state.selected_type, "TestTank");
    assert_eq!(state.selected_health, 120);
    assert_eq!(state.selected_order, "idle");
    assert_eq!(state.last_command, "move_accepted");
    assert!((state.selected_world_x - 20.0).abs() < 1e-4, "x={}", state.selected_world_x);
    assert!((state.selected_world_y - 20.0).abs() < 1e-4, "y={}", state.selected_world_y);
    assert!(state.selected_angle.abs() < 1e-4, "angle={}", state.selected_angle);

    let runtime = build_runtime(&scene(), &catalog(), 60, 8).expect("runtime");
    let entity = runtime.world().resources.get::<Ra3EntityMap>().expect("entity map").entities[0];
    let component = runtime.world().get::<sparkle_ra3::GameEntity>(entity).expect("tank component");
    assert_eq!(component.order, UnitOrder::Idle);
}

#[test]
fn stop_command_cancels_move_and_keeps_current_position() {
    let state = run_driver_case(
        scene(),
        "Allied01",
        12,
        vec![
            pointer_move(1, 2.0, 1.0),
            pointer_button(2, 0, true),
            pointer_button(3, 0, false),
            pointer_move(4, 3.0, 1.0),
            pointer_button(5, 2, true),
            pointer_button(6, 2, false),
            (7, InputEventKind::Key { code: RA3_KEY_STOP, pressed: true }),
            (8, InputEventKind::Key { code: RA3_KEY_STOP, pressed: false }),
        ],
    );
    assert_eq!(state.selected_order, "idle");
    assert_eq!(state.last_command, "stop_accepted");
    assert!((state.selected_world_x - 12.0).abs() < 1e-4, "x={}", state.selected_world_x);
    assert!((state.selected_world_y - 20.0).abs() < 1e-4, "y={}", state.selected_world_y);
}

#[test]
fn move_order_to_building_or_enemy_is_rejected_by_real_owner_and_type_rules() {
    let building_state = run_driver_case(
        scene(),
        "Allied01",
        8,
        vec![
            pointer_move(1, 0.5, 3.5),
            pointer_button(2, 0, true),
            pointer_button(3, 0, false),
            pointer_move(4, 2.0, 1.0),
            pointer_button(5, 2, true),
            pointer_button(6, 2, false),
        ],
    );
    assert_eq!(building_state.selected_index, 1);
    assert_eq!(building_state.selected_type, "PowerPlant");
    assert_eq!(building_state.selected_order, "idle");
    assert_eq!(building_state.last_command, "move_rejected:immobile");
    assert!((building_state.selected_world_x + 5.0).abs() < 1e-4);

    let mut enemy_scene = scene();
    enemy_scene.objects[1].gameplay.owner = "Japan01".to_string();
    let enemy_state = run_driver_case(
        enemy_scene,
        "Allied01",
        6,
        vec![
            pointer_move(1, 0.5, 3.5),
            pointer_button(2, 0, true),
            pointer_button(3, 0, false),
            pointer_move(4, 2.0, 1.0),
            pointer_button(5, 2, true),
            pointer_button(6, 2, false),
        ],
    );
    assert_eq!(enemy_state.selected_index, -1);
    assert_eq!(enemy_state.selected_type, "");
    assert_eq!(enemy_state.last_command, "move_rejected:no_selection");
}

#[test]
fn drag_box_selects_two_owned_units_group_move_assigns_distinct_goal_cells_and_follows_terrain_height() {
    let mut custom = scene_v5();
    let tank = custom.objects[0].clone();
    let mut second = tank.clone();
    second.world_x = 20.0;
    second.world_y = 20.0;
    second.gameplay.unique_id = "TestTank 2".to_string();
    custom.objects = vec![tank.clone(), second];
    let case = Ra3AdapterScenario::simulation("group-move", custom.clone(), 120)
        .with_catalog(catalog())
        .with_player_owner("Allied01")
        .with_inputs(vec![
            pointer_move(1, 0.4, 0.2),
            pointer_button(2, 0, true),
            pointer_move(3, 3.9, 1.8),
            pointer_button(4, 0, false),
            pointer_move(5, 2.0, 3.0),
            pointer_button(6, 2, true),
            pointer_button(7, 2, false),
        ]);
    let spec = case.spec().clone();
    let runtime = case.build().expect("runtime");
    let mut driver = HeadlessDriver::new(runtime);
    register_probes(driver.inspectors_mut());
    driver.prepare_inputs(&spec).expect("prepare inputs");
    sparkle_harness::driver::execute_plan(&mut driver, &spec.plan).expect("execute plan");
    let world = driver.runtime().world();
    let state = state_of(world);
    assert_eq!(state.last_command, "move_accepted");
    assert_eq!(state.selected_indices, vec![0, 1]);
    assert_eq!(state.selected_count, 2);
    assert_eq!(state.selected_index, 0);
    let entity_map = world.resources.get::<Ra3EntityMap>().expect("entity map");
    let terrain = custom.terrain.as_ref().expect("v5 terrain");
    let border = custom.map.border_width as f32;
    let cell = custom.map.cell_world_size;
    let mut goal_cells = Vec::new();
    for (scene_index, start_x, start_y) in [(0usize, 10.0f32, 20.0f32), (1usize, 20.0f32, 20.0f32)] {
        let entity = entity_map.entities[scene_index];
        let component = world.get::<GameEntity>(entity).expect("tank component");
        assert_eq!(component.order, UnitOrder::Idle, "unit {scene_index} 应完成移动");
        let summary = component.last_move.as_ref().expect("move summary");
        assert_eq!(summary.blocked_entered_cells, 0);
        goal_cells.push((summary.goal_cell_x, summary.goal_cell_y));
        let moved = ((component.world_x - start_x).powi(2) + (component.world_y - start_y).powi(2)).sqrt();
        assert!(moved > 10.0, "unit {scene_index} 应实际移动，moved={moved}");
        let terrain_z = terrain.world_z(border, cell, component.world_x, component.world_y).expect("terrain z");
        assert!((component.world_z - terrain_z).abs() <= 1e-4, "unit {scene_index} world_z={} terrain_z={terrain_z}", component.world_z);
        assert!((component.world_z - tank.world_z).abs() > 1.0, "贴地移动应显著改变真实高度");
    }
    assert_ne!(goal_cells[0], goal_cells[1], "组内两个单位必须分配不同的落点格");
    assert!((state.selected_world_z - terrain.world_z(border, cell, state.selected_world_x, state.selected_world_y).expect("selected terrain z")).abs() <= 1e-4);
    assert!((state.selected_terrain_z - state.selected_world_z).abs() <= 1e-4);
}

#[test]
fn damage_uses_real_health_and_indestructible_flag_and_death_clears_order() {
    let parsed = scene();
    let mut runtime = build_runtime(&parsed, &catalog(), 60, 8).expect("runtime");
    let entity = runtime.world().resources.get::<Ra3EntityMap>().expect("entity map").entities[0];
    {
        let world = runtime.world_mut();
        let tank = world.get_mut::<GameEntity>(entity).expect("tank component");
        assert_eq!(tank.move_rejection("Japan01"), Some("not_owned"));
        tank.order = UnitOrder::Move { waypoints: vec![(100.0, 20.0)], next: 0 };
        tank.powered = false;
        assert_eq!(tank.move_rejection("Allied01"), Some("unpowered"));
        tank.powered = true;
        tank.enabled = false;
        assert_eq!(tank.move_rejection("Allied01"), Some("disabled"));
        tank.enabled = true;
        tank.sleeping = true;
        assert_eq!(tank.move_rejection("Allied01"), Some("sleeping"));
        tank.sleeping = false;
        assert_eq!(tank.move_rejection("Allied01"), None);
    }
    let world = runtime.world_mut();
    assert_eq!(apply_damage(world, 0, 50), Some(70));
    assert_eq!(apply_damage(world, 0, 200), Some(0));
    let tank = world.get::<GameEntity>(entity).expect("tank component");
    assert!(!tank.alive);
    assert_eq!(tank.health, 0);
    assert_eq!(tank.order, UnitOrder::Idle);
    assert_eq!(apply_damage(world, 0, 10), Some(0));

    let mut protected_runtime = build_runtime(&parsed, &catalog(), 60, 8).expect("runtime");
    let protected_entity = protected_runtime.world().resources.get::<Ra3EntityMap>().expect("entity map").entities[0];
    {
        let world = protected_runtime.world_mut();
        world.get_mut::<GameEntity>(protected_entity).expect("tank component").indestructible = true;
        assert_eq!(apply_damage(world, 0, 100), Some(120));
    }
    assert_eq!(state_of(protected_runtime.world()).step, 0);
}
