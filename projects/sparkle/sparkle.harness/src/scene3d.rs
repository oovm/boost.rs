//! 正式三维离屏场景：统一 `Scenario` 的三维观察、GPU 提交身份、颜色/对象 ID/深度证据
//! 以及权威世界状态与截图的对应关系。
//!
//! 与 [`crate::offscreen3d`] 的设备探针不同，本模块的场景是几何/材质/实例/视图的正式
//! 合同，Windows 默认后端映射到 `hardware-backend-dx12` 的 `ResidentScene`（与二维离屏
//! 使用同一条常驻场景渲染、批处理、深度测试与目标读回链路）。每帧的捕获记录同时保存
//! 设备身份、提交/读回序号、颜色/对象 ID/深度三个目标摘要与渲染前后的权威快照；任何
//! 一项缺失、陈旧或不一致都会把运行标为失败，绝不把探针或空场景当作通过。

use std::path::{Path, PathBuf};

use sparkle_runtime::{Advance, RuntimeError};

use crate::{
    driver::HeadlessDriver,
    json,
    observe::AuthoritativeSnapshot,
    offscreen::{OffscreenError, OffscreenStatus},
    scenario::{FramePlan, HarnessError, Need, Scenario, TestMode},
};

/// 正式三维场景中的一份几何：顶点位置、可选纹理坐标与三角索引。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3dGeometry {
    /// 几何标识；场景内唯一，实例按此引用。
    pub id: u64,
    /// 局部空间顶点位置。
    pub positions: Vec<[f32; 3]>,
    /// 每顶点纹理坐标；为空时所有顶点取 `(0, 0)`，否则长度必须与 `positions` 相同。
    pub uvs: Vec<[f32; 2]>,
    /// 每顶点线性 RGBA 颜色；为空时所有顶点取不透明白色，否则长度必须与 `positions` 相同。
    pub colors: Vec<[f32; 4]>,
    /// 每顶点 Lightmap 纹理坐标；为空时所有顶点取 `(0, 0)`，否则长度必须与 `positions` 相同。
    pub lightmap_uvs: Vec<[f32; 2]>,
    /// 三角列表索引，长度非零且为 3 的倍数。
    pub indices: Vec<u32>,
}

/// 正式三维场景中的一张 RGBA8 纹理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scene3dTexture {
    /// 宽度（纹素），必须大于 0。
    pub width: u32,
    /// 高度（纹素），必须大于 0。
    pub height: u32,
    /// 紧致行主序 RGBA8，自左上角起，长度 `width * height * 4`。
    pub rgba: Vec<u8>,
}

/// 正式三维场景中的一份材质：直通 RGBA 着色，可叠加纹理采样与 alpha cutoff。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3dMaterial {
    /// 材质标识；场景内唯一，实例按此引用。
    pub id: u64,
    /// 直通 RGBA，每项在 `0..=1`。
    pub rgba: [f32; 4],
    /// 可选 RGBA8 纹理，与 `rgba` 相乘并采用重复线性寻址。
    pub texture: Option<Scene3dTexture>,
    /// 可选 RGBA8 光照图，按 `lightmap_uvs` 采样后乘入 RGB；缺省为白色。
    pub lightmap: Option<Scene3dTexture>,
    /// 可选 alpha cutoff（`0..=1`）：小于该值的片元被丢弃。
    pub alpha_cutoff: Option<f32>,
}

/// 正式三维场景中的一个实例。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3dInstance {
    /// 对象标识，写入对象 ID 目标；`0` 保留给清屏，必须 `>= 1` 且场景内唯一。
    pub object_id: u32,
    /// 引用的几何标识。
    pub geometry: u64,
    /// 引用的材质标识。
    pub material: u64,
    /// 世界矩阵，行向量约定（平移在第 4 行）。
    pub transform: [[f32; 4]; 4],
    /// 是否参与本视图绘制；隐藏实例不写入对象 ID 目标。
    pub visible: bool,
}

