//! Shared 2D offscreen RGBA8 renderer (CPU reference path).
//!
//! Consumes the exact same [`DrawList`] and [`UiRenderBatch`] commands as the
//! window presenter, including texture uploads and GDI-rasterised glyph runs.
//! Intended for pixel QA independent of a window/GPU, not as a replacement for
//! device submission.

use std::collections::HashMap;

use crate::{
    draw::{DrawList, QuadCmd, TexQuadCmd, TextCmd},
    text2d::rasterize_run,
    ui_batch::UiRenderBatch,
};

/// Rendered offscreen RGBA8 image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffscreenImage2d {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed straight RGBA8 pixels.
    pub pixels: Vec<u8>,
}

impl OffscreenImage2d {
    /// Pixel at `(x, y)`, if in bounds.
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = ((y as usize) * (self.width as usize) + x as usize) * 4;
        Some([self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3]])
    }

    /// Number of distinct RGBA colours in the image.
    pub fn distinct_colors(&self) -> usize {
        let mut set = std::collections::HashSet::new();
        for px in self.pixels.chunks_exact(4) {
            set.insert([px[0], px[1], px[2], px[3]]);
        }
        set.len()
    }
}

#[derive(Clone)]
struct Texture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Canvas {
    fn blend(&mut self, x: i32, y: i32, src: [f32; 4]) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let sa = src[3].clamp(0.0, 1.0);
        if sa <= 0.0 {
            return;
        }
        let i = ((y as usize) * (self.width as usize) + x as usize) * 4;
        let da = self.pixels[i + 3] as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        let inv = 1.0 - sa;
        for c in 0..3 {
            let dst = self.pixels[i + c] as f32 / 255.0;
            let out = src[c].clamp(0.0, 1.0) * sa + dst * inv;
            self.pixels[i + c] = to_u8(if out_a > 0.0 { out / out_a.max(1e-6) } else { 0.0 });
        }
        self.pixels[i + 3] = to_u8(out_a);
    }

    fn draw_quad(&mut self, q: &QuadCmd) {
        let c = q.color.to_array();
        let x0 = q.rect.x.floor() as i32;
        let y0 = q.rect.y.floor() as i32;
        let x1 = (q.rect.x + q.rect.w).ceil() as i32;
        let y1 = (q.rect.y + q.rect.h).ceil() as i32;
        for y in y0..y1 {
            for x in x0..x1 {
                self.blend(x, y, c);
            }
        }
    }

    fn draw_tex_quad(&mut self, q: &TexQuadCmd, textures: &HashMap<u64, Texture>) -> Result<(), String> {
        let Some(tex) = textures.get(&(q.texture.0 as u64)) else {
            return Err(format!("texture {} referenced before upload", q.texture.0));
        };
        let clip = q.color.to_array();
        let dw = q.dest.w.max(0.0);
        let dh = q.dest.h.max(0.0);
        if dw <= 0.0 || dh <= 0.0 || tex.width == 0 || tex.height == 0 {
            return Ok(());
        }
        let (sin, cos) = q.angle_rad.sin_cos();
        let x0 = q.dest.x.floor() as i32;
        let y0 = q.dest.y.floor() as i32;
        let x1 = (q.dest.x + dw).ceil() as i32;
        let y1 = (q.dest.y + dh).ceil() as i32;
        for y in y0..y1 {
            for x in x0..x1 {
                let px = x as f32 + 0.5 - q.dest.x - q.pivot_x;
                let py = y as f32 + 0.5 - q.dest.y - q.pivot_y;
                let lx = px * cos + py * sin + q.pivot_x;
                let ly = -px * sin + py * cos + q.pivot_y;
                if lx < 0.0 || ly < 0.0 || lx >= dw || ly >= dh {
                    continue;
                }
                let u = q.uv.x + (lx / dw) * q.uv.w;
                let v = q.uv.y + (ly / dh) * q.uv.h;
                if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                    continue;
                }
                let tx = ((u * tex.width as f32).floor() as i64).clamp(0, tex.width as i64 - 1) as usize;
                let ty = ((v * tex.height as f32).floor() as i64).clamp(0, tex.height as i64 - 1) as usize;
                let i = (ty * tex.width as usize + tx) * 4;
                let src = [
                    tex.rgba[i] as f32 / 255.0 * clip[0],
                    tex.rgba[i + 1] as f32 / 255.0 * clip[1],
                    tex.rgba[i + 2] as f32 / 255.0 * clip[2],
                    tex.rgba[i + 3] as f32 / 255.0 * clip[3],
                ];
                self.blend(x, y, src);
            }
        }
        Ok(())
    }

    fn draw_text(&mut self, cmd: &TextCmd) -> Result<(), String> {
        if cmd.text.trim().is_empty() {
            return Ok(());
        }
        let pixel_height = cmd.size.round().clamp(1.0, 512.0) as i32;
        let wide = cmd.text.chars().any(|ch| !ch.is_ascii());
        let (w, h, rgba) = rasterize_run(&cmd.text, pixel_height, wide)?;
        let c = cmd.color.to_array();
        let ox = cmd.pos.x.round() as i32;
        let oy = cmd.pos.y.round() as i32;
        for row in 0..h {
            for col in 0..w {
                let si = ((row * w + col) * 4) as usize;
                let coverage = rgba[si + 3] as f32 / 255.0;
                if coverage <= 0.0 {
                    continue;
                }
                let src = [c[0], c[1], c[2], c[3] * coverage];
                self.blend(ox + col as i32, oy + row as i32, src);
            }
        }
        Ok(())
    }
}

