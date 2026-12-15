//! 逐帧动画与精灵表：同一画布尺寸的若干帧按网格排成一张 RGBA 图。
//!
//! 每一帧是一份独立的 [`SheetFrame`]：自己的调色板与操作序列，索引语义不
//! 跨帧共享。网格布局、帧率、留白与导出倍率属于整张表，因此播放器只读一
//! 份报告就知道每个格子的位置和播放速度。
//!
//! 合同与 [`crate::render_sprite`] 一致：
//! - 空帧列表、零帧率、越界面积与不可读颜色都是 `invalid_input`；
//! - 颜色只在导出边界展开，编辑期始终是索引；
//! - 默认列数取接近正方形的网格，`columns` 显式给出时不得为零。

use media_image::{Bitmap, Frame};
use media_types::Error;
use serde::Deserialize;

use crate::{
    canvas::PixelCanvas,
    palette::Palette,
    spec::{PixelOp, check_area},
};

/// 精灵表导出面积上限（像素）。64 Mi 像素对应 256 MiB RGBA，足够容纳大片
/// 逐帧素材，同时把恶意尺寸挡在分配之前。
pub const MAX_SHEET_PIXELS: usize = 64 * 1024 * 1024;

/// 未声明帧率时的默认播放速度。
const DEFAULT_FPS: u32 = 12;

fn default_fps() -> u32 {
    DEFAULT_FPS
}

/// 一整张精灵表：统一画布、若干帧与网格参数。
#[derive(Clone, Debug, Deserialize)]
pub struct SheetSpec {
    /// 每帧的画布宽（索引像素）。
    pub width: u32,
    /// 每帧的画布高（索引像素）。
    pub height: u32,
    /// 每帧统一的最邻近导出倍率；缺省为 1，小于 1 按 1 处理。
    #[serde(default)]
    pub scale: Option<u32>,
    /// 按播放顺序排列的帧。
    pub frames: Vec<SheetFrame>,
    /// 每行格子数；缺省取接近正方形的网格，且不超过帧数。
    #[serde(default)]
    pub columns: Option<u32>,
    /// 格子之间的留白（导出像素），缺省为 0。
    #[serde(default)]
    pub gap: u32,
    /// 播放帧率；缺省 12，零被拒绝。
    #[serde(default = "default_fps")]
    pub fps: u32,
}

/// 精灵表里的一帧：独立调色板与有序操作。
#[derive(Clone, Debug, Deserialize)]
pub struct SheetFrame {
    /// 本帧调色板；空表示默认十六色。
    #[serde(default)]
    pub palette: Vec<String>,
    /// 按顺序回放的操作。
    #[serde(default)]
    pub ops: Vec<PixelOp>,
}

/// 渲染完成的精灵表：位图加播放器需要的网格事实。
#[derive(Clone, Debug)]
pub struct Sheet {
    /// 整张表的 RGBA 位图，格子之外保持透明。
    pub bitmap: Bitmap,
    /// 每行格子数。
    pub columns: u32,
    /// 行数。
    pub rows: u32,
    /// 单个格子的导出宽（已含倍率）。
    pub cell_width: u32,
    /// 单个格子的导出高（已含倍率）。
    pub cell_height: u32,
    /// 格子之间的留白（导出像素）。
    pub gap: u32,
    /// 帧数。
    pub frames: usize,
    /// 播放帧率。
    pub fps: u32,
}

impl Sheet {
    /// 第 `index` 帧格子左上角在表内的坐标；越界返回 `None`。
    #[must_use]
    pub fn cell_origin(&self, index: usize) -> Option<(u32, u32)> {
        if index >= self.frames {
            return None;
        }
        let columns = self.columns.max(1);
        let column = index as u32 % columns;
        let row = index as u32 / columns;
        let stride_x = self.cell_width.checked_add(self.gap)?;
        let stride_y = self.cell_height.checked_add(self.gap)?;
        Some((column * stride_x, row * stride_y))
    }
}

