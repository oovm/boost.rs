//! RA3 只读场景适配层命令行：读取产品导出的场景 JSON，经 Sparkle 运行时与无头 harness 执行固定步长或离屏用例。
//!
//! 该入口只作产品命令行的薄驱动，不读取游戏安装或归档，不修改场景文件。

use std::{collections::BTreeSet, path::PathBuf};

use sparkle_harness::{Expectation, HeadlessDriver, OffscreenFrame, ProbeValue, Scenario, Tolerance, run_offscreen_scenario, run_scenario};
use sparkle_ra3::{
    DEFAULT_MOVE_SPEED_WORLD_PER_TICK, GPU_PROXY_SCHEMA, PlannedPath, Ra3AdapterScenario, Ra3Scene, SceneObject, build_gpu_proxy_scene,
    default_player_owner, is_commandable_owner, is_mobile_type_name, register_probes, state_of, world_z_range,
};
use sparkle_runtime::{InputEventKind, KEY_ENTER, KEY_ESCAPE};

fn value_after(args: &[String], name: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == name)?;
    args.get(index + 1).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(scene_path) = value_after(&args, "--scene").map(PathBuf::from)
    else {
        eprintln!(
            "usage: ra3-sparkle-adapter --scene <scene.json> [--case sim|gameplay|offscreen|gpu-depth] [--player-owner <owner>] [--steps N] [--out <dir>]"
        );
        std::process::exit(2);
    };
    let case = value_after(&args, "--case").unwrap_or_else(|| "sim".to_string());
    let player_owner = value_after(&args, "--player-owner");
    let steps: u64 = value_after(&args, "--steps").and_then(|raw| raw.parse().ok()).unwrap_or(3);
    let out = value_after(&args, "--out").map(PathBuf::from);
    let text = match std::fs::read_to_string(&scene_path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("无法读取场景 {}：{error}", scene_path.display());
            std::process::exit(2);
        }
    };
    let scene = match Ra3Scene::from_json(&text) {
        Ok(scene) => scene,
        Err(error) => {
            eprintln!("场景 JSON 无效：{error}");
            std::process::exit(2);
        }
    };
    match case.as_str() {
        "sim" => run_simulation(&scene, steps, player_owner.as_deref()),
        "gameplay" => run_gameplay(&scene, steps, player_owner.as_deref()),
        "offscreen" => run_offscreen(&scene, steps.max(1), out),
        "gpu-depth" => run_gpu_depth(&scene, out),
        other => {
            eprintln!("未知用例 `{other}`，只支持 sim、gameplay、offscreen 或 gpu-depth");
            std::process::exit(2);
        }
    }
}

fn run_simulation(scene: &Ra3Scene, steps: u64, player_owner: Option<&str>) {
    let player_owner = player_owner.map(str::to_string).unwrap_or_else(|| default_player_owner(scene));
    if !is_commandable_owner(&player_owner) {
        println!("{{\"schema\":\"ra3.sparkle-adapter-run/v1\",\"mode\":\"sim\",\"ok\":false,\"reason\":\"no_commandable_owner\"}}");
        std::process::exit(1);
    }
    let Some((index, first)) = scene
        .objects
        .iter()
        .enumerate()
        .find(|(_, object)| object.gameplay.owner == player_owner && object.gameplay.initial_health > 0 && object.gameplay.enabled)
    else {
        println!("{{\"schema\":\"ra3.sparkle-adapter-run/v1\",\"mode\":\"sim\",\"ok\":false,\"reason\":\"no_owned_object\"}}");
        std::process::exit(1);
    };
    let (image_x, image_y) = scene.world_to_image(first.world_x, first.world_y);
    let steps = steps.max(3);
    let inputs = vec![
        (1, InputEventKind::PointerMove { x: image_x, y: image_y }),
        (2, InputEventKind::Key { code: KEY_ENTER, pressed: true }),
        (3, InputEventKind::Key { code: KEY_ESCAPE, pressed: true }),
    ];
    let scenario = Ra3AdapterScenario::simulation("real-scene-sim", scene.clone(), steps)
        .with_inputs(inputs)
        .with_player_owner(&player_owner)
        .with_expectations(vec![
            Expectation::FieldAtStep {
                step: 2,
                field: "selected_index".to_string(),
                expected: ProbeValue::Int(index as i64),
                tolerance: Tolerance::exact(),
            },
            Expectation::FieldAtStep {
                step: 2,
                field: "selected_type".to_string(),
                expected: ProbeValue::Text(first.type_name.clone()),
                tolerance: Tolerance::exact(),
            },
            Expectation::ExitCode(0),
            Expectation::NoRuntimeFailure,
        ]);
    let report = run_scenario(&scenario);
    let ok = report.status.is_success();
    println!(
        "{{\"schema\":\"ra3.sparkle-adapter-run/v1\",\"mode\":\"sim\",\"ok\":{},\"status\":\"{}\",\"player_owner\":{},\"steps\":{},\"frames\":{},\"windows_created\":{},\"observations\":{},\"objects\":{},\"selected_index\":{},\"selected_type\":{},\"cursor_image_x\":{},\"cursor_image_y\":{}}}",
        ok,
        report.status.as_str(),
        json_string(&player_owner),
        report.steps_committed,
        report.frames_completed,
        report.windows_created,
        report.observations,
        scene.objects.len(),
        index,
        json_string(&first.type_name),
        image_x,
        image_y
    );
    if !ok {
        eprintln!("{}", report.to_json());
        std::process::exit(1);
    }
}

