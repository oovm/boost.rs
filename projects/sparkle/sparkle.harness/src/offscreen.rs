//! 无窗口离屏 GPU 渲染与像素读回。
//!
//! 本模块不创建窗口、不创建事件循环、不提交到屏幕。渲染由可注入的
//! [`OffscreenRenderer`] 完成；Windows 默认后端使用 Boost 的 DX12 离屏管线
//! （`hardware-backend-dx12`），直接返回紧致排列的 RGBA8 像素。

use std::fmt;
use std::path::{Path, PathBuf};

use sparkle_runtime::{Advance, RuntimeError};

use crate::driver::HeadlessDriver;
use crate::scenario::{FramePlan, HarnessError, Need, Scenario, TestMode};

/// 离屏渲染顶点：像素坐标（左上原点）与 straight RGBA 颜色。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OffscreenVertex {
    /// 像素坐标（左上原点）。
    pub position: [f32; 2],
    /// straight RGBA，范围 0..=1。
    pub color: [f32; 4],
}

impl OffscreenVertex {
    /// 构造一个顶点。
    pub const fn new(position: [f32; 2], color: [f32; 4]) -> Self {
        Self { position, color }
    }
}

/// 一帧离屏场景：目标尺寸与三角形列表。
#[derive(Debug, Clone, PartialEq)]
pub struct OffscreenScene {
    /// 目标宽度（像素），必须大于 0。
    pub width: u32,
    /// 目标高度（像素），必须大于 0。
    pub height: u32,
    /// 三角形顶点列表，长度必须非零且为 3 的倍数。
    pub vertices: Vec<OffscreenVertex>,
}

impl OffscreenScene {
    /// 构造并校验场景。
    pub fn new(width: u32, height: u32, vertices: Vec<OffscreenVertex>) -> Result<Self, OffscreenError> {
        let scene = Self { width, height, vertices };
        scene.validate()?;
        Ok(scene)
    }

    /// 校验尺寸、顶点数量与数值有限性。
    pub fn validate(&self) -> Result<(), OffscreenError> {
        if self.width == 0 || self.height == 0 {
            return Err(OffscreenError::InvalidSize { width: self.width, height: self.height });
        }
        if self.vertices.is_empty() || self.vertices.len() % 3 != 0 {
            return Err(OffscreenError::InvalidScene(format!(
                "vertex count must be a non-zero multiple of 3, got {}",
                self.vertices.len()
            )));
        }
        if self.vertices.iter().any(|v| v.position.iter().any(|n| !n.is_finite()) || v.color.iter().any(|n| !n.is_finite())) {
            return Err(OffscreenError::InvalidScene("vertices contain non-finite values".to_string()));
        }
        self.width
            .checked_mul(self.height)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| OffscreenError::InvalidScene("target size overflow".to_string()))?;
        Ok(())
    }

    /// 期望的紧致 RGBA8 读回字节数。
    pub fn expected_bytes(&self) -> Result<usize, OffscreenError> {
        self.validate()?;
        self.width
            .checked_mul(self.height)
            .and_then(|n| n.checked_mul(4))
            .map(|n| n as usize)
            .ok_or_else(|| OffscreenError::InvalidScene("target size overflow".to_string()))
    }
}

/// 离屏渲染失败分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OffscreenError {
    /// 当前设备没有可用的硬件适配器。
    NoAdapter(String),
    /// 目标尺寸为零或溢出。
    InvalidSize {
        /// 请求宽度。
        width: u32,
        /// 请求高度。
        height: u32,
    },
    /// 场景内容非法。
    InvalidScene(String),
    /// 设备或提交流程失败。
    Device(String),
    /// 读回失败或超时。
    Readback(String),
    /// 读回字节数与目标尺寸不一致。
    SizeMismatch {
        /// 期望字节数。
        expected: usize,
        /// 实际字节数。
        actual: usize,
    },
    /// 等待 GPU 读回超时。
    Timeout(String),
    /// PNG 写出失败。
    Io(String),
}

