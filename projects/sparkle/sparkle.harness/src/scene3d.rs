//! Harness 三维场景驱动、证据与权威状态绑定；生产渲染类型来自 `sparkle-renderer`。

use std::path::{Path, PathBuf};

pub use sparkle_renderer::scene3d::{Scene3d, Scene3dFrame, Scene3dRenderer};
use sparkle_runtime::{Advance, RuntimeError};

pub use sparkle_renderer::scene3d::{Scene3dBlend, Scene3dGeometry, Scene3dInstance, Scene3dMaterial, Scene3dPresented, Scene3dSky, Scene3dTexture, Scene3dView};
#[cfg(feature = "dx12")]
pub use sparkle_renderer::scene3d::{Dx12Scene3dRenderer, default_scene3d_renderer};

use crate::{
    driver::HeadlessDriver,
    json,
    observe::AuthoritativeSnapshot,
    offscreen::OffscreenStatus,
    scenario::{FramePlan, HarnessError, Need, Scenario, TestMode},
};

/// 一帧正式三维捕获记录：GPU 身份、提交/读回序号、颜色/对象 ID/深度摘要、
/// 绘制统计与权威世界状态快照。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3dRecord {
    /// 视觉帧号（1 起始，等于已完成帧数）。
    pub frame: u64,
    /// 该帧完成后的已提交逻辑步数。
    pub committed_step: u64,
    /// 产生该帧的渲染后端名称。
    pub backend: &'static str,
    /// 产生该帧的 GPU 设备身份。
    pub device: String,
    /// GPU 提交序号。
    pub submit_seq: u64,
    /// GPU 读回序号。
    pub readback_seq: u64,
    /// 目标宽度。
    pub width: u32,
    /// 目标高度。
    pub height: u32,
    /// 颜色目标摘要。
    pub color_digest: u64,
    /// 对象 ID 目标摘要。
    pub object_id_digest: u64,
    /// 深度目标摘要。
    pub depth_digest: u64,
    /// 非全透明像素数。
    pub visible_pixels: usize,
    /// 不透明纯黑像素数。
    pub opaque_black_pixels: usize,
    /// 对象 ID 非零的像素数。
    pub identified_pixels: usize,
    /// 深度小于远平面（`1.0`）的像素数；必须与 `identified_pixels` 一致。
    pub depth_covered_pixels: usize,
    /// 深度目标最小值（包含清屏 `1.0`）。
    pub depth_min: f32,
    /// 深度目标最大值。
    pub depth_max: f32,
    /// 绘制调用数。
    pub draw_calls: u32,
    /// 绘制实例数。
    pub instances: u32,
    /// 提交三角形数。
    pub triangles: u32,
    /// 与该帧截图绑定的权威状态快照；渲染前后摘要必须一致。
    pub authority: AuthoritativeSnapshot,
    /// 若请求了 PNG 输出，对应路径。
    pub png_path: Option<PathBuf>,
}

impl Scene3dRecord {
    /// 导出为紧凑 JSON 对象。
    pub fn to_json(&self) -> String {
        let png = match &self.png_path {
            Some(path) => json::escape(path.to_string_lossy().as_ref()),
            None => "null".to_string(),
        };
        format!(
            "{{\"frame\":{},\"committed_step\":{},\"gpu\":{{\"backend\":{},\"device\":{},\"submit_seq\":{},\"readback_seq\":{}}},\"width\":{},\"height\":{},\"color_digest\":\"{:016x}\",\"object_id_digest\":\"{:016x}\",\"depth_digest\":\"{:016x}\",\"visible_pixels\":{},\"opaque_black_pixels\":{},\"identified_pixels\":{},\"depth_covered_pixels\":{},\"depth_min\":{},\"depth_max\":{},\"draw_calls\":{},\"instances\":{},\"triangles\":{},\"authority\":{},\"png_path\":{}}}",
            self.frame,
            self.committed_step,
            json::escape(self.backend),
            json::escape(&self.device),
            self.submit_seq,
            self.readback_seq,
            self.width,
            self.height,
            self.color_digest,
            self.object_id_digest,
            self.depth_digest,
            self.visible_pixels,
            self.opaque_black_pixels,
            self.identified_pixels,
            self.depth_covered_pixels,
            finite_json(self.depth_min),
            finite_json(self.depth_max),
            self.draw_calls,
            self.instances,
            self.triangles,
            self.authority.to_json(),
            png
        )
    }
}

/// 一次正式三维场景运行结果。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3dRun {
    /// 最终状态。
    pub status: OffscreenStatus,
    /// 成功捕获的帧记录。
    pub frames: Vec<Scene3dRecord>,
    /// 已完成的视觉帧数。
    pub frames_run: u64,
    /// 已提交逻辑步数。
    pub committed_steps: u64,
    /// 实际渲染后端名称。
    pub backend: &'static str,
    /// 实际渲染设备身份。
    pub device: String,
}

impl Scene3dRun {
    /// 是否通过。
    pub fn is_success(&self) -> bool {
        self.status == OffscreenStatus::Passed
    }

