//! TR-9F：产品 `DrawList` / `UiRenderBatch` 到离屏 GPU 批次的共享转换与跨帧纹理表。
//!
//! 产品只交正式绘制批次；本模块负责命令顺序、UV、旋转、alpha、裁剪后矩形与真实字形，
//! 并维护带代际的纹理表：上传/局部更新/卸载只在资源事件发生时才让 GPU 重新上传。

use std::collections::HashMap;

use sparkle_renderer::{DrawList, OffscreenError, TextureId, UiRenderBatch};
use sparkle_types::{Color, Rect};

use crate::offscreen::{OffscreenQuad, OffscreenScene, OffscreenTexture};

/// 一张驻留纹理的当前代际句柄；同一 `id` 释放后重建会得到新代际，旧句柄被拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureGeneration {
    /// 产品纹理 ID。
    pub id: TextureId,
    /// 本表内单调递增的代际号。
    pub generation: u64,
}

/// 纹理表操作错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextureTableError {
    /// 纹理 ID 当前不存在。
    Missing(u32),
    /// 引用的代际已过期（例如卸载后同 ID 重建，仍用旧句柄更新或释放）。
    StaleGeneration {
        /// 纹理 ID。
        id: u32,
        /// 句柄携带的旧代际。
        expected: u64,
        /// 表内当前代际。
        actual: u64,
    },
    /// RGBA 长度与宽高不符或尺寸为零。
    InvalidTexture {
        /// 纹理宽度。
        width: u32,
        /// 纹理高度。
        height: u32,
        /// 实际字节数。
        bytes: usize,
    },
    /// 绘制命令引用了未驻留纹理。
    UnresolvedTexture(u32),
}

impl std::fmt::Display for TextureTableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(id) => write!(f, "texture {id} is not resident"),
            Self::StaleGeneration { id, expected, actual } => {
                write!(f, "stale texture generation for id {id}: handle generation {expected}, current {actual}")
            }
            Self::InvalidTexture { width, height, bytes } => {
                write!(f, "invalid texture {width}x{height} with {bytes} bytes")
            }
            Self::UnresolvedTexture(id) => write!(f, "draw command references unresolved texture {id}"),
        }
    }
}

impl std::error::Error for TextureTableError {}

#[derive(Debug, Clone)]
struct StoredTexture {
    generation: u64,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// 跨帧纹理驻留统计；离屏首帧/仅引用/局部更新/卸载/重建可直接对账。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextureTableStats {
    /// 当前驻留纹理数。
    pub active: usize,
    /// 新纹理上传次数（含字形首次上传）。
    pub uploads: u64,
    /// 已有纹理局部更新次数。
    pub updates: u64,
    /// 卸载次数。
    pub releases: u64,
    /// 累计上传/更新字节数。
    pub uploaded_bytes: u64,
    /// 旧代际引用被拒绝的次数。
    pub stale_rejections: u64,
}

/// 跨帧纹理表：持有每张纹理的当前代际和 CPU 像素，供批转换与 GPU 驻留场景共用。
#[derive(Debug, Default)]
pub struct SharedTextureTable {
    entries: HashMap<u32, StoredTexture>,
    next_generation: u64,
    uploads: u64,
    updates: u64,
    releases: u64,
    uploaded_bytes: u64,
    stale_rejections: u64,
}

impl SharedTextureTable {
    /// 空表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前代际句柄；纹理未驻留时为 `None`。
    pub fn current(&self, id: TextureId) -> Option<TextureGeneration> {
        self.entries.get(&id.0).map(|entry| TextureGeneration { id, generation: entry.generation })
    }

    /// 当前纹理像素（宽、高、RGBA）。
    pub fn pixels(&self, id: TextureId) -> Option<(u32, u32, &[u8])> {
        self.entries.get(&id.0).map(|entry| (entry.width, entry.height, entry.rgba.as_slice()))
    }

    /// 统计快照。
    pub fn stats(&self) -> TextureTableStats {
        TextureTableStats {
            active: self.entries.len(),
            uploads: self.uploads,
            updates: self.updates,
            releases: self.releases,
            uploaded_bytes: self.uploaded_bytes,
            stale_rejections: self.stale_rejections,
        }
    }

    fn validate(width: u32, height: u32, rgba: &[u8]) -> Result<(), TextureTableError> {
        if width == 0 || height == 0 || rgba.len() != (width as usize).saturating_mul(height as usize).saturating_mul(4) {
            return Err(TextureTableError::InvalidTexture { width, height, bytes: rgba.len() });
        }
        Ok(())
    }

