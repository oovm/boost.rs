//! The scene-free image pipeline: decode → process → encode, one call.
//!
//! This is the authoritative composition entry the photo and VFX hosts call
//! instead of orchestrating inside their bindings: `media.codec` decodes, one
//! `media.post-processing` domain operation runs on the RGBA8 frame, `media.codec`
//! encodes the PNG. The output directory is prepared here, the decode budget
//! is the project-layer default, and the processing moment for time-varying
//! stacks is derived from the single rational time base. Bindings map host
//! values in and results out — nothing else.

use std::path::Path;

use geometry::Rgba;
use media_codec::{DecodeLimits, MediaLibrary};
use media_image::{Bitmap, Frame};
use media_post_processing::{Adjustments, DevelopHistory, EffectContext, EffectStack, StackSpec};
use media_raster::{AlphaMatte, BlendMode, CompositeSpace, Paint, composite_over, composite_over_in};
use media_types::{Error, TimeBase};
use serde::Deserialize;

/// 一段连续帧允许的帧数上限，避免一次调用写出天文数字的文件。
pub const MAX_SEQUENCE_FRAMES: u32 = 10_000;

/// 一段按帧导出的效果序列：源图只解码一次，每帧按时刻重新编译参数。
pub struct FrameSequence<'a> {
    /// 要应用的声明栈；轨道在每帧编译时采样。
    pub spec: &'a StackSpec,
    /// 起始帧（含）。
    pub from: u32,
    /// 结束帧（含）。
    pub to: u32,
    /// 单一时间基，秒数由它推导。
    pub time_base: TimeBase,
}

/// 序列里的一帧。
#[derive(serde::Serialize, Debug)]
pub struct SequencedFrame {
    pub frame: u32,
    pub out: String,
    pub bytes: u64,
}

/// 一段序列的导出结果。
#[derive(serde::Serialize, Debug)]
pub struct SequencedImages {
    pub out: String,
    pub width: u32,
    pub height: u32,
    /// 栈里的算子名，按应用顺序。
    pub effects: Vec<String>,
    pub frames: Vec<SequencedFrame>,
}

/// 把同一张源图按 `from..=to` 逐帧应用声明栈，文件名固定为
/// `frame-00000.png` 起的零填充序号。
///
/// 源图只解码一次，每帧都从同一份解码结果出发，所以帧与帧之间没有累积
/// 误差；参数轨道在每帧的秒数上重新编译，跳帧与逐帧导出一致。
///
/// # Errors
/// 帧区间为空、超过 [`MAX_SEQUENCE_FRAMES`]、源图解码失败、任一帧的参数
/// 越界或写文件失败，都是显式错误，并在信息里指出是第几帧。
pub fn process_sequence(src: &Path, out_dir: &Path, sequence: &FrameSequence<'_>) -> Result<SequencedImages, Error> {
    if sequence.to < sequence.from {
        return Err(Error::invalid_input(format!("sequence range {}..={} is empty", sequence.from, sequence.to)));
    }
    let count = sequence.to - sequence.from + 1;
    if count > MAX_SEQUENCE_FRAMES {
        return Err(Error::invalid_input(format!("sequence has {count} frames, above the {MAX_SEQUENCE_FRAMES} frame budget")));
    }
    let src_str = src.to_str().ok_or_else(|| Error::invalid_input("source path is not valid UTF-8"))?;
    let mut library = MediaLibrary::new();
    let bitmap = library.image(src_str, DecodeLimits::unbounded())?;
    let (width, height) = (bitmap.width, bitmap.height);
    std::fs::create_dir_all(out_dir)?;

    let mut names: Option<Vec<String>> = None;
    let mut frames = Vec::with_capacity(count as usize);
    for index in sequence.from..=sequence.to {
        let stack = sequence
            .spec
            .compile_at(sequence.time_base.to_seconds(index) as f32)
            .map_err(|error| Error::invalid_input(format!("sequence frame {index}: {}", error.message)))?;
        if names.is_none() {
            names = Some(stack.names().iter().map(|name| (*name).to_string()).collect());
        }
        let mut frame = Frame::new(width, height);
        frame.pixels.copy_from_slice(&bitmap.rgba);
        stack.apply(&mut frame, &EffectContext::new(index, sequence.time_base));
        let out = out_dir.join(format!("frame-{index:05}.png"));
        crate::write_png_file(&out, width, height, &frame.pixels)?;
        let bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        frames.push(SequencedFrame { frame: index, out: out.display().to_string(), bytes });
    }
    Ok(SequencedImages { out: out_dir.display().to_string(), width, height, effects: names.unwrap_or_default(), frames })
}