    /// 导出为紧凑 JSON；固定模式名 `sparkle.harness.scene3d/v1`。
    pub fn to_json(&self) -> String {
        let frames = self.frames.iter().map(Scene3dRecord::to_json).collect::<Vec<_>>().join(",");
        let (status, message) = match &self.status {
            OffscreenStatus::Passed => ("passed", "null".to_string()),
            OffscreenStatus::Failed(reason) => ("failed", json::escape(reason)),
            OffscreenStatus::Unsupported(reason) => ("unsupported", json::escape(reason)),
        };
        format!(
            "{{\"schema\":\"sparkle.harness.scene3d/v1\",\"status\":\"{status}\",\"message\":{message},\"backend\":{},\"device\":{},\"frames_run\":{},\"committed_steps\":{},\"frames\":[{frames}]}}",
            json::escape(self.backend),
            json::escape(&self.device),
            self.frames_run,
            self.committed_steps
        )
    }
}

/// 按正式运行时相位路径执行三维 `Offscreen` 场景，逐帧走常驻场景渲染并读回
/// 颜色、对象 ID 与深度，同时绑定权威世界状态快照。
///
/// `renderer` 由调用方注入（Windows 默认可用 [`Dx12Scene3dRenderer`]）。
/// 无 GPU 时由调用方转换错误，不得把 [`OffscreenStatus::Unsupported`] 当作通过。
pub fn run_scene3d_scenario(
    scenario: &dyn Scenario,
    renderer: &mut dyn Scene3dRenderer,
    png_dir: Option<&Path>,
) -> Result<Scene3dRun, HarnessError> {
    let spec = scenario.spec().clone();
    if spec.mode != TestMode::Offscreen {
        return Err(HarnessError::InvalidSpec(format!("expected offscreen mode, got `{}`", spec.mode.as_str())));
    }
    let capabilities = scenario.capabilities();
    for need in [Need::Step, Need::Observe, Need::Offscreen] {
        capabilities.require(need)?;
    }
    spec.validate()?;
    let runtime = scenario.build()?;
    if runtime.clock().hz() != spec.step_hz || runtime.clock().max_steps_per_frame() != spec.max_steps_per_frame {
        return Err(HarnessError::Scenario(format!(
            "runtime clock ({} Hz, max {}) does not match spec ({} Hz, max {})",
            runtime.clock().hz(),
            runtime.clock().max_steps_per_frame(),
            spec.step_hz,
            spec.max_steps_per_frame
        )));
    }
    let mut driver = HeadlessDriver::new(runtime);
    driver.runtime_mut().enable_trace(8192);
    scenario.register_probes(driver.inspectors_mut());
    driver.prepare_inputs(&spec)?;

    let dts: Vec<u64> = match &spec.plan {
        FramePlan::Steps(n) => vec![driver.runtime().step_nanos_ceil(); *n as usize],
        FramePlan::Frames(list) => list.clone(),
    };

    let mut frames = Vec::new();
    let mut failure: Option<String> = None;
    let mut frames_run = 0u64;
    let mut last_readback = 0u64;

    for dt in dts {
        if !driver.runtime().is_running() {
            break;
        }
        match driver.runtime_mut().begin_frame(dt) {
            Ok(_) => {}
            Err(RuntimeError::NotRunning) => break,
            Err(error) => {
                failure = Some(error.to_string());
                break;
            }
        }
        loop {
            match driver.execute_next_phase() {
                Ok(Advance::Phase { .. }) => {}
                Ok(Advance::FrameComplete { .. }) => {
                    frames_run += 1;
                    match capture_scene3d_frame(scenario, renderer, png_dir, frames_run, &driver, &mut last_readback) {
                        Ok(record) => frames.push(record),
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    }
                    break;
                }
                Ok(Advance::Failed { message, .. }) => {
                    failure = Some(message);
                    break;
                }
                Ok(Advance::Idle) => break,
                Err(error) => {
                    failure = Some(error.to_string());
                    break;
                }
            }
        }
        if failure.is_some() {
            break;
        }
    }

    if failure.is_none() && frames.is_empty() {
        failure = Some("scene3d run produced no frames".to_string());
    }
    let counters = driver.runtime().counters().clone();
    let status = match failure {
        Some(message) => OffscreenStatus::Failed(message),
        None => OffscreenStatus::Passed,
    };
    Ok(Scene3dRun {
        status,
        frames,
        frames_run,
        committed_steps: counters.steps_committed,
        backend: renderer.backend_name(),
        device: renderer.device_identity().to_string(),
    })
}

