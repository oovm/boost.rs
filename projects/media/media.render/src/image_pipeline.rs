//! The scene-free image pipeline: decode → process → encode, one call.
//!
//! This is the authoritative composition entry the photo and VFX hosts call
//! instead of orchestrating inside their bindings: `media.codec` decodes, one
//! `media.post` domain operation runs on the RGBA8 frame, `media.codec`
//! encodes the PNG. The output directory is prepared here, the decode budget
//! is the project-layer default, and the processing moment for time-varying
//! stacks is derived from the single rational time base. Bindings map host
//! values in and results out — nothing else.

use std::path::Path;

use geometry::Rgba;
use media_codec::{DecodeLimits, MediaLibrary};
use media_image::{Bitmap, Frame};
use media_post::{Adjustments, EffectContext, EffectStack};
use media_raster::{AlphaMatte, BlendMode, CompositeSpace, Paint, composite_over_in};
use media_types::{Error, TimeBase};
use serde::Deserialize;

/// Facts about a finished image pipeline run.
#[derive(serde::Serialize)]
pub struct ProcessedImage {
    pub out: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// Applied stack names in order; empty for the develop recipe.
    pub effects: Vec<&'static str>,
}

/// What runs between decode and encode.
pub enum ImageOperation<'a> {
    /// The deterministic develop recipe (display-space).
    Develop(&'a Adjustments),
    /// One effect stack at one moment (display-space, time-varying operators
    /// derive their phase from `time_base`).
    Stack { stack: &'a EffectStack, frame: u32, time_base: TimeBase },
}

/// Decodes `src`, applies `operation` and encodes the result as a PNG at
/// `out`, returning the observable facts of the run.
pub fn process_image(src: &Path, out: &Path, operation: &ImageOperation<'_>) -> Result<ProcessedImage, Error> {
    let src_str = src.to_str().ok_or_else(|| Error::invalid_input("source path is not valid UTF-8"))?;
    let mut library = MediaLibrary::new();
    // The project-layer decode budget: this entry trusts container sizes;
    // hosts with tighter budgets call the codec directly instead.
    let bitmap = library.image(src_str, DecodeLimits::unbounded())?;
    let (width, height) = (bitmap.width, bitmap.height);
    let mut frame = Frame::new(width, height);
    frame.pixels.copy_from_slice(&bitmap.rgba);
    let effects = match operation {
        ImageOperation::Develop(recipe) => {
            recipe.apply(&mut frame);
            Vec::new()
        }
        ImageOperation::Stack { stack, frame: index, time_base } => {
            stack.apply(&mut frame, &EffectContext::new(*index, *time_base));
            stack.names()
        }
    };
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    media_codec::write_png(out, width, height, &frame.pixels)?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(ProcessedImage { out: out.display().to_string(), width, height, bytes, effects })
}

fn one() -> f32 {
    1.0
}

/// 一层图像合成的输入。
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct CompositeLayer {
    /// 图像路径。
    pub src: String,
    /// 可选的覆盖遮罩；按遮罩 alpha 乘以本层覆盖。
    #[serde(default)]
    pub mask: Option<String>,
    /// 反转遮罩：透明处保留、不透明处去掉。
    #[serde(default)]
    pub invert_mask: bool,
    /// 混合模式。
    #[serde(default)]
    pub blend: LayerBlend,
    /// 本层不透明度 `0..=1`，缺省 1。
    #[serde(default = "one")]
    pub opacity: f32,
}

/// 合成层的混合模式，拼写与 `media.raster` 的合同一致。
#[derive(Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum LayerBlend {
    /// 源色覆盖背景。
    #[default]
    Normal,
    /// 源色与背景相乘。
    Multiply,
    /// 反色相乘的反相。
    Screen,
    /// 相加并截断。
    Add,
}

impl From<LayerBlend> for BlendMode {
    fn from(value: LayerBlend) -> Self {
        match value {
            LayerBlend::Normal => Self::Normal,
            LayerBlend::Multiply => Self::Multiply,
            LayerBlend::Screen => Self::Screen,
            LayerBlend::Add => Self::Add,
        }
    }
}