impl fmt::Display for OffscreenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter(reason) => write!(f, "offscreen gpu unavailable: {reason}"),
            Self::InvalidSize { width, height } => write!(f, "invalid offscreen size {width}x{height}"),
            Self::InvalidScene(reason) => write!(f, "invalid offscreen scene: {reason}"),
            Self::Device(reason) => write!(f, "offscreen device error: {reason}"),
            Self::Readback(reason) => write!(f, "offscreen readback error: {reason}"),
            Self::SizeMismatch { expected, actual } => write!(f, "offscreen readback size mismatch: expected {expected}, got {actual}"),
            Self::Timeout(reason) => write!(f, "offscreen readback timeout: {reason}"),
            Self::Io(reason) => write!(f, "offscreen artifact io error: {reason}"),
        }
    }
}

impl std::error::Error for OffscreenError {}

/// 一帧真实 GPU 读回的 RGBA8 像素。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffscreenFrame {
    /// 目标宽度。
    pub width: u32,
    /// 目标高度。
    pub height: u32,
    /// 紧致排列的 RGBA8 像素，长度为 `width * height * 4`。
    pub pixels: Vec<u8>,
}

impl OffscreenFrame {
    /// 构造并校验读回帧。
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, OffscreenError> {
        if width == 0 || height == 0 {
            return Err(OffscreenError::InvalidSize { width, height });
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| OffscreenError::InvalidScene("frame size overflow".to_string()))?;
        if pixels.len() != expected {
            return Err(OffscreenError::SizeMismatch { expected, actual: pixels.len() });
        }
        Ok(Self { width, height, pixels })
    }

    /// 读取指定像素；越界返回 `None`。
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = ((y as usize) * (self.width as usize) + x as usize) * 4;
        Some([self.pixels[index], self.pixels[index + 1], self.pixels[index + 2], self.pixels[index + 3]])
    }

    /// 非全透明像素数量。
    pub fn visible_pixel_count(&self) -> usize {
        self.pixels.chunks_exact(4).filter(|p| p[3] != 0).count()
    }

    /// 全黑（RGB 为零且 alpha 非零）像素数量，用于识别意外黑图。
    pub fn opaque_black_pixel_count(&self) -> usize {
        self.pixels.chunks_exact(4).filter(|p| p[3] != 0 && p[0] == 0 && p[1] == 0 && p[2] == 0).count()
    }

    /// 与尺寸和像素内容绑定的稳定 64 位 FNV-1a 摘要。
    pub fn digest(&self) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for byte in self.width.to_le_bytes().into_iter().chain(self.height.to_le_bytes()).chain(self.pixels.iter().copied()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }

    /// 写出 PNG。
    pub fn write_png(&self, path: &Path) -> Result<(), OffscreenError> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|error| OffscreenError::Io(format!("create `{}`: {error}", parent.display())))?;
        }
        data_binary_png::write_png(path, self.width, self.height, &self.pixels)
            .map_err(|error| OffscreenError::Io(format!("write `{}`: {error}", path.display())))
    }
}

/// 可注入的离屏渲染后端。
pub trait OffscreenRenderer {
    /// 后端稳定名称。
    fn backend_name(&self) -> &'static str;

    /// 渲染一帧并同步读回 RGBA8 像素。
    fn render(&mut self, scene: &OffscreenScene) -> Result<OffscreenFrame, OffscreenError>;
}

#[cfg(feature = "dx12")]
/// Boost DX12 无窗口离屏后端。
pub struct Dx12OffscreenRenderer {
    backend: hardware_backend_dx12::Dx12Backend,
}

#[cfg(feature = "dx12")]
impl Dx12OffscreenRenderer {
    /// 创建设备；不创建窗口或交换链。
    pub fn new() -> Result<Self, OffscreenError> {
        match hardware_backend_dx12::Dx12Backend::new() {
            Ok(backend) => Ok(Self { backend }),
            Err(error) => Err(OffscreenError::NoAdapter(error.to_string())),
        }
    }
}

#[cfg(feature = "dx12")]
impl OffscreenRenderer for Dx12OffscreenRenderer {
    fn backend_name(&self) -> &'static str {
        "hardware-backend-dx12"
    }

    fn render(&mut self, scene: &OffscreenScene) -> Result<OffscreenFrame, OffscreenError> {
        scene.validate()?;
        let vertices: Vec<hardware_backend_dx12::Vertex> =
            scene.vertices.iter().map(|v| hardware_backend_dx12::Vertex { position: v.position, color: v.color }).collect();
        let pixels = self
            .backend
            .draw_vertex_buffer(&vertices, scene.width, scene.height)
            .map_err(|error| OffscreenError::Readback(error.to_string()))?;
        OffscreenFrame::new(scene.width, scene.height, pixels)
    }
}

