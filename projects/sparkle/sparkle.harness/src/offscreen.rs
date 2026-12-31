//! 无窗口离屏 GPU 渲染与像素读回。
//!
//! 本模块不创建窗口、不创建事件循环、不提交到屏幕。场景描述沿用 Boost 的原生
//! 2D 绘制列表（`DrawList` 的纯色四边形语义）；Windows 默认后端把场景映射为
//! `hardware-backend-dx12` 的 `ResidentScene`（几何/材质/实例/视图），走原有
//! 渲染、批处理、深度测试与颜色读回链路，不另建顶点直绘旁路。

use std::path::{Path, PathBuf};

pub use sparkle_renderer::OffscreenError;

use sparkle_runtime::{Advance, RuntimeError};

use crate::{
    driver::HeadlessDriver,
    observe::AuthoritativeSnapshot,
    scenario::{FramePlan, HarnessError, Need, Scenario, TestMode},
};

/// 一张按全幅 `0..=1` UV 采样的 RGBA8 纹理，随离屏四边形提交到 GPU。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffscreenTexture {
    /// 纹理宽度（像素），必须大于 0。
    pub width: u32,
    /// 纹理高度（像素），必须大于 0。
    pub height: u32,
    /// 左上原点紧致 RGBA8 字节，长度必须为 `width * height * 4`。
    pub rgba: Vec<u8>,
}

/// 离屏场景中的一个四边形，使用像素坐标（左上原点）。
#[derive(Debug, Clone, PartialEq)]
pub struct OffscreenQuad {
    /// 左上角 `[x, y]`（像素）。
    pub min: [f32; 2],
    /// 右下角 `[x, y]`（像素）。
    pub max: [f32; 2],
    /// straight RGBA，范围 0..=1。
    pub color: [f32; 4],
    /// 可选纹理；存在时 GPU 采样纹理并乘以 `color`，否则为纯色四边形。
    pub texture: Option<OffscreenTexture>,
    /// 归一化 UV 子区 `[u0, v0, u1, v1]`（左上原点，缺省整幅 `0..=1`）。
    pub uv: [f32; 4],
    /// 绕枢轴逆时针旋转弧度（屏幕坐标，缺省 0）。
    pub rotation_rad: f32,
    /// 旋转枢轴相对 `min` 左上角的像素偏移（缺省 `[0, 0]`）。
    pub pivot: [f32; 2],
}

impl OffscreenQuad {
    /// 构造一个纯色四边形。
    pub const fn new(min: [f32; 2], max: [f32; 2], color: [f32; 4]) -> Self {
        Self { min, max, color, texture: None, uv: [0.0, 0.0, 1.0, 1.0], rotation_rad: 0.0, pivot: [0.0, 0.0] }
    }

    /// 构造一个带纹理的四边形（全幅 UV `0..=1`）。
    pub const fn textured(min: [f32; 2], max: [f32; 2], color: [f32; 4], texture: OffscreenTexture) -> Self {
        Self { min, max, color, texture: Some(texture), uv: [0.0, 0.0, 1.0, 1.0], rotation_rad: 0.0, pivot: [0.0, 0.0] }
    }

    /// 指定纹理子区 UV（归一化，左上为 `(u0, v0)`，右下为 `(u1, v1)`）。
    pub const fn with_uv(mut self, uv: [f32; 4]) -> Self {
        self.uv = uv;
        self
    }

    /// 指定绕枢轴（相对 `min` 左上角像素）的逆时针旋转弧度。
    pub const fn with_rotation(mut self, rotation_rad: f32, pivot: [f32; 2]) -> Self {
        self.rotation_rad = rotation_rad;
        self.pivot = pivot;
        self
    }
}

/// 一帧离屏场景：目标尺寸、清屏色与按绘制顺序排列的四边形列表。
#[derive(Debug, Clone, PartialEq)]
pub struct OffscreenScene {
    /// 目标宽度（像素），必须大于 0。
    pub width: u32,
    /// 目标高度（像素），必须大于 0。
    pub height: u32,
    /// 清屏色（straight RGBA）。
    pub clear_color: [f32; 4],
    /// 四边形列表，后绘制的覆盖先绘制的。
    pub quads: Vec<OffscreenQuad>,
}

