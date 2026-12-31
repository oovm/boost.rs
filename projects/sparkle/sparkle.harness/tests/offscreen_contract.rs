//! 无窗口离屏 GPU 渲染与像素读回合同测试。

mod common;

use common::*;
#[cfg(feature = "dx12")]
use sparkle_harness::Dx12OffscreenRenderer;
use sparkle_harness::{
    Capabilities, CliCommand, CliContext, FramePlan, HarnessError, OffscreenError, OffscreenFrame, OffscreenQuad, OffscreenRenderer,
    OffscreenScene, OffscreenStatus, OffscreenTexture, Scenario, ScenarioResolver, ScenarioSpec, TestMode, execute_cli, run_offscreen_scenario,
};
use sparkle_runtime::Runtime;

fn quad(x0: f32, y0: f32, x1: f32, y1: f32, color: [f32; 4]) -> OffscreenQuad {
    OffscreenQuad::new([x0, y0], [x1, y1], color)
}

struct OffscreenScenario {
    spec: ScenarioSpec,
    width: u32,
    height: u32,
}

impl OffscreenScenario {
    fn new(width: u32, height: u32, frames: usize) -> Self {
        let mut spec = ScenarioSpec::new("counter", "offscreen", TestMode::Offscreen);
        spec.plan = FramePlan::Steps(frames as u64);
        Self { spec, width, height }
    }
}

impl Scenario for OffscreenScenario {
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

    fn offscreen_scene(&self, frame: u64) -> Result<Option<OffscreenScene>, HarnessError> {
        let color = if frame == 1 { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 0.0, 1.0, 1.0] };
        let half = self.width as f32 / 2.0;
        OffscreenScene::new(self.width, self.height, [0.0; 4], vec![quad(0.0, 0.0, half, self.height as f32, color)])
            .map(Some)
            .map_err(|error| HarnessError::Scenario(error.to_string()))
    }
}

struct SyntheticRenderer {
    device: &'static str,
    frame_device: &'static str,
    frame: OffscreenFrame,
    submit_seq: u64,
    readback_seq: u64,
    bump: bool,
}

impl SyntheticRenderer {
    fn new(width: u32, height: u32, fill: [u8; 4], bump: bool) -> Self {
        let pixels = fill.iter().copied().cycle().take((width * height * 4) as usize).collect();
        Self {
            device: "synthetic-gpu",
            frame_device: "synthetic-gpu",
            frame: OffscreenFrame::new(width, height, pixels).expect("synthetic frame"),
            submit_seq: 0,
            readback_seq: 0,
            bump,
        }
    }
}

impl OffscreenRenderer for SyntheticRenderer {
    fn backend_name(&self) -> &'static str {
        "synthetic-test-backend"
    }

    fn device_identity(&self) -> &str {
        self.device
    }

    fn render(&mut self, _scene: &OffscreenScene) -> Result<OffscreenFrame, OffscreenError> {
        if self.bump {
            self.submit_seq += 1;
            self.readback_seq += 1;
        }
        Ok(self.frame.clone().with_trace(self.frame_device, self.submit_seq, self.readback_seq))
    }
}

