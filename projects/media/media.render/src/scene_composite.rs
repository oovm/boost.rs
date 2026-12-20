//! 场景级合成：图层带出现时刻与可动画的变换，按帧写出 PNG。
//!
//! 与 [`crate::image_pipeline::composite_images`] 的静态多层合成不同，这里
//! 每层有自己的时间窗与变换轨道（位移、缩放、旋转、不透明度），逐帧采样后
//! 反算回源图坐标取样。采样是双线性的、按预乘 alpha 插值，所以缩放与旋转
//! 边缘不会出现颜色渗漏。
//!
//! 合同要点：
//! - 变换以画布与图层平面的几何中心为基准，位移按画布宽高的比例给出；
//! - 每层要么给 `src` 素材，要么给 `fill` 填充，二选一；
//! - 填充平面就是画布尺寸，所以填充层的遮罩必须与画布同尺寸；
//! - 遮罩在图层平面里生效并随图层一起移动，素材层的遮罩必须与源图同尺寸；
//! - 画布尺寸缺省取第一个素材层的源图尺寸，两层尺寸不同是允许的（与静态
//!   合成不同）；一层素材都没有时必须显式声明画布；
//! - 所有图片只解码一次，逐帧渲染不在磁盘上重复读取。

use std::path::Path;

use geometry::Rgba;
use media_codec::{DecodeLimits, MediaLibrary};
use media_image::{Bitmap, Frame};
use media_post_processing::Param;
use media_raster::{CompositeSpace, Paint, composite_over_in};
use media_types::{Error, TimeBase};

use crate::image_pipeline::LayerBlend;

/// 一条场景最多合成多少图层。
pub const MAX_SCENE_LAYERS: usize = 64;
/// 一条场景最多写出多少帧。
pub const MAX_SCENE_FRAMES: usize = 4096;
/// 缩放系数的上限，避免一次声明把画布撑到不可计算。
pub const MAX_SCENE_SCALE: f32 = 64.0;

fn zero() -> Param {
    Param::constant(0.0)
}

fn one() -> Param {
    Param::constant(1.0)
}

/// 图层在画布里的变换，每个分量都可以是常数或关键帧轨道。
#[derive(data_model::FromData, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SceneTransform {
    /// 水平位移，画布宽的比例，正值向右，缺省 0。
    #[serde(default = "zero")]
    pub x: Param,
    /// 垂直位移，画布高的比例，正值向下，缺省 0。
    #[serde(default = "zero")]
    pub y: Param,
    /// 缩放，1 是原始像素，缺省 1。
    #[serde(default = "one")]
    pub scale: Param,
    /// 顺时针旋转角度（度），缺省 0。
    #[serde(default = "zero")]
    pub rotate: Param,
}

impl Default for SceneTransform {
    fn default() -> Self {
        Self { x: zero(), y: zero(), scale: one(), rotate: zero() }
    }
}

/// 不依赖磁盘素材的纯形状填充，与 `src` 二选一。
///
/// 填充平面的尺寸就是画布，所以它天生覆盖整幅画面，再交给图层变换摆放、
/// 缩放与旋转——`scale` 取 0.5 就得到半幅画布的色块或渐变。
#[derive(data_model::FromData, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum FillSpec {
    /// 单色铺满，`color` 与场景背景色同一种写法。
    Solid {
        /// 颜色，`#rrggbb` 或 `#rrggbbaa`。
        color: String,
    },
    /// 线性渐变，从 `from` 沿 `angle` 度方向过渡到 `to`。
    LinearGradient {
        /// 角度反方向那一侧的颜色。
        from: String,
        /// 角度正方向那一侧的颜色。
        to: String,
        /// 渐变方向（度），0 从左到右、90 从上到下；常数或轨道。
        angle: Param,
    },
    /// 棋盘格，两种颜色按格子交替。
    Checker {
        /// 第一种颜色。
        a: String,
        /// 第二种颜色。
        b: String,
        /// 格子边长，短边比例 0.01..=0.5；常数或轨道。
        size: Param,
        /// 棋盘旋转角度（度）；常数或轨道。
        angle: Param,
    },
}

/// 解析颜色写法，失败时把 `scope` 与原文一起报出去。
fn read_color(scope: &str, text: &str) -> Result<Rgba, Error> {
    geometry::parse(text).ok_or_else(|| Error::invalid_input(format!("{scope} `{text}` is unreadable")))
}

impl FillSpec {
    /// 校验颜色写法与渐变角度轨道。
    fn validate(&self, index: usize) -> Result<(), Error> {
        match self {
            Self::Solid { color } => {
                read_color(&format!("scene layer {index} fill colour"), color)?;
            }
            Self::LinearGradient { from, to, angle } => {
                read_color(&format!("scene layer {index} fill start"), from)?;
                read_color(&format!("scene layer {index} fill end"), to)?;
                angle.check_keys(|angle| {
                    if angle.is_finite() {
                        Ok(())
                    }
                    else {
                        Err(Error::invalid_input(format!("scene layer {index} fill angle {angle} must be finite")))
                    }
                })?;
            }
            Self::Checker { a, b, size, angle } => {
                read_color(&format!("scene layer {index} fill colour a"), a)?;
                read_color(&format!("scene layer {index} fill colour b"), b)?;
                size.check_keys(|size| {
                    if size.is_finite() && (0.01..=0.5).contains(&size) {
                        Ok(())
                    }
                    else {
                        Err(Error::invalid_input(format!("scene layer {index} fill cell size {size} must be within 0.01..=0.5")))
                    }
                })?;
                angle.check_keys(|angle| {
                    if angle.is_finite() {
                        Ok(())
                    }
                    else {
                        Err(Error::invalid_input(format!("scene layer {index} fill angle {angle} must be finite")))
                    }
                })?;
            }
        }
        Ok(())
    }