/// 正式三维场景的观察视图：尺寸、清屏色与视图投影矩阵。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3dView {
    /// 目标宽度（像素），必须大于 0。
    pub width: u32,
    /// 目标高度（像素），必须大于 0。
    pub height: u32,
    /// 清屏色（直通 RGBA，每项在 `0..=1`）。
    pub clear_color: [f32; 4],
    /// 视图投影矩阵，行向量约定：`vector * matrix`。
    pub view_projection: [[f32; 4]; 4],
}

/// 一个正式三维离屏场景：视图、几何表、材质表与实例表。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3d {
    /// 观察视图。
    pub view: Scene3dView,
    /// 几何表，不能为空。
    pub geometries: Vec<Scene3dGeometry>,
    /// 材质表，不能为空。
    pub materials: Vec<Scene3dMaterial>,
    /// 实例表，不能为空且至少一个可见实例。
    pub instances: Vec<Scene3dInstance>,
}

impl Scene3d {
    /// 构造并校验正式三维场景。
    pub fn new(
        view: Scene3dView,
        geometries: Vec<Scene3dGeometry>,
        materials: Vec<Scene3dMaterial>,
        instances: Vec<Scene3dInstance>,
    ) -> Result<Self, OffscreenError> {
        let scene = Self { view, geometries, materials, instances };
        scene.validate()?;
        Ok(scene)
    }

