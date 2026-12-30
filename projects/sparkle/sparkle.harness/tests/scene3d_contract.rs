//! 正式三维场景离屏合同测试：统一 Scenario 观察、GPU 提交身份、颜色/对象 ID/深度证据
//! 与权威状态快照绑定；负例通过可注入合成渲染器验证，真实 DX12 走常驻场景。

mod common;

use common::*;
#[cfg(feature = "dx12")]
use sparkle_harness::Dx12Scene3dRenderer;
use sparkle_harness::{
    Capabilities, FramePlan, HarnessError, OffscreenError, OffscreenQuad, OffscreenScene, OffscreenStatus, Scenario, ScenarioSpec, Scene3d,
    Scene3dFrame, Scene3dGeometry, Scene3dInstance, Scene3dBlend, Scene3dMaterial, Scene3dRenderer, Scene3dTexture, Scene3dView, TestMode,
    run_scene3d_scenario,
};
use sparkle_runtime::Runtime;

fn identity() -> [[f32; 4]; 4] {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

fn translated_z(z: f32) -> [[f32; 4]; 4] {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, z, 1.0]]
}

fn triangle_positions() -> Vec<[f32; 3]> {
    vec![[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.0, 0.5, 0.0]]
}

fn scene_for_frame(frame: u64) -> Scene3d {
    let (near_object, near_material, near_z) = if frame == 1 { (3, 1, 0.2) } else { (5, 3, 0.15) };
    let view = Scene3dView { width: 64, height: 48, clear_color: [0.0, 0.0, 0.0, 0.0], view_projection: identity() };
    let geometries = vec![Scene3dGeometry { id: 1, positions: triangle_positions(), uvs: Vec::new(), colors: Vec::new(), lightmap_uvs: Vec::new(), indices: vec![0, 1, 2] }];
    let materials = vec![
        Scene3dMaterial { id: 1, rgba: [0.0, 1.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: Scene3dBlend::Alpha },
        Scene3dMaterial { id: 2, rgba: [1.0, 0.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: Scene3dBlend::Alpha },
        Scene3dMaterial { id: 3, rgba: [0.0, 0.0, 1.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: Scene3dBlend::Alpha },
    ];
    let instances = vec![
        Scene3dInstance { object_id: near_object, geometry: 1, material: near_material, transform: translated_z(near_z), visible: true },
        Scene3dInstance { object_id: 7, geometry: 1, material: 2, transform: translated_z(0.8), visible: true },
        Scene3dInstance { object_id: 9, geometry: 1, material: 1, transform: translated_z(0.05), visible: false },
    ];
    Scene3d::new(view, geometries, materials, instances).expect("fixture scene")
}

struct Scene3dScenario {
    spec: ScenarioSpec,
    probes: bool,
    provide_scene: bool,
}

impl Scene3dScenario {
    fn new(frames: u64) -> Self {
        let mut spec = ScenarioSpec::new("counter", "scene3d", TestMode::Offscreen);
        spec.plan = FramePlan::Steps(frames);
        Self { spec, probes: true, provide_scene: true }
    }
}

impl Scenario for Scene3dScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        counter_runtime(self.spec.step_hz, self.spec.max_steps_per_frame)
    }

    fn register_probes(&self, inspectors: &mut sparkle_harness::Inspectors) {
        if self.probes {
            register_counter_probes(inspectors);
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { offscreen: true, ..Capabilities::default() }
    }

    fn offscreen_scene_3d(&self, frame: u64) -> Result<Option<Scene3d>, HarnessError> {
        if self.provide_scene { Ok(Some(scene_for_frame(frame))) } else { Ok(None) }
    }
}

/// 旧二维离屏场景（对应旧 Offscreen3dScene 设备探针一类的替代品）：不能冒充三维正式场景。
struct TwoDOnlyScenario {
    spec: ScenarioSpec,
}

impl Scenario for TwoDOnlyScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        counter_runtime(self.spec.step_hz, self.spec.max_steps_per_frame)
    }

    fn register_probes(&self, inspectors: &mut sparkle_harness::Inspectors) {
        register_counter_probes(inspectors);
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { offscreen: true, ..Capabilities::default() }
    }

    fn offscreen_scene(&self, _frame: u64) -> Result<Option<OffscreenScene>, HarnessError> {
        OffscreenScene::new(16, 16, [0.0; 4], vec![OffscreenQuad::new([0.0, 0.0], [8.0, 16.0], [1.0, 0.0, 0.0, 1.0])])
            .map(Some)
            .map_err(|error| HarnessError::Scenario(error.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyntheticMode {
    Valid,
    BlankColor,
    BlankIds,
    DepthMismatch,
    UnknownId,
    NonFiniteDepth,
    WrongSize,
    Failing,
}

struct SyntheticScene3dRenderer {
    device: &'static str,
    frame_device: &'static str,
    mode: SyntheticMode,
    bump: bool,
    submit_seq: u64,
    readback_seq: u64,
}

impl SyntheticScene3dRenderer {
    fn new(mode: SyntheticMode) -> Self {
        Self { device: "synthetic-gpu-3d", frame_device: "synthetic-gpu-3d", mode, bump: true, submit_seq: 0, readback_seq: 0 }
    }
}

impl Scene3dRenderer for SyntheticScene3dRenderer {
    fn backend_name(&self) -> &'static str {
        "synthetic-scene3d-backend"
    }

    fn device_identity(&self) -> &str {
        self.device
    }

    fn render(&mut self, scene: &Scene3d) -> Result<Scene3dFrame, OffscreenError> {
        if self.mode == SyntheticMode::Failing {
            return Err(OffscreenError::Readback("injected scene3d readback failure".to_string()));
        }
        if self.bump {
            self.submit_seq += 1;
            self.readback_seq += 1;
        }
        let (width, height) = if self.mode == SyntheticMode::WrongSize {
            (scene.view.width.saturating_sub(1), scene.view.height)
        }
        else {
            (scene.view.width, scene.view.height)
        };
        let pixels = width as usize * height as usize;
        let visible = scene.instances.iter().find(|instance| instance.visible).expect("visible instance");
        let rgba = scene.materials.iter().find(|material| material.id == visible.material).expect("material").rgba;
        let color_pixel = [(rgba[0] * 255.0).round() as u8, (rgba[1] * 255.0).round() as u8, (rgba[2] * 255.0).round() as u8, 255];
        let half_width = width / 2;
        let near_depth = if visible.transform[3][2] > 0.0 { visible.transform[3][2] } else { 0.5 };
        let mut color = vec![0u8; pixels * 4];
        let mut object_ids = vec![0u32; pixels];
        let mut depth = vec![1.0f32; pixels];
        for y in 0..height {
            for x in 0..half_width {
                let index = (y as usize) * width as usize + x as usize;
                color[index * 4..index * 4 + 4].copy_from_slice(&color_pixel);
                object_ids[index] = visible.object_id;
                depth[index] = near_depth;
            }
        }
        match self.mode {
            SyntheticMode::BlankColor => color.fill(0),
            SyntheticMode::BlankIds => object_ids.fill(0),
            SyntheticMode::DepthMismatch => depth.fill(1.0),
            SyntheticMode::UnknownId => {
                if let Some(slot) = object_ids.iter_mut().find(|id| **id != 0) {
                    *slot = 99;
                }
            }
            SyntheticMode::NonFiniteDepth => {
                if let Some(slot) = depth.iter_mut().find(|value| **value < 1.0) {
                    *slot = f32::NAN;
                }
            }
            SyntheticMode::Valid | SyntheticMode::WrongSize | SyntheticMode::Failing => {}
        }
        let frame = Scene3dFrame::new(width, height, color, object_ids, depth)?
            .with_trace(self.frame_device, self.submit_seq, self.readback_seq)
            .with_stats(1, 2, 1);
        Ok(frame)
    }
}

#[test]
fn scene3d_validation_rejects_bad_inputs() {
    let valid = scene_for_frame(1);
    assert!(valid.validate().is_ok());
    assert_eq!(valid.pixel_count().expect("pixels"), 64 * 48);

    let bad_view = |mutate: &dyn Fn(&mut Scene3dView)| {
        let mut scene = valid.clone();
        mutate(&mut scene.view);
        scene.validate()
    };
    assert!(matches!(bad_view(&|view| view.width = 0), Err(OffscreenError::InvalidSize { width: 0, .. })));
    assert!(matches!(bad_view(&|view| view.clear_color = [0.0, 2.0, 0.0, 1.0]), Err(OffscreenError::InvalidScene(_))));
    assert!(matches!(bad_view(&|view| view.view_projection[0][0] = f32::INFINITY), Err(OffscreenError::InvalidScene(_))));

    let mut empty_geometries = valid.clone();
    empty_geometries.geometries.clear();
    assert!(matches!(empty_geometries.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut bad_indices = valid.clone();
    bad_indices.geometries[0].indices = vec![0, 1];
    assert!(matches!(bad_indices.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut out_of_range = valid.clone();
    out_of_range.geometries[0].indices = vec![0, 1, 3];
    assert!(matches!(out_of_range.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut duplicate_geometry = valid.clone();
    duplicate_geometry.geometries.push(valid.geometries[0].clone());
    assert!(matches!(duplicate_geometry.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut missing_material = valid.clone();
    missing_material.instances[0].material = 404;
    assert!(matches!(missing_material.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut reserved_object = valid.clone();
    reserved_object.instances[0].object_id = 0;
    assert!(matches!(reserved_object.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut duplicate_object = valid.clone();
    duplicate_object.instances[1].object_id = duplicate_object.instances[0].object_id;
    assert!(matches!(duplicate_object.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut non_finite_transform = valid.clone();
    non_finite_transform.instances[0].transform[3][2] = f32::NAN;
    assert!(matches!(non_finite_transform.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut hidden_only = valid.clone();
    for instance in &mut hidden_only.instances {
        instance.visible = false;
    }
    assert!(matches!(hidden_only.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut bad_uv_count = valid.clone();
    bad_uv_count.geometries[0].uvs = vec![[0.0, 0.0]];
    assert!(matches!(bad_uv_count.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut non_finite_uv = valid.clone();
    non_finite_uv.geometries[0].uvs = vec![[0.0, 0.0], [f32::NAN, 0.0], [0.0, 1.0]];
    assert!(matches!(non_finite_uv.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut bad_cutoff = valid.clone();
    bad_cutoff.materials[0].alpha_cutoff = Some(1.5);
    assert!(matches!(bad_cutoff.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut zero_texture = valid.clone();
    zero_texture.materials[0].texture = Some(Scene3dTexture { width: 0, height: 2, rgba: Vec::new() });
    assert!(matches!(zero_texture.validate(), Err(OffscreenError::InvalidScene(_))));

    let mut short_texture = valid.clone();
    short_texture.materials[0].texture = Some(Scene3dTexture { width: 2, height: 2, rgba: vec![0; 8] });
    assert!(matches!(short_texture.validate(), Err(OffscreenError::InvalidScene(_))));

    assert!(matches!(Scene3dFrame::new(2, 2, vec![0; 4], vec![0; 4], vec![1.0; 4]), Err(OffscreenError::SizeMismatch { .. })));
    assert!(matches!(Scene3dFrame::new(2, 2, vec![0; 16], vec![0; 3], vec![1.0; 4]), Err(OffscreenError::FrameRejected(_))));
    assert!(matches!(Scene3dFrame::new(2, 2, vec![0; 16], vec![0; 4], vec![1.0; 3]), Err(OffscreenError::FrameRejected(_))));
}

#[test]
fn scene3d_contract_binds_authority_gpu_trace_and_target_digests() {
    let scenario = Scene3dScenario::new(2);
    let mut renderer = SyntheticScene3dRenderer::new(SyntheticMode::Valid);
    let dir = std::env::temp_dir().join(format!("sparkle-scene3d-contract-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }
    let run = run_scene3d_scenario(&scenario, &mut renderer, Some(&dir)).expect("scene3d run");
    assert_eq!(run.status, OffscreenStatus::Passed, "{run:?}");
    assert!(run.is_success());
    assert_eq!(run.backend, "synthetic-scene3d-backend");
    assert_eq!(run.device, "synthetic-gpu-3d");
    assert_eq!(run.frames_run, 2);
    assert_eq!(run.frames.len(), 2);
    assert_eq!(run.committed_steps, 2);
    for (index, record) in run.frames.iter().enumerate() {
        let n = index as u64 + 1;
        assert_eq!(record.frame, n);
        assert_eq!(record.committed_step, n);
        assert_eq!(record.backend, run.backend);
        assert_eq!(record.device, run.device);
        assert_eq!(record.submit_seq, n);
        assert_eq!(record.readback_seq, n);
        assert_eq!((record.width, record.height), (64, 48));
        assert!(record.visible_pixels > 0);
        assert!(record.identified_pixels > 0);
        assert_eq!(record.depth_covered_pixels, record.identified_pixels);
        assert!(record.depth_min <= record.depth_max);
        assert_eq!(record.depth_min, if index == 0 { 0.2 } else { 0.15 });
        assert_eq!(record.depth_max, 1.0);
        assert_eq!(record.authority.frame, n);
        assert_eq!(record.authority.committed_step, n);
        assert_eq!(record.authority.fields.get("held_steps"), Some(&sparkle_harness::ProbeValue::Int(0)));
        assert!(record.authority.fields.contains_key("pressed_edges"));
        let path = record.png_path.clone().expect("png path");
        assert_eq!(path, dir.join(format!("frame-{n:04}.png")));
        let bytes = std::fs::read(&path).expect("png exists");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "output must be a real PNG");
    }
    assert_ne!(run.frames[0].color_digest, run.frames[1].color_digest);
    assert_ne!(run.frames[0].object_id_digest, run.frames[1].object_id_digest);
    assert_ne!(run.frames[0].depth_digest, run.frames[1].depth_digest);
    assert_ne!(run.frames[0].authority.digest, run.frames[1].authority.digest);
    let json = run.to_json();
    assert!(json.contains("\"schema\":\"sparkle.harness.scene3d/v1\""), "{json}");
    assert!(json.contains("\"status\":\"passed\""), "{json}");
    assert!(json.contains(&format!("\"{:016x}\"", run.frames[0].color_digest)), "{json}");
    assert!(json.contains(&format!("\"{:016x}\"", run.frames[1].authority.digest)), "{json}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn scene3d_contract_rejects_spoofed_stale_or_missing_evidence() {
    let scenario = Scene3dScenario::new(1);
    let failed = |renderer: &mut SyntheticScene3dRenderer| -> String {
        let run = run_scene3d_scenario(&scenario, renderer, None).expect("run result");
        match run.status {
            OffscreenStatus::Failed(message) => message,
            other => panic!("expected failed status, got {other:?}"),
        }
    };
    let message = failed(&mut SyntheticScene3dRenderer::new(SyntheticMode::BlankColor));
    assert!(message.contains("rejected blank frame"), "{message}");
    let message = failed(&mut SyntheticScene3dRenderer::new(SyntheticMode::BlankIds));
    assert!(message.contains("rejected blank frame: no object id pixels"), "{message}");
    let message = failed(&mut SyntheticScene3dRenderer::new(SyntheticMode::DepthMismatch));
    assert!(message.contains("depth/id mismatch"), "{message}");
    let message = failed(&mut SyntheticScene3dRenderer::new(SyntheticMode::UnknownId));
    assert!(message.contains("not a visible instance"), "{message}");
    let message = failed(&mut SyntheticScene3dRenderer::new(SyntheticMode::NonFiniteDepth));
    assert!(message.contains("invalid depth"), "{message}");
    let message = failed(&mut SyntheticScene3dRenderer::new(SyntheticMode::WrongSize));
    assert!(message.contains("size mismatch"), "{message}");
    let message = failed(&mut SyntheticScene3dRenderer::new(SyntheticMode::Failing));
    assert!(message.contains("injected scene3d readback failure"), "{message}");

    let mut wrong_device = SyntheticScene3dRenderer::new(SyntheticMode::Valid);
    wrong_device.frame_device = "other-gpu";
    let message = failed(&mut wrong_device);
    assert!(message.contains("device identity"), "{message}");

    let mut untraced = SyntheticScene3dRenderer::new(SyntheticMode::Valid);
    untraced.bump = false;
    let message = failed(&mut untraced);
    assert!(message.contains("readback trace"), "{message}");

    let stale_scenario = Scene3dScenario::new(2);
    let mut stale = SyntheticScene3dRenderer::new(SyntheticMode::Valid);
    stale.bump = false;
    stale.submit_seq = 1;
    stale.readback_seq = 1;
    let run = run_scene3d_scenario(&stale_scenario, &mut stale, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("stale frame")), "{:?}", run.status);
    assert_eq!(run.frames.len(), 1, "second reuse must not be recorded");

    let mut no_scene = Scene3dScenario::new(1);
    no_scene.provide_scene = false;
    let mut renderer = SyntheticScene3dRenderer::new(SyntheticMode::Valid);
    let run = run_scene3d_scenario(&no_scene, &mut renderer, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("no 3d scene")), "{:?}", run.status);

    let mut no_probes = Scene3dScenario::new(1);
    no_probes.probes = false;
    let mut renderer = SyntheticScene3dRenderer::new(SyntheticMode::Valid);
    let run = run_scene3d_scenario(&no_probes, &mut renderer, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("authoritative probe fields")), "{:?}", run.status);

    // 旧二维离屏场景（旧设备探针同类替代品）不能作为正式三维场景通过。
    let mut spec = ScenarioSpec::new("counter", "two-d-only", TestMode::Offscreen);
    spec.plan = FramePlan::Steps(1);
    let mut renderer = SyntheticScene3dRenderer::new(SyntheticMode::Valid);
    let run = run_scene3d_scenario(&TwoDOnlyScenario { spec }, &mut renderer, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("no 3d scene")), "{:?}", run.status);
}

#[cfg(feature = "dx12")]
#[test]
fn dx12_scene3d_formal_resident_scene_captures_color_id_depth_and_png() {
    let mut renderer = match Dx12Scene3dRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            eprintln!("skip dx12 scene3d contract: no adapter ({reason})");
            return;
        }
        Err(error) => panic!("unexpected renderer init error: {error}"),
    };
    let scenario = Scene3dScenario::new(2);
    let dir = std::env::temp_dir().join(format!("sparkle-scene3d-dx12-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }
    let run = run_scene3d_scenario(&scenario, &mut renderer, Some(&dir)).expect("scene3d run");
    assert_eq!(run.status, OffscreenStatus::Passed, "{run:?}");
    assert_eq!(run.backend, "hardware-backend-dx12");
    assert_eq!(run.frames_run, 2);
    assert_eq!(run.frames.len(), 2);
    assert_eq!(run.committed_steps, 2);
    assert!(!run.device.is_empty(), "device identity must be reported");
    for (index, record) in run.frames.iter().enumerate() {
        let n = index as u64 + 1;
        assert_eq!(record.frame, n);
        assert_eq!(record.committed_step, n);
        assert_eq!(record.device, run.device);
        assert_eq!(record.submit_seq, n);
        assert_eq!(record.readback_seq, n);
        assert_eq!((record.width, record.height), (64, 48));
        assert!(record.visible_pixels > 0);
        assert!(record.identified_pixels > 0, "object id target must be populated");
        assert_eq!(record.depth_covered_pixels, record.identified_pixels, "depth and id targets must cover the same pixels");
        assert!(record.depth_min >= 0.0 && record.depth_min < 1.0, "near depth must be recorded: {}", record.depth_min);
        assert_eq!(record.depth_max, 1.0, "cleared far depth must be read back");
        assert!(record.draw_calls >= 1);
        assert!(record.instances >= 1);
        assert!(record.triangles >= 1);
        assert_eq!(record.authority.frame, n);
        assert_eq!(record.authority.committed_step, n);
        let path = record.png_path.clone().expect("png path");
        let bytes = std::fs::read(&path).expect("png exists");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "output must be a real PNG");
    }
    assert_ne!(run.frames[0].color_digest, run.frames[1].color_digest);
    assert_ne!(run.frames[0].object_id_digest, run.frames[1].object_id_digest);
    assert_ne!(run.frames[0].depth_digest, run.frames[1].depth_digest);
    assert_ne!(run.frames[0].authority.digest, run.frames[1].authority.digest);

    // 直接驱动渲染器核对深度测试、对象 ID、颜色与深度值。
    let frame = renderer.render(&scene_for_frame(1)).expect("direct resident render");
    assert_eq!(frame.width, 64);
    assert_eq!(frame.height, 48);
    assert_eq!(frame.device, run.device);
    assert_eq!(frame.submit_seq, 3);
    assert_eq!(frame.readback_seq, 3);
    assert_eq!(frame.object_id(32, 24), Some(3), "near object id must win at the triangle centre");
    assert_eq!(frame.object_id(0, 0), Some(0), "cleared background must keep id 0");
    assert_eq!(frame.pixel_at(32, 24), Some([0, 255, 0, 255]), "near material colour must win");
    assert_eq!(frame.pixel_at(0, 0), Some([0, 0, 0, 0]));
    let center_depth = frame.depth_at(32, 24).expect("centre depth");
    assert!((center_depth - 0.2).abs() < 1e-4, "near depth expected ~0.2, got {center_depth}");
    assert_eq!(frame.depth_at(0, 0), Some(1.0), "cleared far depth must be 1.0");
    assert_eq!(frame.identified_pixel_count(), frame.visible_pixel_count(), "synthetic scene material alpha is 1");
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(feature = "dx12")]
#[test]
fn dx12_scene3d_textured_material_and_alpha_cutoff_reach_harness_readback() {
    let mut renderer = match Dx12Scene3dRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            eprintln!("skip dx12 scene3d texture contract: no adapter ({reason})");
            return;
        }
        Err(error) => panic!("unexpected renderer init error: {error}"),
    };
    let mut rgba = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4 {
        for x in 0..4 {
            if y < 2 {
                rgba.extend_from_slice(if x < 2 { &[255, 0, 0, 255] } else { &[0, 255, 0, 255] });
            }
            else {
                rgba.extend_from_slice(&[0, 0, 255, 0]);
            }
        }
    }
    let view = Scene3dView { width: 32, height: 32, clear_color: [0.0, 0.0, 0.0, 0.0], view_projection: identity() };
    let geometries = vec![Scene3dGeometry {
        id: 1,
        positions: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, 1.0, 0.0]],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        colors: Vec::new(),
        lightmap_uvs: Vec::new(),
        indices: vec![0, 1, 2, 3, 4, 5],
    }];
    let materials = vec![Scene3dMaterial {
        id: 1,
        rgba: [1.0, 1.0, 1.0, 1.0],
        texture: Some(Scene3dTexture { width: 4, height: 4, rgba }),
        lightmap: None,
        alpha_cutoff: Some(0.5), blend: Scene3dBlend::Alpha,
    }];
    let instances = vec![Scene3dInstance { object_id: 1, geometry: 1, material: 1, transform: identity(), visible: true }];
    let scene = Scene3d::new(view, geometries, materials, instances).expect("textured scene");
    let frame = renderer.render(&scene).expect("textured render");
    assert_eq!((frame.width, frame.height), (32, 32));
    assert_eq!(frame.pixel_at(4, 27), Some([255, 0, 0, 255]), "lower-left texel is red");
    assert_eq!(frame.pixel_at(27, 27), Some([0, 255, 0, 255]), "lower-right texel is green");
    assert_eq!(frame.pixel_at(4, 4), Some([0, 0, 0, 0]), "alpha cutoff discards the transparent upper half");
    assert_eq!(frame.object_id(4, 27), Some(1));
    assert_eq!(frame.object_id(4, 4), Some(0));
    assert_eq!(frame.identified_pixel_count(), 32 * 32 / 2, "only the opaque lower half carries object ids");
}

#[cfg(feature = "dx12")]
#[test]
fn dx12_scene3d_per_vertex_colors_interpolate_across_triangle() {
    let mut renderer = match Dx12Scene3dRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            eprintln!("skip dx12 scene3d contract: no adapter ({reason})");
            return;
        }
        Err(error) => panic!("unexpected renderer init error: {error}"),
    };
    let view = Scene3dView { width: 32, height: 32, clear_color: [0.0, 0.0, 0.0, 0.0], view_projection: identity() };
    let geometries = vec![Scene3dGeometry {
        id: 1,
        positions: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]],
        uvs: Vec::new(),
        colors: vec![[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]],
        lightmap_uvs: Vec::new(),
        indices: vec![0, 1, 2],
    }];
    let materials = vec![Scene3dMaterial { id: 1, rgba: [1.0, 1.0, 1.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: Scene3dBlend::Alpha }];
    let instances = vec![Scene3dInstance { object_id: 1, geometry: 1, material: 1, transform: identity(), visible: true }];
    let scene = Scene3d::new(view, geometries, materials, instances).expect("vertex color scene");
    let frame = renderer.render(&scene).expect("vertex color render");
    let left = frame.pixel_at(4, 27).expect("lower-left pixel");
    let right = frame.pixel_at(27, 27).expect("lower-right pixel");
    let top = frame.pixel_at(16, 4).expect("top pixel");
    assert!(left[0] > left[1] && left[0] > left[2], "lower-left must lean red: {left:?}");
    assert!(right[1] > right[0] && right[1] > right[2], "lower-right must lean green: {right:?}");
    assert!(top[2] > top[0] && top[2] > top[1], "top must lean blue: {top:?}");
}

#[cfg(feature = "dx12")]
#[test]
fn dx12_scene3d_lightmap_texture_modulates_rgb_per_pixel() {
    let mut renderer = match Dx12Scene3dRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            eprintln!("skip dx12 scene3d lightmap contract: no adapter ({reason})");
            return;
        }
        Err(error) => panic!("unexpected renderer init error: {error}"),
    };
    let view = Scene3dView { width: 32, height: 32, clear_color: [0.0, 0.0, 0.0, 0.0], view_projection: identity() };
    let quad_uvs = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let geometries = vec![Scene3dGeometry {
        id: 1,
        positions: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, 1.0, 0.0]],
        uvs: Vec::new(),
        colors: Vec::new(),
        lightmap_uvs: quad_uvs,
        indices: vec![0, 1, 2, 3, 4, 5],
    }];
    let materials = vec![Scene3dMaterial {
        id: 1,
        rgba: [1.0, 1.0, 1.0, 1.0],
        texture: None,
        lightmap: Some(Scene3dTexture { width: 2, height: 1, rgba: vec![64, 64, 64, 255, 255, 255, 255, 255] }),
        alpha_cutoff: None, blend: Scene3dBlend::Alpha,
    }];
    let instances = vec![Scene3dInstance { object_id: 1, geometry: 1, material: 1, transform: identity(), visible: true }];
    let scene = Scene3d::new(view, geometries, materials, instances).expect("lightmap scene");
    let frame = renderer.render(&scene).expect("lightmap render");
    let left = frame.pixel_at(8, 16).expect("left pixel");
    let right = frame.pixel_at(24, 16).expect("right pixel");
    assert!((60..=80).contains(&left[0]), "left pixel must be modulated near 64: {left:?}");
    assert!((235..=255).contains(&right[0]), "right pixel must stay bright: {right:?}");
    assert_eq!(left[3], 255, "lightmap alpha must not cut out fragments");
    assert_eq!(right[3], 255, "lightmap alpha must not cut out fragments");
}

#[cfg(all(feature = "dx12", windows))]
#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: *mut core::ffi::c_void,
        menu: *mut core::ffi::c_void,
        instance: *mut core::ffi::c_void,
        param: *mut core::ffi::c_void,
    ) -> *mut core::ffi::c_void;
    fn DestroyWindow(hwnd: *mut core::ffi::c_void) -> i32;
}

#[cfg(all(feature = "dx12", windows))]
#[test]
fn dx12_scene3d_present_scene_skips_full_readback() {
    let mut renderer = match Dx12Scene3dRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            eprintln!("skip dx12 scene3d present contract: no adapter ({reason})");
            return;
        }
        Err(error) => panic!("unexpected renderer init error: {error}"),
    };
    let class: Vec<u16> = "STATIC".encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "sparkle-present-contract".encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            0x00CF_0000,
            0,
            0,
            64,
            48,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert!(!hwnd.is_null(), "hidden test window must be created");
    renderer.attach_swapchain(hwnd as isize, 64, 48).expect("attach hidden swapchain");
    let scene = scene_for_frame(1);
    let first = renderer.present_scene(&scene).expect("first presented frame");
    assert_eq!((first.width, first.height), (64, 48));
    assert!(first.draw_calls > 0 && first.triangles > 0, "scene must submit draws");
    assert_eq!(first.readback_seq, 0, "present path must not read back");
    assert_eq!(renderer.readback_count(), 0);
    let second = renderer.present_scene(&scene).expect("second presented frame");
    assert_eq!(second.submit_seq, first.submit_seq + 1);
    assert_eq!(second.readback_seq, 0);
    assert_eq!(renderer.readback_count(), 0, "repeated presentation stays readback-free");
    renderer.attach_swapchain(hwnd as isize, 80, 60).expect("resize existing swapchain in place");
    let mut resized = scene.clone();
    resized.view.width = 80;
    resized.view.height = 60;
    let third = renderer.present_scene(&resized).expect("present after swapchain resize");
    assert_eq!((third.width, third.height), (80, 60));
    assert!(third.draw_calls > 0 && third.triangles > 0, "resized view must still draw");
    assert_eq!(third.readback_seq, 0, "resize present stays readback-free");
    let frame = renderer.render(&resized).expect("explicit capture after present");
    assert!(frame.readback_seq >= 1);
    assert_eq!(renderer.readback_count(), 1, "only explicit render increments readback");
    unsafe {
        DestroyWindow(hwnd);
    }
}