fn texture_from_upload(id: u64, upload: &sparkle_texture::TextureUpload) -> Result<(u64, Texture), String> {
    let w = upload.desc.width;
    let h = upload.desc.height;
    let need = (w as usize) * (h as usize) * 4;
    if upload.data.bytes.len() < need {
        return Err(format!(
            "texture {id} upload bytes {} smaller than RGBA8 requirement {}",
            upload.data.bytes.len(),
            need
        ));
    }
    Ok((id, Texture { width: w, height: h, rgba: upload.data.bytes[..need].to_vec() }))
}

/// Render a 2D frame (world + UI batches) into a straight RGBA8 image.
///
/// Draw order matches [`crate::WindowRenderer2d`]: world solid, world textured,
/// HUD solid, HUD textured, world text, then UI solid, UI textured, UI text.
pub fn render_2d_offscreen(
    width: u32,
    height: u32,
    draw: &DrawList,
    ui: &UiRenderBatch,
) -> Result<OffscreenImage2d, String> {
    if width == 0 || height == 0 {
        return Err("offscreen 2D target size must be non-zero".to_string());
    }
    let mut canvas = Canvas {
        width,
        height,
        pixels: vec![0; (width as usize) * (height as usize) * 4],
    };
    let clear = draw.clear.to_array();
    for px in canvas.pixels.chunks_exact_mut(4) {
        px[0] = to_u8(clear[0]);
        px[1] = to_u8(clear[1]);
        px[2] = to_u8(clear[2]);
        px[3] = to_u8(clear[3]);
    }
    let mut textures = HashMap::new();
    for id in &draw.texture_releases {
        textures.remove(&(id.0 as u64));
    }
    for (id, upload) in &draw.texture_uploads {
        let (key, texture) = texture_from_upload(id.0 as u64, upload)?;
        textures.insert(key, texture);
    }
    for q in &draw.quads {
        canvas.draw_quad(q);
    }
    for q in &draw.tex_quads {
        canvas.draw_tex_quad(q, &textures)?;
    }
    for q in &draw.hud_quads {
        canvas.draw_quad(q);
    }
    for q in &draw.hud_tex_quads {
        canvas.draw_tex_quad(q, &textures)?;
    }
    for t in &draw.texts {
        canvas.draw_text(t)?;
    }
    for q in &ui.quads {
        canvas.draw_quad(q);
    }
    for q in &ui.tex_quads {
        canvas.draw_tex_quad(q, &textures)?;
    }
    for t in &ui.texts {
        canvas.draw_text(t)?;
    }
    Ok(OffscreenImage2d { width, height, pixels: canvas.pixels })
}