    /// 校验视图尺寸、矩阵、几何/材质/实例引用与数值有限性。
    pub fn validate(&self) -> Result<(), OffscreenError> {
        if self.view.width == 0 || self.view.height == 0 {
            return Err(OffscreenError::InvalidSize { width: self.view.width, height: self.view.height });
        }
        self.pixel_count()?;
        if self.view.clear_color.iter().any(|value| !value.is_finite() || !(0.0..=1.0).contains(value)) {
            return Err(OffscreenError::InvalidScene("clear color must be finite RGBA in 0..=1".to_string()));
        }
        if has_non_finite_matrix(&self.view.view_projection) {
            return Err(OffscreenError::InvalidScene("view_projection contains non-finite values".to_string()));
        }
        if self.geometries.is_empty() {
            return Err(OffscreenError::InvalidScene("3d scene needs at least one geometry".to_string()));
        }
        let mut geometry_ids = std::collections::BTreeSet::new();
        for geometry in &self.geometries {
            if !geometry_ids.insert(geometry.id) {
                return Err(OffscreenError::InvalidScene(format!("geometry {} defined twice", geometry.id)));
            }
            if geometry.positions.is_empty() || geometry.indices.is_empty() {
                return Err(OffscreenError::InvalidScene(format!("geometry {} needs positions and triangle indices", geometry.id)));
            }
            if geometry.indices.len() % 3 != 0 {
                return Err(OffscreenError::InvalidScene(format!(
                    "geometry {} index count must be a multiple of 3, got {}",
                    geometry.id,
                    geometry.indices.len()
                )));
            }
            if let Some(index) = geometry.indices.iter().find(|index| **index as usize >= geometry.positions.len()) {
                return Err(OffscreenError::InvalidScene(format!(
                    "geometry {} index {index} is outside {} vertices",
                    geometry.id,
                    geometry.positions.len()
                )));
            }
            if geometry.positions.iter().any(|position| position.iter().any(|value| !value.is_finite())) {
                return Err(OffscreenError::InvalidScene(format!("geometry {} contains non-finite positions", geometry.id)));
            }
            if !geometry.uvs.is_empty() && geometry.uvs.len() != geometry.positions.len() {
                return Err(OffscreenError::InvalidScene(format!(
                    "geometry {} has {} uvs for {} positions",
                    geometry.id,
                    geometry.uvs.len(),
                    geometry.positions.len()
                )));
            }
            if geometry.uvs.iter().flatten().any(|value| !value.is_finite()) {
                return Err(OffscreenError::InvalidScene(format!("geometry {} contains non-finite uvs", geometry.id)));
            }
            if !geometry.colors.is_empty() && geometry.colors.len() != geometry.positions.len() {
                return Err(OffscreenError::InvalidScene(format!(
                    "geometry {} has {} colors for {} positions",
                    geometry.id,
                    geometry.colors.len(),
                    geometry.positions.len()
                )));
            }
            if geometry.colors.iter().flatten().any(|value| !value.is_finite() || !(0.0..=1.0).contains(value)) {
                return Err(OffscreenError::InvalidScene(format!("geometry {} colors must be finite in 0..=1", geometry.id)));
            }
            if !geometry.lightmap_uvs.is_empty() && geometry.lightmap_uvs.len() != geometry.positions.len() {
                return Err(OffscreenError::InvalidScene(format!(
                    "geometry {} has {} lightmap uvs for {} positions",
                    geometry.id,
                    geometry.lightmap_uvs.len(),
                    geometry.positions.len()
                )));
            }
            if geometry.lightmap_uvs.iter().flatten().any(|value| !value.is_finite()) {
                return Err(OffscreenError::InvalidScene(format!("geometry {} contains non-finite lightmap uvs", geometry.id)));
            }
        }
        if self.materials.is_empty() {
            return Err(OffscreenError::InvalidScene("3d scene needs at least one material".to_string()));
        }
        let mut material_ids = std::collections::BTreeSet::new();
        for material in &self.materials {
            if !material_ids.insert(material.id) {
                return Err(OffscreenError::InvalidScene(format!("material {} defined twice", material.id)));
            }
            if material.rgba.iter().any(|value| !value.is_finite() || !(0.0..=1.0).contains(value)) {
                return Err(OffscreenError::InvalidScene(format!("material {} must be finite RGBA in 0..=1", material.id)));
            }
            if let Some(cutoff) = material.alpha_cutoff {
                if !cutoff.is_finite() || !(0.0..=1.0).contains(&cutoff) {
                    return Err(OffscreenError::InvalidScene(format!("material {} alpha cutoff must be finite in 0..=1", material.id)));
                }
            }
            if let Some(texture) = &material.texture {
                if texture.width == 0 || texture.height == 0 {
                    return Err(OffscreenError::InvalidScene(format!(
                        "material {} texture must be non-empty, got {}x{}",
                        material.id, texture.width, texture.height
                    )));
                }
                if texture.width > 16384 || texture.height > 16384 {
                    return Err(OffscreenError::InvalidScene(format!(
                        "material {} texture {}x{} exceeds 16384",
                        material.id, texture.width, texture.height
                    )));
                }
                let expected = (texture.width as usize)
                    .checked_mul(texture.height as usize)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .ok_or_else(|| OffscreenError::InvalidScene(format!("material {} texture size overflow", material.id)))?;
                if texture.rgba.len() != expected {
                    return Err(OffscreenError::InvalidScene(format!(
                        "material {} texture needs {expected} bytes for {}x{}, got {}",
                        material.id,
                        texture.width,
                        texture.height,
                        texture.rgba.len()
                    )));
                }
            }
        }
        if self.instances.is_empty() {
            return Err(OffscreenError::InvalidScene("3d scene needs at least one instance".to_string()));
        }
        let mut object_ids = std::collections::BTreeSet::new();
        let mut has_visible = false;
        for instance in &self.instances {
            if instance.object_id == 0 {
                return Err(OffscreenError::InvalidScene("instance object_id 0 is reserved for clear".to_string()));
            }
            if !object_ids.insert(instance.object_id) {
                return Err(OffscreenError::InvalidScene(format!("instance object_id {} defined twice", instance.object_id)));
            }
            if !geometry_ids.contains(&instance.geometry) {
                return Err(OffscreenError::InvalidScene(format!(
                    "instance {} references missing geometry {}",
                    instance.object_id, instance.geometry
                )));
            }
            if !material_ids.contains(&instance.material) {
                return Err(OffscreenError::InvalidScene(format!(
                    "instance {} references missing material {}",
                    instance.object_id, instance.material
                )));
            }
            if has_non_finite_matrix(&instance.transform) {
                return Err(OffscreenError::InvalidScene(format!("instance {} transform contains non-finite values", instance.object_id)));
            }
            has_visible |= instance.visible;
        }
        if !has_visible {
            return Err(OffscreenError::InvalidScene("3d scene needs at least one visible instance".to_string()));
        }
        Ok(())
    }

