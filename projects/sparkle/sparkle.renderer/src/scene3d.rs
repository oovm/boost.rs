//! Sparkle 正式三维场景、材质、实例、视图及原生渲染会话。

use std::path::Path;

use crate::OffscreenError;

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
    /// 颜色混合模式；标准 alpha 混合或加法混合。
    pub blend: Scene3dBlend,
}

/// 三维材质混合语义。alpha cutoff 只决定裁切，不是混合模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scene3dBlend {
    /// 标准源 alpha 混合；不透明材质使用 alpha=1。
    #[default]
    Alpha,
    /// 加法混合：源 RGB 乘源 alpha 后加到目标，不写深度。
    Additive,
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

/// 六方向天空环境颜色（线性 RGB，alpha 忽略）；方向轴为 +X/-X/+Y/-Y/+Z/-Z。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3dSky {
    /// 朝 +X 方向。若提供 `atlas`，六色仅作回退。
    pub positive_x: [f32; 4],
    /// 朝 -X 方向。
    pub negative_x: [f32; 4],
    /// 朝 +Y 方向。
    pub positive_y: [f32; 4],
    /// 朝 -Y 方向。
    pub negative_y: [f32; 4],
    /// 朝 +Z 方向。
    pub positive_z: [f32; 4],
    /// 朝 -Z 方向。
    pub negative_z: [f32; 4],
    /// 可选六面天空图集：宽度为高度的 6 倍，从左到右按 +X,-X,+Y,-Y,+Z,-Z 排列。
    pub atlas: Option<Scene3dTexture>,
}

impl Scene3dSky {
    fn colors(&self) -> [[f32; 4]; 6] {
        [
            self.positive_x,
            self.negative_x,
            self.positive_y,
            self.negative_y,
            self.positive_z,
            self.negative_z,
        ]
    }
}

/// 一个正式三维离屏场景：视图、几何表、材质表与实例表。
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3d {
    /// 观察视图。
    pub view: Scene3dView,
    /// 可选六方向天空环境；不写对象 ID/深度，由视图投影反算方向。
    pub sky: Option<Scene3dSky>,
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
        let scene = Self { view, sky: None, geometries, materials, instances };
        scene.validate()?;
        Ok(scene)
    }

    /// 设置六方向天空环境并校验颜色。
    pub fn with_sky(mut self, sky: Scene3dSky) -> Result<Self, OffscreenError> {
        self.sky = Some(sky);
        self.validate()?;
        Ok(self)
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
        if let Some(sky) = &self.sky {
            for (index, colour) in sky.colors().into_iter().enumerate() {
                if colour[..3].iter().any(|value| !value.is_finite() || !(0.0..=1.0).contains(value)) {
                    return Err(OffscreenError::InvalidScene(format!(
                        "sky direction {index} must have finite RGB in 0..=1"
                    )));
                }
            }
            if let Some(atlas) = &sky.atlas {
                if atlas.width == 0 || atlas.height == 0 || atlas.width != atlas.height * 6 {
                    return Err(OffscreenError::InvalidScene(
                        "sky atlas must be six square faces laid out horizontally".to_string(),
                    ));
                }
                if atlas.rgba.len() != atlas.width as usize * atlas.height as usize * 4 {
                    return Err(OffscreenError::InvalidScene(
                        "sky atlas pixel byte length does not match width*height*4".to_string(),
                    ));
                }
            }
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
            if material.blend == Scene3dBlend::Additive && material.alpha_cutoff.is_some() {
                return Err(OffscreenError::InvalidScene(format!(
                    "material {} additive blend cannot also use alpha cutoff",
                    material.id
                )));
            }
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

    /// 写出 PNG；仅在启用 `png` feature 时可用。
    #[cfg(feature = "png")]
    pub fn write_png(&self, path: &Path) -> Result<(), OffscreenError> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|error| OffscreenError::Io(format!("create `{}`: {error}", parent.display())))?;
        }
        data_binary_png::write_png(path, self.width, self.height, &self.color)
            .map_err(|error| OffscreenError::Io(format!("write `{}`: {error}", path.display())))
    }
}