#[test]
fn rejected_frame_contracts_fail_run_instead_of_passing() {
    let scenario = OffscreenScenario::new(16, 16, 1);

    let mut transparent = SyntheticRenderer::new(16, 16, [0, 0, 0, 0], true);
    let run = run_offscreen_scenario(&scenario, &mut transparent, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("rejected blank frame")), "{:?}", run.status);

    let mut black = SyntheticRenderer::new(16, 16, [0, 0, 0, 255], true);
    let run = run_offscreen_scenario(&scenario, &mut black, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("rejected blank frame")), "{:?}", run.status);

    let mut wrong_size = SyntheticRenderer::new(8, 8, [255, 0, 0, 255], true);
    let run = run_offscreen_scenario(&scenario, &mut wrong_size, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("size mismatch")), "{:?}", run.status);

    let mut wrong_device = SyntheticRenderer::new(16, 16, [255, 0, 0, 255], true);
    wrong_device.frame_device = "other-gpu";
    let run = run_offscreen_scenario(&scenario, &mut wrong_device, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("device identity")), "{:?}", run.status);

    let mut untraced = SyntheticRenderer::new(16, 16, [255, 0, 0, 255], false);
    let run = run_offscreen_scenario(&scenario, &mut untraced, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("readback trace")), "{:?}", run.status);

    let stale_scenario = OffscreenScenario::new(16, 16, 2);
    let mut stale = SyntheticRenderer::new(16, 16, [255, 0, 0, 255], false);
    stale.submit_seq = 1;
    stale.readback_seq = 1;
    let run = run_offscreen_scenario(&stale_scenario, &mut stale, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref m) if m.contains("stale frame")), "{:?}", run.status);
    assert_eq!(run.frames.len(), 1, "second reuse must not be recorded");
}

struct FailingRenderer;

impl OffscreenRenderer for FailingRenderer {
    fn backend_name(&self) -> &'static str {
        "failing-test-backend"
    }

    fn render(&mut self, _scene: &OffscreenScene) -> Result<OffscreenFrame, OffscreenError> {
        Err(OffscreenError::Readback("injected readback failure".to_string()))
    }
}

#[test]
fn frame_and_scene_validation_rejects_bad_inputs() {
    assert_eq!(
        OffscreenScene::new(0, 10, [0.0; 4], vec![quad(0.0, 0.0, 1.0, 1.0, [1.0; 4])]),
        Err(OffscreenError::InvalidSize { width: 0, height: 10 })
    );
    assert!(matches!(OffscreenScene::new(4, 4, [0.0; 4], Vec::new()), Err(OffscreenError::InvalidScene(_))));
    assert!(matches!(OffscreenScene::new(4, 4, [0.0; 4], vec![quad(0.0, 0.0, f32::NAN, 1.0, [1.0; 4])]), Err(OffscreenError::InvalidScene(_))));
    assert!(matches!(OffscreenFrame::new(2, 2, vec![0; 4]), Err(OffscreenError::SizeMismatch { expected: 16, actual: 4 })));
    // 纹理四边形必须拒绝零尺寸、长度不匹配和非法 UV，不得把坏纹理静默当纯色渲染。
    assert!(matches!(
        OffscreenScene::new(4, 4, [0.0; 4], vec![OffscreenQuad::textured([0.0, 0.0], [2.0, 2.0], [1.0; 4], OffscreenTexture { width: 0, height: 1, rgba: Vec::new() })]),
        Err(OffscreenError::InvalidScene(_))
    ));
    assert!(matches!(
        OffscreenScene::new(4, 4, [0.0; 4], vec![OffscreenQuad::textured([0.0, 0.0], [2.0, 2.0], [1.0; 4], OffscreenTexture { width: 2, height: 2, rgba: vec![255; 15] })]),
        Err(OffscreenError::InvalidScene(_))
    ));
    assert!(matches!(
        OffscreenScene::new(4, 4, [0.0; 4], vec![OffscreenQuad::textured([0.0, 0.0], [2.0, 2.0], [1.0; 4], OffscreenTexture { width: 1, height: 1, rgba: vec![255; 4] }).with_uv([0.0, f32::NAN, 1.0, 1.0])]),
        Err(OffscreenError::InvalidScene(_))
    ));
    assert!(!TestMode::Offscreen.needs_window());
}

#[test]
fn injected_readback_failure_fails_run_instead_of_passing() {
    let scenario = OffscreenScenario::new(16, 16, 1);
    let mut renderer = FailingRenderer;
    let run = run_offscreen_scenario(&scenario, &mut renderer, None).expect("run result");
    assert!(!run.is_success());
    assert!(matches!(run.status, OffscreenStatus::Failed(ref message) if message.contains("injected readback failure")), "{:?}", run.status);
    assert!(run.frames.is_empty());
}