impl OffscreenScene {
    /// 构造并校验场景。
    pub fn new(width: u32, height: u32, clear_color: [f32; 4], quads: Vec<OffscreenQuad>) -> Result<Self, OffscreenError> {
        let scene = Self { width, height, clear_color, quads };
        scene.validate()?;
        Ok(scene)
    }

    /// 校验尺寸、四边形列表与数值有限性。
    pub fn validate(&self) -> Result<(), OffscreenError> {
        if self.width == 0 || self.height == 0 {
            return Err(OffscreenError::InvalidSize { width: self.width, height: self.height });
        }
        if self.clear_color.iter().any(|n| !n.is_finite()) {
            return Err(OffscreenError::InvalidScene("clear color contains non-finite values".to_string()));
        }
        if self.quads.is_empty() {
            return Err(OffscreenError::InvalidScene("scene needs at least one quad".to_string()));
        }
        for quad in &self.quads {
            if quad.min.iter().chain(quad.max.iter()).chain(quad.color.iter()).any(|n| !n.is_finite()) {
                return Err(OffscreenError::InvalidScene("quad contains non-finite values".to_string()));
            }
            if quad.max[0] <= quad.min[0] || quad.max[1] <= quad.min[1] {
                return Err(OffscreenError::InvalidScene("quad must have positive width and height".to_string()));
            }
            if !quad.uv.iter().all(|v| v.is_finite()) {
                return Err(OffscreenError::InvalidScene("quad uv must be finite".to_string()));
            }
            if !quad.rotation_rad.is_finite() || !quad.pivot.iter().all(|v| v.is_finite()) {
                return Err(OffscreenError::InvalidScene("quad rotation and pivot must be finite".to_string()));
            }
            if let Some(texture) = &quad.texture {
                if texture.width == 0 || texture.height == 0 {
                    return Err(OffscreenError::InvalidScene("texture dimensions must be positive".to_string()));
                }
                let expected = (texture.width as usize)
                    .checked_mul(texture.height as usize)
                    .and_then(|n| n.checked_mul(4))
                    .ok_or_else(|| OffscreenError::InvalidScene("texture size overflow".to_string()))?;
                if texture.rgba.len() != expected {
                    return Err(OffscreenError::InvalidScene(format!(
                        "texture RGBA length {} does not match {}x{}",
                        texture.rgba.len(),
                        texture.width,
                        texture.height
                    )));
                }
            }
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


/// 一帧真实 GPU 读回的 RGBA8 像素。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffscreenFrame {
    /// 目标宽度。
    pub width: u32,
    /// 目标高度。
    pub height: u32,
    /// 紧致排列的 RGBA8 像素，长度为 `width * height * 4`。
    pub pixels: Vec<u8>,
    /// 产生该帧的 GPU 设备身份（DXGI 适配器名）。
    pub device: String,
    /// GPU 提交序号；每次实际提交递增。
    pub submit_seq: u64,
    /// 读回序号；成功读回并与提交序号配对后递增。
    pub readback_seq: u64,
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
        Ok(Self { width, height, pixels, device: String::new(), submit_seq: 0, readback_seq: 0 })
    }

    /// 绑定设备身份与提交/读回序号。
    pub fn with_trace(mut self, device: impl Into<String>, submit_seq: u64, readback_seq: u64) -> Self {
        self.device = device.into();
        self.submit_seq = submit_seq;
        self.readback_seq = readback_seq;
        self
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

    /// 当前渲染设备的稳定身份；缺失时运行会被拒绝。
    fn device_identity(&self) -> &str {
        ""
    }

    /// 渲染一帧并同步读回 RGBA8 像素。
    fn render(&mut self, scene: &OffscreenScene) -> Result<OffscreenFrame, OffscreenError>;
}

#[cfg(feature = "dx12")]
struct CachedResident {
    resident: hardware_backend_dx12::ResidentScene,
    view_id: String,
    width: u32,
    height: u32,
    clear: [f32; 4],
    layout: Vec<OffscreenLayoutKey>,
    materials: Vec<hardware_backend_dx12::SceneMaterial>,
}

#[cfg(feature = "dx12")]
#[derive(Clone, PartialEq)]
struct OffscreenLayoutKey {
    positions: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    z: f32,
}

#[cfg(feature = "dx12")]
/// Boost DX12 无窗口离屏后端。
pub struct Dx12OffscreenRenderer {
    backend: hardware_backend_dx12::Dx12Backend,
    device: String,
    submits: u64,
    readbacks: u64,
    resident: Option<CachedResident>,
    scene_builds: u64,
    resident_reuses: u64,
    material_updates: u64,
}

#[cfg(feature = "dx12")]
impl Dx12OffscreenRenderer {
    /// 创建设备；不创建窗口或交换链。
    pub fn new() -> Result<Self, OffscreenError> {
        match hardware_backend_dx12::Dx12Backend::new() {
            Ok(backend) => {
                let device = backend.adapter_info().name.clone();
                let device = if device.is_empty() { "dx12-adapter".to_string() } else { device };
                Ok(Self {
                    backend,
                    device,
                    submits: 0,
                    readbacks: 0,
                    resident: None,
                    scene_builds: 0,
                    resident_reuses: 0,
                    material_updates: 0,
                })
            }
            Err(error) => Err(OffscreenError::NoAdapter(error.to_string())),
        }
    }

    /// 跨帧驻留统计：`(场景构建次数, 驻留复用次数, 局部材质更新次数)`。
    pub fn resident_stats(&self) -> (u64, u64, u64) {
        (self.scene_builds, self.resident_reuses, self.material_updates)
    }

    /// 打开设备时记录的 DXGI 适配器描述。
    pub fn adapter_info(&self) -> &hardware_backend_dx12::AdapterInfo {
        self.backend.adapter_info()
    }
}

#[cfg(feature = "dx12")]
impl OffscreenRenderer for Dx12OffscreenRenderer {
    fn backend_name(&self) -> &'static str {
        "hardware-backend-dx12"
    }

    fn device_identity(&self) -> &str {
        &self.device
    }

    fn render(&mut self, scene: &OffscreenScene) -> Result<OffscreenFrame, OffscreenError> {
        use hardware_backend_dx12::{ResidentInstance, ResidentSceneDesc, ResidentViewDesc, SceneGeometry, SceneMaterial, ViewVisibility};

        const IDENTITY: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        scene.validate()?;
        self.submits += 1;
        let submit_seq = self.submits;

        // One unit-quad geometry per draw-list quad so each command carries its
        // own normalized UV sub-rectangle; materials carry tint + optional texture.
        let count = scene.quads.len();
        let mut geometries = Vec::with_capacity(count);
        let mut materials = Vec::with_capacity(count);
        let mut instances = Vec::with_capacity(count);
        let mut visible = Vec::with_capacity(count);
        let mut layout = Vec::with_capacity(count);
        let w = scene.width as f32;
        let h = scene.height as f32;
        for (index, quad) in scene.quads.iter().enumerate() {
            let material = index as u64 + 1;
            let object = index as u32 + 1;
            let geometry = index as u64 + 1;
            let [u0, v0, u1, v1] = quad.uv;
            // 唯一方向归属点：屏幕像素坐标（y 向下）→ NDC（y 向上）。四角固定为
            // 左上、右上、右下、左下，UV 同序为 (u0,v0)、(u1,v0)、(u1,v1)、(u0,v1)，
            // 与 CPU 参考 offscreen2d.rs「左上原点、顶边 v0、底边 v1」一致。
            // 零角与旋转走同一分支，不允许在产品、上传或读回再补一次翻转。
            let cx = quad.min[0] + quad.pivot[0];
            let cy = quad.min[1] + quad.pivot[1];
            let (sin, cos) = quad.rotation_rad.sin_cos();
            let corner = |x: f32, y: f32| {
                let dx = x - cx;
                let dy = y - cy;
                // 屏幕 y 向下：逆时针旋转对应 y 分量取反。
                let rx = cx + dx * cos + dy * sin;
                let ry = cy - dx * sin + dy * cos;
                [rx / w * 2.0 - 1.0, 1.0 - ry / h * 2.0, 0.0]
            };
            let geometry_positions = vec![
                corner(quad.min[0], quad.min[1]),
                corner(quad.max[0], quad.min[1]),
                corner(quad.max[0], quad.max[1]),
                corner(quad.min[0], quad.min[1]),
                corner(quad.max[0], quad.max[1]),
                corner(quad.min[0], quad.max[1]),
            ];
            geometries.push(SceneGeometry {
                id: geometry,
                positions: geometry_positions,
                // 上传纹理原点在左上：顶边取 v0，底边取 v1。
                uvs: vec![[u0, v0], [u1, v0], [u1, v1], [u0, v0], [u1, v1], [u0, v1]],
                colors: Vec::new(),
                lightmap_uvs: Vec::new(),
                indices: vec![0, 1, 2, 3, 4, 5],
            });
            // Later draw-list quads sit closer to the camera (D3D LESS depth).
            let z = if count <= 1 { 0.5 } else { 0.9 - 0.8 * (index as f32 / (count - 1) as f32) };
            layout.push(OffscreenLayoutKey {
                positions: geometries.last().expect("geometry pushed above").positions.clone(),
                uvs: geometries.last().expect("geometry pushed above").uvs.clone(),
                indices: geometries.last().expect("geometry pushed above").indices.clone(),
                z,
            });
            let texture = quad.texture.as_ref().map(|texture| hardware_backend_dx12::SceneTexture {
                width: texture.width,
                height: texture.height,
                rgba: texture.rgba.clone(),
            });
            materials.push(SceneMaterial { id: material, rgba: quad.color, texture, lightmap: None, alpha_cutoff: None, blend: hardware_backend_dx12::SceneBlendMode::Alpha });
            instances.push(ResidentInstance {
                object,
                geometry,
                material,
                // 顶点已是最终 NDC 位置，实例矩阵只保留深度排序。
                transform: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, z, 1.0]],
            });
            visible.push(ViewVisibility { object, lod: 0 });
        }
        let desc = ResidentSceneDesc { geometries, materials: materials.clone(), shadow_size: 64 };
        let view = ResidentViewDesc { id: "offscreen".to_string(), width: scene.width, height: scene.height, view_projection: IDENTITY };
        let can_reuse = self.resident.as_ref().is_some_and(|cached| {
            cached.width == scene.width
                && cached.height == scene.height
                && cached.clear == scene.clear_color
                && cached.layout == layout
                && cached.materials.len() == materials.len()
                && cached.materials.iter().zip(materials.iter()).all(|(old, new)| {
                    old.id == new.id && old.rgba == new.rgba && old.alpha_cutoff == new.alpha_cutoff && old.blend == new.blend
                })
        });
        if can_reuse {
            let cached = self.resident.as_mut().expect("checked above");
            for (index, material) in materials.iter().enumerate() {
                if cached.materials[index] != *material {
                    cached
                        .resident
                        .update_material(material)
                        .map_err(|error| OffscreenError::Device(error.to_string()))?;
                    cached.materials[index] = material.clone();
                    self.material_updates += 1;
                }
            }
            self.resident_reuses += 1;
        } else {
            let mut resident = self.backend.resident_scene(&desc).map_err(|error| OffscreenError::Device(error.to_string()))?;
            for instance in &instances {
                resident.add_instance(instance).map_err(|error| OffscreenError::Device(error.to_string()))?;
            }
            resident.define_view(&view).map_err(|error| OffscreenError::Device(error.to_string()))?;
            if scene.clear_color != [0.0, 0.0, 0.0, 0.0] {
                resident.set_view_clear_color(&view.id, scene.clear_color).map_err(|error| OffscreenError::Device(error.to_string()))?;
            }
            resident.set_visibility(&view.id, &visible).map_err(|error| OffscreenError::Device(error.to_string()))?;
            self.scene_builds += 1;
            self.resident = Some(CachedResident {
                resident,
                view_id: view.id.clone(),
                width: scene.width,
                height: scene.height,
                clear: scene.clear_color,
                layout,
                materials,
            });
        }
        let cached = self.resident.as_mut().expect("resident created or reused above");
        cached.resident.render(&cached.view_id).map_err(|error| OffscreenError::Device(error.to_string()))?;
        let (width, height, pixels) = cached.resident.read_color(&cached.view_id).map_err(|error| OffscreenError::Readback(error.to_string()))?;
        if width != scene.width || height != scene.height {
            return Err(OffscreenError::SizeMismatch { expected: scene.width as usize * scene.height as usize * 4, actual: pixels.len() });
        }
        self.readbacks += 1;
        let readback_seq = self.readbacks;
        Ok(OffscreenFrame::new(width, height, pixels)?.with_trace(self.device.clone(), submit_seq, readback_seq))
    }
}