fn choose_gameplay_target(scene: &Ra3Scene, unit: &SceneObject) -> Option<((f32, f32), PlannedPath)> {
    let terrain = scene.terrain.as_ref()?;
    let border = scene.map.border_width as f32;
    let cell = scene.map.cell_world_size;
    let start = (unit.world_x, unit.world_y);
    let (start_cell_x, start_cell_y) = terrain.world_to_cell(border, cell, start.0, start.1)?;
    let mut best: Option<(f32, (f32, f32), PlannedPath)> = None;
    // 优先找有真实绕路的较远目标；必须在真实不可通行位图上规划成功后才采纳，找不到绕路目标则回退到最佳可达目标。
    for radius in [24i64, 20, 16] {
        for step in 0..32 {
            let angle = step as f32 * std::f32::consts::TAU / 32.0;
            let dx = (angle.cos() * radius as f32).round() as i64;
            let dy = (angle.sin() * radius as f32).round() as i64;
            if dx == 0 && dy == 0 {
                continue;
            }
            let cell_x = i64::from(start_cell_x) + dx;
            let cell_y = i64::from(start_cell_y) + dy;
            if cell_x < 0 || cell_y < 0 || cell_x >= i64::from(terrain.width) || cell_y >= i64::from(terrain.height) {
                continue;
            }
            let (cell_x, cell_y) = (cell_x as u32, cell_y as u32);
            if terrain.is_blocked_cell(cell_x, cell_y) {
                continue;
            }
            let target = terrain.cell_center_world(border, cell, cell_x, cell_y);
            let Ok(planned) = terrain.plan_path(border, cell, start, target)
            else {
                continue;
            };
            let straight = ((target.0 - start.0).powi(2) + (target.1 - start.1).powi(2)).sqrt();
            let detour = planned.path_length - straight;
            if detour >= cell {
                return Some((target, planned));
            }
            if best.as_ref().is_none_or(|(best_detour, _, _)| detour > *best_detour) {
                best = Some((detour, target, planned));
            }
        }
    }
    best.map(|(_, target, planned)| (target, planned))
}