    /// 把这一层填充画成一张与画布同尺寸的位图。
    ///
    /// 渐变在存储值空间里线性插值，方向由一个角度给出：画布在方向上的投影
    /// 长度就是整条渐变的跨度，因此两端的像素正好是 `from` 与 `to`，不会
    /// 因为画布是长方形而只用到渐变中间一段。
    fn bitmap(&self, canvas: (u32, u32), seconds: f32) -> Result<Bitmap, Error> {
        let (width, height) = canvas;
        let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
        match self {
            Self::Solid { color } => {
                let color = read_color("scene fill colour", color)?;
                for texel in rgba.chunks_exact_mut(4) {
                    texel.copy_from_slice(&color.0);
                }
            }
            Self::LinearGradient { from, to, angle } => {
                let from = read_color("scene fill start", from)?;
                let to = read_color("scene fill end", to)?;
                let angle = angle.sample(seconds)?;
                let (sin, cos) = angle.to_radians().sin_cos();
                let span = (width as f32 * cos).abs() + (height as f32 * sin).abs();
                let span = if span > f32::EPSILON { span } else { 1.0 };
                let cx = width as f32 * 0.5;
                let cy = height as f32 * 0.5;
                for y in 0..height {
                    for x in 0..width {
                        let px = x as f32 + 0.5 - cx;
                        let py = y as f32 + 0.5 - cy;
                        let t = ((px * cos + py * sin) / span + 0.5).clamp(0.0, 1.0);
                        let offset = ((y as usize * width as usize) + x as usize) * 4;
                        for (channel, slot) in rgba[offset..offset + 4].iter_mut().enumerate() {
                            *slot = (f32::from(from.0[channel]) * (1.0 - t) + f32::from(to.0[channel]) * t).round() as u8;
                        }
                    }
                }
            }
            Self::Checker { a, b, size, angle } => {
                let a = read_color("scene fill colour a", a)?;
                let b = read_color("scene fill colour b", b)?;
                let size = size.sample(seconds)?;
                let angle = angle.sample(seconds)?;
                let cell = (size * width.min(height) as f32).round().max(1.0);
                let (sin, cos) = angle.to_radians().sin_cos();
                let cx = width as f32 * 0.5;
                let cy = height as f32 * 0.5;
                for y in 0..height {
                    for x in 0..width {
                        let px = x as f32 + 0.5 - cx;
                        let py = y as f32 + 0.5 - cy;
                        let u = (cos * px + sin * py) / cell;
                        let v = (-sin * px + cos * py) / cell;
                        let parity = (u.floor() as i64 + v.floor() as i64).rem_euclid(2);
                        let colour = if parity == 0 { a } else { b };
                        let offset = ((y as usize * width as usize) + x as usize) * 4;
                        rgba[offset..offset + 4].copy_from_slice(&colour.0);
                    }
                }
            }
        }
        Ok(Bitmap::new(width, height, rgba))
    }
}

/// 场景里的一层：素材或填充、混合、变换与时间窗。
#[derive(data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct SceneLayer {
    /// 源图路径；与 `fill` 二选一。
    #[serde(default)]
    pub src: Option<String>,
    /// 纯形状填充；与 `src` 二选一，平面尺寸按画布算。
    #[serde(default)]
    pub fill: Option<FillSpec>,
    /// 源图空间里的遮罩，必须与图层平面同尺寸，随图层一起变换。
    #[serde(default)]
    pub mask: Option<String>,
    /// 只作用于这一层的显示空间效果栈，逐帧在合成前应用；缺省为空。
    #[serde(default)]
    pub effects: Vec<media_post_processing::EffectSpec>,
    /// 混合模式，缺省覆盖。
    #[serde(default)]
    pub blend: LayerBlend,
    /// 不透明度 `0..=1`，常数或轨道，缺省 1。
    #[serde(default = "one")]
    pub opacity: Param,
    /// 图层变换。
    #[serde(default)]
    pub transform: SceneTransform,
    /// 出现时刻（秒），缺省从零开始。
    #[serde(default)]
    pub at: Option<f32>,
    /// 消失时刻（秒，不含），缺省到片尾。
    #[serde(default)]
    pub until: Option<f32>,
}

/// 一条可逐帧渲染的合成场景。
#[derive(data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct SceneSpec {
    /// 画布宽；与 `height` 一起省略时取第一层的源图尺寸。
    #[serde(default)]
    pub width: Option<u32>,
    /// 画布高；与 `width` 一起省略时取第一层的源图尺寸。
    #[serde(default)]
    pub height: Option<u32>,
    /// 背景色，缺省透明。
    #[serde(default)]
    pub background: Option<String>,
    /// 在线性光下合成；缺省按存储值。
    #[serde(default)]
    pub linear: bool,
    /// 帧率，整数，必须大于零。
    pub fps: u32,
    /// 时长（秒）。
    pub duration: f32,
    /// 从下到上的图层。
    pub layers: Vec<SceneLayer>,
}

/// 渲染一帧之后的事实。
#[derive(Debug)]
pub struct SceneFrame {
    pub out: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// 这一帧实际参与合成的图层数。
    pub layers: usize,
    /// 这一帧对应的时刻（秒）。
    pub seconds: f32,
}

/// 渲染整条序列之后的事实。
#[derive(Debug)]
pub struct SceneSequence {
    pub out: String,
    pub width: u32,
    pub height: u32,
    pub frames: usize,
    pub first: String,
    pub last: String,
}

/// 图层的平面来源：素材解码一次逐帧复用，填充每帧按画布现画。
enum Source {
    Image(std::rc::Rc<Bitmap>),
    Fill(FillSpec),
}

/// 准备好的图层，逐帧复用。
struct Prepared {
    layer: SceneLayer,
    source: Source,
    mask: Option<std::rc::Rc<Bitmap>>,
    /// 该层的显示空间效果栈；空栈是恒等直通。
    effects: media_post_processing::StackSpec,
}

