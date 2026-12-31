//! P1-B 可控三维色块、视口/DPI 与 UI 穿透合同。
//!
//! 本模块不依赖 RA3 原版模型资源：用两个可控色块验证相机投影、GPU 颜色/深度/ID 读回、
//! 视口平移/缩放/窗口尺寸/DPI 与 UI 面板不穿透；所有坐标与投影以物理像素读回和逻辑指针命中共用一套变换。

use sparkle_renderer::scene3d::{
    Scene3d, Scene3dBlend, Scene3dFrame, Scene3dGeometry, Scene3dInstance, Scene3dMaterial, Scene3dView,
};
use sparkle_renderer::UiRenderBatch;
use sparkle_types::{Color, Rect};

/// 位于逻辑屏幕坐标系中的 UI 面板；像素绘制与指针命中共用该矩形。
#[derive(Debug, Clone, PartialEq)]
pub struct UiPanel {
    /// 左边距（逻辑像素）。
    pub left: f32,
    /// 上边距（逻辑像素）。
    pub top: f32,
    /// 宽度（逻辑像素）。
    pub width: f32,
    /// 高度（逻辑像素）。
    pub height: f32,
    /// 面板 RGBA 颜色，每项在 `0..=1`。
    pub color: [f32; 4],
}

impl UiPanel {
    /// 构造并校验面板矩形和颜色。
    pub fn new(left: f32, top: f32, width: f32, height: f32, color: [f32; 4]) -> Result<Self, String> {
        if ![left, top, width, height].iter().all(|value| value.is_finite()) || width <= 0.0 || height <= 0.0 {
            return Err("UI panel rectangle must be finite with positive width and height".to_string());
        }
        validate_color(color)?;
        Ok(Self { left, top, width, height, color })
    }

    /// 逻辑点是否落在面板内；右/下边界为开区间，与像素覆盖像素中心一致。
    pub fn contains_logical(&self, x: f32, y: f32) -> bool {
        x >= self.left && x < self.left + self.width && y >= self.top && y < self.top + self.height
    }

    /// 面板在物理窗口中的矩形 `(x, y, width, height)`。
    pub fn physical_rect(&self, viewport: &VisualViewport) -> [f32; 4] {
        let dpi = viewport.dpi_scale;
        [self.left * dpi, self.top * dpi, self.width * dpi, self.height * dpi]
    }

    /// 把面板写入 UI 渲染批次；坐标已按 DPI 转换为物理像素。
    pub fn append_to_batch(&self, viewport: &VisualViewport, batch: &mut UiRenderBatch) {
        let [x, y, width, height] = self.physical_rect(viewport);
        batch.fill_rect(
            Rect::new(x, y, width, height),
            Color::rgba(self.color[0], self.color[1], self.color[2], self.color[3]),
        );
    }
}

/// 物理窗口到逻辑屏幕、图像坐标和 UI 的唯一视口变换。
#[derive(Debug, Clone, PartialEq)]
pub struct VisualViewport {
    /// 物理窗口宽度。
    pub window_width_px: u32,
    /// 物理窗口高度。
    pub window_height_px: u32,
    /// 物理像素 / 逻辑像素。
    pub dpi_scale: f32,
    /// 图像平面宽度（与 RA3 图像坐标同单位）。
    pub map_width: f32,
    /// 图像平面高度。
    pub map_height: f32,
    /// 逻辑屏幕平移 X（正向右）。
    pub pan_x: f32,
    /// 逻辑屏幕平移 Y（正向下）。
    pub pan_y: f32,
    /// 图像到逻辑屏幕缩放（1 表示 1 图像单位 = 1 逻辑像素）。
    pub zoom: f32,
    /// 可选交互 UI 面板；命中时世界指针被阻断。
    pub ui_panel: Option<UiPanel>,
}