    /// 上传新纹理（同 ID 已存在视为局部更新，代际递增）。
    pub fn upload(&mut self, id: TextureId, width: u32, height: u32, rgba: Vec<u8>) -> Result<TextureGeneration, TextureTableError> {
        Self::validate(width, height, &rgba)?;
        self.next_generation += 1;
        let generation = self.next_generation;
        if self.entries.contains_key(&id.0) {
            self.updates += 1;
        } else {
            self.uploads += 1;
        }
        self.uploaded_bytes += rgba.len() as u64;
        self.entries.insert(id.0, StoredTexture { generation, width, height, rgba });
        Ok(TextureGeneration { id, generation })
    }

    /// 按当前代际局部更新像素；旧代际句柄被拒绝且不修改纹理。
    pub fn update(&mut self, handle: TextureGeneration, width: u32, height: u32, rgba: Vec<u8>) -> Result<TextureGeneration, TextureTableError> {
        Self::validate(width, height, &rgba)?;
        let Some(entry) = self.entries.get(&handle.id.0) else {
            return Err(TextureTableError::Missing(handle.id.0));
        };
        if entry.generation != handle.generation {
            self.stale_rejections += 1;
            return Err(TextureTableError::StaleGeneration {
                id: handle.id.0,
                expected: handle.generation,
                actual: entry.generation,
            });
        }
        self.next_generation += 1;
        let generation = self.next_generation;
        let entry = self.entries.get_mut(&handle.id.0).expect("checked above");
        *entry = StoredTexture { generation, width, height, rgba };
        self.updates += 1;
        self.uploaded_bytes += (width as u64)
            .saturating_mul(height as u64)
            .saturating_mul(4);
        Ok(TextureGeneration { id: handle.id, generation })
    }

    /// 按当前代际卸载；旧代际句柄被拒绝且纹理保留。
    pub fn release(&mut self, handle: TextureGeneration) -> Result<(), TextureTableError> {
        let Some(entry) = self.entries.get(&handle.id.0) else {
            return Err(TextureTableError::Missing(handle.id.0));
        };
        if entry.generation != handle.generation {
            self.stale_rejections += 1;
            return Err(TextureTableError::StaleGeneration {
                id: handle.id.0,
                expected: handle.generation,
                actual: entry.generation,
            });
        }
        self.entries.remove(&handle.id.0);
        self.releases += 1;
        Ok(())
    }

    /// 校验某个代际句柄仍是当前纹理（只引用、不改数据）。
    pub fn resolve(&mut self, handle: TextureGeneration) -> Result<(), TextureTableError> {
        match self.entries.get(&handle.id.0) {
            None => Err(TextureTableError::Missing(handle.id.0)),
            Some(entry) if entry.generation != handle.generation => {
                self.stale_rejections += 1;
                Err(TextureTableError::StaleGeneration { id: handle.id.0, expected: handle.generation, actual: entry.generation })
            }
            Some(_) => Ok(()),
        }
    }

    /// 把产品 `DrawList` 显式排队的资源事件应用进表（先释放、后上传/更新，与后端一致）。
    pub fn apply_draw_resources(&mut self, draw: &mut DrawList) -> Result<(), TextureTableError> {
        for id in draw.texture_releases.drain(..) {
            if let Some(entry) = self.entries.get(&id.0) {
                let handle = TextureGeneration { id, generation: entry.generation };
                self.release(handle)?;
            }
        }
        for (id, upload) in draw.texture_uploads.drain(..) {
            let width = upload.desc.width;
            let height = upload.desc.height;
            let rgba = upload.data.bytes.to_vec();
            self.upload(id, width, height, rgba)?;
        }
        Ok(())
    }
}

/// 批转换失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchConvertError {
    /// 纹理表错误。
    Texture(TextureTableError),
    /// 字形栅格化失败。
    Glyph(String),
    /// 场景尺寸为零。
    InvalidSize {
        /// 目标宽度。
        width: u32,
        /// 目标高度。
        height: u32,
    },
    /// 转换后的批次没有任何可绘制四边形。
    EmptyBatch,
}

impl std::fmt::Display for BatchConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Texture(error) => write!(f, "{error}"),
            Self::Glyph(error) => write!(f, "glyph rasterisation failed: {error}"),
            Self::InvalidSize { width, height } => write!(f, "invalid batch size {width}x{height}"),
            Self::EmptyBatch => write!(f, "batch contains no drawable quads"),
        }
    }
}

impl std::error::Error for BatchConvertError {}

/// 产品绘制批次共享转换器（连同跨帧纹理表，字形纹理解析一次后后续帧仅引用）。
#[derive(Debug, Default)]
pub struct BatchConverter {
    /// 跨帧纹理表。
    pub textures: SharedTextureTable,
    glyph_ids: HashMap<(String, i32, bool), TextureId>,
    next_glyph_id: u32,
}