struct Scene {
    width: u32,
    height: u32,
    fps: u32,
    background: Rgba,
    space: CompositeSpace,
    layers: Vec<Prepared>,
}

impl SceneSpec {
    /// 按 `fps` 与 `duration` 算出的整段帧数，向上取整，至少一帧。
    ///
    /// # Errors
    /// 帧率或时长越界，或帧数超过 [`MAX_SCENE_FRAMES`]，都是 `invalid_input`。
    pub fn frame_count(&self) -> Result<usize, Error> {
        if self.fps == 0 {
            return Err(Error::invalid_input("scene fps must be positive"));
        }
        if !self.duration.is_finite() || self.duration <= 0.0 {
            return Err(Error::invalid_input(format!("scene duration {} must be finite and positive", self.duration)));
        }
        let frames = (self.duration * self.fps as f32).ceil().max(1.0) as usize;
        if frames > MAX_SCENE_FRAMES {
            return Err(Error::invalid_input(format!("scene needs {frames} frames, at most {MAX_SCENE_FRAMES} are allowed")));
        }
        Ok(frames)
    }

    /// 校验整条场景声明，不解码素材。
    ///
    /// # Errors
    /// 帧率、时长、画布尺寸、图层数量、时间窗、变换轨道越界或非有限，
    /// 都是 `invalid_input`。
    pub fn validate(&self) -> Result<(), Error> {
        self.frame_count()?;
        if self.layers.is_empty() {
            return Err(Error::invalid_input("a scene needs at least one layer"));
        }
        if self.layers.len() > MAX_SCENE_LAYERS {
            return Err(Error::invalid_input(format!("scene holds {} layers, at most {MAX_SCENE_LAYERS} are allowed", self.layers.len())));
        }
        match (self.width, self.height) {
            (Some(0), _) | (_, Some(0)) => return Err(Error::invalid_input("scene canvas is empty")),
            (Some(_), None) | (None, Some(_)) => {
                return Err(Error::invalid_input("scene width and height must be given together"));
            }
            _ => {}
        }
        for (index, layer) in self.layers.iter().enumerate() {
            match (layer.src.as_deref(), layer.fill.as_ref()) {
                (Some(src), None) if src.trim().is_empty() => {
                    return Err(Error::invalid_input(format!("scene layer {index} has an empty source")));
                }
                (Some(_), None) => {}
                (None, Some(_)) => {}
                (None, None) => {
                    return Err(Error::invalid_input(format!("scene layer {index} needs either a `src` or a `fill`")));
                }
                (Some(_), Some(_)) => {
                    return Err(Error::invalid_input(format!("scene layer {index} cannot carry both a `src` and a `fill`")));
                }
            }
            if let Some(fill) = &layer.fill {
                fill.validate(index)?;
            }
            // 效果栈在准备阶段先编译一次：参数越界必须在写任何一帧之前拒绝。
            if !layer.effects.is_empty() {
                media_post_processing::StackSpec { effects: layer.effects.clone() }
                    .compile()
                    .map_err(|error| Error::invalid_input(format!("scene layer {index} effect: {error}")))?;
            }
            layer.opacity.check_keys(|opacity| {
                if (0.0..=1.0).contains(&opacity) {
                    Ok(())
                }
                else {
                    Err(Error::invalid_input(format!("scene layer {index} opacity {opacity} must be within 0..=1")))
                }
            })?;
            layer.transform.scale.check_keys(|scale| {
                if scale.is_finite() && scale > 0.0 && scale <= MAX_SCENE_SCALE {
                    Ok(())
                }
                else {
                    Err(Error::invalid_input(format!("scene layer {index} scale {scale} must be within 0..={MAX_SCENE_SCALE}")))
                }
            })?;
            for (name, track) in [("x", &layer.transform.x), ("y", &layer.transform.y), ("rotate", &layer.transform.rotate)] {
                track.check_keys(|value| {
                    if value.is_finite() {
                        Ok(())
                    }
                    else {
                        Err(Error::invalid_input(format!("scene layer {index} {name} {value} must be finite")))
                    }
                })?;
            }
            let at = layer.at.unwrap_or(0.0);
            let until = layer.until.unwrap_or(self.duration);
            if !at.is_finite() || !until.is_finite() || at < 0.0 || until > self.duration || at >= until {
                return Err(Error::invalid_input(format!(
                    "scene layer {index} time window {at}..{until} must sit inside 0..={} with at before until",
                    self.duration
                )));
            }
        }
        Ok(())
    }
}

/// 渲染 `seconds` 时刻的一帧并返回像素，不落文件。
///
/// 宿主做预览、比对或再加工时用它：不必为了拿一帧像素先写一张 PNG。
///
/// # Errors
/// 见 [`SceneSpec::validate`]；时刻越界、素材或遮罩解码失败、遮罩与源图尺寸
/// 不符、图层效果参数越界，都是显式错误。
pub fn render_scene_pixels(spec: &SceneSpec, seconds: f32) -> Result<(Bitmap, usize), Error> {
    let scene = prepare(spec)?;
    if !seconds.is_finite() || seconds < 0.0 || seconds > spec.duration {
        return Err(Error::invalid_input(format!("scene time {seconds} must be within 0..={}", spec.duration)));
    }
    let (frame, layers) = draw(&scene, (seconds * spec.fps as f32).floor() as u32, seconds)?;
    Ok((Bitmap::new(scene.width, scene.height, frame.pixels), layers))
}

/// 渲染 `seconds` 时刻的一帧并写出 PNG。
///
/// # Errors
/// 见 [`SceneSpec::validate`]；时刻越界、素材或遮罩解码失败、遮罩与源图尺寸
/// 不符、写文件失败，都是显式错误。
pub fn render_scene_frame(spec: &SceneSpec, seconds: f32, out: &Path) -> Result<SceneFrame, Error> {
    let (bitmap, layers) = render_scene_pixels(spec, seconds)?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::write_png_file(out, bitmap.width, bitmap.height, &bitmap.rgba)?;
    let bytes = std::fs::metadata(out).map(|metadata| metadata.len()).unwrap_or(0);
    Ok(SceneFrame { out: out.display().to_string(), width: bitmap.width, height: bitmap.height, bytes, layers, seconds })
}