impl VisualViewport {
    /// 创建单位缩放、无平移、无 UI 面板的视口。
    pub fn new(window_width_px: u32, window_height_px: u32, dpi_scale: f32, map_width: f32, map_height: f32) -> Result<Self, String> {
        validate_window(window_width_px, window_height_px, dpi_scale)?;
        if !map_width.is_finite() || !map_height.is_finite() || map_width <= 0.0 || map_height <= 0.0 {
            return Err("map dimensions must be finite and positive".to_string());
        }
        Ok(Self {
            window_width_px,
            window_height_px,
            dpi_scale,
            map_width,
            map_height,
            pan_x: 0.0,
            pan_y: 0.0,
            zoom: 1.0,
            ui_panel: None,
        })
    }

    /// 逻辑屏幕宽度（物理宽度 / DPI）。
    pub fn logical_width(&self) -> f32 {
        self.window_width_px as f32 / self.dpi_scale
    }

    /// 逻辑屏幕高度（物理高度 / DPI）。
    pub fn logical_height(&self) -> f32 {
        self.window_height_px as f32 / self.dpi_scale
    }

    /// 更新物理窗口尺寸与 DPI；拒绝零尺寸和非正 DPI。
    pub fn set_window(&mut self, window_width_px: u32, window_height_px: u32, dpi_scale: f32) -> Result<(), String> {
        validate_window(window_width_px, window_height_px, dpi_scale)?;
        self.window_width_px = window_width_px;
        self.window_height_px = window_height_px;
        self.dpi_scale = dpi_scale;
        Ok(())
    }

    /// 设置逻辑屏幕平移；非有限值拒绝。
    pub fn set_pan(&mut self, pan_x: f32, pan_y: f32) -> Result<(), String> {
        if !pan_x.is_finite() || !pan_y.is_finite() {
            return Err("pan must be finite".to_string());
        }
        self.pan_x = pan_x;
        self.pan_y = pan_y;
        Ok(())
    }

    /// 设置缩放；必须为有限正数。
    pub fn set_zoom(&mut self, zoom: f32) -> Result<(), String> {
        if !zoom.is_finite() || zoom <= 0.0 {
            return Err("zoom must be finite and positive".to_string());
        }
        self.zoom = zoom;
        Ok(())
    }

    /// 设置 UI 面板；`None` 清除面板。
    pub fn set_ui_panel(&mut self, panel: Option<UiPanel>) {
        self.ui_panel = panel;
    }

    /// 物理屏幕坐标转逻辑坐标。
    pub fn physical_to_logical(&self, px: f32, py: f32) -> (f32, f32) {
        (px / self.dpi_scale, py / self.dpi_scale)
    }

    /// 逻辑屏幕坐标转图像坐标（逆变换与 [`Self::image_to_logical`] 精确互逆）。
    pub fn logical_to_image(&self, lx: f32, ly: f32) -> (f32, f32) {
        (
            (lx - self.logical_width() * 0.5 - self.pan_x) / self.zoom + self.map_width * 0.5,
            (ly - self.logical_height() * 0.5 - self.pan_y) / self.zoom + self.map_height * 0.5,
        )
    }

    /// 图像坐标转逻辑屏幕坐标。
    pub fn image_to_logical(&self, image_x: f32, image_y: f32) -> (f32, f32) {
        (
            (image_x - self.map_width * 0.5) * self.zoom + self.logical_width() * 0.5 + self.pan_x,
            (image_y - self.map_height * 0.5) * self.zoom + self.logical_height() * 0.5 + self.pan_y,
        )
    }

    /// 物理屏幕坐标转图像坐标。
    pub fn physical_to_image(&self, px: f32, py: f32) -> (f32, f32) {
        let (lx, ly) = self.physical_to_logical(px, py);
        self.logical_to_image(lx, ly)
    }

    /// 图像坐标转物理屏幕坐标。
    pub fn image_to_physical(&self, image_x: f32, image_y: f32) -> (f32, f32) {
        let (lx, ly) = self.image_to_logical(image_x, image_y);
        (lx * self.dpi_scale, ly * self.dpi_scale)
    }

