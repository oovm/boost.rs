//! RA3 只读场景适配层命令行：读取产品导出的场景 JSON，经 Sparkle 运行时与无头 harness 执行固定步长或离屏用例。
//!
//! 该入口只作产品命令行的薄驱动，不读取游戏安装或归档，不修改场景文件。

use std::path::PathBuf;

use sparkle_harness::{Expectation, ProbeValue, Scenario, Tolerance, run_offscreen_scenario, run_scenario};
use sparkle_ra3::{Ra3AdapterScenario, Ra3Scene};
use sparkle_runtime::{InputEventKind, KEY_ENTER, KEY_ESCAPE};

fn value_after(args: &[String], name: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == name)?;
    args.get(index + 1).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(scene_path) = value_after(&args, "--scene").map(PathBuf::from)
    else {
        eprintln!("usage: ra3-sparkle-adapter --scene <scene.json> [--case sim|offscreen] [--steps N] [--out <dir>]");
        std::process::exit(2);
    };
    let case = value_after(&args, "--case").unwrap_or_else(|| "sim".to_string());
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
        "sim" => run_simulation(&scene, steps),
        "offscreen" => run_offscreen(&scene, steps.max(1), out),
        other => {
            eprintln!("未知用例 `{other}`，只支持 sim 或 offscreen");
            std::process::exit(2);
        }
    }
}

fn run_simulation(scene: &Ra3Scene, steps: u64) {
    let Some(first) = scene.objects.first()
    else {
        println!("{{\"ok\":false,\"reason\":\"scene_empty\"}}");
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
        .with_expectations(vec![
            Expectation::FieldAtStep {
                step: 2,
                field: "selected_index".to_string(),
                expected: ProbeValue::Int(0),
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
        "{{\"schema\":\"ra3.sparkle-adapter-run/v1\",\"mode\":\"sim\",\"ok\":{},\"status\":\"{}\",\"steps\":{},\"frames\":{},\"windows_created\":{},\"observations\":{},\"objects\":{},\"selected_index\":0,\"selected_type\":{},\"cursor_image_x\":{},\"cursor_image_y\":{}}}",
        ok,
        report.status.as_str(),
        report.steps_committed,
        report.frames_completed,
        report.windows_created,
        report.observations,
        scene.objects.len(),
        json_string(&first.type_name),
        image_x,
        image_y
    );
    if !ok {
        eprintln!("{}", report.to_json());
        std::process::exit(1);
    }
}

fn run_offscreen(scene: &Ra3Scene, frames: u64, out: Option<PathBuf>) {
    let scenario = Ra3AdapterScenario::offscreen("real-scene-offscreen", scene.clone(), frames);
    let mut renderer = match sparkle_harness::Dx12OffscreenRenderer::new() {
        Ok(renderer) => renderer,
        Err(error) => {
            println!("{{\"schema\":\"ra3.sparkle-adapter-run/v1\",\"mode\":\"offscreen\",\"ok\":false,\"reason\":{}}}", json_string(&error.to_string()));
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
            println!("{{\"schema\":\"ra3.sparkle-adapter-run/v1\",\"mode\":\"offscreen\",\"ok\":false,\"reason\":{}}}", json_string(&error.to_string()));
            std::process::exit(1);
        }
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