/// 写出 RGBA8 图像；供正式捕获与证据输出使用，产品不直接依赖底层 PNG 包。
#[cfg(feature = "png")]
pub fn write_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), OffscreenError> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|error| OffscreenError::Io(format!("create `{}`: {error}", parent.display())))?;
    }
    data_binary_png::write_png(path, width, height, rgba)
        .map_err(|error| OffscreenError::Io(format!("write `{}`: {error}", path.display())))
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
    resident: Option<hardware_backend_dx12::ResidentScene>,
    resident_geometries: Vec<(u64, u64)>,
    resident_materials: std::collections::BTreeMap<u64, hardware_backend_dx12::SceneMaterial>,
    resident_instances: std::collections::BTreeMap<u32, hardware_backend_dx12::ResidentInstance>,
    resident_builds: u64,
    material_updates: u64,
    instance_adds: u64,
    instance_updates: u64,
    instance_removals: u64,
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
                Ok(Self {
                    backend,
                    device,
                    submits: 0,
                    readbacks: 0,
                    resident: None,
                    resident_geometries: Vec::new(),
                    resident_materials: std::collections::BTreeMap::new(),
                    resident_instances: std::collections::BTreeMap::new(),
                    resident_builds: 0,
                    material_updates: 0,
                    instance_adds: 0,
                    instance_updates: 0,
                    instance_removals: 0,
                    #[cfg(windows)]
                    swapchain: None,
                })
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
        if let Some(swapchain) = self.swapchain.as_mut() {
            if swapchain.hwnd() == hwnd {
                swapchain
                    .resize(width, height)
                    .map_err(|error| OffscreenError::Device(error.to_string()))?;
                return Ok(());
            }
            self.swapchain = None;
        }
        let swapchain = self
            .backend
            .create_swapchain(hwnd, width, height)
            .map_err(|error| OffscreenError::Device(error.to_string()))?;
        self.swapchain = Some(swapchain);
        Ok(())
    }

    /// 是否已挂接原生交换链。
    #[cfg(windows)]
    pub fn has_swapchain(&self) -> bool {
        self.swapchain.is_some()
    }

    /// 常驻 GPU 场景的分配与增量上传统计。
    pub fn resident_stats(&self) -> Option<hardware_backend_dx12::SceneStats> {
        self.resident.as_ref().map(|resident| resident.stats())
    }

    /// 截至目前的整帧颜色/对象 ID/深度读回次数。
    pub fn readback_count(&self) -> u64 {
        self.readbacks
    }

    /// 已建立的常驻场景构建次数、材质增量更新次数与实例增量操作计数。
    pub fn residency_stats(&self) -> (u64, u64, u64, u64, u64) {
        (
            self.resident_builds,
            self.material_updates,
            self.instance_adds,
            self.instance_updates,
            self.instance_removals,
        )
    }

    /// 构建常驻场景、渲染一帧并在已挂接交换链上呈现；不执行整帧 CPU 读回。
    #[cfg(windows)]
    pub fn present_scene(&mut self, scene: &Scene3d) -> Result<Scene3dPresented, OffscreenError> {
        if self.swapchain.is_none() {
            return Err(OffscreenError::Device("present_scene requires attach_swapchain".into()));
        }
        let (submit_seq, stats) = self.render_resident(scene)?;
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

    /// 常驻场景的增量更新或材质 id 集合变化才重建；相机、变换、
    /// 可见性与材质内容变化走原地更新，不丢弃 `ResidentScene`。
    fn render_resident(
        &mut self,
        scene: &Scene3d,
    ) -> Result<(u64, hardware_backend_dx12::ViewFrameStats), OffscreenError> {
        use hardware_backend_dx12::{
            ResidentInstance, ResidentSceneDesc, ResidentViewDesc, SceneBlendMode, SceneGeometry, SceneMaterial, SceneTexture,
            ViewVisibility,
        };

        scene.validate()?;
        self.submits += 1;
        let submit_seq = self.submits;
        let view_id = "scene3d";
        let geometries: Vec<SceneGeometry> = scene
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
        let geometry_signatures: Vec<(u64, u64)> =
            geometries.iter().map(|geometry| (geometry.id, scene_geometry_fingerprint(geometry))).collect();
        let materials: std::collections::BTreeMap<u64, SceneMaterial> = scene
            .materials
            .iter()
            .map(|material| {
                (
                    material.id,
                    SceneMaterial {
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
                        blend: match material.blend {
                            Scene3dBlend::Alpha => SceneBlendMode::Alpha,
                            Scene3dBlend::Additive => SceneBlendMode::Additive,
                        },
                    },
                )
            })
            .collect();
        let desired_instances: std::collections::BTreeMap<u32, ResidentInstance> = scene
            .instances
            .iter()
            .map(|instance| {
                (
                    instance.object_id,
                    ResidentInstance {
                        object: instance.object_id,
                        geometry: instance.geometry,
                        material: instance.material,
                        transform: instance.transform,
                    },
                )
            })
            .collect();
        let view = ResidentViewDesc {
            id: view_id.to_string(),
            width: scene.view.width,
            height: scene.view.height,
            view_projection: scene.view.view_projection,
        };
        let visible: Vec<ViewVisibility> = scene
            .instances
            .iter()
            .filter(|instance| instance.visible)
            .map(|instance| ViewVisibility { object: instance.object_id, lod: 0 })
            .collect();

        let same_material_ids = self.resident_materials.len() == materials.len()
            && self.resident_materials.keys().eq(materials.keys());
        let rebuild =
            self.resident.is_none() || self.resident_geometries != geometry_signatures || !same_material_ids;
        if rebuild {
            let desc = ResidentSceneDesc {
                geometries,
                materials: materials.values().cloned().collect(),
                shadow_size: 64,
            };
            let mut resident = self.backend.resident_scene(&desc).map_err(|error| OffscreenError::Device(error.to_string()))?;
            for instance in desired_instances.values() {
                resident
                    .add_instance(instance)
                    .map_err(|error| OffscreenError::Device(error.to_string()))?;
            }
            resident.define_view(&view).map_err(|error| OffscreenError::Device(error.to_string()))?;
            if scene.view.clear_color != [0.0, 0.0, 0.0, 0.0] {
                resident
                    .set_view_clear_color(view_id, scene.view.clear_color)
                    .map_err(|error| OffscreenError::Device(error.to_string()))?;
            }
            resident
                .set_visibility(view_id, &visible)
                .map_err(|error| OffscreenError::Device(error.to_string()))?;
            self.resident = Some(resident);
            self.resident_geometries = geometry_signatures;
            self.resident_materials = materials;
            self.resident_instances = desired_instances;
            self.resident_builds += 1;
        } else {
            let resident = self.resident.as_mut().expect("resident exists when not rebuilding");
            for (id, material) in &materials {
                if self.resident_materials.get(id) != Some(material) {
                    resident
                        .update_material(material)
                        .map_err(|error| OffscreenError::Device(error.to_string()))?;
                    self.material_updates += 1;
                }
            }
            self.resident_materials = materials;
            let stale_objects: Vec<u32> = self
                .resident_instances
                .keys()
                .filter(|object| !desired_instances.contains_key(object))
                .copied()
                .collect();
            for object in stale_objects {
                resident
                    .remove_instance(object)
                    .map_err(|error| OffscreenError::Device(error.to_string()))?;
                self.instance_removals += 1;
            }
            for (object, instance) in &desired_instances {
                match self.resident_instances.get(object) {
                    None => {
                        resident
                            .add_instance(instance)
                            .map_err(|error| OffscreenError::Device(error.to_string()))?;
                        self.instance_adds += 1;
                    }
                    Some(previous)
                        if previous.geometry != instance.geometry || previous.material != instance.material =>
                    {
                        resident
                            .remove_instance(*object)
                            .map_err(|error| OffscreenError::Device(error.to_string()))?;
                        resident
                            .add_instance(instance)
                            .map_err(|error| OffscreenError::Device(error.to_string()))?;
                        self.instance_removals += 1;
                        self.instance_adds += 1;
                    }
                    Some(previous) if previous.transform != instance.transform => {
                        resident
                            .update_instance(*object, instance.transform)
                            .map_err(|error| OffscreenError::Device(error.to_string()))?;
                        self.instance_updates += 1;
                    }
                    Some(_) => {}
                }
            }
            self.resident_instances = desired_instances;
            resident.define_view(&view).map_err(|error| OffscreenError::Device(error.to_string()))?;
            resident
                .set_view_clear_color(view_id, scene.view.clear_color)
                .map_err(|error| OffscreenError::Device(error.to_string()))?;
            resident
                .set_visibility(view_id, &visible)
                .map_err(|error| OffscreenError::Device(error.to_string()))?;
        }
        let resident = self
            .resident
            .as_mut()
            .expect("resident scene exists after update");
        resident
            .set_view_sky(
                view_id,
                scene.sky.as_ref().map(|sky| hardware_backend_dx12::SceneSky {
                    positive_x: sky.positive_x,
                    negative_x: sky.negative_x,
                    positive_y: sky.positive_y,
                    negative_y: sky.negative_y,
                    positive_z: sky.positive_z,
                    negative_z: sky.negative_z,
                    atlas: sky.atlas.clone().map(|atlas| hardware_backend_dx12::SceneTexture {
                        width: atlas.width,
                        height: atlas.height,
                        rgba: atlas.rgba,
                    }),
                }),
            )
            .map_err(|error| OffscreenError::Device(error.to_string()))?;
        let stats = resident
            .render(view_id)
            .map_err(|error| OffscreenError::Device(error.to_string()))?;
        #[cfg(windows)]
        if let Some(swapchain) = self.swapchain.as_mut() {
            self.resident
                .as_mut()
                .expect("resident scene exists for present")
                .present(view_id, swapchain)
                .map_err(|error| OffscreenError::Device(error.to_string()))?;
        }
        Ok((submit_seq, stats))
    }

    }