#[test]
fn missing_scene_fails_run_instead_of_passing() {
    struct NoScene(ScenarioSpec);
    impl Scenario for NoScene {
        fn spec(&self) -> &ScenarioSpec {
            &self.0
        }
        fn build(&self) -> Result<Runtime, HarnessError> {
            counter_runtime(60, 8)
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities { offscreen: true, ..Capabilities::default() }
        }
    }
    let mut spec = ScenarioSpec::new("counter", "empty-offscreen", TestMode::Offscreen);
    spec.plan = FramePlan::Steps(1);
    let mut renderer = FailingRenderer;
    let run = run_offscreen_scenario(&NoScene(spec), &mut renderer, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref message) if message.contains("no offscreen scene")), "{:?}", run.status);
}

#[test]
fn offscreen_capture_requires_authoritative_probes() {
    struct ProbeLess(ScenarioSpec);
    impl Scenario for ProbeLess {
        fn spec(&self) -> &ScenarioSpec {
            &self.0
        }
        fn build(&self) -> Result<Runtime, HarnessError> {
            counter_runtime(60, 8)
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities { offscreen: true, ..Capabilities::default() }
        }
        fn offscreen_scene(&self, _frame: u64) -> Result<Option<OffscreenScene>, HarnessError> {
            OffscreenScene::new(16, 16, [0.0; 4], vec![quad(0.0, 0.0, 8.0, 16.0, [1.0, 0.0, 0.0, 1.0])])
                .map(Some)
                .map_err(|error| HarnessError::Scenario(error.to_string()))
        }
    }
    let mut spec = ScenarioSpec::new("counter", "probe-less-offscreen", TestMode::Offscreen);
    spec.plan = FramePlan::Steps(1);
    let mut renderer = SyntheticRenderer::new(16, 16, [255, 0, 0, 255], true);
    let run = run_offscreen_scenario(&ProbeLess(spec), &mut renderer, None).expect("run result");
    assert!(matches!(run.status, OffscreenStatus::Failed(ref message) if message.contains("authoritative probe fields")), "{:?}", run.status);
    assert!(run.frames.is_empty());
}

