//! PDF 页面阅读渲染：内容流 → `DisplayScene` → SVG + 文字几何。
//!
//! 与 `document-renderer-pdf`（文档 → PDF 输出）方向相反，本 crate 把已有
//! PDF 的一页渲染成可直接放进 WebView 的 SVG，并输出每个字符的设备空间包围
//! 盒，供阅读器做选区、搜索定位与批注锚点。能力边界与近似策略见 readme。

#![warn(missing_docs)]
#![doc = include_str!("../readme.md")]

mod content;
mod error;
mod font;

pub use error::RenderError;

use data_binary_pdf::filters;
use data_binary_pdf::object::{PdfObject, PdfStream};
use data_binary_pdf::parse::{parse_document, resolve_object, PdfDocument, PdfPage};
use plotter_scene::DisplayScene;
use plotter_types::{Rect, Size, Transform};

use crate::content::{Interpreter, RunOptions};

/// 渲染选项。
#[derive(Debug, Clone, Copy)]
pub struct RenderOptions {
    /// 图像 XObject 以 `data:` URI 内嵌进 SVG；关闭时跳过并记 loss。
    pub embed_images: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self { embed_images: true }
    }
}

/// 一页的渲染结果。
#[derive(Debug, Clone)]
pub struct RenderedPage {
    /// 1 起始的页码。
    pub page: usize,
    /// 旋转后的可见宽度，单位 pt。
    pub width_pt: f64,
    /// 旋转后的可见高度，单位 pt。
    pub height_pt: f64,
    /// 完整 SVG 文档，viewBox 以 pt 为单位。
    pub svg: String,
    /// 文字段几何，按内容流出现顺序。
    pub runs: Vec<TextRun>,
    /// 本次渲染跳过的能力，稳定 code + 说明，从不静默。
    pub losses: Vec<RenderLoss>,
}

/// 一次文字显示操作（`Tj`/`TJ`/`'`/`"`）的几何记录。
#[derive(Debug, Clone)]
pub struct TextRun {
    /// 还原出的 Unicode 文本。
    pub text: String,
    /// 设备空间包围盒 `[x0, y0, x1, y1]`，y 向下，单位 pt。
    pub bbox: [f64; 4],
    /// 字号，单位 pt。
    pub font_size: f64,
    /// 填充色（CSS 颜色串）。
    pub color: String,
    /// 渲染模式 3 的隐形文字：有几何、无可见节点，扫描件搜索层即属此类。
    pub invisible: bool,
    /// 逐字符几何，选区与锚点的最小粒度。
    pub chars: Vec<CharBox>,
}

/// 一个字符的设备空间包围盒。
#[derive(Debug, Clone)]
pub struct CharBox {
    /// 字符本身。
    pub ch: String,
    /// 设备空间包围盒 `[x0, y0, x1, y1]`，单位 pt。
    pub bbox: [f64; 4],
}

/// 一条能力降级说明。
#[derive(Debug, Clone)]
pub struct RenderLoss {
    /// 稳定原因码，例如 `font/tounicode-missing`。
    pub code: String,
    /// 面向用户的说明。
    pub message: String,
}

/// 从 PDF 字节渲染一页。
pub fn render_page_bytes(bytes: &[u8], page: usize, options: &RenderOptions) -> Result<RenderedPage, RenderError> {
    let document = parse_document(bytes).map_err(|error| RenderError::new(error.code(), error.message().to_string()))?;
    render_page(&document, page, options)
}