/// 渲染整条场景到 `out_dir`，逐帧写成 `frame-0000.png` 起的编号文件。
///
/// # Errors
/// 同 [`render_scene_frame`]；任何一帧失败即整体失败，已写出的帧保留为
/// 现场证据而不删除。
pub fn render_scene(spec: &SceneSpec, out_dir: &Path) -> Result<SceneSequence, Error> {
    let scene = prepare(spec)?;
    let frames = spec.frame_count()?;
    std::fs::create_dir_all(out_dir)?;
    let mut first = String::new();
    let mut last = String::new();
    for index in 0..frames {
        let seconds = index as f32 / spec.fps as f32;
        let (frame, _) = draw(&scene, index as u32, seconds)?;
        let path = out_dir.join(format!("frame-{index:04}.png"));
        crate::write_png_file(&path, scene.width, scene.height, &frame.pixels)?;
        let written = path.display().to_string();
        if index == 0 {
            first = written.clone();
        }
        last = written;
    }
    Ok(SceneSequence { out: out_dir.display().to_string(), width: scene.width, height: scene.height, frames, first, last })
}

/// 解码图层、解析画布与背景。
///
/// 画布可以从第一层的源图推出来，但填充没有自己的尺寸，所以整条场景一层
/// 素材都没有时必须显式声明画布。
fn prepare(spec: &SceneSpec) -> Result<Scene, Error> {
    spec.validate()?;
    let limits = DecodeLimits::unbounded();
    let mut library = MediaLibrary::new();
    let mut layers = Vec::with_capacity(spec.layers.len());
    let mut first_image = None;
    for (index, layer) in spec.layers.iter().enumerate() {
        let source = match (&layer.src, &layer.fill) {
            (Some(src), None) => {
                let bitmap = library.image(src, limits).map_err(|error| Error::media(format!("scene layer {index} `{src}`: {error}")))?;
                if first_image.is_none() {
                    first_image = Some((bitmap.width, bitmap.height));
                }
                Source::Image(bitmap)
            }
            (None, Some(fill)) => Source::Fill(fill.clone()),
            // 校验阶段已经要求二选一，这里不会再有别的组合。
            _ => return Err(Error::invalid_input(format!("scene layer {index} needs exactly one of `src` and `fill`"))),
        };
        let mask = match layer.mask.as_deref() {
            Some(src) => Some(library.image(src, limits).map_err(|error| Error::media(format!("scene layer {index} mask `{src}`: {error}")))?),
            None => None,
        };
        layers.push(Prepared { layer: layer.clone(), source, mask, effects: media_post_processing::StackSpec { effects: layer.effects.clone() } });
    }
    let (width, height) = match (spec.width, spec.height) {
        (Some(width), Some(height)) => (width, height),
        (None, None) => first_image.ok_or_else(|| Error::invalid_input("scene canvas must be declared when no layer carries a source"))?,
        _ => return Err(Error::invalid_input("scene width and height must be given together")),
    };
    // 遮罩在图层平面上取样，所以素材层要求与源图同尺寸，填充层要求与画布同尺寸。
    for (index, prepared) in layers.iter().enumerate() {
        let (plane, noun) = match &prepared.source {
            Source::Image(bitmap) => ((bitmap.width, bitmap.height), "source"),
            Source::Fill(_) => ((width, height), "canvas"),
        };
        if let Some(mask) = &prepared.mask {
            if (mask.width, mask.height) != plane {
                return Err(Error::invalid_input(format!(
                    "scene layer {index} mask is {}x{} but its {noun} is {}x{}",
                    mask.width, mask.height, plane.0, plane.1
                )));
            }
        }
    }
    let background = match spec.background.as_deref() {
        None => Rgba([0, 0, 0, 0]),
        Some(text) => geometry::parse(text).ok_or_else(|| Error::invalid_input(format!("scene background `{text}` is unreadable")))?,
    };
    let space = if spec.linear { CompositeSpace::LinearSrgb } else { CompositeSpace::Stored };
    Ok(Scene { width, height, fps: spec.fps, background, space, layers })
}

/// 在 `seconds` 时刻、第 `index` 帧画一帧，返回画面与实际参与合成的图层数。
fn draw(scene: &Scene, index: u32, seconds: f32) -> Result<(Frame, usize), Error> {
    let mut frame = Frame::new(scene.width, scene.height);
    frame.fill(scene.background);
    let context = media_post_processing::EffectContext::new(index, TimeBase::from_fps(scene.fps));
    let mut drawn = 0;
    for (layer_index, prepared) in scene.layers.iter().enumerate() {
        let layer = &prepared.layer;
        let at = layer.at.unwrap_or(0.0);
        let until = layer.until.unwrap_or(f32::INFINITY);
        if seconds < at || seconds >= until {
            continue;
        }
        let opacity = layer.opacity.sample(seconds)?;
        let scale = layer.transform.scale.sample(seconds)?;
        let x = layer.transform.x.sample(seconds)?;
        let y = layer.transform.y.sample(seconds)?;
        let rotate = layer.transform.rotate.sample(seconds)?;
        if !(0.0..=1.0).contains(&opacity) || !(scale > 0.0) {
            return Err(Error::invalid_input(format!("scene layer {layer_index} samples an out-of-range opacity or scale at {seconds}s")));
        }
        let fill;
        let plane: &Bitmap = match &prepared.source {
            Source::Image(bitmap) => bitmap,
            Source::Fill(spec) => {
                fill = spec.bitmap((scene.width, scene.height), seconds)?;
                &fill
            }
        };
        // 图层自带的效果栈在合成前作用在自己的平面上，所以它只改这一层，
        // 不影响画布、背景或其它层。空栈直接复用平面，不复制像素。
        let effected;
        let bitmap = if prepared.effects.effects.is_empty() {
            plane
        }
        else {
            let stack = prepared
                .effects
                .compile_at(seconds)
                .map_err(|error| Error::invalid_input(format!("scene layer {layer_index} effect: {error}")))?;
            let mut owned = Frame::new(plane.width, plane.height);
            owned.pixels.copy_from_slice(&plane.rgba);
            stack.apply(&mut owned, &context);
            effected = Bitmap::new(plane.width, plane.height, owned.pixels);
            &effected
        };
        let placed = place(
            (scene.width, scene.height),
            bitmap,
            prepared.mask.as_deref(),
            x * scene.width as f32,
            y * scene.height as f32,
            scale,
            rotate,
        );
        composite_over_in(&mut frame, &placed, opacity, layer.blend.into(), None, scene.space)?;
        drawn += 1;
    }
    Ok((frame, drawn))
}