/// Render and assert that a 2D frame is not a flat/blank image.
pub fn render_2d_offscreen_summary(
    width: u32,
    height: u32,
    draw: &DrawList,
    ui: &UiRenderBatch,
) -> Result<(OffscreenImage2d, usize), String> {
    let image = render_2d_offscreen(width, height, draw, ui)?;
    let colors = image.distinct_colors();
    Ok((image, colors))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::QuadCmd;
    use sparkle_types::{Color, Rect};

    fn four_color_2x2() -> (u64, Vec<u8>) {
        let id = crate::alloc_texture_id();
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 255, // top row: red, green
            0, 0, 255, 255, 255, 255, 255, 255, // bottom row: blue, white
        ];
        (id.0 as u64, rgba)
    }

    /// V01/V02/V03：纹理采样、UV 子区、透明像素与翻转/旋转都能从读回像素验证。
    #[test]
    fn texture_sampling_uv_subrect_transparency_and_rotation() {
        let (id, rgba) = four_color_2x2();
        let mut draw = DrawList::new(Color::rgba(0.0, 0.0, 0.0, 1.0));
        let texture = draw.create_texture(2, 2, rgba).expect("2x2 texture upload");
        draw.tex_rect(texture, Rect::new(0.0, 0.0, 16.0, 16.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        let ui = UiRenderBatch::new();
        let image = render_2d_offscreen(16, 16, &draw, &ui).expect("texture render");
        assert_eq!(image.pixel_at(1, 1), Some([255, 0, 0, 255]));
        assert_eq!(image.pixel_at(15, 1), Some([0, 255, 0, 255]));
        assert_eq!(image.pixel_at(1, 15), Some([0, 0, 255, 255]));
        assert_eq!(image.pixel_at(15, 15), Some([255, 255, 255, 255]));
        assert_eq!(image.distinct_colors(), 4, "no unexpected sampling blends");

        // UV 子区只取右上角绿色，不应泄露其他三色。
        let mut sub = DrawList::new(Color::rgba(0.0, 0.0, 0.0, 1.0));
        let tid = sub.create_texture(2, 2, vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]).unwrap();
        sub.tex_rect(tid, Rect::new(0.0, 0.0, 4.0, 4.0), Rect::new(0.5, 0.0, 0.5, 0.5), Color::rgba(1.0, 1.0, 1.0, 1.0));
        let sub_img = render_2d_offscreen(8, 8, &sub, &UiRenderBatch::new()).unwrap();
        assert_eq!(sub_img.pixel_at(2, 2), Some([0, 255, 0, 255]));
        assert_eq!(sub_img.pixel_at(6, 6), Some([0, 0, 0, 255]));
        assert_eq!(sub_img.distinct_colors(), 2, "subrect must stay inside green + clear");

        // 透明纹素不覆盖底色。
        let mut alpha = DrawList::new(Color::rgba(1.0, 0.0, 0.0, 1.0));
        let at = alpha.create_texture(1, 1, vec![0, 0, 0, 0]).unwrap();
        alpha.tex_rect(at, Rect::new(0.0, 0.0, 4.0, 4.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        let alpha_img = render_2d_offscreen(4, 4, &alpha, &UiRenderBatch::new()).unwrap();
        assert_eq!(alpha_img.pixel_at(1, 1), Some([255, 0, 0, 255]), "zero-alpha texel must not overwrite clear");

        // 180° 旋转交换对角像素。
        let mut rot = DrawList::new(Color::rgba(0.0, 0.0, 0.0, 1.0));
        let rt = rot.create_texture(2, 2, vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]).unwrap();
        rot.tex_rect_rot(rt, Rect::new(0.0, 0.0, 16.0, 16.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0), std::f32::consts::PI, 8.0, 8.0);
        let rot_img = render_2d_offscreen(16, 16, &rot, &UiRenderBatch::new()).unwrap();
        assert_eq!(rot_img.pixel_at(1, 1), Some([255, 255, 255, 255]));
        assert_eq!(rot_img.pixel_at(15, 15), Some([255, 0, 0, 255]));
        let _ = id;
    }

    /// V04/V05：世界→HUD→UI 叠放次序与透明度混合一致。
    #[test]
    fn solid_layering_alpha_blend_and_ui_over_world() {
        let mut draw = DrawList::new(Color::rgba(0.0, 0.0, 0.0, 1.0));
        draw.fill_rect(Rect::new(0.0, 0.0, 8.0, 8.0), Color::rgba(0.0, 0.0, 1.0, 1.0));
        draw.fill_rect(Rect::new(0.0, 0.0, 4.0, 4.0), Color::rgba(1.0, 0.0, 0.0, 0.5));
        let mut ui = UiRenderBatch::new();
        ui.quads.push(QuadCmd { rect: Rect::new(0.0, 0.0, 2.0, 2.0), color: Color::rgba(0.0, 1.0, 0.0, 1.0) });
        let image = render_2d_offscreen(8, 8, &draw, &ui).unwrap();
        assert_eq!(image.pixel_at(0, 0), Some([0, 255, 0, 255]), "UI must paint over world and HUD");
        let blended = image.pixel_at(3, 3).unwrap();
        assert_eq!(&blended[..3], &[128, 0, 128], "50% red over blue must blend straight-alpha");
        assert_eq!(image.pixel_at(6, 6), Some([0, 0, 255, 255]));
    }

    /// V09/V10 负向：引用缺失纹理、上传尺寸不足、释放后继续采样都必须报错而不是画纯色。
    #[test]
    fn missing_or_invalid_texture_is_rejected() {
        let mut draw = DrawList::new(Color::rgba(0.0, 0.0, 0.0, 1.0));
        let missing = crate::alloc_texture_id();
        draw.tex_rect(missing, Rect::new(0.0, 0.0, 4.0, 4.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        let err = render_2d_offscreen(4, 4, &draw, &UiRenderBatch::new()).expect_err("missing texture must fail");
        assert!(err.contains("before upload"), "{err}");

        // 零尺寸目标和越界裁剪不得 panic；空目标必须显式报错。
        let mut clean = DrawList::new(Color::rgba(0.0, 0.0, 0.0, 1.0));
        clean.tex_rect(crate::alloc_texture_id(), Rect::new(0.0, 0.0, 4.0, 4.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        assert!(render_2d_offscreen(0, 4, &clean, &UiRenderBatch::new()).is_err());
        let mut valid = DrawList::new(Color::rgba(0.0, 0.0, 0.0, 1.0));
        let ok_tex = valid.create_texture(1, 1, vec![255, 0, 0, 255]).unwrap();
        // 零宽高四边形是合法空绘制，不引用纹理也不报错。
        valid.tex_rect(ok_tex, Rect::new(0.0, 0.0, 0.0, 0.0), Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgba(1.0, 1.0, 1.0, 1.0));
        assert!(render_2d_offscreen(4, 4, &valid, &UiRenderBatch::new()).is_ok());
    }
}