fn run_gameplay(scene: &Ra3Scene, steps: u64, player_owner: Option<&str>) {
    let player_owner = player_owner.map(str::to_string).unwrap_or_else(|| default_player_owner(scene));
    if !is_commandable_owner(&player_owner) {
        println!("{{\"schema\":\"ra3.gameplay-run/v2\",\"ok\":false,\"reason\":\"no_commandable_owner\"}}");
        std::process::exit(1);
    }
    let Some((index, unit)) = scene.objects.iter().enumerate().find(|(_, object)| {
        object.gameplay.owner == player_owner
            && object.gameplay.initial_health > 0
            && object.gameplay.enabled
            && object.gameplay.powered
            && !object.gameplay.sleeping
            && is_mobile_type_name(&object.type_name)
    })
    else {
        println!("{{\"schema\":\"ra3.gameplay-run/v2\",\"ok\":false,\"reason\":\"no_owned_mobile_unit\"}}");
        std::process::exit(1);
    };
    let Some(((target_world_x, target_world_y), planned)) = choose_gameplay_target(scene, unit)
    else {
        println!("{{\"schema\":\"ra3.gameplay-run/v2\",\"ok\":false,\"reason\":\"no_reachable_terrain_target\"}}");
        std::process::exit(1);
    };
    let (image_x, image_y) = scene.world_to_image(unit.world_x, unit.world_y);
    let (target_image_x, target_image_y) = scene.world_to_image(target_world_x, target_world_y);
    let expected_distance = ((target_world_x - unit.world_x).powi(2) + (target_world_y - unit.world_y).powi(2)).sqrt();
    let travel_steps = ((planned.path_length / DEFAULT_MOVE_SPEED_WORLD_PER_TICK).ceil() as u64).max(1);
    let steps = steps.max(6 + travel_steps + 2);
    let inputs = vec![
        (1, InputEventKind::PointerMove { x: image_x, y: image_y }),
        (2, InputEventKind::PointerButton { button: 0, pressed: true }),
        (3, InputEventKind::PointerButton { button: 0, pressed: false }),
        (4, InputEventKind::PointerMove { x: target_image_x, y: target_image_y }),
        (5, InputEventKind::PointerButton { button: 2, pressed: true }),
        (6, InputEventKind::PointerButton { button: 2, pressed: false }),
    ];
    let scenario =
        Ra3AdapterScenario::simulation("real-scene-gameplay", scene.clone(), steps).with_inputs(inputs).with_player_owner(&player_owner);
    let spec = scenario.spec().clone();
    let runtime = match scenario.build() {
        Ok(runtime) => runtime,
        Err(error) => {
            println!("{{\"schema\":\"ra3.gameplay-run/v2\",\"ok\":false,\"reason\":{}}}", json_string(&error.to_string()));
            std::process::exit(1);
        }
    };
    let mut driver = HeadlessDriver::new(runtime);
    register_probes(driver.inspectors_mut());
    if let Err(error) = driver.prepare_inputs(&spec) {
        println!("{{\"schema\":\"ra3.gameplay-run/v2\",\"ok\":false,\"reason\":{}}}", json_string(&error.to_string()));
        std::process::exit(1);
    }
    let execution = sparkle_harness::driver::execute_plan(&mut driver, &spec.plan);
    let state = state_of(driver.runtime().world());
    let execution_ok = execution.is_ok();
    let moved = ((state.selected_world_x - unit.world_x).powi(2) + (state.selected_world_y - unit.world_y).powi(2)).sqrt();
    let final_error = ((state.selected_world_x - target_world_x).powi(2) + (state.selected_world_y - target_world_y).powi(2)).sqrt();
    let path_blocked_cells = state.selected_path_blocked_cells.max(i64::from(planned.blocked_entered_cells));
    let ok = execution_ok
        && !state.exit_requested
        && state.player_owner == player_owner
        && state.selected_index == index as i64
        && state.selected_type == unit.type_name
        && state.selected_health == i64::from(unit.gameplay.initial_health)
        && state.selected_order == "idle"
        && state.last_command == "move_accepted"
        && moved >= expected_distance - 1e-3
        && final_error <= 1e-2
        && path_blocked_cells == 0
        && state.selected_path_waypoints == planned.waypoints.len() as i64
        && state.selected_goal_cell_x == i64::from(planned.goal_cell.0)
        && state.selected_goal_cell_y == i64::from(planned.goal_cell.1)
        && (state.selected_path_length - planned.path_length).abs() <= 1e-2;
    println!(
        "{{\"schema\":\"ra3.gameplay-run/v2\",\"ok\":{},\"player_owner\":{},\"objects\":{},\"steps\":{},\"frames\":{},\"windows_created\":{},\"selected_index\":{},\"selected_type\":{},\"max_health\":{},\"health\":{},\"order\":{},\"last_command\":{},\"start_world_x\":{},\"start_world_y\":{},\"target_world_x\":{},\"target_world_y\":{},\"final_world_x\":{},\"final_world_y\":{},\"final_angle\":{},\"expected_distance\":{},\"moved_distance\":{},\"final_error\":{},\"path_length\":{},\"path_waypoint_count\":{},\"goal_cell_x\":{},\"goal_cell_y\":{},\"path_blocked_cells\":{}}}",
        ok,
        json_string(&player_owner),
        scene.objects.len(),
        driver.runtime().counters().steps_committed,
        driver.runtime().counters().frames_completed,
        0u32,
        state.selected_index,
        json_string(&state.selected_type),
        unit.gameplay.initial_health,
        state.selected_health,
        json_string(&state.selected_order),
        json_string(&state.last_command),
        unit.world_x,
        unit.world_y,
        target_world_x,
        target_world_y,
        state.selected_world_x,
        state.selected_world_y,
        state.selected_angle,
        expected_distance,
        moved,
        final_error,
        planned.path_length,
        planned.waypoints.len(),
        planned.goal_cell.0,
        planned.goal_cell.1,
        path_blocked_cells
    );
    if !ok {
        eprintln!("gameplay execution failed: {:?}", execution.err());
        std::process::exit(1);
    }
}