fn capture_scene3d_frame(
    scenario: &dyn Scenario,
    renderer: &mut dyn Scene3dRenderer,
    png_dir: Option<&Path>,
    frame: u64,
    driver: &HeadlessDriver,
    last_readback: &mut u64,
) -> Result<Scene3dRecord, String> {
    let scene = scenario
        .offscreen_scene_3d(frame)
        .map_err(|error| format!("frame {frame}: scene3d scene failed: {error}"))?
        .ok_or_else(|| format!("frame {frame}: scenario returned no 3d scene"))?;
    scene.validate().map_err(|error| format!("frame {frame}: {error}"))?;
    if driver.inspectors().names().is_empty() {
        return Err(format!("frame {frame}: rejected capture without authoritative probe fields"));
    }
    let authority = AuthoritativeSnapshot::capture(frame, driver.runtime().counters().steps_committed, driver.snapshot_fields());
    let rendered = renderer.render(&scene).map_err(|error| format!("frame {frame}: {error}"))?;
    let authority_after = AuthoritativeSnapshot::capture(frame, driver.runtime().counters().steps_committed, driver.snapshot_fields());
    if authority_after.digest != authority.digest
        || authority_after.frame != authority.frame
        || authority_after.committed_step != authority.committed_step
    {
        return Err(format!("frame {frame}: rejected capture: authoritative state changed during rendering"));
    }
    if rendered.width != scene.view.width || rendered.height != scene.view.height {
        return Err(format!(
            "frame {frame}: rejected size mismatch: readback {}x{}, scene {}x{}",
            rendered.width, rendered.height, scene.view.width, scene.view.height
        ));
    }
    let expected_device = renderer.device_identity();
    if expected_device.is_empty() || rendered.device.is_empty() || rendered.device != expected_device {
        return Err(format!("frame {frame}: rejected device identity: frame `{}`, renderer `{}`", rendered.device, expected_device));
    }
    if rendered.submit_seq == 0 || rendered.readback_seq != rendered.submit_seq {
        return Err(format!(
            "frame {frame}: rejected readback trace: submit_seq {}, readback_seq {}",
            rendered.submit_seq, rendered.readback_seq
        ));
    }
    if *last_readback > 0 && rendered.submit_seq != *last_readback + 1 {
        return Err(format!("frame {frame}: rejected stale frame: submit_seq {} after readback {}", rendered.submit_seq, *last_readback));
    }
    let total_pixels = scene.pixel_count().map_err(|error| format!("frame {frame}: {error}"))?;
    if rendered.color.len() != total_pixels * 4 || rendered.object_ids.len() != total_pixels || rendered.depth.len() != total_pixels {
        return Err(format!("frame {frame}: rejected readback target length mismatch"));
    }
    let visible_pixels = rendered.visible_pixel_count();
    let opaque_black_pixels = rendered.opaque_black_pixel_count();
    if visible_pixels == 0 {
        return Err(format!("frame {frame}: rejected blank frame: all {total_pixels} pixels are transparent"));
    }
    if opaque_black_pixels == total_pixels {
        return Err(format!("frame {frame}: rejected blank frame: all {total_pixels} pixels are opaque black"));
    }
    let visible_ids = scene.visible_object_ids();
    if let Some(unknown) = rendered.object_ids.iter().copied().find(|id| *id != 0 && !visible_ids.contains(id)) {
        return Err(format!("frame {frame}: rejected object id {unknown}: not a visible instance of the scene"));
    }
    let identified_pixels = rendered.identified_pixel_count();
    if identified_pixels == 0 {
        return Err(format!("frame {frame}: rejected blank frame: no object id pixels"));
    }
    let mut depth_min = f32::INFINITY;
    let mut depth_max = f32::NEG_INFINITY;
    let mut depth_covered_pixels = 0usize;
    for depth in &rendered.depth {
        if !depth.is_finite() || !(0.0..=1.0).contains(depth) {
            return Err(format!("frame {frame}: rejected invalid depth value {depth}"));
        }
        depth_min = depth_min.min(*depth);
        depth_max = depth_max.max(*depth);
        if *depth < 1.0 {
            depth_covered_pixels += 1;
        }
    }
    if depth_covered_pixels != identified_pixels {
        return Err(format!(
            "frame {frame}: rejected depth/id mismatch: {depth_covered_pixels} depth-covered pixels, {identified_pixels} object-id pixels"
        ));
    }
    *last_readback = rendered.readback_seq;
    let png_path = if let Some(dir) = png_dir {
        let path = dir.join(format!("frame-{frame:04}.png"));
        rendered.write_png(&path).map_err(|error| format!("frame {frame}: {error}"))?;
        Some(path)
    }
    else {
        None
    };
    Ok(Scene3dRecord {
        frame,
        committed_step: authority.committed_step,
        backend: renderer.backend_name(),
        device: rendered.device.clone(),
        submit_seq: rendered.submit_seq,
        readback_seq: rendered.readback_seq,
        width: rendered.width,
        height: rendered.height,
        color_digest: rendered.color_digest(),
        object_id_digest: rendered.object_id_digest(),
        depth_digest: rendered.depth_digest(),
        visible_pixels,
        opaque_black_pixels,
        identified_pixels,
        depth_covered_pixels,
        depth_min,
        depth_max,
        draw_calls: rendered.draw_calls,
        instances: rendered.instances,
        triangles: rendered.triangles,
        authority,
        png_path,
    })
}

fn finite_json(value: f32) -> String {
    if value.is_finite() { format!("{value}") } else { "null".to_string() }
}