/// Facts about a finished image pipeline run.
#[derive(serde::Serialize, Debug)]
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
    /// The applied prefix of an undoable develop history, oldest step first.
    History(&'a DevelopHistory),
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
        ImageOperation::History(history) => {
            history.apply(&mut frame);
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
    crate::write_png_file(out, width, height, &frame.pixels)?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(ProcessedImage { out: out.display().to_string(), width, height, bytes, effects })
}

/// 局部显影：遮罩 alpha 决定调整覆盖，可反转并缩放强度。
///
/// 没有遮罩时等价于按 `strength` 全图混合；`strength` 为 0 留下原图。遮罩
/// 与源图必须同尺寸，不做隐式缩放。alpha 通道保持调整后的值（显影配方本
/// 身不改变覆盖）。
///
/// # Errors
/// 强度越界、遮罩尺寸不符或任一解码失败，都是显式错误。
pub fn develop_masked(
    src: &Path,
    out: &Path,
    mask: Option<&Path>,
    invert_mask: bool,
    strength: f32,
    recipe: &Adjustments,
) -> Result<ProcessedImage, Error> {
    if !strength.is_finite() || !(0.0..=1.0).contains(&strength) {
        return Err(Error::invalid_input(format!("develop strength {strength} must be within 0..=1")));
    }
    let src_str = src.to_str().ok_or_else(|| Error::invalid_input("source path is not valid UTF-8"))?;
    let mut library = MediaLibrary::new();
    let limits = DecodeLimits::unbounded();
    let bitmap = library.image(src_str, limits)?;
    let (width, height) = (bitmap.width, bitmap.height);
    let mut original = Frame::new(width, height);
    original.pixels.copy_from_slice(&bitmap.rgba);
    let mut adjusted = Frame::new(width, height);
    adjusted.pixels.copy_from_slice(&bitmap.rgba);
    recipe.apply(&mut adjusted);
    let mask_bitmap = match mask {
        Some(path) => {
            let text = path.to_str().ok_or_else(|| Error::invalid_input("mask path is not valid UTF-8"))?;
            Some(library.image(text, limits).map_err(|error| Error::media(format!("mask `{}`: {error}", path.display())))?)
        }
        None => None,
    };
    if let Some(mask) = &mask_bitmap
        && (mask.width, mask.height) != (width, height)
    {
        return Err(Error::invalid_input(format!("mask is {}x{} but the source is {width}x{height}", mask.width, mask.height)));
    }
    let mut frame = Frame::new(width, height);
    for index in 0..(width as usize * height as usize) {
        let base = match &mask_bitmap {
            Some(mask) => mask.rgba[index * 4 + 3] as f32 / 255.0,
            None => 1.0,
        };
        let coverage = (if invert_mask { 1.0 - base } else { base }) * strength;
        let offset = index * 4;
        for channel in 0..3 {
            let from = original.pixels[offset + channel] as f32;
            let to = adjusted.pixels[offset + channel] as f32;
            frame.pixels[offset + channel] = (from + (to - from) * coverage).round().clamp(0.0, 255.0) as u8;
        }
        frame.pixels[offset + 3] = adjusted.pixels[offset + 3];
    }
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::write_png_file(out, width, height, &frame.pixels)?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(ProcessedImage { out: out.display().to_string(), width, height, bytes, effects: Vec::new() })
}

fn one() -> f32 {
    1.0
}

/// 一层调整：配方加可选的遮罩、强度、不透明度与混合模式。
#[derive(Clone, Debug)]
pub struct AdjustmentLayer {
    /// 调整配方。
    pub recipe: Adjustments,
    /// 可选的覆盖遮罩；按遮罩 alpha 乘以本层覆盖。
    pub mask: Option<std::path::PathBuf>,
    /// 反转遮罩：透明处保留、不透明处去掉。
    pub invert_mask: bool,
    /// 配方强度 `0..=1`。
    pub strength: f32,
    /// 本层不透明度 `0..=1`。
    pub opacity: f32,
    /// 混合模式。
    pub blend: BlendMode,
}

impl AdjustmentLayer {
    /// 只带配方的整层调整：无遮罩、强度与不透明度都是 1、正常混合。
    #[must_use]
    pub fn whole(recipe: Adjustments) -> Self {
        Self { recipe, mask: None, invert_mask: false, strength: 1.0, opacity: 1.0, blend: BlendMode::Normal }
    }
}

/// 调整图层栈的导出结果。
#[derive(serde::Serialize, Debug)]
pub struct LayeredImage {
    pub out: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// 实际应用的调整层数。
    pub layers: usize,
}

/// 按声明顺序把每一层调整叠加到当前结果上，再编码成 PNG。
///
/// 源图只解码一次；每层都是「在当前结果上应用配方，再按遮罩、强度、不透明度
/// 与混合模式合回去」，所以后一层看到的是前一层的结果，与逐次导出等价。
/// 空层列表是恒等输出。
///
/// # Errors
/// 强度或不透明度越界、遮罩尺寸不符（信息里带层号）、解码或写文件失败，
/// 都是显式错误。
pub fn develop_layers(src: &Path, out: &Path, layers: &[AdjustmentLayer]) -> Result<LayeredImage, Error> {
    for (index, layer) in layers.iter().enumerate() {
        if !layer.strength.is_finite() || !(0.0..=1.0).contains(&layer.strength) {
            return Err(Error::invalid_input(format!("layer {index} strength {} must be within 0..=1", layer.strength)));
        }
        if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
            return Err(Error::invalid_input(format!("layer {index} opacity {} must be within 0..=1", layer.opacity)));
        }
    }
    let src_str = src.to_str().ok_or_else(|| Error::invalid_input("source path is not valid UTF-8"))?;
    let mut library = MediaLibrary::new();
    let limits = DecodeLimits::unbounded();
    let bitmap = library.image(src_str, limits)?;
    let (width, height) = (bitmap.width, bitmap.height);
    let mut current = Frame::new(width, height);
    current.pixels.copy_from_slice(&bitmap.rgba);

    for (index, layer) in layers.iter().enumerate() {
        let mut adjusted = Frame::new(width, height);
        adjusted.pixels.copy_from_slice(&current.pixels);
        layer.recipe.apply(&mut adjusted);
        let mask_frame = match &layer.mask {
            Some(path) => {
                let text = path.to_str().ok_or_else(|| Error::invalid_input(format!("layer {index} mask path is not valid UTF-8")))?;
                let mask =
                    library.image(text, limits).map_err(|error| Error::media(format!("layer {index} mask `{}`: {error}", path.display())))?;
                if (mask.width, mask.height) != (width, height) {
                    return Err(Error::invalid_input(format!(
                        "layer {index} mask is {}x{} but the source is {width}x{height}",
                        mask.width, mask.height
                    )));
                }
                let mut frame = Frame::new(mask.width, mask.height);
                frame.pixels.copy_from_slice(&mask.rgba);
                Some(frame)
            }
            None => None,
        };
        let matte = mask_frame.as_ref().map(|frame| if layer.invert_mask { AlphaMatte::Inverted(frame) } else { AlphaMatte::Direct(frame) });
        composite_over(&mut current, &adjusted, layer.strength * layer.opacity, layer.blend, matte)
            .map_err(|error| Error::invalid_input(format!("layer {index}: {error}")))?;
    }

    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::write_png_file(out, width, height, &current.pixels)?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(LayeredImage { out: out.display().to_string(), width, height, bytes, layers: layers.len() })
}