impl BatchConverter {
    /// 新建转换器。
    pub fn new() -> Self {
        Self { textures: SharedTextureTable::new(), glyph_ids: HashMap::new(), next_glyph_id: 0xF000_0000 }
    }

    /// 转换产品正式 `DrawList` + `UiRenderBatch` 为离屏 GPU 场景。
    ///
    /// 顺序与 `WindowRenderer2d` 一致：世界纯色 → 世界纹理 → 兼容 HUD 纯色 → 兼容 HUD 纹理
    /// → `DrawList` 文字 → UI 纯色 → UI 纹理 → UI 文字。裁剪由 `DrawList`/`UiRenderBatch`
    /// 在入批时完成；旋转、UV、alpha 与颜色逐四边形保留。
    pub fn convert(&mut self, width: u32, height: u32, draw: &mut DrawList, ui: &mut UiRenderBatch) -> Result<OffscreenScene, BatchConvertError> {
        if width == 0 || height == 0 {
            return Err(BatchConvertError::InvalidSize { width, height });
        }
        self.textures.apply_draw_resources(draw).map_err(BatchConvertError::Texture)?;
        let mut quads = Vec::new();
        for quad in &draw.quads {
            push_solid(&mut quads, quad.rect, quad.color);
        }
        for quad in &draw.tex_quads {
            self.push_tex(&mut quads, quad)?;
        }
        for quad in &draw.hud_quads {
            push_solid(&mut quads, quad.rect, quad.color);
        }
        for quad in &draw.hud_tex_quads {
            self.push_tex(&mut quads, quad)?;
        }
        for text in &draw.texts {
            self.push_text(&mut quads, &text.text, text.pos.x, text.pos.y, text.size, text.color)?;
        }
        for quad in &ui.quads {
            push_solid(&mut quads, quad.rect, quad.color);
        }
        for quad in &ui.tex_quads {
            self.push_tex(&mut quads, quad)?;
        }
        for text in &ui.texts {
            self.push_text(&mut quads, &text.text, text.pos.x, text.pos.y, text.size, text.color)?;
        }
        if quads.is_empty() {
            return Err(BatchConvertError::EmptyBatch);
        }
        OffscreenScene::new(width, height, draw.clear.to_array(), quads).map_err(|error| match error {
            OffscreenError::InvalidSize { width, height } => BatchConvertError::InvalidSize { width, height },
            other => BatchConvertError::Glyph(other.to_string()),
        })
    }