    /// 目标像素数。
    pub fn pixel_count(&self) -> Result<usize, OffscreenError> {
        let pixels = self
            .view
            .width
            .checked_mul(self.view.height)
            .and_then(|count| usize::try_from(count).ok())
            .ok_or_else(|| OffscreenError::InvalidScene("target size overflow".to_string()))?;
        if pixels.checked_mul(4).and_then(|bytes| bytes.checked_mul(std::mem::size_of::<u32>())).is_none() {
            return Err(OffscreenError::InvalidScene("target byte size overflow".to_string()));
        }
        Ok(pixels)
    }

    /// 本场景可见实例的对象标识集合（用于核对读回的对象 ID）。
    pub fn visible_object_ids(&self) -> std::collections::BTreeSet<u32> {
        self.instances.iter().filter(|instance| instance.visible).map(|instance| instance.object_id).collect()
    }
}

/// 一帧正式三维离屏读回：颜色、对象 ID、深度与 GPU 提交/读回轨迹。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3dFrame {
    /// 目标宽度。
    pub width: u32,
    /// 目标高度。
    pub height: u32,
    /// RGBA8 颜色目标，紧致行主序，长度 `width * height * 4`。
    pub color: Vec<u8>,
    /// `R32_UINT` 对象 ID 目标，紧致行主序，长度 `width * height`；`0` 为清屏。
    pub object_ids: Vec<u32>,
    /// `D32_FLOAT` 深度目标，紧致行主序，长度 `width * height`；`1.0` 为清屏/远平面。
    pub depth: Vec<f32>,
    /// 产生该帧的 GPU 设备身份。
    pub device: String,
    /// GPU 提交序号；每次实际提交递增。
    pub submit_seq: u64,
    /// 读回序号；成功读回并与提交序号配对后递增。
    pub readback_seq: u64,
    /// 该帧实际发出的绘制调用数。
    pub draw_calls: u32,
    /// 该帧实际绘制的实例数。
    pub instances: u32,
    /// 该帧提交的三角形数。
    pub triangles: u32,
}

impl Scene3dFrame {
    /// 构造并校验三目标长度。
    pub fn new(width: u32, height: u32, color: Vec<u8>, object_ids: Vec<u32>, depth: Vec<f32>) -> Result<Self, OffscreenError> {
        if width == 0 || height == 0 {
            return Err(OffscreenError::InvalidSize { width, height });
        }
        let pixels =
            (width as usize).checked_mul(height as usize).ok_or_else(|| OffscreenError::InvalidScene("frame size overflow".to_string()))?;
        let expected_color = pixels.checked_mul(4).ok_or_else(|| OffscreenError::InvalidScene("frame size overflow".to_string()))?;
        if color.len() != expected_color {
            return Err(OffscreenError::SizeMismatch { expected: expected_color, actual: color.len() });
        }
        if object_ids.len() != pixels {
            return Err(OffscreenError::FrameRejected(format!(
                "object id target length mismatch: expected {pixels}, got {}",
                object_ids.len()
            )));
        }
        if depth.len() != pixels {
            return Err(OffscreenError::FrameRejected(format!("depth target length mismatch: expected {pixels}, got {}", depth.len())));
        }
        Ok(Self {
            width,
            height,
            color,
            object_ids,
            depth,
            device: String::new(),
            submit_seq: 0,
            readback_seq: 0,
            draw_calls: 0,
            instances: 0,
            triangles: 0,
        })
    }

    /// 绑定设备身份与提交/读回序号。
    pub fn with_trace(mut self, device: impl Into<String>, submit_seq: u64, readback_seq: u64) -> Self {
        self.device = device.into();
        self.submit_seq = submit_seq;
        self.readback_seq = readback_seq;
        self
    }