/// 一层图像合成的输入。
#[derive(Deserialize, data_model::FromData, Clone, Debug)]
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
#[derive(Deserialize, data_model::FromData, Clone, Copy, Debug, Default, PartialEq, Eq)]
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
#[derive(Deserialize, data_model::FromData, Clone, Debug)]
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
        let bitmap = library.image(&layer.src, limits).map_err(|error| Error::media(format!("layer {index} `{}`: {error}", layer.src)))?;
        let mask = match layer.mask.as_deref() {
            Some(src) => Some(library.image(src, limits).map_err(|error| Error::media(format!("layer {index} mask `{src}`: {error}")))?),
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
        Some(text) => geometry::parse(text).ok_or_else(|| Error::invalid_input(format!("composite background `{text}` is unreadable")))?,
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
        let matte = mask_frame.as_ref().map(|mask| if layer.invert_mask { AlphaMatte::Inverted(mask) } else { AlphaMatte::Direct(mask) });
        composite_over_in(&mut frame, &layer_frame, layer.opacity, layer.blend.into(), matte, space)?;
    }
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::write_png_file(out, width, height, &frame.pixels)?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(CompositedImage { out: out.display().to_string(), width, height, bytes, layers: spec.layers.len() })
}

/// 基础照片先按配方显影，再叠图像层，写成一张 PNG。
///
/// 底图只解码一次；每层与遮罩都必须与底图同尺寸（不做隐式缩放），按声明
/// 顺序自下而上合成。空层列表就等于一次普通显影。
///
/// # Errors
/// 不透明度越界、图层或遮罩尺寸不符（信息带层号）、解码或写文件失败，
/// 都是显式错误。
pub fn develop_composite(src: &Path, out: &Path, recipe: &Adjustments, layers: &[CompositeLayer]) -> Result<CompositedImage, Error> {
    for (index, layer) in layers.iter().enumerate() {
        if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
            return Err(Error::invalid_input(format!("layer {index} opacity {} must be within 0..=1", layer.opacity)));
        }
    }
    let src_str = src.to_str().ok_or_else(|| Error::invalid_input("source path is not valid UTF-8"))?;
    let mut library = MediaLibrary::new();
    let limits = DecodeLimits::unbounded();
    let base = library.image(src_str, limits)?;
    let (width, height) = (base.width, base.height);
    let mut frame = Frame::new(width, height);
    frame.pixels.copy_from_slice(&base.rgba);
    recipe.apply(&mut frame);

    for (index, layer) in layers.iter().enumerate() {
        let bitmap = library.image(&layer.src, limits).map_err(|error| Error::media(format!("layer {index} `{}`: {error}", layer.src)))?;
        if (bitmap.width, bitmap.height) != (width, height) {
            return Err(Error::invalid_input(format!("layer {index} is {}x{} but the base is {width}x{height}", bitmap.width, bitmap.height)));
        }
        let mut layer_frame = Frame::new(width, height);
        layer_frame.pixels.copy_from_slice(&bitmap.rgba);
        let mask_frame = match layer.mask.as_deref() {
            Some(path) => {
                let mask = library.image(path, limits).map_err(|error| Error::media(format!("layer {index} mask `{path}`: {error}")))?;
                if (mask.width, mask.height) != (width, height) {
                    return Err(Error::invalid_input(format!(
                        "layer {index} mask is {}x{} but the base is {width}x{height}",
                        mask.width, mask.height
                    )));
                }
                let mut frame = Frame::new(width, height);
                frame.pixels.copy_from_slice(&mask.rgba);
                Some(frame)
            }
            None => None,
        };
        let matte = mask_frame.as_ref().map(|mask| if layer.invert_mask { AlphaMatte::Inverted(mask) } else { AlphaMatte::Direct(mask) });
        composite_over(&mut frame, &layer_frame, layer.opacity, layer.blend.into(), matte)?;
    }

    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::write_png_file(out, width, height, &frame.pixels)?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(CompositedImage { out: out.display().to_string(), width, height, bytes, layers: layers.len() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_image::decode_png;

    fn root(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("media-composite-{}-{name}", std::process::id()))
    }

    fn write(path: &Path, width: u32, height: u32, pixels: &[u8]) {
        crate::write_png_file(path, width, height, pixels).unwrap();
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
        let layer = CompositeLayer { src: red.display().to_string(), mask: None, invert_mask: false, blend: LayerBlend::Normal, opacity: 1.0 };
        let one_axis = CompositeSpec { layers: vec![layer.clone()], ..one_axis };
        assert!(composite_images(&one_axis, &root.join("out.png")).unwrap_err().message.contains("together"));
        let bad_opacity = CompositeSpec {
            layers: vec![CompositeLayer { opacity: 2.0, ..layer }],
            width: None,
            height: None,
            background: None,
            linear: false,
        };
        assert!(composite_images(&bad_opacity, &root.join("out.png")).unwrap_err().message.contains("opacity"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn masked_develop_limits_the_recipe_to_the_mask() {
        let root = root("masked");
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("red.png");
        let mask = root.join("mask.png");
        let big = root.join("big.png");
        write(&src, 2, 2, &[255, 0, 0, 255].repeat(4));
        write(&mask, 2, 2, &[0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255]);
        write(&big, 4, 4, &[0, 0, 0, 255].repeat(16));
        let recipe = Adjustments { saturation: -1.0, ..Adjustments::default() };
        let out = root.join("masked.png");
        develop_masked(&src, &out, Some(&mask), false, 1.0, &recipe).unwrap();
        let (width, rgba) = {
            let decoded = decode_png(&std::fs::read(&out).unwrap(), media_image::DecodeLimits::unbounded()).unwrap();
            (decoded.bitmap.width, decoded.bitmap.rgba)
        };
        assert_eq!(pixel(&rgba, width, 0, 0), [255, 0, 0, 255], "the unmasked column keeps its colour");
        let grey = pixel(&rgba, width, 1, 0);
        assert!(grey[0] == grey[1] && grey[1] == grey[2], "the masked column is desaturated: {grey:?}");

        let inverted = root.join("inverted.png");
        develop_masked(&src, &inverted, Some(&mask), true, 1.0, &recipe).unwrap();
        let decoded = decode_png(&std::fs::read(&inverted).unwrap(), media_image::DecodeLimits::unbounded()).unwrap();
        let grey = pixel(&decoded.bitmap.rgba, 2, 0, 0);
        assert!(grey[0] == grey[1] && grey[1] == grey[2], "inversion desaturates the other column: {grey:?}");
        assert_eq!(pixel(&decoded.bitmap.rgba, 2, 1, 0), [255, 0, 0, 255], "the transparent side keeps its colour");

        let half = root.join("half.png");
        develop_masked(&src, &half, None, false, 0.5, &recipe).unwrap();
        let decoded = decode_png(&std::fs::read(&half).unwrap(), media_image::DecodeLimits::unbounded()).unwrap();
        let mixed = pixel(&decoded.bitmap.rgba, 2, 0, 0);
        assert!((0..255).contains(&mixed[1]), "half strength sits between the original and the recipe: {mixed:?}");

        let error = develop_masked(&src, &out, Some(&big), false, 1.0, &recipe).unwrap_err();
        assert!(error.message.contains("mask is"), "{error}");
        let error = develop_masked(&src, &out, None, false, 2.0, &recipe).unwrap_err();
        assert!(error.message.contains("strength"), "{error}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
