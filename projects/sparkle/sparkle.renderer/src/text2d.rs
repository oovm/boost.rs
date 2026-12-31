//! CPU text rasterisation and atlas cache for the D3D12 2D window presenter.
//!
//! Runs are rasterised through the system GDI font engine (system fonts, no
//! bundled font assets) into coverage bitmaps, then packed into a single
//! persistent RGBA8 atlas texture.  The atlas is re-uploaded only when a new
//! `(text, pixel size)` run is first seen, so steady-state frames add no
//! texture uploads.

use std::collections::HashMap;
use std::mem::size_of;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DeleteDC, DeleteObject, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DrawTextW, FF_DONTCARE, FW_NORMAL,
    HGDIOBJ, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, DT_CALCRECT,
    DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, TRANSPARENT,
};

/// High texture-id range reserved for presenter-owned atlas textures.
pub(crate) const TEXT_ATLAS_TEXTURE_ID: u32 = 0xFFFF_FF00;

const MAX_ATLAS_DIM: u32 = 4096;
const INITIAL_ATLAS_W: u32 = 512;
const INITIAL_ATLAS_H: u32 = 256;
const PADDING: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TextUv {
    pub(crate) u0: f32,
    pub(crate) v0: f32,
    pub(crate) u1: f32,
    pub(crate) v1: f32,
}

/// One rasterised text command positioned in the atlas.
#[derive(Debug, Clone)]
pub(crate) struct PlacedText {
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) uv: TextUv,
}

struct CachedRun {
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    placement: Option<(u32, u32)>,
}