    /// 绑定绘制统计。
    pub fn with_stats(mut self, draw_calls: u32, instances: u32, triangles: u32) -> Self {
        self.draw_calls = draw_calls;
        self.instances = instances;
        self.triangles = triangles;
        self
    }

    /// 读取指定像素颜色；越界返回 `None`。
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let offset = ((y as usize) * (self.width as usize) + x as usize) * 4;
        let bytes = self.color.get(offset..offset + 4)?;
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    /// 读取指定像素的原始对象 ID；越界返回 `None`，`0` 表示清屏。
    pub fn object_id(&self, x: u32, y: u32) -> Option<u32> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.object_ids.get((y as usize) * (self.width as usize) + x as usize).copied()
    }

    /// 读取指定像素的深度值；越界返回 `None`，`1.0` 表示清屏/远平面。
    pub fn depth_at(&self, x: u32, y: u32) -> Option<f32> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.depth.get((y as usize) * (self.width as usize) + x as usize).copied()
    }

    /// 非全透明像素数量。
    pub fn visible_pixel_count(&self) -> usize {
        self.color.chunks_exact(4).filter(|pixel| pixel[3] != 0).count()
    }

    /// 全黑（RGB 为零且 alpha 非零）像素数量。
    pub fn opaque_black_pixel_count(&self) -> usize {
        self.color.chunks_exact(4).filter(|pixel| pixel[3] != 0 && pixel[0] == 0 && pixel[1] == 0 && pixel[2] == 0).count()
    }

    /// 对象 ID 非零的像素数量。
    pub fn identified_pixel_count(&self) -> usize {
        self.object_ids.iter().filter(|id| **id != 0).count()
    }

    /// 颜色目标与尺寸绑定的稳定 64 位 FNV-1a 摘要。
    pub fn color_digest(&self) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for byte in self.width.to_le_bytes().into_iter().chain(self.height.to_le_bytes()).chain(self.color.iter().copied()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }

    /// 对象 ID 目标与尺寸绑定的稳定 64 位 FNV-1a 摘要。
    pub fn object_id_digest(&self) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for byte in self.width.to_le_bytes().into_iter().chain(self.height.to_le_bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        for id in &self.object_ids {
            for byte in id.to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
        }
        hash
    }

    /// 深度目标与尺寸绑定的稳定 64 位 FNV-1a 摘要。
    pub fn depth_digest(&self) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for byte in self.width.to_le_bytes().into_iter().chain(self.height.to_le_bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        for depth in &self.depth {
            for byte in depth.to_bits().to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
        }
        hash
    }

    /// 写出 PNG。
    pub fn write_png(&self, path: &Path) -> Result<(), OffscreenError> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|error| OffscreenError::Io(format!("create `{}`: {error}", parent.display())))?;
        }
        data_binary_png::write_png(path, self.width, self.height, &self.color)
            .map_err(|error| OffscreenError::Io(format!("write `{}`: {error}", path.display())))
    }
}

/// 可注入的正式三维离屏渲染后端。
pub trait Scene3dRenderer {
    /// 后端稳定名称。
    fn backend_name(&self) -> &'static str;

    /// 当前渲染设备的稳定身份；缺失时运行会被拒绝。
    fn device_identity(&self) -> &str {
        ""
    }

    /// 渲染一帧正式三维场景并同步读回颜色、对象 ID 与深度。
    fn render(&mut self, scene: &Scene3d) -> Result<Scene3dFrame, OffscreenError>;
}

#[cfg(feature = "dx12")]
/// Boost DX12 无窗口正式三维场景后端：映射到 `ResidentScene`。
pub struct Dx12Scene3dRenderer {
    backend: hardware_backend_dx12::Dx12Backend,
    device: String,
    submits: u64,
    readbacks: u64,
    #[cfg(windows)]
    swapchain: Option<hardware_backend_dx12::Dx12Swapchain>,
}