/// 一帧离屏捕获记录。
#[derive(Debug, Clone, PartialEq)]
pub struct OffscreenRecord {
    /// 视觉帧号（1 起始，等于已完成帧数）。
    pub frame: u64,
    /// 该帧完成后的已提交逻辑步数。
    pub committed_step: u64,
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
    /// 像素摘要。
    pub digest: u64,
    /// 非全透明像素数。
    pub visible_pixels: usize,
    /// 不透明纯黑像素数（用于识别意外黑图）。
    pub opaque_black_pixels: usize,
    /// 与该帧截图绑定的权威世界状态快照；渲染前后摘要必须一致。
    pub authority: AuthoritativeSnapshot,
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
#[derive(Debug, Clone, PartialEq)]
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
    /// 实际渲染设备身份。
    pub device: String,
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
                    match capture_frame(scenario, renderer, png_dir, frames_run, &driver, &mut last_readback) {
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
        device: renderer.device_identity().to_string(),
    })
}

fn capture_frame(
    scenario: &dyn Scenario,
    renderer: &mut dyn OffscreenRenderer,
    png_dir: Option<&Path>,
    frame: u64,
    driver: &HeadlessDriver,
    last_readback: &mut u64,
) -> Result<OffscreenRecord, String> {
    let scene = scenario
        .offscreen_scene(frame)
        .map_err(|error| format!("frame {frame}: offscreen scene failed: {error}"))?
        .ok_or_else(|| format!("frame {frame}: scenario returned no offscreen scene"))?;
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
    if rendered.width != scene.width || rendered.height != scene.height {
        return Err(format!(
            "frame {frame}: rejected size mismatch: readback {}x{}, scene {}x{}",
            rendered.width, rendered.height, scene.width, scene.height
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
    let total_pixels = (rendered.width as usize) * (rendered.height as usize);
    let visible_pixels = rendered.visible_pixel_count();
    let opaque_black_pixels = rendered.opaque_black_pixel_count();
    if visible_pixels == 0 {
        return Err(format!("frame {frame}: rejected blank frame: all {total_pixels} pixels are transparent"));
    }
    if opaque_black_pixels == total_pixels {
        return Err(format!("frame {frame}: rejected blank frame: all {total_pixels} pixels are opaque black"));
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
    Ok(OffscreenRecord {
        frame,
        committed_step: authority.committed_step,
        device: rendered.device.clone(),
        submit_seq: rendered.submit_seq,
        readback_seq: rendered.readback_seq,
        width: rendered.width,
        height: rendered.height,
        digest: rendered.digest(),
        visible_pixels,
        opaque_black_pixels,
        authority,
        png_path,
    })
}

/// 默认离屏渲染器工厂；无可用 GPU 时返回 [`OffscreenError::NoAdapter`]。
#[cfg(feature = "dx12")]
pub fn default_offscreen_renderer() -> Result<Box<dyn OffscreenRenderer>, OffscreenError> {
    Ok(Box::new(Dx12OffscreenRenderer::new()?))
}