    /// 路由物理指针：UI 面板优先，否则转换到世界图像坐标。
    pub fn pointer_route(&self, px: f32, py: f32) -> PointerRoute {
        if !px.is_finite() || !py.is_finite() {
            return PointerRoute::Invalid;
        }
        let (lx, ly) = self.physical_to_logical(px, py);
        if self.ui_panel.as_ref().is_some_and(|panel| panel.contains_logical(lx, ly)) {
            return PointerRoute::Ui;
        }
        let (image_x, image_y) = self.logical_to_image(lx, ly);
        PointerRoute::World { image_x, image_y }
    }
}

/// 物理指针的路由结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerRoute {
    /// 坐标非有限，拒绝。
    Invalid,
    /// 被 UI 面板消费，世界不得处理该指针。
    Ui,
    /// 世界图像坐标。
    World {
        /// 图像 X。
        image_x: f32,
        /// 图像 Y。
        image_y: f32,
    },
}

/// 正交相机：把图像平面与世界 Z 投影到 D3D 裁剪空间（行向量约定）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisualCamera {
    /// 近平面世界 Z。
    pub z_near: f32,
    /// 远平面世界 Z。
    pub z_far: f32,
}

impl VisualCamera {
    /// 构造并校验近/远平面。
    pub fn new(z_near: f32, z_far: f32) -> Result<Self, String> {
        if !z_near.is_finite() || !z_far.is_finite() || z_far <= z_near {
            return Err("camera requires finite z_far > z_near".to_string());
        }
        Ok(Self { z_near, z_far })
    }

    /// 计算与视口（尺寸、DPI、平移、缩放）一致的行向量视图投影矩阵。
    pub fn view_projection(&self, viewport: &VisualViewport) -> [[f32; 4]; 4] {
        let logical_w = viewport.logical_width();
        let logical_h = viewport.logical_height();
        let scale_x = 2.0 * viewport.zoom / logical_w;
        let translate_x = (-viewport.map_width * viewport.zoom + 2.0 * viewport.pan_x) / logical_w;
        let scale_y = -2.0 * viewport.zoom / logical_h;
        let translate_y = (viewport.map_height * viewport.zoom - 2.0 * viewport.pan_y) / logical_h;
        let scale_z = 1.0 / (self.z_far - self.z_near);
        let translate_z = -self.z_near / (self.z_far - self.z_near);
        [
            [scale_x, 0.0, 0.0, 0.0],
            [0.0, scale_y, 0.0, 0.0],
            [0.0, 0.0, scale_z, 0.0],
            [translate_x, translate_y, translate_z, 1.0],
        ]
    }
}

/// 一个可控三维色块：图像平面矩形、世界 Z 深度、对象 ID 与纯色。
#[derive(Debug, Clone, PartialEq)]
pub struct VisualBlock {
    /// 写入对象 ID 目标的对象 ID（必须 >= 1）。
    pub object_id: u32,
    /// 图像坐标中心 `(x, y)`。
    pub center_image: [f32; 2],
    /// 图像单位尺寸 `(宽, 高)`。
    pub size_image: [f32; 2],
    /// 世界 Z 深度（处于相机近/远平面之间）。
    pub world_z: f32,
    /// 直通 RGBA 颜色。
    pub color: [f32; 4],
}

/// 绘制实例提交次序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualDrawOrder {
    /// 按色块列表顺序提交。
    Submitted,
    /// 逆序提交，用于验证深度与对象 ID 不依赖绘制次序。
    Reversed,
}

/// 拾取结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualPick {
    /// 指针被 UI 面板消费，世界拾取未发生。
    Ui,
    /// 世界拾取：`Some(id)` 命中对象，`None` 为空白。
    World {
        /// GPU 对象 ID 目标的像素值（`0` 为空白）。
        object_id: Option<u32>,
    },
}

