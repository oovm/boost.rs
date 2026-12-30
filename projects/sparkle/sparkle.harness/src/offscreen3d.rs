//! 三维无窗口离屏目标：颜色、深度测试后的对象 ID 与实例几何。
//!
//! 本模块复用硬件后端的 `probe_3d` 路径：一次带索引、带实例矩阵的绘制同时写入
//! RGBA8 颜色目标和 `R32_UINT` 对象 ID 目标，并由 `D32_FLOAT` 深度缓冲决定可见实例。
//! ID `0` 表示清屏背景，`n > 0` 对应实例下标 `n - 1`。调用方不得把该结果当成完整
//! 原版渲染；它是供产品适配层核对遮挡、读回与拾取的通用 GPU 合同。
//!
//! 本模块不创建窗口或交换链，也不在 CPU 侧重算深度结果。

use crate::offscreen::OffscreenError;

/// 三维离屏顶点：位置由调用方矩阵解释，颜色为直通 RGBA（0..=1）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OffscreenVertex3d {
    /// 顶点位置。
    pub position: [f32; 3],
    /// 直通 RGBA 颜色，每项在 0..=1。
    pub color: [f32; 4],
}

impl OffscreenVertex3d {
    /// 构造一个带颜色的三维顶点。
    pub const fn new(position: [f32; 3], color: [f32; 4]) -> Self {
        Self { position, color }
    }
}

/// 一次三维离屏绘制：颜色目标、对象 ID 目标与全部实例。
#[derive(Debug, Clone, PartialEq)]
pub struct Offscreen3dScene {
    /// 目标宽度（像素），必须大于 0。
    pub width: u32,
    /// 目标高度（像素），必须大于 0。
    pub height: u32,
    /// 视图投影矩阵，行向量约定：`vector * matrix`。
    pub view_projection: [[f32; 4]; 4],
    /// 共享顶点列表，不能为空。
    pub vertices: Vec<OffscreenVertex3d>,
    /// 三角列表索引，长度非零且为 3 的倍数。
    pub indices: Vec<u32>,
    /// 实例矩阵，行向量约定，第 4 行为平移；实例顺序决定对象 ID（下标 + 1）。
    pub instances: Vec<[[f32; 4]; 4]>,
}

impl Offscreen3dScene {
    /// 构造并校验三维离屏场景。
    pub fn new(
        width: u32,
        height: u32,
        view_projection: [[f32; 4]; 4],
        vertices: Vec<OffscreenVertex3d>,
        indices: Vec<u32>,
        instances: Vec<[[f32; 4]; 4]>,
    ) -> Result<Self, OffscreenError> {
        let scene = Self { width, height, view_projection, vertices, indices, instances };
        scene.validate()?;
        Ok(scene)
    }

    /// 校验尺寸、索引、颜色、矩阵与数值有限性。
    pub fn validate(&self) -> Result<(), OffscreenError> {
        if self.width == 0 || self.height == 0 {
            return Err(OffscreenError::InvalidSize { width: self.width, height: self.height });
        }
        self.pixel_count()?;
        if self.vertices.is_empty() || self.indices.is_empty() || self.instances.is_empty() {
            return Err(OffscreenError::InvalidScene("3d scene needs vertices, indices and at least one instance".to_string()));
        }
        if self.indices.len() % 3 != 0 {
            return Err(OffscreenError::InvalidScene(format!("index count must be a multiple of 3, got {}", self.indices.len())));
        }
        if let Some(index) = self.indices.iter().find(|index| **index as usize >= self.vertices.len()) {
            return Err(OffscreenError::InvalidScene(format!("index {index} is outside {} vertices", self.vertices.len())));
        }
        if self.vertices.iter().any(|vertex| {
            vertex.position.iter().any(|value| !value.is_finite())
                || vertex.color.iter().any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
        }) {
            return Err(OffscreenError::InvalidScene("vertices must contain finite positions and RGBA values in 0..=1".to_string()));
        }
        if has_non_finite_matrix(&self.view_projection) {
            return Err(OffscreenError::InvalidScene("view_projection contains non-finite values".to_string()));
        }
        if self.instances.iter().any(has_non_finite_matrix) {
            return Err(OffscreenError::InvalidScene("instance matrix contains non-finite values".to_string()));
        }
        Ok(())
    }

    /// 目标像素数。
    pub fn pixel_count(&self) -> Result<usize, OffscreenError> {
        let pixels = self
            .width
            .checked_mul(self.height)
            .and_then(|count| usize::try_from(count).ok())
            .ok_or_else(|| OffscreenError::InvalidScene("target size overflow".to_string()))?;
        if pixels.checked_mul(4).and_then(|bytes| bytes.checked_mul(std::mem::size_of::<u32>())).is_none() {
            return Err(OffscreenError::InvalidScene("target byte size overflow".to_string()));
        }
        Ok(pixels)
    }