impl CachedRun {
    fn uv(&self, atlas_w: u32, atlas_h: u32) -> TextUv {
        let (x, y) = self.placement.expect("placed run has an atlas position");
        TextUv {
            u0: x as f32 / atlas_w as f32,
            v0: y as f32 / atlas_h as f32,
            u1: (x + self.width) as f32 / atlas_w as f32,
            v1: (y + self.height) as f32 / atlas_h as f32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RunKey {
    text: String,
    pixel_height: i32,
    wide: bool,
}

pub(crate) struct TextAtlas {
    runs: Vec<CachedRun>,
    index: HashMap<RunKey, usize>,
    atlas_w: u32,
    atlas_h: u32,
    pixels: Vec<u8>,
    next_x: u32,
    next_y: u32,
    row_h: u32,
    dirty: bool,
    last_layout_runs: usize,
}

impl Default for TextAtlas {
    fn default() -> Self {
        Self {
            runs: Vec::new(),
            index: HashMap::new(),
            atlas_w: INITIAL_ATLAS_W,
            atlas_h: INITIAL_ATLAS_H,
            pixels: vec![0; INITIAL_ATLAS_W as usize * INITIAL_ATLAS_H as usize * 4],
            next_x: 0,
            next_y: 0,
            row_h: 0,
            dirty: false,
            last_layout_runs: 0,
        }
    }
}

impl TextAtlas {
    fn key_for(text: &str, size: f32) -> RunKey {
        RunKey {
            text: text.to_string(),
            pixel_height: size.round().clamp(1.0, 512.0) as i32,
            wide: text.chars().any(|ch| !ch.is_ascii()),
        }
    }

    /// Returns the run's placement using the atlas's current dimensions.
    ///
    /// Call after all runs for a frame are ensured so a later atlas growth in
    /// the same frame cannot leave earlier quads with stale UVs.
    pub(crate) fn lookup(&self, text: &str, size: f32) -> Option<PlacedText> {
        if text.trim().is_empty() {
            return None;
        }
        let key = Self::key_for(text, size);
        let idx = *self.index.get(&key)?;
        let run = &self.runs[idx];
        run.placement.map(|_| PlacedText {
            width: run.width as f32,
            height: run.height as f32,
            uv: run.uv(self.atlas_w, self.atlas_h),
        })
    }

    pub(crate) fn ensure_run(&mut self, text: &str, size: f32) -> Result<Option<PlacedText>, String> {
        if text.trim().is_empty() {
            return Ok(None);
        }
        let key = Self::key_for(text, size);
        let pixel_height = key.pixel_height;
        let wide = key.wide;
        if let Some(&idx) = self.index.get(&key) {
            let run = &self.runs[idx];
            return Ok(run.placement.map(|_| PlacedText {
                width: run.width as f32,
                height: run.height as f32,
                uv: run.uv(self.atlas_w, self.atlas_h),
            }));
        }

        let (width, height, pixels) = rasterize_run(text, pixel_height, wide)?;
        if width > MAX_ATLAS_DIM || height > MAX_ATLAS_DIM {
            return Err(format!(
                "text run {text:?} rasterises to {width}x{height}, exceeding atlas limit {MAX_ATLAS_DIM}"
            ));
        }
        let idx = self.runs.len();
        self.runs.push(CachedRun { pixels, width, height, placement: None });
        self.index.insert(key, idx);
        self.dirty = true;

        let needed_w = width + PADDING * 2;
        let needed_h = height + PADDING;
        if needed_w > self.atlas_w {
            let target = next_power_of_two(needed_w).min(MAX_ATLAS_DIM);
            if target <= self.atlas_w {
                return Err(format!("text run {text:?} exceeds atlas width"));
            }
            self.atlas_w = target;
            self.repack()?;
        } else if self.next_x + needed_w > self.atlas_w
            || self.next_y + self.row_h + needed_h > self.atlas_h
        {
            // Shelf full or run does not fit in current height: first try a
            // fresh shelf layout, then grow height when necessary.
            if let Err(()) = self.try_place_all(self.atlas_w, self.atlas_h) {
                self.grow_height(needed_h)?;
                self.repack()?;
            } else {
                self.commit_layout()?;
            }
        } else {
            self.place_one(idx)?;
        }

        let run = &self.runs[idx];
        let placed = run.placement.map(|_| PlacedText {
            width: run.width as f32,
            height: run.height as f32,
            uv: run.uv(self.atlas_w, self.atlas_h),
        });
        Ok(placed)
    }

    fn place_one(&mut self, idx: usize) -> Result<(), String> {
        let run = &self.runs[idx];
        let w = run.width + PADDING * 2;
        let h = run.height + PADDING;
        if self.next_x + w > self.atlas_w || self.next_y + self.row_h + h > self.atlas_h {
            return Err("shelf full".into());
        }
        let x = self.next_x + PADDING;
        let y = self.next_y + PADDING;
        let (rw, rh, src) = (run.width, run.height, run.pixels.clone());
        self.blit(x, y, rw, rh, &src);
        let run = &mut self.runs[idx];
        run.placement = Some((x, y));
        self.next_x += w;
        if h > self.row_h {
            self.row_h = h;
        }
        Ok(())
    }

    fn grow_height(&mut self, needed_h: u32) -> Result<(), String> {
        let mut target = next_power_of_two((self.atlas_h + needed_h).max(self.atlas_h * 2));
        if target > MAX_ATLAS_DIM {
            target = MAX_ATLAS_DIM;
        }
        if target <= self.atlas_h {
            return Err("text atlas height exhausted".into());
        }
        self.atlas_h = target;
        Ok(())
    }

    fn repack(&mut self) -> Result<(), String> {
        loop {
            match self.try_place_all(self.atlas_w, self.atlas_h) {
                Ok(()) => return self.commit_layout(),
                Err(()) => self.grow_height(1)?,
            }
        }
    }

    fn try_place_all(&mut self, atlas_w: u32, atlas_h: u32) -> Result<(), ()> {
        let mut x = 0u32;
        let mut y = 0u32;
        let mut row_h = 0u32;
        for run in &mut self.runs {
            let w = run.width + PADDING * 2;
            let h = run.height + PADDING;
            if w > atlas_w {
                return Err(());
            }
            if x + w > atlas_w {
                x = 0;
                y += row_h;
                row_h = 0;
            }
            if y + h > atlas_h {
                return Err(());
            }
            run.placement = Some((x + PADDING, y + PADDING));
            x += w;
            row_h = row_h.max(h);
        }
        self.next_x = x;
        self.next_y = y;
        self.row_h = row_h;
        Ok(())
    }

    fn commit_layout(&mut self) -> Result<(), String> {
        self.pixels
            .resize(self.atlas_w as usize * self.atlas_h as usize * 4, 0);
        self.pixels.fill(0);
        // Snapshot placements first so blit can borrow pixels mutably while
        // reading each run's coverage bitmap.
        let placements: Vec<(u32, u32, u32, u32)> = self
            .runs
            .iter()
            .map(|run| {
                let (x, y) = run.placement.unwrap_or((0, 0));
                (x, y, run.width, run.height)
            })
            .collect();
        for (idx, (x, y, w, h)) in placements.into_iter().enumerate() {
            let src = self.runs[idx].pixels.clone();
            self.blit(x, y, w, h, &src);
        }
        self.dirty = true;
        Ok(())
    }

    fn blit(&mut self, x: u32, y: u32, w: u32, h: u32, src: &[u8]) {
        let dst_stride = self.atlas_w as usize * 4;
        let row_bytes = w as usize * 4;
        for row in 0..h as usize {
            let dst = (y as usize + row) * dst_stride + x as usize * 4;
            let src_start = row * row_bytes;
            if src_start + row_bytes <= src.len() && dst + row_bytes <= self.pixels.len() {
                self.pixels[dst..dst + row_bytes]
                    .copy_from_slice(&src[src_start..src_start + row_bytes]);
            }
        }
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(crate) fn mark_clean(&mut self) {
        self.dirty = false;
    }

    /// Creates the upload payload when the atlas has changed.
    pub(crate) fn pending_upload(&self) -> Option<(u64, u32, u32, Vec<u8>)> {
        if !self.dirty || self.runs.is_empty() {
            return None;
        }
        Some((TEXT_ATLAS_TEXTURE_ID as u64, self.atlas_w, self.atlas_h, self.pixels.clone()))
    }

    #[cfg(test)]
    pub(crate) fn atlas_pixels(&self) -> &[u8] {
        &self.pixels
    }

    #[cfg(test)]
    pub(crate) fn run_count(&self) -> usize {
        self.runs.len()
    }

    #[cfg(test)]
    pub(crate) fn atlas_size(&self) -> (u32, u32) {
        (self.atlas_w, self.atlas_h)
    }
}

fn next_power_of_two(value: u32) -> u32 {
    if value <= 1 { 1 } else { value.next_power_of_two() }
}

/// 将一行真实系统字形栅格化为白底透明背景的 RGBA8 图块，供 GPU 纹理上传与共享离屏核验使用。
pub fn rasterize_text_run(text: &str, pixel_height: i32, wide: bool) -> Result<(u32, u32, Vec<u8>), String> {
    rasterize_run(text, pixel_height, wide)
}

pub(crate) fn rasterize_run(text: &str, pixel_height: i32, wide: bool) -> Result<(u32, u32, Vec<u8>), String> {
    let normalized: String = text
        .chars()
        .map(|ch| if ch == '\n' || ch == '\r' || ch == '\t' { ' ' } else { ch })
        .collect();
    let mut wide_text: Vec<u16> = normalized.encode_utf16().collect();
    if wide_text.is_empty() {
        return Ok((1, 1, vec![0; 4]));
    }
    let face: Vec<u16> = if wide {
        "Microsoft YaHei UI".encode_utf16().chain(std::iter::once(0)).collect()
    } else {
        "Segoe UI".encode_utf16().chain(std::iter::once(0)).collect()
    };

    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err("text rasteriser: CreateCompatibleDC failed".into());
        }
        let font = CreateFontW(
            -pixel_height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(face.as_ptr()),
        );
        if font.is_invalid() {
            let _ = DeleteDC(dc);
            return Err("text rasteriser: CreateFontW failed".into());
        }
        let old_font: HGDIOBJ = SelectObject(dc, font.into());
        let mut measure = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let measure_format: DRAW_TEXT_FORMAT =
            DT_CALCRECT | DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX;
        DrawTextW(dc, &mut wide_text, &mut measure, measure_format);
        let width = (measure.right - measure.left).max(1) as u32;
        let height = (measure.bottom - measure.top).max(1) as u32;

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bitmap = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) => bitmap,
            Err(error) => {
                let _ = SelectObject(dc, old_font);
                let _ = DeleteObject(font.into());
                let _ = DeleteDC(dc);
                return Err(format!("text rasteriser: CreateDIBSection failed: {error}"));
            }
        };
        if bits.is_null() {
            let _ = DeleteObject(bitmap.into());
            let _ = SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            return Err("text rasteriser: DIB points at null".into());
        }
        let old_bitmap: HGDIOBJ = SelectObject(dc, bitmap.into());
        let _ = SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        let mut draw_rect = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
        let draw_format: DRAW_TEXT_FORMAT = DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX;
        DrawTextW(dc, &mut wide_text, &mut draw_rect, draw_format);

        let bgra = std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize);
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        let mut lit = false;
        for chunk in bgra.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
            let (src, dst) = chunk;
            // White text on a zeroed black DIB: the red channel is coverage.
            let coverage = src[2].max(src[1]).max(src[0]);
            if coverage != 0 {
                lit = true;
            }
            dst[0] = 255;
            dst[1] = 255;
            dst[2] = 255;
            dst[3] = coverage;
        }

        let _ = SelectObject(dc, old_bitmap);
        let _ = DeleteObject(bitmap.into());
        let _ = SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);

        if !lit {
            // Glyphs may be unsupported by the chosen face; report a failed
            // rasterisation instead of silently drawing an invisible quad.
            return Err(format!("text rasteriser produced no coverage for {text:?}"));
        }
        Ok((width, height, rgba))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterises_ascii_and_cjk_with_coverage() {
        let mut atlas = TextAtlas::default();
        let ascii = atlas.ensure_run("Hello 42", 20.0).expect("ascii run").expect("ascii placement");
        let cjk = atlas.ensure_run("中文测试", 20.0).expect("cjk run").expect("cjk placement");
        assert!(ascii.width > 10.0 && ascii.height >= 10.0, "ascii run {ascii:?}");
        assert!(cjk.width > 10.0 && cjk.height >= 10.0, "cjk run {cjk:?}");
        assert!(atlas.is_dirty());
        let (_, w, h, pixels) = atlas.pending_upload().expect("dirty atlas upload");
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        assert!(pixels.chunks_exact(4).any(|p| p[3] > 0), "atlas contains coverage");
        assert_eq!(atlas.run_count(), 2);
    }

    #[test]
    fn reuses_cached_runs_and_grows_atlas_for_many_strings() {
        let mut atlas = TextAtlas::default();
        let first = atlas.ensure_run("Reusable", 16.0).expect("first").expect("placed");
        let second = atlas.ensure_run("Reusable", 16.0).expect("second").expect("cached");
        assert_eq!((first.width, first.height), (second.width, second.height));
        assert_eq!(atlas.run_count(), 1);
        for i in 0..80 {
            atlas
                .ensure_run(&format!("Interface label {i} with a longer tail"), 16.0)
                .expect("label");
        }
        assert!(atlas.atlas_size().0 <= MAX_ATLAS_DIM && atlas.atlas_size().1 <= MAX_ATLAS_DIM);
        let (_, w, h, _) = atlas.pending_upload().expect("upload after growth");
        assert!(w >= 512 && h >= 256);
        for run in &atlas.runs {
            assert!(run.placement.is_some(), "all runs placed after repack");
        }
    }
}