fn run_offscreen(scene: &Ra3Scene, frames: u64, out: Option<PathBuf>) {
    let scenario = Ra3AdapterScenario::offscreen("real-scene-offscreen", scene.clone(), frames);
    let mut renderer = match sparkle_harness::Dx12OffscreenRenderer::new() {
        Ok(renderer) => renderer,
        Err(error) => {
            println!(
                "{{\"schema\":\"ra3.sparkle-adapter-run/v1\",\"mode\":\"offscreen\",\"ok\":false,\"reason\":{}}}",
                json_string(&error.to_string())
            );
            std::process::exit(1);
        }
    };
    match run_offscreen_scenario(&scenario, &mut renderer, out.as_deref()) {
        Ok(run) => {
            let ok = run.is_success();
            let frame = run.frames.first();
            let png = frame.and_then(|f| f.png_path.clone()).unwrap_or_default();
            println!(
                "{{\"schema\":\"ra3.sparkle-adapter-run/v1\",\"mode\":\"offscreen\",\"ok\":{},\"status\":{},\"backend\":{},\"frames_run\":{},\"committed_steps\":{},\"width\":{},\"height\":{},\"visible_pixels\":{},\"digest\":{},\"png_path\":{}}}",
                ok,
                json_string(&format!("{:?}", run.status)),
                json_string(&run.backend),
                run.frames_run,
                run.committed_steps,
                frame.map(|f| f.width).unwrap_or(0),
                frame.map(|f| f.height).unwrap_or(0),
                frame.map(|f| f.visible_pixels).unwrap_or(0),
                frame.map(|f| format!("{:016x}", f.digest)).unwrap_or_default(),
                json_string(&png.to_string_lossy())
            );
            if !ok {
                std::process::exit(1);
            }
        }
        Err(error) => {
            println!(
                "{{\"schema\":\"ra3.sparkle-adapter-run/v1\",\"mode\":\"offscreen\",\"ok\":false,\"reason\":{}}}",
                json_string(&error.to_string())
            );
            std::process::exit(1);
        }
    }
}