#[cfg(feature = "dx12")]
impl Dx12Scene3dRenderer {
    /// 创建设备；不创建窗口或交换链。
    pub fn new() -> Result<Self, OffscreenError> {
        match hardware_backend_dx12::Dx12Backend::new() {
            Ok(backend) => {
                let device = backend.adapter_info().name.clone();
                let device = if device.is_empty() { "dx12-adapter".to_string() } else { device };
                Ok(Self { backend, device, submits: 0, readbacks: 0, #[cfg(windows)] swapchain: None })
            }
            Err(error) => Err(OffscreenError::NoAdapter(error.to_string())),
        }
    }

    /// 打开设备时记录的 DXGI 适配器描述。
    pub fn adapter_info(&self) -> &hardware_backend_dx12::AdapterInfo {
        self.backend.adapter_info()
    }

    /// 将后续每帧渲染结果通过原生 DXGI 交换链呈现到 `hwnd`。窗口客户区必须与
    /// 场景视图同尺寸且宽高非零。
    #[cfg(windows)]
    pub fn attach_swapchain(&mut self, hwnd: isize, width: u32, height: u32) -> Result<(), OffscreenError> {
        let swapchain = self.backend.create_swapchain(hwnd, width, height).map_err(|error| OffscreenError::Device(error.to_string()))?;
        self.swapchain = Some(swapchain);
        Ok(())
    }

    /// 是否已挂接原生交换链。
    #[cfg(windows)]
    pub fn has_swapchain(&self) -> bool {
        self.swapchain.is_some()
    }

    /// 截至目前的整帧颜色/对象 ID/深度读回次数。
    pub fn readback_count(&self) -> u64 {
        self.readbacks
    }

    /// 构建常驻场景、渲染一帧并在已挂接交换链上呈现；不执行整帧 CPU 读回。
    #[cfg(windows)]
    pub fn present_scene(&mut self, scene: &Scene3d) -> Result<Scene3dPresented, OffscreenError> {
        if self.swapchain.is_none() {
            return Err(OffscreenError::Device("present_scene requires attach_swapchain".into()));
        }
        let (resident, submit_seq, stats) = self.render_resident(scene)?;
        drop(resident);
        Ok(Scene3dPresented {
            width: scene.view.width,
            height: scene.view.height,
            submit_seq,
            readback_seq: self.readbacks,
            draw_calls: stats.draw_calls,
            instances: stats.instances,
            triangles: stats.triangles,
        })
    }

    /// Converts the public scene contract into a resident GPU scene, renders it
    /// once and presents it when a swap chain is attached.
    fn render_resident(
        &mut self,
        scene: &Scene3d,
    ) -> Result<(hardware_backend_dx12::ResidentScene, u64, hardware_backend_dx12::ViewFrameStats), OffscreenError> {
        use hardware_backend_dx12::{
            ResidentInstance, ResidentSceneDesc, ResidentViewDesc, SceneGeometry, SceneMaterial, SceneTexture, ViewVisibility,
        };

        scene.validate()?;
        self.submits += 1;
        let submit_seq = self.submits;
        let view_id = "scene3d";
        let geometries = scene
            .geometries
            .iter()
            .map(|geometry| SceneGeometry {
                id: geometry.id,
                positions: geometry.positions.clone(),
                uvs: geometry.uvs.clone(),
                colors: geometry.colors.clone(),
                lightmap_uvs: geometry.lightmap_uvs.clone(),
                indices: geometry.indices.clone(),
            })
            .collect();
        let materials = scene
            .materials
            .iter()
            .map(|material| SceneMaterial {
                id: material.id,
                rgba: material.rgba,
                texture: material.texture.as_ref().map(|texture| SceneTexture {
                    width: texture.width,
                    height: texture.height,
                    rgba: texture.rgba.clone(),
                }),
                lightmap: material.lightmap.as_ref().map(|texture| SceneTexture {
                    width: texture.width,
                    height: texture.height,
                    rgba: texture.rgba.clone(),
                }),
                alpha_cutoff: material.alpha_cutoff,
            })
            .collect();
        let desc = ResidentSceneDesc { geometries, materials, shadow_size: 64 };
        let view = ResidentViewDesc {
            id: view_id.to_string(),
            width: scene.view.width,
            height: scene.view.height,
            view_projection: scene.view.view_projection,
        };
        let mut resident = self.backend.resident_scene(&desc).map_err(|error| OffscreenError::Device(error.to_string()))?;
        for instance in &scene.instances {
            resident
                .add_instance(&ResidentInstance {
                    object: instance.object_id,
                    geometry: instance.geometry,
                    material: instance.material,
                    transform: instance.transform,
                })
                .map_err(|error| OffscreenError::Device(error.to_string()))?;
        }
        resident.define_view(&view).map_err(|error| OffscreenError::Device(error.to_string()))?;
        if scene.view.clear_color != [0.0, 0.0, 0.0, 0.0] {
            resident.set_view_clear_color(view_id, scene.view.clear_color).map_err(|error| OffscreenError::Device(error.to_string()))?;
        }
        let visible: Vec<ViewVisibility> = scene
            .instances
            .iter()
            .filter(|instance| instance.visible)
            .map(|instance| ViewVisibility { object: instance.object_id, lod: 0 })
            .collect();
        resident.set_visibility(view_id, &visible).map_err(|error| OffscreenError::Device(error.to_string()))?;
        let stats = resident.render(view_id).map_err(|error| OffscreenError::Device(error.to_string()))?;
        #[cfg(windows)]
        if let Some(swapchain) = self.swapchain.as_mut() {
            resident.present(view_id, swapchain).map_err(|error| OffscreenError::Device(error.to_string()))?;
        }
        Ok((resident, submit_seq, stats))
    }
}

/// 原生交换链呈现一帧的统计；不包含任何整帧 CPU 读回像素。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3dPresented {
    /// 目标宽度。
    pub width: u32,
    /// 目标高度。
    pub height: u32,
    /// GPU 提交序号。
    pub submit_seq: u64,
    /// 当前整帧读回序号；呈现路径不递增它。
    pub readback_seq: u64,
    /// 绘制调用数。
    pub draw_calls: u32,
    /// 可见实例数。
    pub instances: u32,
    /// 三角形数。
    pub triangles: u32,
}

#[cfg(feature = "dx12")]
impl Scene3dRenderer for Dx12Scene3dRenderer {
    fn backend_name(&self) -> &'static str {
        "hardware-backend-dx12"
    }