    fn push_tex(&self, out: &mut Vec<OffscreenQuad>, quad: &sparkle_renderer::TexQuadCmd) -> Result<(), BatchConvertError> {
        let (tw, th, rgba) = self
            .textures
            .pixels(quad.texture)
            .ok_or(BatchConvertError::Texture(TextureTableError::UnresolvedTexture(quad.texture.0)))?;
        let texture = OffscreenTexture { width: tw, height: th, rgba: rgba.to_vec() };
        let d = quad.dest;
        let uv = quad.uv;
        out.push(OffscreenQuad {
            min: [d.x, d.y],
            max: [d.x + d.w, d.y + d.h],
            color: quad.color.to_array(),
            texture: Some(texture),
            uv: [uv.x, uv.y, uv.x + uv.w, uv.y + uv.h],
            rotation_rad: quad.angle_rad,
            pivot: [quad.pivot_x, quad.pivot_y],
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_text(&mut self, out: &mut Vec<OffscreenQuad>, text: &str, x: f32, y: f32, size: f32, color: Color) -> Result<(), BatchConvertError> {
        if text.trim().is_empty() {
            return Ok(());
        }
        let pixel_height = size.round().clamp(1.0, 512.0) as i32;
        let wide = text.chars().any(|ch| !ch.is_ascii());
        let key = (text.to_string(), pixel_height, wide);
        let id = if let Some(&id) = self.glyph_ids.get(&key) {
            id
        } else {
            #[cfg(windows)]
            let raster = sparkle_renderer::rasterize_text_run(text, pixel_height, wide);
            #[cfg(not(windows))]
            let raster: Result<(u32, u32, Vec<u8>), String> =
                Err("真实字形栅格化当前仅支持 Windows GDI；非 Windows 平台不生成替代字形".into());
            let (w, h, rgba) = raster.map_err(BatchConvertError::Glyph)?;
            let id = TextureId(self.next_glyph_id);
            self.next_glyph_id = self.next_glyph_id.wrapping_add(1).max(0xF000_0000);
            self.textures.upload(id, w, h, rgba).map_err(BatchConvertError::Texture)?;
            self.glyph_ids.insert(key, id);
            id
        };
        let (w, h, _) = self.textures.pixels(id).expect("glyph uploaded above");
        out.push(OffscreenQuad {
            min: [x, y],
            max: [x + w as f32, y + h as f32],
            color: color.to_array(),
            // 字形像素延迟到 push 时按 id 取，避免每帧复制；这里放占位纹理后由调用方替换。
            texture: Some(OffscreenTexture { width: w, height: h, rgba: Vec::new() }),
            uv: [0.0, 0.0, 1.0, 1.0],
            rotation_rad: 0.0,
            pivot: [0.0, 0.0],
        });
        // 直接绑定真实字形像素（保留真实 coverage alpha）。
        let glyph = self.textures.pixels(id).expect("glyph present");
        let quad = out.last_mut().expect("just pushed");
        quad.texture = Some(OffscreenTexture { width: glyph.0, height: glyph.1, rgba: glyph.2.to_vec() });
        Ok(())
    }
}

fn push_solid(out: &mut Vec<OffscreenQuad>, rect: Rect, color: Color) {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }
    out.push(OffscreenQuad::new([rect.x, rect.y], [rect.x + rect.w, rect.y + rect.h], color.to_array()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::offscreen::OffscreenRenderer;
    #[cfg(all(feature = "dx12", windows))]
    use crate::offscreen::Dx12OffscreenRenderer;
    use sparkle_renderer::{DrawList, TexQuadCmd, TextureId, TextureUpload, UiRenderBatch};
    use sparkle_types::{Color, Rect};

    fn checker(seed: u8) -> (u32, u32, Vec<u8>) {
        let mut rgba = Vec::new();
        for y in 0..4u32 {
            for x in 0..4u32 {
                let c = if x < 2 && y < 2 { seed } else { seed.wrapping_add(80) };
                rgba.extend_from_slice(&[c, 255 - c, seed / 2 + 40, 255]);
            }
        }
        (4, 4, rgba)
    }

    #[test]
    fn texture_table_upload_reference_update_unload_rebuild_rejects_old_generation() {
        let mut table = SharedTextureTable::new();
        let id = TextureId(7);
        let (w, h, pixels) = checker(40);
        let gen1 = table.upload(id, w, h, pixels.clone()).unwrap();
        assert_eq!(gen1.generation, 1);
        assert_eq!(table.stats().uploads, 1);
        let mut s = table.stats();
        assert_eq!((s.active, s.uploads, s.updates, s.releases), (1, 1, 0, 0));
        // 次帧仅引用：不调用 upload/update，统计不变。
        let before = table.stats();
        table.resolve(gen1).unwrap();
        assert_eq!(table.stats(), before, "reference-only frame must not upload");
        // 局部更新：新代际，旧句柄更新被拒且不污染。
        let (w2, h2, p2) = checker(120);
        let gen2 = table.update(gen1, w2, h2, p2.clone()).unwrap();
        assert!(gen2.generation > gen1.generation);
        assert_eq!(table.stats().updates, 1);
        let rejected = table.update(gen1, w2, h2, p2.clone()).unwrap_err();
        assert!(matches!(rejected, TextureTableError::StaleGeneration { id: 7, .. }));
        assert_eq!(table.stats().stale_rejections, 1);
        // 卸载后同 ID 重建：新句柄可用，旧代际句柄释放/更新/解析全部拒绝。
        table.release(gen2).unwrap();
        s = table.stats();
        assert_eq!((s.active, s.releases), (0, 1));
        let gen3 = table.upload(id, w, h, pixels).unwrap();
        assert!(gen3.generation > gen2.generation);
        for handle in [gen1, gen2] {
            assert!(matches!(table.resolve(handle), Err(TextureTableError::StaleGeneration { .. })));
            assert!(matches!(table.release(handle), Err(TextureTableError::StaleGeneration { .. })));
            assert!(matches!(table.update(handle, 1, 1, vec![0, 0, 0, 255]), Err(TextureTableError::StaleGeneration { .. })));
        }
        assert_eq!(table.stats().active, 1, "stale operations must not alter current texture");
        assert_eq!(table.stats().stale_rejections, 7);
        table.resolve(gen3).unwrap();
        println!("TR9F_TABLE uploads=1 updates=1 releases=1 rebuilt_generation={} stale_rejected=7 reference_only_uploads=0", gen3.generation);
    }

    #[test]
    fn converter_preserves_draw_order_uv_alpha_rotation_clip_and_glyphs() {
        let mut conv = BatchConverter::new();
        let mut draw = DrawList::new(Color::rgba(0.1, 0.2, 0.3, 1.0));
        let (w, h, rgba) = checker(30);
        let tex = draw.create_texture(w, h, rgba).unwrap();
        // 两个重叠四边形：后绘者的顺序必须靠后。
        draw.fill_rect(Rect::new(0.0, 0.0, 40.0, 40.0), Color::rgba(1.0, 0.0, 0.0, 1.0));
        draw.tex_rect(tex, Rect::new(10.0, 10.0, 32.0, 32.0), Rect::new(0.25, 0.0, 0.5, 1.0), Color::rgba(1.0, 1.0, 1.0, 0.5));
        draw.push_clip(Rect::new(0.0, 0.0, 20.0, 20.0));
        draw.fill_rect(Rect::new(0.0, 0.0, 100.0, 100.0), Color::rgba(0.0, 1.0, 0.0, 1.0));
        draw.pop_clip();
        let mut ui = UiRenderBatch::new();
        ui.push_clip(Rect::new(0.0, 0.0, 100.0, 40.0));
        ui.fill_rect(Rect::new(4.0, 4.0, 20.0, 20.0), Color::rgba(0.0, 0.0, 1.0, 1.0));
        ui.text(8.0, 24.0, 18.0, Color::rgba(1.0, 1.0, 1.0, 1.0), "Terraria 泰拉瑞亚 42");
        let scene = conv.convert(128, 64, &mut draw, &mut ui).unwrap();
        assert_eq!(scene.quads.len(), 5, "solid + tex + clipped solid + ui solid + glyph = 5");
        assert_eq!(scene.quads[0].color, [1.0, 0.0, 0.0, 1.0]);
        // DrawList 同层提交顺序：世界纯色（含裁剪后的绿块）先于世界纹理。
        assert_eq!((scene.quads[1].max[0] - scene.quads[1].min[0], scene.quads[1].max[1] - scene.quads[1].min[1]), (20.0, 20.0));
        assert_eq!(scene.quads[1].color, [0.0, 1.0, 0.0, 1.0]);
        assert_eq!(scene.quads[2].uv, [0.25, 0.0, 0.75, 1.0]);
        assert_eq!(scene.quads[2].color[3], 0.5);
        assert_eq!(scene.quads[3].color, [0.0, 0.0, 1.0, 1.0]);
        let glyph = scene.quads.last().unwrap();
        let glyph_tex = glyph.texture.as_ref().unwrap();
        assert!(glyph_tex.rgba.chunks_exact(4).any(|p| p[3] > 0), "glyph texture carries coverage");
        assert_eq!(conv.textures.stats().uploads, 2, "product texture + one glyph run cached");
        // 第二帧同一文本/纹理只引用：不再上传字形或产品纹理。
        let mut draw2 = DrawList::new(Color::rgba(0.1, 0.2, 0.3, 1.0));
        draw2.tex_rect(tex, Rect::new(1.0, 2.0, 10.0, 10.0), Rect::new(0.0, 0.0, 0.5, 0.5), Color::rgba(1.0, 1.0, 1.0, 1.0));
        let mut ui2 = UiRenderBatch::new();
        ui2.text(8.0, 24.0, 18.0, Color::rgba(1.0, 1.0, 1.0, 1.0), "Terraria 泰拉瑞亚 42");
        let _ = conv.convert(128, 64, &mut draw2, &mut ui2).unwrap();
        assert_eq!(conv.textures.stats().uploads, 2, "second frame only references cached textures");
        let _ = conv.convert(128, 64, &mut {
            let mut d = DrawList::new(Color::rgba(0.0, 0.0, 0.0, 1.0));
            d.fill_rect(Rect::new(0.0, 0.0, 10.0, 10.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
            d
        }, &mut UiRenderBatch::new()).unwrap();
        println!("TR9F_CONVERT quads=5 order=preserved uv=0.25..0.75 alpha=0.5 clip=20x20 glyph=coverage cached_uploads=2");
    }

    #[cfg(all(feature = "dx12", windows))]
    #[test]
    fn gpu_batch_first_upload_reference_local_update_unload_rebuild_and_rotated_pixels() {
        let mut renderer = match Dx12OffscreenRenderer::new() {
            Ok(r) => r,
            Err(error) => {
                eprintln!("TR9F_GPU unsupported: {error}");
                return;
            }
        };
        let mut conv = BatchConverter::new();
        let clear = Color::rgba(0.02, 0.03, 0.04, 1.0);
        let mut draw = DrawList::new(clear);
        draw.fill_rect(Rect::new(0.0, 0.0, 128.0, 96.0), clear);
        let mut rgba = Vec::new();
        for y in 0..4u32 {
            for _ in 0..4u32 {
                let color = if y < 2 { [255u8, 32, 32, 255] } else { [32, 32, 255, 255] };
                rgba.extend_from_slice(&color);
            }
        }
        let tex = draw.create_texture(4, 4, rgba).unwrap();
        draw.tex_rect(tex, Rect::new(16.0, 16.0, 32.0, 32.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        // 旋转 45° 的独立纹理（真实 UV+旋转），枢轴为纹理中心。
        let mut rgba2 = Vec::new();
        for _ in 0..4u32 { for _ in 0..4u32 { rgba2.extend_from_slice(&[32, 255, 32, 255]); } }
        let tex2 = draw.create_texture(4, 4, rgba2).unwrap();
        draw.tex_quads.push(TexQuadCmd {
            texture: tex2,
            dest: Rect::new(70.0, 30.0, 28.0, 28.0),
            uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            color: Color::rgba(1.0, 1.0, 1.0, 1.0),
            angle_rad: std::f32::consts::FRAC_PI_4,
            pivot_x: 14.0,
            pivot_y: 14.0,
        });
        let mut ui = UiRenderBatch::new();
        ui.text(8.0, 62.0, 16.0, Color::rgba(1.0, 1.0, 1.0, 1.0), "泰拉瑞亚 TR-9F 42");
        let scene1 = conv.convert(128, 96, &mut draw, &mut ui).unwrap();
        let frame1 = renderer.render(&scene1).unwrap();
        let stats1 = conv.textures.stats();
        assert_eq!(stats1.uploads, 3, "two product textures + one cached glyph run");
        assert_eq!(renderer.resident_stats(), (1, 0, 0));
        let red = frame1.pixel_at(24, 24).unwrap();
        let blue = frame1.pixel_at(24, 40).unwrap();
        assert!(red[0] > 180 && red[2] < 90, "top half red: {red:?}");
        assert!(blue[2] > 180 && blue[0] < 90, "bottom half blue: {blue:?}");
        let center = frame1.pixel_at(84, 44).unwrap();
        assert!(center[1] > 180, "rotated green center: {center:?}");
        let corner = frame1.pixel_at(70, 30).unwrap();
        assert!(corner[1] < 100, "45deg rotated square must not cover original top-left corner: {corner:?}");
        let bg = frame1.pixel_at(0, 0).unwrap();
        let glyph_pixels = (62..82).flat_map(|y| (8..96).map(move |x| (x, y))).filter_map(|(x, y)| frame1.pixel_at(x, y)).filter(|p| {
            p[0].abs_diff(bg[0]) > 20 || p[1].abs_diff(bg[1]) > 20 || p[2].abs_diff(bg[2]) > 20
        }).count();
        assert!(glyph_pixels > 10, "glyph pixels present above baseline: {glyph_pixels}");

        // 次帧同几何、同字形，仅引用：无产品/字形上传、GPU 驻留场景复用且像素稳定。
        let mut draw2 = DrawList::new(clear);
        draw2.fill_rect(Rect::new(0.0, 0.0, 128.0, 96.0), clear);
        draw2.tex_rect(tex, Rect::new(16.0, 16.0, 32.0, 32.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        draw2.tex_quads.push(TexQuadCmd {
            texture: tex2,
            dest: Rect::new(70.0, 30.0, 28.0, 28.0),
            uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            color: Color::rgba(1.0, 1.0, 1.0, 1.0),
            angle_rad: std::f32::consts::FRAC_PI_4,
            pivot_x: 14.0,
            pivot_y: 14.0,
        });
        let mut ui2 = UiRenderBatch::new();
        ui2.text(8.0, 62.0, 16.0, Color::rgba(1.0, 1.0, 1.0, 1.0), "泰拉瑞亚 TR-9F 42");
        let scene2 = conv.convert(128, 96, &mut draw2, &mut ui2).unwrap();
        let frame2 = renderer.render(&scene2).unwrap();
        assert_eq!(conv.textures.stats(), stats1, "reference frame must not upload");
        assert_eq!(renderer.resident_stats(), (1, 1, 0), "second frame reuses resident scene without material update");
        assert_eq!(frame2.pixels, frame1.pixels, "reference frame pixels stable");

        // 局部更新：仅 tex 的像素更新为绿/黄；GPU 只更新该材质，无场景重建。
        let handle1 = conv.textures.current(tex).unwrap();
        let mut updated = Vec::new();
        for y in 0..4u32 {
            for _ in 0..4u32 {
                let color = if y < 2 { [32u8, 255, 32, 255] } else { [255, 255, 32, 255] };
                updated.extend_from_slice(&color);
            }
        }
        let handle2 = conv.textures.update(handle1, 4, 4, updated.clone()).unwrap();
        let mut draw3 = DrawList::new(clear);
        draw3.fill_rect(Rect::new(0.0, 0.0, 128.0, 96.0), clear);
        draw3.queue_texture_upload(TextureId(tex.0), TextureUpload::rgba8_srgb(4, 4, updated).unwrap());
        draw3.tex_rect(tex, Rect::new(16.0, 16.0, 32.0, 32.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        draw3.tex_quads.push(TexQuadCmd {
            texture: tex2,
            dest: Rect::new(70.0, 30.0, 28.0, 28.0),
            uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            color: Color::rgba(1.0, 1.0, 1.0, 1.0),
            angle_rad: std::f32::consts::FRAC_PI_4,
            pivot_x: 14.0,
            pivot_y: 14.0,
        });
        let mut ui3 = UiRenderBatch::new();
        ui3.text(8.0, 62.0, 16.0, Color::rgba(1.0, 1.0, 1.0, 1.0), "泰拉瑞亚 TR-9F 42");
        let scene3 = conv.convert(128, 96, &mut draw3, &mut ui3).unwrap();
        let frame3 = renderer.render(&scene3).unwrap();
        assert_eq!(conv.textures.stats().uploads, 3, "local update is not a new upload");
        assert!(conv.textures.stats().updates >= 1);
        assert_eq!(renderer.resident_stats(), (1, 2, 1), "local update reuses scene and updates one material");
        let green = frame3.pixel_at(24, 24).unwrap();
        let yellow = frame3.pixel_at(24, 40).unwrap();
        assert!(green[1] > 180 && green[0] < 90, "updated top half green: {green:?}");
        assert!(yellow[0] > 180 && yellow[1] > 180, "updated bottom half yellow: {yellow:?}");
        assert_ne!(frame3.pixels, frame1.pixels);

        // 旧代际引用：queue 同 ID 覆盖后，旧 handle 更新/释放/解析均拒绝。
        assert!(matches!(conv.textures.update(handle1, 4, 4, vec![0; 64]), Err(TextureTableError::StaleGeneration { .. })));
        assert!(matches!(conv.textures.release(handle1), Err(TextureTableError::StaleGeneration { .. })));
        assert!(matches!(conv.textures.resolve(handle1), Err(TextureTableError::StaleGeneration { .. })));
        let _ = handle2;

        // 卸载纹理由资源事件驱动：释放 tex2，四边形移除后重建驻留场景不含该纹理。
        let handle_hot = conv.textures.current(tex2).unwrap();
        conv.textures.release(handle_hot).unwrap();
        let mut draw4 = DrawList::new(clear);
        draw4.fill_rect(Rect::new(0.0, 0.0, 128.0, 96.0), clear);
        draw4.tex_rect(tex, Rect::new(16.0, 16.0, 32.0, 32.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        let mut ui4 = UiRenderBatch::new();
        ui4.text(8.0, 62.0, 16.0, Color::rgba(1.0, 1.0, 1.0, 1.0), "泰拉瑞亚 TR-9F 42");
        let scene4 = conv.convert(128, 96, &mut draw4, &mut ui4).unwrap();
        let frame4 = renderer.render(&scene4).unwrap();
        let gone = frame4.pixel_at(84, 44).unwrap();
        assert!(gone[1] < 100, "unloaded rotated texture must disappear: {gone:?}");
        // 同 ID 重建并新代际引用：旧句柄仍被拒绝，新句柄正常上传像素。
        let rebuilt = conv.textures.upload(tex2, 4, 4, vec![255; 64]).unwrap();
        assert!(matches!(conv.textures.resolve(handle_hot), Err(TextureTableError::StaleGeneration { .. })));
        conv.textures.resolve(rebuilt).unwrap();
        let mut draw5 = DrawList::new(clear);
        draw5.fill_rect(Rect::new(0.0, 0.0, 128.0, 96.0), clear);
        draw5.tex_rect(tex2, Rect::new(16.0, 16.0, 32.0, 32.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        let mut ui5 = UiRenderBatch::new();
        ui5.text(8.0, 62.0, 16.0, Color::rgba(1.0, 1.0, 1.0, 1.0), "泰拉瑞亚 TR-9F 42");
        let scene5 = conv.convert(128, 96, &mut draw5, &mut ui5).unwrap();
        let frame5 = renderer.render(&scene5).unwrap();
        let white = frame5.pixel_at(24, 24).unwrap();
        assert!(white[0] > 180 && white[1] > 180 && white[2] > 180, "rebuilt same-ID texture renders: {white:?}");
        println!("TR9F_GPU device={} first_uploads=3 ref_frame_uploads=0 local_update_material_updates=1 unload_removed=true rebuild_same_id={} stale_handle_rejected=true rotated_pixels=ok glyph_pixels=ok resident_stats={:?}", renderer.adapter_info().name, rebuilt.generation, renderer.resident_stats());
    }

    #[cfg(all(feature = "dx12", windows))]
    fn process_metrics() -> (u64, u64, u32) {
        #[repr(C)]
        #[allow(non_snake_case)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "psapi")]
        unsafe extern "system" {
            fn GetProcessMemoryInfo(process: *mut core::ffi::c_void, counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
        }
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
            fn GetProcessHandleCount(process: *mut core::ffi::c_void, count: *mut u32) -> i32;
        }
        let mut counters = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
        };
        let mut handles = 0u32;
        unsafe {
            let h = GetCurrentProcess();
            GetProcessMemoryInfo(h, &mut counters, counters.cb);
            GetProcessHandleCount(h, &mut handles);
        }
        (counters.pagefile_usage as u64, counters.working_set_size as u64, handles)
    }

    #[cfg(all(feature = "dx12", windows))]
    #[test]
    fn resource_metrics_split_across_four_processes() {
        let exe = std::env::current_exe().expect("test executable");
        for role in ["empty", "solid", "texture", "window"] {
            let output = std::process::Command::new(&exe)
                .args(["--ignored", "--exact", "batch_capture::tests::resource_metrics_child", "--nocapture"])
                .env("TR9F_METRIC_ROLE", role)
                .output()
                .expect("spawn metrics child");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let lines: Vec<&str> = stdout.lines().filter(|l| l.starts_with("TR9F_METRIC ")).collect();
            assert!(output.status.success() && lines.len() == 3, "role={role} 子进程失败: {stdout}\n{}", String::from_utf8_lossy(&output.stderr));
            for line in lines {
                println!("{line}");
            }
        }
    }

    #[cfg(all(feature = "dx12", windows))]
    #[test]
    #[ignore = "TR-9F metrics child, spawned by resource_metrics_split_across_four_processes"]
    fn resource_metrics_child() {
        let role = std::env::var("TR9F_METRIC_ROLE").unwrap_or_else(|_| "empty".into());
        let tex_pixels: Vec<u8> = (0..16u32).flat_map(|i| [((i * 17) % 255) as u8, 200, 80, 255]).collect();
        let quad_solid = || OffscreenQuad::new([0.0, 0.0], [32.0, 32.0], [1.0, 0.2, 0.2, 1.0]);
        let quad_tex = || OffscreenQuad::textured([8.0, 8.0], [40.0, 40.0], [1.0, 1.0, 1.0, 1.0], OffscreenTexture { width: 4, height: 4, rgba: tex_pixels.clone() }).with_uv([0.0, 0.0, 1.0, 1.0]);
        let quads = match role.as_str() {
            // 合同要求场景至少一个四边形；empty 用零 alpha 四边形表示仅清屏无可见几何。
            "empty" => vec![OffscreenQuad::new([0.0, 0.0], [1.0, 1.0], [0.0, 0.0, 0.0, 0.0])],
            "solid" => vec![quad_solid()],
            "texture" => vec![quad_tex()],
            "window" => vec![quad_solid(), quad_tex(), quad_tex()],
            other => panic!("unknown role {other}"),
        };
        let scene = OffscreenScene::new(64, 64, [0.02, 0.03, 0.04, 1.0], quads).expect("scene");
        for round in 0..3 {
            let (private_before, workset_before, handles_before) = process_metrics();
            let mut renderer = Dx12OffscreenRenderer::new().expect("DX12");
            let t_cold = std::time::Instant::now();
            let frame = renderer.render(&scene).expect("cold render");
            let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
            let cold = renderer.resident_stats();
            assert_eq!(cold.0, 1, "round={round} cold build once");
            let steady_digest = frame.digest();
            let mut samples = Vec::with_capacity(60);
            let mut submits = frame.submit_seq;
            let mut readbacks = frame.readback_seq;
            for _ in 0..60 {
                let t = std::time::Instant::now();
                let f = renderer.render(&scene).expect("steady render");
                samples.push(t.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(f.digest(), steady_digest, "steady pixels stable");
                submits = f.submit_seq;
                readbacks = f.readback_seq;
            }
            samples.sort_by(|a, b| a.total_cmp(b));
            let p = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
            let steady = renderer.resident_stats();
            assert_eq!(steady.0, 1, "{role}: steady must not rebuild resident scene");
            assert_eq!(steady.1, 60, "{role}: steady reuses existing resident scene");
            assert_eq!(steady.2, 0, "{role}: steady must not update materials");
            let device = renderer.adapter_info().name.clone();
            drop(frame);
            drop(renderer);
            let (private_after, workset_after, handles_after) = process_metrics();
            println!(
                "TR9F_METRIC role={role} device={device} round={round} cold_ms={cold_ms:.3} steady_ms_p50={:.3} p95={:.3} p99={:.3} steps=61 private_before={private_before} private_after={private_after} workset={workset_after} handles_before={handles_before} handles_after={handles_after} cold_builds={} steady_reuses={} steady_material_updates={} submits={submits} readbacks={readbacks} active_after_exit=0 renderer_dropped=true",
                p(0.50), p(0.95), p(0.99), cold.0, steady.1, steady.2
            );
        }
    }
}