/// 把逐帧描述排版成一张精灵表。
///
/// # Errors
/// 空帧列表、零帧率、零列数、越界面积、不可读颜色，都是 `invalid_input`。
pub fn render_sheet(spec: &SheetSpec) -> Result<Sheet, Error> {
    if spec.frames.is_empty() {
        return Err(Error::invalid_input("a sheet needs at least one frame"));
    }
    if spec.fps == 0 {
        return Err(Error::invalid_input("a sheet needs a positive fps"));
    }
    let width = spec.width.max(1);
    let height = spec.height.max(1);
    let factor = spec.scale.unwrap_or(1).max(1);
    let cell_width =
        width.checked_mul(factor).ok_or_else(|| Error::invalid_input(format!("sheet scale {factor} overflows {width}x{height}")))?;
    let cell_height =
        height.checked_mul(factor).ok_or_else(|| Error::invalid_input(format!("sheet scale {factor} overflows {width}x{height}")))?;
    check_area(cell_width, cell_height)?;
    let frames = spec.frames.len() as u32;
    let columns = spec.columns.unwrap_or_else(|| (frames as f64).sqrt().ceil() as u32).max(1).min(frames);
    let rows = frames.div_ceil(columns);
    let gap = spec.gap;
    let stride_x = cell_width.checked_add(gap).ok_or_else(|| Error::invalid_input("sheet gap overflows the cell width"))?;
    let stride_y = cell_height.checked_add(gap).ok_or_else(|| Error::invalid_input("sheet gap overflows the cell height"))?;
    let sheet_width =
        columns.checked_mul(stride_x).and_then(|w| w.checked_sub(gap)).ok_or_else(|| Error::invalid_input("sheet width overflows"))?;
    let sheet_height =
        rows.checked_mul(stride_y).and_then(|h| h.checked_sub(gap)).ok_or_else(|| Error::invalid_input("sheet height overflows"))?;
    let area = (sheet_width as usize)
        .checked_mul(sheet_height as usize)
        .ok_or_else(|| Error::invalid_input(format!("sheet area {sheet_width}x{sheet_height} overflows")))?;
    if area > MAX_SHEET_PIXELS {
        return Err(Error::invalid_input(format!("sheet area {area} exceeds the {MAX_SHEET_PIXELS} pixel budget")));
    }
    let mut sheet = Frame::new(sheet_width, sheet_height);
    for (index, frame) in spec.frames.iter().enumerate() {
        let palette = if frame.palette.is_empty() {
            Palette::default()
        }
        else {
            Palette::from_hex(&frame.palette).map_err(|error| Error::invalid_input(format!("sheet frame {index}: {error}")))?
        };
        let mut canvas = PixelCanvas::new(spec.width, spec.height);
        for op in &frame.ops {
            op.apply(&mut canvas);
        }
        let bitmap = canvas.scale(factor).to_bitmap(&palette);
        let column = index as u32 % columns;
        let row = index as u32 / columns;
        let x = column * stride_x;
        let y = row * stride_y;
        // 倍率在每帧内部已经应用，格子尺寸与位图一致，直接逐行复制即可。
        for line in 0..cell_height {
            let source = (line * cell_width * 4) as usize;
            let target = (((y + line) * sheet_width + x) * 4) as usize;
            let length = (cell_width * 4) as usize;
            sheet.pixels[target..target + length].copy_from_slice(&bitmap.rgba[source..source + length]);
        }
    }
    Ok(Sheet {
        bitmap: Bitmap::new(sheet_width, sheet_height, sheet.pixels),
        columns,
        rows,
        cell_width,
        cell_height,
        gap,
        frames: spec.frames.len(),
        fps: spec.fps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ops: Vec<PixelOp>, palette: Vec<&str>) -> SheetFrame {
        SheetFrame { palette: palette.into_iter().map(str::to_string).collect(), ops }
    }

    fn pixel(bitmap: &Bitmap, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * bitmap.width + x) as usize) * 4;
        bitmap.rgba[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn two_frames_land_in_their_own_cells() {
        let spec = SheetSpec {
            width: 2,
            height: 2,
            scale: Some(2),
            frames: vec![
                frame(vec![PixelOp::Pixel { x: 0, y: 0, index: 1 }], vec!["#000000", "#ff0000"]),
                frame(vec![PixelOp::Pixel { x: 1, y: 1, index: 1 }], vec!["#000000", "#0000ff"]),
            ],
            columns: Some(2),
            gap: 1,
            fps: 8,
        };
        let sheet = render_sheet(&spec).unwrap();
        assert_eq!((sheet.bitmap.width, sheet.bitmap.height), (9, 4));
        assert_eq!((sheet.columns, sheet.rows, sheet.cell_width, sheet.cell_height), (2, 1, 4, 4));
        assert_eq!(sheet.frames, 2);
        assert_eq!(sheet.fps, 8);
        assert_eq!(pixel(&sheet.bitmap, 0, 0), [255, 0, 0, 255], "first frame keeps its own palette");
        // 第二格从 x = 4 + 1 = 5 开始；帧内像素 (1,1) 在 2 倍缩放下覆盖 2x2 块。
        assert_eq!(pixel(&sheet.bitmap, 7, 2), [0, 0, 255, 255], "second frame is independent");
        assert_eq!(pixel(&sheet.bitmap, 4, 0), [0, 0, 0, 0], "the gap stays transparent");
        assert_eq!(sheet.cell_origin(1), Some((5, 0)));
        assert_eq!(sheet.cell_origin(2), None);
    }

    #[test]
    fn default_columns_form_a_near_square_grid() {
        let spec = SheetSpec {
            width: 1,
            height: 1,
            scale: None,
            frames: vec![
                frame(Vec::new(), Vec::new()),
                frame(Vec::new(), Vec::new()),
                frame(Vec::new(), Vec::new()),
            ],
            columns: None,
            gap: 0,
            fps: DEFAULT_FPS,
        };
        let sheet = render_sheet(&spec).unwrap();
        assert_eq!((sheet.columns, sheet.rows), (2, 2));
        assert_eq!((sheet.bitmap.width, sheet.bitmap.height), (2, 2));
        assert_eq!(pixel(&sheet.bitmap, 1, 1), [0, 0, 0, 0], "the empty cell stays transparent");
    }

    #[test]
    fn invalid_sheets_are_explicit_errors() {
        let base = |frames: Vec<SheetFrame>| SheetSpec {
            width: 1,
            height: 1,
            scale: None,
            frames,
            columns: None,
            gap: 0,
            fps: 12,
        };
        let error = render_sheet(&base(Vec::new())).unwrap_err();
        assert!(error.message.contains("at least one frame"), "{error}");
        let mut zero_fps = base(vec![frame(Vec::new(), Vec::new())]);
        zero_fps.fps = 0;
        assert!(render_sheet(&zero_fps).unwrap_err().message.contains("positive fps"));
        let mut bad_palette = base(vec![frame(Vec::new(), vec!["not a colour"])]);
        bad_palette.width = 2;
        bad_palette.height = 2;
        let error = render_sheet(&bad_palette).unwrap_err();
        assert!(error.message.contains("sheet frame 0"), "{error}");
        let mut zero_columns = base(vec![frame(Vec::new(), Vec::new())]);
        zero_columns.columns = Some(0);
        assert_eq!(render_sheet(&zero_columns).unwrap().columns, 1, "zero columns clamp to one");
    }
}