    fn device_identity(&self) -> &str {
        &self.device
    }

    fn render(&mut self, scene: &Scene3d) -> Result<Scene3dFrame, OffscreenError> {
        let (mut resident, submit_seq, stats) = self.render_resident(scene)?;
        let evidence = resident.read_evidence("scene3d").map_err(|error| OffscreenError::Readback(error.to_string()))?;
        if evidence.width != scene.view.width || evidence.height != scene.view.height {
            let expected = scene.view.width as usize * scene.view.height as usize * 4;
            return Err(OffscreenError::SizeMismatch { expected, actual: evidence.color.len() });
        }
        let mut frame = Scene3dFrame::new(evidence.width, evidence.height, evidence.color, evidence.object_ids, evidence.depth)?
            .with_trace(self.device.clone(), submit_seq, 0)
            .with_stats(stats.draw_calls, stats.instances, stats.triangles);
        self.readbacks += 1;
        frame.readback_seq = self.readbacks;
        Ok(frame)
    }
}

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

/// 默认正式三维渲染器工厂；无可用 GPU 时返回 [`OffscreenError::NoAdapter`]。
#[cfg(feature = "dx12")]
pub fn default_scene3d_renderer() -> Result<Box<dyn Scene3dRenderer>, OffscreenError> {
    Ok(Box::new(Dx12Scene3dRenderer::new()?))
}

fn has_non_finite_matrix(matrix: &[[f32; 4]; 4]) -> bool {
    matrix.iter().flat_map(|row| row.iter()).any(|value| !value.is_finite())
}

fn finite_json(value: f32) -> String {
    if value.is_finite() { format!("{value}") } else { "null".to_string() }
}