/// 从已解析文档渲染一页。`page` 为 1 起始页码。
pub fn render_page(document: &PdfDocument, page: usize, options: &RenderOptions) -> Result<RenderedPage, RenderError> {
    let index = page.checked_sub(1).ok_or_else(|| RenderError::new("page/out-of-range", "页码从 1 开始"))?;
    let page_object = document
        .pages
        .get(index)
        .ok_or_else(|| RenderError::new("page/out-of-range", format!("文档共 {} 页，请求第 {page} 页", document.pages.len())))?;

    let visible = visible_box(document, page_object);
    let (llx, lly, urx, ury) = visible;
    let width = urx - llx;
    let height = ury - lly;
    if !(width.is_finite() && height.is_finite()) || width <= 0.0 || height <= 0.0 {
        return Err(RenderError::new("page/degenerate-box", "页面可见框退化，无法渲染"));
    }

    let user_unit = page_object
        .inherited
        .get("UserUnit")
        .and_then(|value| resolve_object(&document.objects, value).ok())
        .and_then(|value| match value {
            PdfObject::Real(v) if *v > 0.0 => Some(*v),
            PdfObject::Integer(v) if *v > 0 => Some(*v as f64),
            _ => None,
        })
        .unwrap_or(1.0);

    // 翻转把 PDF 的 y-up 用户空间映射到场景的 y-down；旋转在翻转之后。
    let flip = Transform::new(1.0, 0.0, 0.0, -1.0, -llx, ury);
    let (canvas_width, canvas_height, rotation) = match page_object.rotation.rem_euclid(360) {
        90 => (height, width, Transform::new(0.0, 1.0, -1.0, 0.0, height, 0.0)),
        180 => (width, height, Transform::new(-1.0, 0.0, 0.0, -1.0, width, height)),
        270 => (height, width, Transform::new(0.0, -1.0, 1.0, 0.0, 0.0, width)),
        _ => (width, height, Transform::IDENTITY),
    };
    let root = Transform::scale(user_unit, user_unit).then(flip).then(rotation);
    let canvas_width = canvas_width * user_unit;
    let canvas_height = canvas_height * user_unit;
    let clip = Rect::new(0.0, 0.0, canvas_width, canvas_height);

    let resources = page_object
        .inherited
        .get("Resources")
        .and_then(|value| resolve_object(&document.objects, value).ok())
        .and_then(PdfObject::as_dict);

    let mut interpreter = Interpreter::new(document, RunOptions { embed_images: options.embed_images }, root, clip);
    for stream in contents_of(document, page_object)? {
        match filters::decode(stream, &document.objects) {
            Ok(bytes) => interpreter.run(&bytes, resources),
            Err(error) => interpreter.loss("content/filter-unsupported", format!("内容流解码失败：{}", error.message())),
        }
    }
    let (groups, runs, losses) = interpreter.finish();

    let mut scene = DisplayScene::new(Size::new(canvas_width, canvas_height));
    for node in groups {
        scene.push(node);
    }
    let svg = scene.to_svg().map_err(|error| RenderError::new("scene/invalid", error.to_string()))?;
    Ok(RenderedPage { page, width_pt: canvas_width, height_pt: canvas_height, svg, runs, losses })
}

/// 页面可见框：`/CropBox` 有效时优先，否则 `/MediaBox`。
fn visible_box(document: &PdfDocument, page: &PdfPage) -> (f64, f64, f64, f64) {
    let crop = page
        .own
        .get("CropBox")
        .or(page.inherited.get("CropBox"))
        .and_then(|value| resolve_object(&document.objects, value).ok())
        .and_then(PdfObject::as_array)
        .filter(|items| items.len() == 4)
        .and_then(|items| {
            let mut values = [0.0f64; 4];
            for (slot, item) in values.iter_mut().zip(items.iter()) {
                *slot = match item {
                    PdfObject::Integer(v) => *v as f64,
                    PdfObject::Real(v) => *v,
                    _ => return None,
                };
            }
            Some(values)
        });
    let box_values = crop.unwrap_or(page.media_box);
    let (a, b) = (box_values[0].min(box_values[2]), box_values[1].min(box_values[3]));
    let (c, d) = (box_values[0].max(box_values[2]), box_values[1].max(box_values[3]));
    (a, b, c, d)
}

fn contents_of<'a>(document: &'a PdfDocument, page: &'a PdfPage) -> Result<Vec<&'a PdfStream>, RenderError> {
    let Some(value) = page.own.get("Contents") else {
        return Ok(Vec::new());
    };
    let mut streams = Vec::new();
    match resolve_object(&document.objects, value).map_err(|error| RenderError::new(error.code(), error.message().to_string()))? {
        PdfObject::Null => {}
        PdfObject::Stream(stream) => streams.push(stream),
        PdfObject::Array(items) => {
            for item in items {
                match resolve_object(&document.objects, item).map_err(|error| RenderError::new(error.code(), error.message().to_string()))? {
                    PdfObject::Stream(stream) => streams.push(stream),
                    PdfObject::Null => {}
                    _ => return Err(RenderError::new("page/contents-invalid", "/Contents 数组包含非流对象")),
                }
            }
        }
        _ => return Err(RenderError::new("page/contents-invalid", "/Contents 不是流或流数组")),
    }
    Ok(streams)
}