/// 一帧离屏捕获记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffscreenRecord {
    /// 视觉帧号（1 起始，等于已完成帧数）。
    pub frame: u64,
    /// 该帧完成后的已提交逻辑步数。
    pub committed_step: u64,
    /// 目标宽度。
    pub width: u32,
    /// 目标高度。
    pub height: u32,
    /// 像素摘要。
    pub digest: u64,
    /// 非全透明像素数。
    pub visible_pixels: usize,
    /// 不透明纯黑像素数（用于识别意外黑图）。
    pub opaque_black_pixels: usize,
    /// 若请求了 PNG 输出，对应路径。
    pub png_path: Option<PathBuf>,
}

/// 离屏场景执行状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OffscreenStatus {
    /// 所有帧均完成 GPU 渲染、读回与可选 PNG 写出。
    Passed,
    /// 场景或 GPU 失败；不得视为通过。
    Failed(String),
    /// 当前环境明确不支持（例如无可用 GPU），不得视为通过。
    Unsupported(String),
}

/// 一次离屏场景运行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffscreenRun {
    /// 最终状态。
    pub status: OffscreenStatus,
    /// 成功捕获的帧记录。
    pub frames: Vec<OffscreenRecord>,
    /// 已完成的视觉帧数。
    pub frames_run: u64,
    /// 已提交逻辑步数。
    pub committed_steps: u64,
    /// 实际渲染后端名称。
    pub backend: &'static str,
}

impl OffscreenRun {
    /// 是否通过。
    pub fn is_success(&self) -> bool {
        self.status == OffscreenStatus::Passed
    }
}

/// 按正式运行时相位路径执行 `Offscreen` 场景，逐帧真实 GPU 渲染并读回。
///
/// `renderer` 由调用方注入（Windows 默认可用 [`Dx12OffscreenRenderer`]）。
/// 无 GPU 时由调用方转换错误，不得把 [`OffscreenStatus::Unsupported`] 当作通过。
pub fn run_offscreen_scenario(
    scenario: &dyn Scenario,
    renderer: &mut dyn OffscreenRenderer,
    png_dir: Option<&Path>,
) -> Result<OffscreenRun, HarnessError> {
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
                    match capture_frame(scenario, renderer, png_dir, frames_run, &driver) {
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
        failure = Some("offscreen run produced no frames".to_string());
    }
    let counters = driver.runtime().counters().clone();
    let status = match failure {
        Some(message) => OffscreenStatus::Failed(message),
        None => OffscreenStatus::Passed,
    };
    Ok(OffscreenRun {
        status,
        frames,
        frames_run,
        committed_steps: counters.steps_committed,
        backend: renderer.backend_name(),
    })
}

fn capture_frame(
    scenario: &dyn Scenario,
    renderer: &mut dyn OffscreenRenderer,
    png_dir: Option<&Path>,
    frame: u64,
    driver: &HeadlessDriver,
) -> Result<OffscreenRecord, String> {
    let scene = scenario
        .offscreen_scene(frame)
        .map_err(|error| format!("frame {frame}: offscreen scene failed: {error}"))?
        .ok_or_else(|| format!("frame {frame}: scenario returned no offscreen scene"))?;
    scene.validate().map_err(|error| format!("frame {frame}: {error}"))?;
    let rendered = renderer.render(&scene).map_err(|error| format!("frame {frame}: {error}"))?;
    let png_path = if let Some(dir) = png_dir {
        let path = dir.join(format!("frame-{frame:04}.png"));
        rendered.write_png(&path).map_err(|error| format!("frame {frame}: {error}"))?;
        Some(path)
    }
    else {
        None
    };
    Ok(OffscreenRecord {
        frame,
        committed_step: driver.runtime().counters().steps_committed,
        width: rendered.width,
        height: rendered.height,
        digest: rendered.digest(),
        visible_pixels: rendered.visible_pixel_count(),
        opaque_black_pixels: rendered.opaque_black_pixel_count(),
        png_path,
    })
}

/// 默认离屏渲染器工厂；无可用 GPU 时返回 [`OffscreenError::NoAdapter`]。
#[cfg(feature = "dx12")]
pub fn default_offscreen_renderer() -> Result<Box<dyn OffscreenRenderer>, OffscreenError> {
    Ok(Box::new(Dx12OffscreenRenderer::new()?))
}