/// 一张多层合成图：画布、背景、从下到上的图层。
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct CompositeSpec {
    /// 画布宽；与 `height` 一起省略时取第一层尺寸。
    #[serde(default)]
    pub width: Option<u32>,
    /// 画布高；与 `width` 一起省略时取第一层尺寸。
    #[serde(default)]
    pub height: Option<u32>,
    /// 背景色，缺省透明。
    #[serde(default)]
    pub background: Option<String>,
    /// 在线性光下合成；缺省按存储值。
    #[serde(default)]
    pub linear: bool,
    /// 从下到上的图层。
    pub layers: Vec<CompositeLayer>,
}

/// 合成完成的图像事实。
#[derive(serde::Serialize, Debug)]
pub struct CompositedImage {
    pub out: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// 实际合成的图层数。
    pub layers: usize,
}

/// 把所有图层合成到背景上并写出 PNG。
///
/// 画布尺寸缺省取第一层；所有图层与遮罩必须与画布同尺寸，否则报错而不缩放
/// （隐式缩放会让素材在多个产品间出现不同结果）。
///
/// # Errors
/// 空图层、尺寸不一致、越界不透明度、不可读背景或素材解码失败，都是显式
/// 错误。
pub fn composite_images(spec: &CompositeSpec, out: &Path) -> Result<CompositedImage, Error> {
    if spec.layers.is_empty() {
        return Err(Error::invalid_input("compositing needs at least one layer"));
    }
    let limits = DecodeLimits::unbounded();
    let mut library = MediaLibrary::new();
    let mut decoded: Vec<(std::rc::Rc<Bitmap>, Option<std::rc::Rc<Bitmap>>)> = Vec::with_capacity(spec.layers.len());
    for (index, layer) in spec.layers.iter().enumerate() {
        if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
            return Err(Error::invalid_input(format!("layer {index} opacity {} must be within 0..=1", layer.opacity)));
        }
        let bitmap = library
            .image(&layer.src, limits)
            .map_err(|error| Error::media(format!("layer {index} `{}`: {error}", layer.src)))?;
        let mask = match layer.mask.as_deref() {
            Some(src) => {
                Some(library.image(src, limits).map_err(|error| Error::media(format!("layer {index} mask `{src}`: {error}")))?)
            }
            None => None,
        };
        decoded.push((bitmap, mask));
    }
    let first = &decoded[0].0;
    let (width, height) = match (spec.width, spec.height) {
        (Some(width), Some(height)) => (width, height),
        (None, None) => (first.width, first.height),
        _ => return Err(Error::invalid_input("composite width and height must be given together")),
    };
    if width == 0 || height == 0 {
        return Err(Error::invalid_input(format!("composite canvas {width}x{height} is empty")));
    }
    let background = match spec.background.as_deref() {
        None => Rgba([0, 0, 0, 0]),
        Some(text) => {
            geometry::parse(text).ok_or_else(|| Error::invalid_input(format!("composite background `{text}` is unreadable")))?
        }
    };
    let space = if spec.linear { CompositeSpace::LinearSrgb } else { CompositeSpace::Stored };
    let mut frame = Frame::new(width, height);
    frame.fill(background);
    for (index, (layer, (bitmap, mask))) in spec.layers.iter().zip(&decoded).enumerate() {
        if (bitmap.width, bitmap.height) != (width, height) {
            return Err(Error::invalid_input(format!(
                "layer {index} is {}x{} but the canvas is {width}x{height}",
                bitmap.width, bitmap.height
            )));
        }
        let mut layer_frame = Frame::new(width, height);
        layer_frame.pixels.copy_from_slice(&bitmap.rgba);
        let mut mask_frame = None;
        if let Some(mask) = mask {
            if (mask.width, mask.height) != (width, height) {
                return Err(Error::invalid_input(format!(
                    "layer {index} mask is {}x{} but the canvas is {width}x{height}",
                    mask.width, mask.height
                )));
            }
            let mut frame = Frame::new(width, height);
            frame.pixels.copy_from_slice(&mask.rgba);
            mask_frame = Some(frame);
        }
        let matte = mask_frame.as_ref().map(|mask| {
            if layer.invert_mask {
                AlphaMatte::Inverted(mask)
            }
            else {
                AlphaMatte::Direct(mask)
            }
        });
        composite_over_in(&mut frame, &layer_frame, layer.opacity, layer.blend.into(), matte, space)?;
    }
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    media_codec::write_png(out, width, height, &frame.pixels)?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(CompositedImage { out: out.display().to_string(), width, height, bytes, layers: spec.layers.len() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_image::decode_png;

    fn root(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("media-composite-{}-{name}", std::process::id()))
    }

    fn write(path: &Path, width: u32, height: u32, pixels: &[u8]) {
        media_codec::write_png(path, width, height, pixels).unwrap();
    }

    fn pixel(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * width + x) * 4) as usize;
        rgba[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn layers_composite_with_opacity_and_masks() {
        let root = root("layers");
        std::fs::create_dir_all(&root).unwrap();
        let red = root.join("red.png");
        let blue = root.join("blue.png");
        let mask = root.join("mask.png");
        write(&red, 2, 2, &[255, 0, 0, 255].repeat(4));
        write(&blue, 2, 2, &[0, 0, 255, 255].repeat(4));
        // 左列透明、右列不透明。
        write(&mask, 2, 2, &[0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255]);
        let out = root.join("out.png");
        let layer = |src: &Path, mask: Option<&Path>, opacity: f32| CompositeLayer {
            src: src.display().to_string(),
            mask: mask.map(|path| path.display().to_string()),
            invert_mask: false,
            blend: LayerBlend::Normal,
            opacity,
        };
        let spec = CompositeSpec {
            width: None,
            height: None,
            background: None,
            linear: false,
            layers: vec![layer(&red, None, 1.0), layer(&blue, Some(&mask), 1.0)],
        };
        let done = composite_images(&spec, &out).unwrap();
        assert_eq!((done.width, done.height, done.layers), (2, 2, 2));
        let decoded = decode_png(&std::fs::read(&out).unwrap(), media_image::DecodeLimits::unbounded()).unwrap();
        assert_eq!(pixel(&decoded.bitmap.rgba, 2, 0, 0), [255, 0, 0, 255], "the mask keeps the left column red");
        assert_eq!(pixel(&decoded.bitmap.rgba, 2, 1, 0), [0, 0, 255, 255], "the opaque column paints blue");

        let half = root.join("half.png");
        let spec = CompositeSpec { layers: vec![layer(&red, None, 1.0), layer(&blue, None, 0.5)], ..spec };
        composite_images(&spec, &half).unwrap();
        let decoded = decode_png(&std::fs::read(&half).unwrap(), media_image::DecodeLimits::unbounded()).unwrap();
        let mixed = pixel(&decoded.bitmap.rgba, 2, 0, 0);
        assert!((127..=128).contains(&mixed[0]) && mixed[2] >= 127, "{mixed:?}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn invalid_specs_are_explicit() {
        let empty = CompositeSpec { width: None, height: None, background: None, linear: false, layers: Vec::new() };
        assert!(composite_images(&empty, Path::new("unused.png")).unwrap_err().message.contains("at least one layer"));
        let one_axis = CompositeSpec { width: Some(4), height: None, background: None, linear: false, layers: Vec::new() };
        // 空图层先报错，因此构造一层合法输入来覆盖尺寸规则。
        let root = root("invalid");
        std::fs::create_dir_all(&root).unwrap();
        let red = root.join("red.png");
        write(&red, 2, 2, &[255, 0, 0, 255].repeat(4));
        let layer = CompositeLayer {
            src: red.display().to_string(),
            mask: None,
            invert_mask: false,
            blend: LayerBlend::Normal,
            opacity: 1.0,
        };
        let one_axis = CompositeSpec { layers: vec![layer.clone()], ..one_axis };
        assert!(composite_images(&one_axis, &root.join("out.png")).unwrap_err().message.contains("together"));
        let bad_opacity = CompositeSpec { layers: vec![CompositeLayer { opacity: 2.0, ..layer }], width: None, height: None, background: None, linear: false };
        assert!(composite_images(&bad_opacity, &root.join("out.png")).unwrap_err().message.contains("opacity"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}