#[cfg(feature = "dx12")]
fn scene_geometry_fingerprint(geometry: &hardware_backend_dx12::SceneGeometry) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    feed(&geometry.id.to_le_bytes());
    feed(&(geometry.positions.len() as u64).to_le_bytes());
    for p in &geometry.positions {
        for c in p {
            feed(&c.to_bits().to_le_bytes());
        }
    }
    for uv in &geometry.uvs {
        for c in uv {
            feed(&c.to_bits().to_le_bytes());
        }
    }
    for color in &geometry.colors {
        for c in color {
            feed(&c.to_bits().to_le_bytes());
        }
    }
    for uv in &geometry.lightmap_uvs {
        for c in uv {
            feed(&c.to_bits().to_le_bytes());
        }
    }
    feed(&(geometry.indices.len() as u64).to_le_bytes());
    for index in &geometry.indices {
        feed(&index.to_le_bytes());
    }
    hash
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
        let (submit_seq, stats) = self.render_resident(scene)?;
        let evidence = self
            .resident
            .as_mut()
            .expect("resident exists after render")
            .read_evidence("scene3d")
            .map_err(|error| OffscreenError::Readback(error.to_string()))?;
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
/// 默认正式三维渲染器工厂；无可用 GPU 时返回 [`OffscreenError::NoAdapter`]。
#[cfg(feature = "dx12")]
pub fn default_scene3d_renderer() -> Result<Box<dyn Scene3dRenderer>, OffscreenError> {
    Ok(Box::new(Dx12Scene3dRenderer::new()?))
}

fn has_non_finite_matrix(matrix: &[[f32; 4]; 4]) -> bool {
    matrix.iter().flat_map(|row| row.iter()).any(|value| !value.is_finite())
}