#[cfg(feature = "dx12")]
#[test]
fn dx12_offscreen_non_aligned_readback_sequence_and_png() {
    let mut renderer = match Dx12OffscreenRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            eprintln!("skip dx12 offscreen contract: no adapter ({reason})");
            return;
        }
        Err(error) => panic!("unexpected renderer init error: {error}"),
    };
    let scenario = OffscreenScenario::new(127, 73, 2);
    let dir = std::env::temp_dir().join(format!("sparkle-offscreen-test-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }
    let run = run_offscreen_scenario(&scenario, &mut renderer, Some(&dir)).expect("offscreen run");
    assert_eq!(run.status, OffscreenStatus::Passed, "{run:?}");
    assert_eq!(run.backend, "hardware-backend-dx12");
    assert_eq!(run.frames_run, 2);
    assert_eq!(run.frames.len(), 2);
    assert_eq!(run.committed_steps, 2);
    assert!(!run.device.is_empty(), "device identity must be reported");
    assert_ne!(run.frames[0].digest, run.frames[1].digest, "second frame must not reuse first frame pixels");
    assert_ne!(run.frames[0].authority.digest, run.frames[1].authority.digest);
    for (index, record) in run.frames.iter().enumerate() {
        assert_eq!(record.frame, index as u64 + 1);
        assert_eq!(record.committed_step, index as u64 + 1);
        assert_eq!(record.device, run.device);
        assert_eq!(record.submit_seq, index as u64 + 1);
        assert_eq!(record.readback_seq, index as u64 + 1);
        assert_eq!((record.width, record.height), (127, 73));
        assert!(record.visible_pixels > 0);
        assert_eq!(record.authority.frame, index as u64 + 1);
        assert_eq!(record.authority.committed_step, index as u64 + 1);
        assert_eq!(record.authority.fields.get("held_steps"), Some(&sparkle_harness::ProbeValue::Int(0)));
        assert!(record.authority.fields.contains_key("pressed_edges"));
        let path = record.png_path.clone().expect("png path");
        assert_eq!(path, dir.join(format!("frame-{:04}.png", index + 1)));
        let bytes = std::fs::read(&path).expect("png exists");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "output must be a real PNG");
    }

    let first = renderer
        .render(&OffscreenScene::new(127, 73, [0.0; 4], vec![quad(0.0, 0.0, 63.5, 73.0, [1.0, 0.0, 0.0, 1.0])]).expect("scene"))
        .expect("first direct frame");
    let second = renderer
        .render(&OffscreenScene::new(127, 73, [0.0; 4], vec![quad(0.0, 0.0, 63.5, 73.0, [0.0, 0.0, 1.0, 1.0])]).expect("scene"))
        .expect("second direct frame");
    assert_eq!(first.pixels.len(), 127 * 73 * 4);
    assert_eq!(second.pixels.len(), 127 * 73 * 4);
    assert_eq!(first.device, run.device);
    assert_eq!(first.submit_seq, 3);
    assert_eq!(first.readback_seq, 3);
    assert_eq!(second.submit_seq, 4);
    assert_eq!(second.readback_seq, 4);
    assert_eq!(first.pixel_at(10, 36), Some([255, 0, 0, 255]));
    assert_eq!(first.pixel_at(126, 72), Some([0, 0, 0, 0]));
    assert_eq!(second.pixel_at(10, 36), Some([0, 0, 255, 255]));
    assert_eq!(first.pixel_at(126, 72), second.pixel_at(126, 72));
    assert_ne!(first.digest(), second.digest());
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(feature = "dx12")]
#[test]
fn cli_offscreen_writes_png_frames_through_library_entry() {
    if let Err(OffscreenError::NoAdapter(reason)) = Dx12OffscreenRenderer::new() {
        eprintln!("skip dx12 offscreen cli contract: no adapter ({reason})");
        return;
    }
    struct Resolver;
    impl ScenarioResolver for Resolver {
        fn resolve(&self, _spec: &ScenarioSpec) -> Result<Box<dyn Scenario>, HarnessError> {
            Ok(Box::new(OffscreenScenario::new(32, 16, 1)))
        }
    }
    let dir = std::env::temp_dir().join(format!("sparkle-offscreen-cli-test-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }
    let args = vec![
        "test".to_string(),
        "--game".to_string(),
        "counter".to_string(),
        "--case".to_string(),
        "offscreen".to_string(),
        "--mode".to_string(),
        "offscreen".to_string(),
        "--offscreen-png".to_string(),
        dir.to_string_lossy().to_string(),
        "--json".to_string(),
    ];
    let command = CliCommand::parse(&args).expect("parse cli");
    let context = CliContext { resolver: Some(&Resolver), launcher: None, work_dir: &dir };
    let outcome = execute_cli(command, &context).expect("execute offscreen cli");
    assert_eq!(outcome.exit_code, 0, "{}", outcome.output);
    assert!(outcome.output.contains("\"schema\":\"sparkle.harness.offscreen/v1\""), "{}", outcome.output);
    assert!(outcome.output.contains("\"frames_run\":1"), "{}", outcome.output);
    assert!(outcome.output.contains("\"device\":\"") || outcome.output.contains("\"device\":\""), "{}", outcome.output);
    assert!(outcome.output.contains("\"submit_seq\":1"), "{}", outcome.output);
    assert!(outcome.output.contains("\"readback_seq\":1"), "{}", outcome.output);
    assert!(dir.join("frame-0001.png").exists(), "cli must write png artifact");
    std::fs::remove_dir_all(&dir).ok();
}
