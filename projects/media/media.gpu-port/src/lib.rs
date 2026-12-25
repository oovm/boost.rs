//! 媒体观察的真实 GPU 端口（54 · A6）。
//!
//! 本 crate 通过 Boost 的 `hardware-backend-dx12` 把体素预览计划送到真实
//! D3D12 离屏目标，读回 RGBA 像素。能力报告只写真实验证过的能力；索引绘制、
//! 实例绘制、深度目标、整数 ID 与设备丢失重建在本端口仍显式返回
//! [`GpuPortError::Unsupported`]，不会被 CPU 结果冒充。

use geometry::Rgba;
use hardware_backend_dx12::{Dx12Backend, Vertex};
use media_voxel::VoxelPreview;

/// 端口能力报告；`false` 表示未实现、调用会显式失败。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuCapabilities {
    /// 顶点缓冲光栅（`draw_vertex_buffer`）。
    pub vertex_buffers: bool,
    /// 离屏渲染目标。
    pub offscreen_targets: bool,
    /// 像素读回。
    pub readback: bool,
    /// 索引缓冲绘制。
    pub indexed_draw: bool,
    /// 实例化绘制。
    pub instancing: bool,
    /// 深度目标与深度测试。
    pub depth_target: bool,
    /// 整数拾取 ID 目标。
    pub integer_ids: bool,
    /// 设备丢失检测与重建。
    pub device_loss_recovery: bool,
}

/// 本端口当前真实声明：只承诺已由测试覆盖的顶点、离屏目标与读回。
#[must_use]
pub fn capabilities() -> GpuCapabilities {
    GpuCapabilities {
        vertex_buffers: true,
        offscreen_targets: true,
        readback: true,
        indexed_draw: false,
        instancing: false,
        depth_target: false,
        integer_ids: false,
        device_loss_recovery: false,
    }
}

/// GPU 端口错误；`Unavailable` 表示本机没有可用 D3D12 设备（调用方须声明降级）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GpuPortError {
    /// 本机没有可用的真实 GPU 后端。
    Unavailable(String),
    /// 请求的能力尚未实现；绝不静默回退到 CPU。
    Unsupported(&'static str),
}

impl std::fmt::Display for GpuPortError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message) => write!(f, "gpu unavailable: {message}"),
            Self::Unsupported(feature) => write!(f, "gpu feature unsupported: {feature}"),
        }
    }
}

impl std::error::Error for GpuPortError {}

/// 从真实 D3D12 离屏渲染读回的图像。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuImage {
    /// 宽。
    pub width: u32,
    /// 高。
    pub height: u32,
    /// 行主序 RGBA8。
    pub rgba: Vec<u8>,
    /// 产生该图像的后端。
    pub backend: String,
}

impl GpuImage {
    /// 取像素。
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = ((y * self.width + x) * 4) as usize;
        let bytes = self.rgba.get(index..index + 4)?;
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    }
}

/// 真实 D3D12 后端上的体素预览端口。
pub struct VoxelGpuPort {
    backend: Dx12Backend,
}

impl VoxelGpuPort {
    /// 打开真实 D3D12 设备；失败必须对外报告为 [`GpuPortError::Unavailable`]。
    ///
    /// # Errors
    /// 没有可用 D3D12 设备时返回 `Unavailable`，不回退 CPU。
    pub fn open() -> Result<Self, GpuPortError> {
        Dx12Backend::new().map(|backend| Self { backend }).map_err(|error| GpuPortError::Unavailable(error.to_string()))
    }

    /// 把体素预览计划送到 GPU：背景与每个多边形四边形拆成三角形，经 D3D12
    /// 离屏渲染后读回像素。
    ///
    /// # Errors
    /// 预览尺寸非法或 GPU 调用失败时返回 `Unavailable`。
    pub fn render_preview(&mut self, preview: &VoxelPreview) -> Result<GpuImage, GpuPortError> {
        if preview.width == 0 || preview.height == 0 {
            return Err(GpuPortError::Unavailable("preview size must be non-zero".to_owned()));
        }
        let mut vertices = Vec::with_capacity(6 + preview.polygons.len() * 6);
        let width = preview.width as f32;
        let height = preview.height as f32;
        let background = normalized(preview.background);
        for [x, y] in [[0.0, 0.0], [width, 0.0], [width, height], [0.0, 0.0], [width, height], [0.0, height]] {
            vertices.push(Vertex { position: [x, y], color: background });
        }
        for polygon in &preview.polygons {
            let color = normalized(polygon.color);
            for index in [0usize, 1, 2, 0, 2, 3] {
                vertices.push(Vertex { position: polygon.points[index], color });
            }
        }
        let rgba = self
            .backend
            .draw_vertex_buffer(&vertices, preview.width, preview.height)
            .map_err(|error| GpuPortError::Unavailable(error.to_string()))?;
        Ok(GpuImage { width: preview.width, height: preview.height, rgba, backend: "d3d12".to_owned() })
    }

    /// 索引绘制入口；当前端口未实现，显式拒绝。
    ///
    /// # Errors
    /// 始终返回 `Unsupported("indexed_draw")`。
    pub fn render_indexed(&mut self) -> Result<GpuImage, GpuPortError> {
        Err(GpuPortError::Unsupported("indexed_draw"))
    }

    /// 实例化绘制入口；当前端口未实现，显式拒绝。
    ///
    /// # Errors
    /// 始终返回 `Unsupported("instancing")`。
    pub fn render_instanced(&mut self) -> Result<GpuImage, GpuPortError> {
        Err(GpuPortError::Unsupported("instancing"))
    }

    /// 深度目标入口；当前端口未实现，显式拒绝。
    ///
    /// # Errors
    /// 始终返回 `Unsupported("depth_target")`。
    pub fn render_depth(&mut self) -> Result<GpuImage, GpuPortError> {
        Err(GpuPortError::Unsupported("depth_target"))
    }

    /// 整数 ID 目标入口；当前端口未实现，显式拒绝。
    ///
    /// # Errors
    /// 始终返回 `Unsupported("integer_ids")`。
    pub fn render_integer_ids(&mut self) -> Result<GpuImage, GpuPortError> {
        Err(GpuPortError::Unsupported("integer_ids"))
    }

    /// 设备丢失重建入口；当前端口未实现，显式拒绝。
    ///
    /// # Errors
    /// 始终返回 `Unsupported("device_loss_recovery")`。
    pub fn recover_device_loss(&mut self) -> Result<(), GpuPortError> {
        Err(GpuPortError::Unsupported("device_loss_recovery"))
    }
}

fn normalized(color: Rgba) -> [f32; 4] {
    [f32::from(color.0[0]) / 255.0, f32::from(color.0[1]) / 255.0, f32::from(color.0[2]) / 255.0, f32::from(color.0[3]) / 255.0]
}