    /// 期望的颜色目标字节数。
    pub fn expected_color_bytes(&self) -> Result<usize, OffscreenError> {
        self.pixel_count()?.checked_mul(4).ok_or_else(|| OffscreenError::InvalidScene("colour target size overflow".to_string()))
    }

    /// 期望的对象 ID 目标元素数。
    pub fn expected_id_count(&self) -> Result<usize, OffscreenError> {
        self.pixel_count()
    }
}

/// 一次三维离屏实际读回：颜色、对象 ID 与深度。
#[derive(Debug, Clone, PartialEq)]
pub struct Offscreen3dFrame {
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
    /// 该次绘制实际发出的绘制调用数。
    pub draw_calls: u32,
    /// 实例数。
    pub instances: u32,
    /// 三角形数。
    pub triangles: u32,
}

impl Offscreen3dFrame {
    /// 读取指定像素颜色；越界返回 `None`。
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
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

    /// 读取指定像素的原始深度值；越界返回 `None`，`1.0` 表示清屏/远平面。
    pub fn depth_at(&self, x: u32, y: u32) -> Option<f32> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.depth.get((y as usize) * (self.width as usize) + x as usize).copied()
    }

    /// 读取指定像素的可见实例下标；背景或越界返回 `None`。
    pub fn pick_instance(&self, x: u32, y: u32) -> Option<usize> {
        self.object_id(x, y).filter(|id| *id > 0).map(|id| (id - 1) as usize)
    }

    /// 颜色与对象 ID 目标中不透明像素的并集计数。
    ///
    /// 正常绘制中颜色 alpha 与 ID 覆盖应一致；返回两者计数可让测试直接断言契约。
    pub fn coverage_counts(&self) -> (usize, usize) {
        let opaque = self.color.chunks_exact(4).filter(|pixel| pixel.get(3).copied().unwrap_or(0) != 0).count();
        let identified = self.object_ids.iter().filter(|id| **id != 0).count();
        (opaque, identified)
    }
}

/// Windows DX12 无窗口三维离屏渲染器。
#[cfg(feature = "dx12")]
pub struct Dx12Offscreen3dRenderer {
    backend: hardware_backend_dx12::Dx12Backend,
    device: String,
}

#[cfg(feature = "dx12")]
impl Dx12Offscreen3dRenderer {
    /// 创建无窗口 DX12 设备；失败时返回 `NoAdapter`。
    pub fn new() -> Result<Self, OffscreenError> {
        match hardware_backend_dx12::Dx12Backend::new() {
            Ok(backend) => {
                let info = backend.adapter_info();
                let device = if info.name.is_empty() { "dx12-adapter".to_string() } else { info.name.clone() };
                Ok(Self { backend, device })
            }
            Err(error) => Err(OffscreenError::NoAdapter(error.to_string())),
        }
    }

    /// 当前渲染设备身份（DXGI 适配器名）。
    pub fn device_identity(&self) -> &str {
        &self.device
    }

    /// 离屏渲染一帧并同步读回颜色、对象 ID 与深度；不创建窗口或交换链。
    pub fn render(&mut self, scene: &Offscreen3dScene) -> Result<Offscreen3dFrame, OffscreenError> {
        scene.validate()?;
        let vertices: Vec<hardware_backend_dx12::Vertex3d> =
            scene.vertices.iter().map(|vertex| hardware_backend_dx12::Vertex3d { position: vertex.position, color: vertex.color }).collect();
        let request = hardware_backend_dx12::Probe3dRequest {
            width: scene.width,
            height: scene.height,
            view_projection: scene.view_projection,
            vertices: &vertices,
            indices: &scene.indices,
            instances: &scene.instances,
        };
        let frame = self.backend.probe_3d(&request).map_err(|error| OffscreenError::Device(error.to_string()))?;
        let expected_color = scene.expected_color_bytes()?;
        if frame.color.len() != expected_color {
            return Err(OffscreenError::SizeMismatch { expected: expected_color, actual: frame.color.len() });
        }
        let expected_ids = scene.expected_id_count()?;
        if frame.ids.len() != expected_ids {
            return Err(OffscreenError::FrameRejected(format!("id target length mismatch: expected {expected_ids}, got {}", frame.ids.len())));
        }
        if frame.depth.len() != expected_ids {
            return Err(OffscreenError::FrameRejected(format!(
                "depth target length mismatch: expected {expected_ids}, got {}",
                frame.depth.len()
            )));
        }
        Ok(Offscreen3dFrame {
            width: scene.width,
            height: scene.height,
            color: frame.color,
            object_ids: frame.ids,
            depth: frame.depth,
            draw_calls: frame.draw_calls,
            instances: frame.instances,
            triangles: frame.triangles,
        })
    }
}

fn has_non_finite_matrix(matrix: &[[f32; 4]; 4]) -> bool {
    matrix.iter().flat_map(|row| row.iter()).any(|value| !value.is_finite())
}