/// 把源图按变换放进一张与画布同尺寸的透明帧。
///
/// 逐目标像素反算回源图坐标：先减去画布中心与位移，再反向旋转，最后除以
/// 缩放，落在源图外就保持透明。取样是双线性的，颜色按预乘 alpha 插值后再
/// 还原，避免透明边缘出现黑边或色边。
fn place(canvas: (u32, u32), src: &Bitmap, mask: Option<&Bitmap>, dx: f32, dy: f32, scale: f32, rotate: f32) -> Frame {
    let (width, height) = canvas;
    let mut frame = Frame::new(width, height);
    let (sin, cos) = rotate.to_radians().sin_cos();
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    let sx = src.width as f32 * 0.5;
    let sy = src.height as f32 * 0.5;
    for y in 0..height {
        for x in 0..width {
            let px = x as f32 + 0.5 - cx - dx;
            let py = y as f32 + 0.5 - cy - dy;
            let u = sx + (px * cos + py * sin) / scale;
            let v = sy + (-px * sin + py * cos) / scale;
            if u < 0.0 || v < 0.0 || u >= src.width as f32 || v >= src.height as f32 {
                continue;
            }
            let mut texel = sample(src, u, v);
            if let Some(mask) = mask {
                texel[3] *= sample(mask, u, v)[3];
            }
            if texel[3] <= 0.0 {
                continue;
            }
            let offset = ((y as usize * width as usize) + x as usize) * 4;
            frame.pixels[offset..offset + 4].copy_from_slice(&[
                texel[0].clamp(0.0, 255.0) as u8,
                texel[1].clamp(0.0, 255.0) as u8,
                texel[2].clamp(0.0, 255.0) as u8,
                (texel[3] * 255.0).clamp(0.0, 255.0) as u8,
            ]);
        }
    }
    frame
}