impl VisualBlock {
    /// 世界到图像的实例矩阵（行向量约定，平移在第四行）。
    pub fn transform(&self) -> [[f32; 4]; 4] {
        [
            [self.size_image[0], 0.0, 0.0, 0.0],
            [0.0, self.size_image[1], 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [self.center_image[0], self.center_image[1], self.world_z, 1.0],
        ]
    }
}

/// 构造可控三维色块场景；颜色、深度、ID 与相机投影全部由参数决定。
pub fn build_visual_scene(
    viewport: &VisualViewport,
    camera: &VisualCamera,
    blocks: &[VisualBlock],
    order: VisualDrawOrder,
) -> Result<Scene3d, String> {
    if blocks.is_empty() {
        return Err("visual scene requires at least one block".to_string());
    }
    let mut geometries = Vec::with_capacity(blocks.len());
    let mut materials = Vec::with_capacity(blocks.len());
    let mut instances = Vec::with_capacity(blocks.len());
    for (index, block) in blocks.iter().enumerate() {
        if block.object_id == 0 {
            return Err("block object_id must be >= 1".to_string());
        }
        if !block.center_image.iter().all(|value| value.is_finite())
            || !block.size_image.iter().all(|value| value.is_finite())
            || block.size_image[0] <= 0.0
            || block.size_image[1] <= 0.0
            || !block.world_z.is_finite()
        {
            return Err("block geometry must be finite with positive size".to_string());
        }
        validate_color(block.color)?;
        let geometry_id = index as u64 + 1;
        let material_id = index as u64 + 1;
        geometries.push(Scene3dGeometry {
            id: geometry_id,
            positions: vec![[-0.5, -0.5, 0.0], [0.5, -0.5, 0.0], [0.5, 0.5, 0.0], [-0.5, 0.5, 0.0]],
            uvs: Vec::new(),
            colors: Vec::new(),
            lightmap_uvs: Vec::new(),
            indices: vec![0, 1, 2, 0, 2, 3],
        });
        materials.push(Scene3dMaterial {
            id: material_id,
            rgba: block.color,
            texture: None,
            lightmap: None,
            alpha_cutoff: None,
            blend: Scene3dBlend::Alpha,
        });
        instances.push((geometry_id, material_id, block));
    }
    if order == VisualDrawOrder::Reversed {
        instances.reverse();
    }
    let instances = instances
        .into_iter()
        .map(|(geometry, material, block)| Scene3dInstance {
            object_id: block.object_id,
            geometry,
            material,
            transform: block.transform(),
            visible: true,
        })
        .collect();
    let view = Scene3dView {
        width: viewport.window_width_px,
        height: viewport.window_height_px,
        clear_color: [0.0, 0.0, 0.0, 1.0],
        view_projection: camera.view_projection(viewport),
    };
    Scene3d::new(view, geometries, materials, instances).map_err(|error| error.to_string())
}

/// 按物理屏幕坐标拾取三维帧中的对象；UI 面板优先阻断世界命中。
pub fn pick_visual(frame: &Scene3dFrame, viewport: &VisualViewport, physical_x: f32, physical_y: f32) -> VisualPick {
    match viewport.pointer_route(physical_x, physical_y) {
        PointerRoute::Ui => VisualPick::Ui,
        PointerRoute::Invalid => VisualPick::World { object_id: None },
        PointerRoute::World { .. } => {
            if physical_x < 0.0 || physical_y < 0.0 {
                return VisualPick::World { object_id: None };
            }
            let x = physical_x.floor() as i64;
            let y = physical_y.floor() as i64;
            if x < 0 || y < 0 || x >= i64::from(frame.width) || y >= i64::from(frame.height) {
                return VisualPick::World { object_id: None };
            }
            let index = y as usize * frame.width as usize + x as usize;
            let id = frame.object_ids[index];
            VisualPick::World { object_id: if id == 0 { None } else { Some(id) } }
        }
    }
}

fn validate_window(width: u32, height: u32, dpi_scale: f32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("window dimensions must be positive".to_string());
    }
    if !dpi_scale.is_finite() || dpi_scale <= 0.0 {
        return Err("dpi_scale must be finite and positive".to_string());
    }
    Ok(())
}

fn validate_color(color: [f32; 4]) -> Result<(), String> {
    if !color.iter().all(|value| value.is_finite() && (0.0..=1.0).contains(value)) {
        return Err("color components must be finite values in 0..=1".to_string());
    }
    Ok(())
}