fn run_gpu_depth(scene: &Ra3Scene, out: Option<PathBuf>) {
    let (min_world_z, max_world_z) = world_z_range(scene);
    let depth_bits = |value: f32| if value == 0.0 { 0u32 } else { value.to_bits() };
    let distinct_world_z: BTreeSet<u32> = scene.objects.iter().map(|object| depth_bits(object.world_z)).collect();
    let distinct_angles: BTreeSet<u32> = scene.objects.iter().map(|object| depth_bits(object.angle)).collect();
    let nonzero_z_objects = scene.objects.iter().filter(|object| object.world_z != 0.0).count();
    let oriented_objects = scene.objects.iter().filter(|object| object.angle != 0.0).count();
    let proxy = match build_gpu_proxy_scene(scene) {
        Ok(proxy) => proxy,
        Err(error) => {
            println!("{{\"schema\":\"ra3.gpu-depth-run/v1\",\"ok\":false,\"reason\":{}}}", json_string(&error.to_string()));
            std::process::exit(1);
        }
    };
    let mut renderer = match sparkle_harness::Dx12Offscreen3dRenderer::new() {
        Ok(renderer) => renderer,
        Err(error) => {
            println!("{{\"schema\":\"ra3.gpu-depth-run/v1\",\"ok\":false,\"reason\":{}}}", json_string(&error.to_string()));
            std::process::exit(1);
        }
    };
    let device = renderer.device_identity().to_string();
    let frame = match renderer.render(&proxy) {
        Ok(frame) => frame,
        Err(error) => {
            println!("{{\"schema\":\"ra3.gpu-depth-run/v1\",\"ok\":false,\"reason\":{}}}", json_string(&error.to_string()));
            std::process::exit(1);
        }
    };
    let (opaque_pixels, identified_pixels) = frame.coverage_counts();
    let mut distinct_ids = BTreeSet::new();
    let mut matches = 0usize;
    let mut mismatches = 0usize;
    let mut sample: Option<(u32, u32, usize, usize)> = None;
    for y in 0..frame.height {
        for x in 0..frame.width {
            let Some(gpu_index) = frame.pick_instance(x, y)
            else {
                continue;
            };
            if gpu_index >= scene.objects.len() {
                mismatches += 1;
                continue;
            }
            distinct_ids.insert(gpu_index);
            let cpu_pick = scene.pick_at_image(x as f32 + 0.5, y as f32 + 0.5);
            match cpu_pick {
                Some(cpu_index) if cpu_index == gpu_index => {
                    matches += 1;
                    if sample.is_none() {
                        sample = Some((x, y, gpu_index, cpu_index));
                    }
                }
                _ => mismatches += 1,
            }
        }
    }
    let ok = opaque_pixels == identified_pixels
        && opaque_pixels > 0
        && !distinct_ids.is_empty()
        && matches > 0
        && frame.instances as usize == scene.objects.len();
    let (sample_x, sample_y, sample_gpu, sample_cpu) = match sample {
        Some((x, y, gpu, cpu)) => (i64::from(x), i64::from(y), gpu as i64, cpu as i64),
        None => (-1, -1, -1, -1),
    };
    let sample_type = sample.map(|(_, _, gpu, _)| scene.objects[gpu].type_name.as_str()).unwrap_or("");
    let mut color_png = String::new();
    let mut ids_png = String::new();
    if let Some(dir) = out {
        if let Err(error) = std::fs::create_dir_all(&dir) {
            println!("{{\"schema\":\"ra3.gpu-depth-run/v1\",\"ok\":false,\"reason\":{}}}", json_string(&format!("无法创建输出目录：{error}")));
            std::process::exit(1);
        }
        let color_path = dir.join("gpu-depth.png");
        let ids_path = dir.join("gpu-ids.png");
        let raw_ok = OffscreenFrame::new(frame.width, frame.height, frame.color.clone()).and_then(|raw| raw.write_png(&color_path));
        if let Err(error) = raw_ok {
            println!("{{\"schema\":\"ra3.gpu-depth-run/v1\",\"ok\":false,\"reason\":{}}}", json_string(&error.to_string()));
            std::process::exit(1);
        }
        let mut palette = Vec::with_capacity(frame.object_ids.len() * 4);
        for id in &frame.object_ids {
            if *id == 0 {
                palette.extend_from_slice(&[0, 0, 0, 0]);
            }
            else {
                palette.extend_from_slice(&[((id * 53) % 256) as u8, ((id * 97) % 256) as u8, ((id * 193) % 256) as u8, 255]);
            }
        }
        let id_ok = OffscreenFrame::new(frame.width, frame.height, palette).and_then(|raw| raw.write_png(&ids_path));
        if let Err(error) = id_ok {
            println!("{{\"schema\":\"ra3.gpu-depth-run/v1\",\"ok\":false,\"reason\":{}}}", json_string(&error.to_string()));
            std::process::exit(1);
        }
        color_png = color_path.to_string_lossy().into_owned();
        ids_png = ids_path.to_string_lossy().into_owned();
    }
    println!(
        "{{\"schema\":\"ra3.gpu-depth-run/v1\",\"proxy_schema\":{},\"ok\":{},\"backend\":\"hardware-backend-dx12\",\"device\":{},\"width\":{},\"height\":{},\"objects\":{},\"instances\":{},\"nonzero_z_objects\":{},\"oriented_objects\":{},\"distinct_world_z\":{},\"distinct_angles\":{},\"world_z_min\":{},\"world_z_max\":{},\"triangles\":{},\"draw_calls\":{},\"opaque_pixels\":{},\"identified_pixels\":{},\"distinct_visible_ids\":{},\"cpu_gpu_match_pixels\":{},\"cpu_gpu_mismatch_pixels\":{},\"sample_image_x\":{},\"sample_image_y\":{},\"sample_gpu_index\":{},\"sample_cpu_index\":{},\"sample_type\":{},\"color_png_path\":{},\"ids_png_path\":{}}}",
        json_string(GPU_PROXY_SCHEMA),
        ok,
        json_string(&device),
        frame.width,
        frame.height,
        scene.objects.len(),
        frame.instances,
        nonzero_z_objects,
        oriented_objects,
        distinct_world_z.len(),
        distinct_angles.len(),
        min_world_z,
        max_world_z,
        frame.triangles,
        frame.draw_calls,
        opaque_pixels,
        identified_pixels,
        distinct_ids.len(),
        matches,
        mismatches,
        sample_x,
        sample_y,
        sample_gpu,
        sample_cpu,
        json_string(sample_type),
        json_string(&color_png),
        json_string(&ids_png)
    );
    if !ok {
        std::process::exit(1);
    }
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if u32::from(other) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(other))),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}