/// 预乘 alpha 的双线性取样，返回直通 alpha 的 RGBA（0..255 与 0..1）。
fn sample(bitmap: &Bitmap, u: f32, v: f32) -> [f32; 4] {
    let x0 = u.floor();
    let y0 = v.floor();
    let fx = u - x0;
    let fy = v - y0;
    let mut acc = [0.0_f32; 4];
    let mut alpha = 0.0_f32;
    for (step_x, step_y, weight) in
        [(0.0, 0.0, (1.0 - fx) * (1.0 - fy)), (1.0, 0.0, fx * (1.0 - fy)), (0.0, 1.0, (1.0 - fx) * fy), (1.0, 1.0, fx * fy)]
    {
        if weight == 0.0 {
            continue;
        }
        let x = x0 + step_x;
        let y = y0 + step_y;
        if x < 0.0 || y < 0.0 || x >= bitmap.width as f32 || y >= bitmap.height as f32 {
            continue;
        }
        let offset = ((y as usize * bitmap.width as usize) + x as usize) * 4;
        let texel = &bitmap.rgba[offset..offset + 4];
        let a = f32::from(texel[3]) / 255.0 * weight;
        for channel in 0..3 {
            acc[channel] += f32::from(texel[channel]) * a;
        }
        alpha += a;
    }
    if alpha <= 0.0 {
        return [0.0; 4];
    }
    [acc[0] / alpha, acc[1] / alpha, acc[2] / alpha, alpha]
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_image::decode_png;

    fn root(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("media-scene-{}-{name}", std::process::id()))
    }

    fn write(path: &Path, width: u32, height: u32, pixels: &[u8]) {
        crate::write_png_file(path, width, height, pixels).unwrap();
    }

    fn pixel(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * width + x) * 4) as usize;
        rgba[offset..offset + 4].try_into().unwrap()
    }

    fn decode(path: &Path) -> (u32, u32, Vec<u8>) {
        let decoded = decode_png(&std::fs::read(path).unwrap(), media_image::DecodeLimits::unbounded()).unwrap();
        (decoded.bitmap.width, decoded.bitmap.height, decoded.bitmap.rgba)
    }

    fn layer(src: &Path) -> SceneLayer {
        SceneLayer {
            src: Some(src.display().to_string()),
            fill: None,
            mask: None,
            effects: Vec::new(),
            blend: LayerBlend::Normal,
            opacity: one(),
            transform: SceneTransform::default(),
            at: None,
            until: None,
        }
    }

    fn filled(fill: FillSpec) -> SceneLayer {
        SceneLayer {
            src: None,
            fill: Some(fill),
            mask: None,
            effects: Vec::new(),
            blend: LayerBlend::Normal,
            opacity: one(),
            transform: SceneTransform::default(),
            at: None,
            until: None,
        }
    }

    fn scene(width: u32, height: u32, layers: Vec<SceneLayer>) -> SceneSpec {
        SceneSpec { width: Some(width), height: Some(height), background: None, linear: false, fps: 8, duration: 1.0, layers }
    }

    #[test]
    fn a_transform_places_and_scales_the_layer() {
        let root = root("place");
        std::fs::create_dir_all(&root).unwrap();
        let dot = root.join("dot.png");
        write(&dot, 4, 4, &[255, 0, 0, 255].repeat(16));
        let out = root.join("out.png");
        // 4×4 源图放在 8×8 画布中心：覆盖 2..=5 四个像素。
        render_scene_frame(&scene(8, 8, vec![layer(&dot)]), 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        assert_eq!(pixel(&rgba, width, 3, 3), [255, 0, 0, 255]);
        // 最外一列落在源图边界上，按双线性只剩部分覆盖。
        let edge = pixel(&rgba, width, 5, 5);
        assert!(edge[3] > 0 && edge[3] < 255, "边界像素是部分覆盖: {edge:?}");
        assert_eq!(pixel(&rgba, width, 1, 1), [0, 0, 0, 0], "源图之外保持透明");

        // 位移半格画布宽：整体向右 4 像素。
        let mut shifted = layer(&dot);
        shifted.transform.x = Param::constant(0.5);
        render_scene_frame(&scene(8, 8, vec![shifted]), 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        assert_eq!(pixel(&rgba, width, 6, 2), [255, 0, 0, 255]);
        assert_eq!(pixel(&rgba, width, 1, 2), [0, 0, 0, 0]);

        // 放大两倍：4×4 变成 8×8，铺满整块画布。
        let mut scaled = layer(&dot);
        scaled.transform.scale = Param::constant(2.0);
        render_scene_frame(&scene(8, 8, vec![scaled]), 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        for inside in [(1, 1), (4, 1), (1, 4), (4, 4)] {
            assert_eq!(pixel(&rgba, width, inside.0, inside.1), [255, 0, 0, 255], "放大后铺满 {inside:?}");
        }
        assert!(pixel(&rgba, width, 0, 0)[3] > 0, "画布角落也被覆盖到");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rotation_turns_a_tall_layer_sideways() {
        let root = root("rotate");
        std::fs::create_dir_all(&root).unwrap();
        let bar = root.join("bar.png");
        // 2×4 的竖条。
        write(&bar, 2, 4, &[0, 255, 0, 255].repeat(8));
        let out = root.join("out.png");
        let mut turned = layer(&bar);
        turned.transform.rotate = Param::constant(90.0);
        render_scene_frame(&scene(8, 8, vec![turned]), 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        // 转 90 度后变成横条：中间一行横向铺开，上下原本的位置已经空了。
        assert_eq!(pixel(&rgba, width, 3, 3)[3], 255, "横向铺开");
        assert_eq!(pixel(&rgba, width, 5, 3)[3], 255, "横向铺开");
        assert_eq!(pixel(&rgba, width, 4, 1)[3], 0, "竖条原来的上下位置已经空了");
        assert_eq!(pixel(&rgba, width, 1, 4)[3], 0, "横条之外保持透明");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn keyed_opacity_and_time_windows_gate_the_layer() {
        let root = root("time");
        std::fs::create_dir_all(&root).unwrap();
        let dot = root.join("dot.png");
        write(&dot, 8, 8, &[0, 0, 255, 255].repeat(64));
        let out = root.join("out.png");
        let mut fading = layer(&dot);
        fading.opacity = Param::keys(vec![
            media_post_processing::ParamKey { at: 0.0, value: 0.0, ease: Default::default() },
            media_post_processing::ParamKey { at: 1.0, value: 1.0, ease: Default::default() },
        ]);
        let spec = scene(8, 8, vec![fading.clone()]);
        render_scene_frame(&spec, 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        assert_eq!(pixel(&rgba, width, 4, 4)[3], 0, "轨道开头完全透明");
        render_scene_frame(&spec, 1.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        assert_eq!(pixel(&rgba, width, 4, 4), [0, 0, 255, 255], "轨道末尾完全显形");

        let mut windowed = layer(&dot);
        windowed.at = Some(0.4);
        windowed.until = Some(0.6);
        let spec = scene(8, 8, vec![windowed]);
        for (seconds, expected) in [(0.2, 0u8), (0.5, 255), (0.6, 0)] {
            let frame = render_scene_frame(&spec, seconds, &out).unwrap();
            assert_eq!(frame.layers, usize::from(expected > 0), "{seconds}s 的可见图层数");
            let (width, _, rgba) = decode(&out);
            assert_eq!(pixel(&rgba, width, 4, 4)[3], expected, "{seconds}s");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_sequence_writes_the_declared_frames() {
        let root = root("sequence");
        std::fs::create_dir_all(&root).unwrap();
        let dot = root.join("dot.png");
        write(&dot, 4, 4, &[255, 255, 0, 255].repeat(16));
        let spec = SceneSpec { fps: 4, duration: 1.0, ..scene(4, 4, vec![layer(&dot)]) };
        let dir = root.join("frames");
        let done = render_scene(&spec, &dir).unwrap();
        assert_eq!((done.frames, done.width, done.height), (4, 4, 4));
        assert!(done.first.ends_with("frame-0000.png") && done.last.ends_with("frame-0003.png"), "{done:?}");
        for index in 0..4 {
            assert!(dir.join(format!("frame-{index:04}.png")).exists(), "第 {index} 帧");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn invalid_scenes_are_explicit() {
        let root = root("invalid");
        std::fs::create_dir_all(&root).unwrap();
        let dot = root.join("dot.png");
        write(&dot, 4, 4, &[255, 255, 255, 255].repeat(16));
        let out = root.join("out.png");
        let zero_fps = SceneSpec { fps: 0, ..scene(4, 4, vec![layer(&dot)]) };
        assert!(render_scene_frame(&zero_fps, 0.0, &out).unwrap_err().message.contains("fps"));
        let empty = scene(4, 4, Vec::new());
        assert!(render_scene_frame(&empty, 0.0, &out).unwrap_err().message.contains("at least one layer"));
        let mut bad_scale = layer(&dot);
        bad_scale.transform.scale = Param::constant(0.0);
        assert!(render_scene_frame(&scene(4, 4, vec![bad_scale]), 0.0, &out).unwrap_err().message.contains("scale"));
        let mut bad_window = layer(&dot);
        bad_window.at = Some(0.8);
        bad_window.until = Some(0.2);
        assert!(render_scene_frame(&scene(4, 4, vec![bad_window]), 0.0, &out).unwrap_err().message.contains("time window"));
        let too_late = scene(4, 4, vec![layer(&dot)]);
        assert!(render_scene_frame(&too_late, 1.5, &out).unwrap_err().message.contains("scene time"));
        // 遮罩必须与源图同尺寸。
        let big_mask = root.join("mask.png");
        write(&big_mask, 8, 8, &[255, 255, 255, 255].repeat(64));
        let mut masked = layer(&dot);
        masked.mask = Some(big_mask.display().to_string());
        let error = render_scene_frame(&scene(4, 4, vec![masked]), 0.0, &out).unwrap_err();
        assert!(error.message.contains("mask is"), "{error}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_source_mask_moves_with_its_layer() {
        let root = root("mask");
        std::fs::create_dir_all(&root).unwrap();
        let dot = root.join("dot.png");
        let mask = root.join("mask.png");
        write(&dot, 4, 4, &[255, 0, 0, 255].repeat(16));
        // 左半透明、右半不透明（逐行写出，所以按列拼）。
        let mut mask_pixels = Vec::new();
        for _ in 0..4 {
            mask_pixels.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255]);
        }
        write(&mask, 4, 4, &mask_pixels);
        let out = root.join("out.png");
        let mut masked = layer(&dot);
        masked.mask = Some(mask.display().to_string());
        render_scene_frame(&scene(8, 8, vec![masked]), 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        assert_eq!(pixel(&rgba, width, 2, 2)[3], 0, "遮罩的透明半边不出图");
        assert_eq!(pixel(&rgba, width, 4, 2), [255, 0, 0, 255], "遮罩的不透明半边出图");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_solid_fill_paints_the_canvas_without_a_file() {
        let root = root("solid");
        std::fs::create_dir_all(&root).unwrap();
        let out = root.join("out.png");
        let spec = scene(4, 4, vec![filled(FillSpec::Solid { color: "#3fa9f5".to_string() })]);
        let frame = render_scene_frame(&spec, 0.0, &out).unwrap();
        assert_eq!((frame.layers, frame.width, frame.height), (1, 4, 4));
        let (width, _, rgba) = decode(&out);
        for (x, y) in [(0, 0), (2, 0), (0, 2), (2, 2)] {
            assert_eq!(pixel(&rgba, width, x, y), [0x3f, 0xa9, 0xf5, 255], "画布内部都是填充色");
        }
        let corner = pixel(&rgba, width, 3, 3)[3];
        assert!(corner > 0 && corner < 255, "填充平面与画布同尺寸，最外一列落在边界上只剩部分覆盖: {corner}");

        // 填充平面就是画布，缩小一半只剩中间四分之一。
        let mut half = filled(FillSpec::Solid { color: "#ffffff".to_string() });
        half.transform.scale = Param::constant(0.5);
        render_scene_frame(&scene(8, 8, vec![half]), 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        assert_eq!(pixel(&rgba, width, 3, 3), [255, 255, 255, 255]);
        assert_eq!(pixel(&rgba, width, 0, 0)[3], 0, "缩小后不再铺满画布");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_gradient_runs_along_its_angle() {
        let root = root("gradient");
        std::fs::create_dir_all(&root).unwrap();
        let out = root.join("out.png");
        let ramp = |angle: f32| {
            filled(FillSpec::LinearGradient { from: "#000000".to_string(), to: "#ffffff".to_string(), angle: Param::constant(angle) })
        };
        render_scene_frame(&scene(8, 8, vec![ramp(0.0)]), 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        let left = pixel(&rgba, width, 1, 4)[0];
        let right = pixel(&rgba, width, 6, 4)[0];
        assert!(left < 90 && right > 200, "0 度从左到右变亮: {left} -> {right}");
        assert_eq!(pixel(&rgba, width, 1, 1), pixel(&rgba, width, 1, 6), "0 度时纵向不变");
        render_scene_frame(&scene(8, 8, vec![ramp(90.0)]), 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        let top = pixel(&rgba, width, 4, 1)[0];
        let bottom = pixel(&rgba, width, 4, 6)[0];
        assert!(top < 90 && bottom > 200, "90 度从上到下变亮: {top} -> {bottom}");
        assert_eq!(pixel(&rgba, width, 1, 1), pixel(&rgba, width, 6, 1), "90 度时横向不变");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn fills_reject_bad_declarations_and_animate_their_angle() {
        let root = root("fill-invalid");
        std::fs::create_dir_all(&root).unwrap();
        let out = root.join("out.png");
        let mut both = filled(FillSpec::Solid { color: "#ffffff".to_string() });
        both.src = Some(root.join("unused.png").display().to_string());
        let error = render_scene_frame(&scene(4, 4, vec![both]), 0.0, &out).unwrap_err();
        assert!(error.message.contains("both"), "{error}");
        let mut neither = filled(FillSpec::Solid { color: "#ffffff".to_string() });
        neither.fill = None;
        let error = render_scene_frame(&scene(4, 4, vec![neither]), 0.0, &out).unwrap_err();
        assert!(error.message.contains("either a `src` or a `fill`"), "{error}");
        let unreadable = filled(FillSpec::Solid { color: "not-a-colour".to_string() });
        let error = render_scene_frame(&scene(4, 4, vec![unreadable]), 0.0, &out).unwrap_err();
        assert!(error.message.contains("unreadable"), "{error}");

        // 角度是轨道：同一份填充在两个时刻取样不同。
        let turning = filled(FillSpec::LinearGradient {
            from: "#000000".to_string(),
            to: "#ffffff".to_string(),
            angle: Param::keys(vec![
                media_post_processing::ParamKey { at: 0.0, value: 0.0, ease: Default::default() },
                media_post_processing::ParamKey { at: 1.0, value: 90.0, ease: Default::default() },
            ]),
        });
        let spec = scene(8, 8, vec![turning]);
        let first = root.join("first.png");
        let last = root.join("last.png");
        render_scene_frame(&spec, 0.0, &first).unwrap();
        render_scene_frame(&spec, 1.0, &last).unwrap();
        let (width, _, early) = decode(&first);
        let (_, _, late) = decode(&last);
        assert_eq!(pixel(&early, width, 1, 1), pixel(&early, width, 1, 6), "起始角度只沿横向变化");
        assert!(pixel(&late, width, 4, 1)[0] < pixel(&late, width, 4, 6)[0], "末时刻已经转成纵向");
        assert_ne!(pixel(&early, width, 1, 4)[0], pixel(&late, width, 1, 4)[0], "角度轨道改变了同一个像素");

        // 填充层的遮罩按画布尺寸算。
        let big_mask = root.join("mask.png");
        write(&big_mask, 8, 8, &[255, 255, 255, 255].repeat(64));
        let mut masked = filled(FillSpec::Solid { color: "#ffffff".to_string() });
        masked.mask = Some(big_mask.display().to_string());
        let error = render_scene_frame(&scene(4, 4, vec![masked]), 0.0, &out).unwrap_err();
        assert!(error.message.contains("mask is") && error.message.contains("canvas"), "{error}");

        // 填充没有自己的尺寸，一层素材都没有时画布必须显式声明。
        let undeclared = SceneSpec {
            width: None,
            height: None,
            background: None,
            linear: false,
            fps: 8,
            duration: 1.0,
            layers: vec![filled(FillSpec::Solid { color: "#ffffff".to_string() })],
        };
        let error = render_scene_frame(&undeclared, 0.0, &out).unwrap_err();
        assert!(error.message.contains("canvas must be declared"), "{error}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_checker_fill_alternates_its_cells() {
        let root = root("checker");
        std::fs::create_dir_all(&root).unwrap();
        let out = root.join("out.png");
        // 8×8 画布、0.25 短边 = 2 像素格子。
        let fill =
            FillSpec::Checker { a: "#ff0000".to_string(), b: "#0000ff".to_string(), size: Param::constant(0.25), angle: Param::constant(0.0) };
        render_scene_frame(&scene(8, 8, vec![filled(fill)]), 0.0, &out).unwrap();
        let (width, _, rgba) = decode(&out);
        assert_eq!(pixel(&rgba, width, 0, 0), [255, 0, 0, 255], "左上格是第一种颜色");
        assert_eq!(pixel(&rgba, width, 2, 0), [0, 0, 255, 255], "横向第二格换色");
        assert_eq!(pixel(&rgba, width, 0, 2), [0, 0, 255, 255], "纵向第二格换色");
        assert_eq!(pixel(&rgba, width, 2, 2), [255, 0, 0, 255], "对角回到第一种颜色");

        // 尺寸是轨道：格子变大后同一个像素落到另一种颜色。
        let keyed = FillSpec::Checker {
            a: "#ff0000".to_string(),
            b: "#0000ff".to_string(),
            size: Param::keys(vec![
                media_post_processing::ParamKey { at: 0.0, value: 0.25, ease: Default::default() },
                media_post_processing::ParamKey { at: 1.0, value: 0.5, ease: Default::default() },
            ]),
            angle: Param::constant(0.0),
        };
        let spec = scene(8, 8, vec![filled(keyed)]);
        render_scene_frame(&spec, 0.0, &out).unwrap();
        let (width, _, early) = decode(&out);
        assert_eq!(pixel(&early, width, 2, 0), [0, 0, 255, 255], "小格时第二格是蓝色");
        render_scene_frame(&spec, 1.0, &out).unwrap();
        let (width, _, late) = decode(&out);
        assert_eq!(pixel(&late, width, 2, 0), [255, 0, 0, 255], "格子变大后同一像素回到红色");

        // 旋转改变棋盘方向。
        let straight =
            FillSpec::Checker { a: "#ffffff".to_string(), b: "#000000".to_string(), size: Param::constant(0.25), angle: Param::constant(0.0) };
        render_scene_frame(&scene(8, 8, vec![filled(straight)]), 0.0, &out).unwrap();
        let (_, _, orthogonal) = decode(&out);
        let turned =
            FillSpec::Checker { a: "#ffffff".to_string(), b: "#000000".to_string(), size: Param::constant(0.25), angle: Param::constant(45.0) };
        render_scene_frame(&scene(8, 8, vec![filled(turned)]), 0.0, &out).unwrap();
        let (_, _, rotated) = decode(&out);
        assert_ne!(rotated, orthogonal, "旋转棋盘与正交棋盘不同");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn bad_checker_fills_are_rejected() {
        let root = root("checker-bad");
        std::fs::create_dir_all(&root).unwrap();
        let out = root.join("out.png");
        let bad_colour =
            FillSpec::Checker { a: "nope".to_string(), b: "#0000ff".to_string(), size: Param::constant(0.25), angle: Param::constant(0.0) };
        let error = render_scene_frame(&scene(8, 8, vec![filled(bad_colour)]), 0.0, &out).unwrap_err();
        assert!(error.message.contains("unreadable"), "{error}");
        let bad_size =
            FillSpec::Checker { a: "#ff0000".to_string(), b: "#0000ff".to_string(), size: Param::constant(0.9), angle: Param::constant(0.0) };
        let error = render_scene_frame(&scene(8, 8, vec![filled(bad_size)]), 0.0, &out).unwrap_err();
        assert!(error.message.contains("cell size"), "{error}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
