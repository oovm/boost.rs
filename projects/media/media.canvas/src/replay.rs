//! 绘画过程回放：带时间的笔触记录，按时间轴重建成任意一帧。
//!
//! 这是 openCanvas 式过程回放的上游合同：作者面只记录「哪一笔、用哪支笔、
//! 什么时刻落笔、画了多久、落在哪一层」，回放时由本模块在干净文档上按记
//! 录顺序重放。它不保存中间帧，也不依赖编辑器状态：
//!
//! - 同一时刻重复求值逐字节一致；
//! - 还没到落笔时刻的笔触完全不出现；
//! - 正在画的一笔按弧长展开，`duration` 归零表示瞬时出现；
//! - 到所有笔触结束之后，回放结果与直接按同一顺序整笔画出的文档一致。
//!
//! 擦除只作用于所在图层；跨层擦除不是回放的语义，需要作者把笔触放到正确
//! 的层。

use data_model::{FromData, ToData};
use geometry::Rgba;
use media_image::Frame;
use media_types::Error;

use crate::{
    brush::{Brush, BrushMode, validate_pressures},
    doc::ImageDoc,
    layer::BlendMode,
};

/// 一笔回放允许的最大图层索引加一。超过它的记录显式报错，而不是悄悄
/// 分配上千个空层。
pub const MAX_REPLAY_LAYERS: usize = 64;

/// 一份回放允许的最大笔触数。
pub const MAX_REPLAY_STROKES: usize = 100_000;

fn default_hardness() -> f32 {
    0.6
}

fn default_flow() -> f32 {
    1.0
}

fn default_background() -> String {
    "#00000000".to_string()
}

/// 一笔笔刷参数，颜色与模式都是显式数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq, data_model::ToData, data_model::FromData)]
#[serde(rename_all = "kebab-case")]
pub enum BrushModeSpec {
    /// 正常上色。
    Paint,
    /// 擦除所在图层的覆盖。
    Erase,
    /// 相加，像光一样叠加。
    Add,
    /// 涂抹：把笔尖中心已有的颜色带进这一下覆盖的区域。
    Smudge,
}

impl From<BrushModeSpec> for BrushMode {
    fn from(value: BrushModeSpec) -> Self {
        match value {
            BrushModeSpec::Paint => Self::Paint,
            BrushModeSpec::Erase => Self::Erase,
            BrushModeSpec::Add => Self::Add,
            BrushModeSpec::Smudge => Self::Smudge,
        }
    }
}

/// 可序列化的笔刷：半径（像素）、硬度、颜色、流量与模式。
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct BrushSpec {
    /// 半径（像素），必须有限且大于零。
    pub radius: f32,
    /// `0` 是硬边，`1` 是宽羽化。
    #[serde(default = "default_hardness")]
    pub hardness: f32,
    /// 颜色，`#rgb`、`#rgba`、`#rrggbb` 或 `#rrggbbaa`。
    pub color: String,
    /// 每个笔尖的流量，`0..=1`。
    #[serde(default = "default_flow")]
    pub flow: f32,
    /// 纸面颗粒 `0..=1`，缺省 0（不改变笔触）。
    #[serde(default)]
    pub grain: f32,
    /// 湿边强度 `0..=1`，缺省 0。
    #[serde(default)]
    pub edge: f32,
    /// 笔刷模式。
    #[serde(default = "default_mode")]
    pub mode: BrushModeSpec,
}

fn default_mode() -> BrushModeSpec {
    BrushModeSpec::Paint
}

impl BrushSpec {
    /// 校验参数并解析颜色。
    ///
    /// # Errors
    /// 半径非正或非有限、硬度/流量越界、颜色不可读，都是 `invalid_input`。
    pub fn resolve(&self) -> Result<Brush, Error> {
        if !self.radius.is_finite() || self.radius <= 0.0 {
            return Err(Error::invalid_input(format!("brush radius {} must be finite and positive", self.radius)));
        }
        if !self.hardness.is_finite() || !(0.0..=1.0).contains(&self.hardness) {
            return Err(Error::invalid_input(format!("brush hardness {} must be within 0..=1", self.hardness)));
        }
        if !self.flow.is_finite() || !(0.0..=1.0).contains(&self.flow) {
            return Err(Error::invalid_input(format!("brush flow {} must be within 0..=1", self.flow)));
        }
        if !self.grain.is_finite() || !(0.0..=1.0).contains(&self.grain) {
            return Err(Error::invalid_input(format!("brush grain {} must be within 0..=1", self.grain)));
        }
        if !self.edge.is_finite() || !(0.0..=1.0).contains(&self.edge) {
            return Err(Error::invalid_input(format!("brush edge {} must be within 0..=1", self.edge)));
        }
        let color = geometry::parse(&self.color).ok_or_else(|| Error::invalid_input(format!("brush colour `{}` is unreadable", self.color)))?;
        Ok(Brush {
            radius: self.radius,
            hardness: self.hardness,
            color,
            flow: self.flow,
            mode: self.mode.into(),
            grain: self.grain,
            edge: self.edge,
        })
    }
}

/// 一笔带时间的记录。时间是相对回放起点的秒。
#[derive(Clone, Debug, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct StrokeRecord {
    /// 落笔时刻（秒）。
    pub at: f32,
    /// 画完这一笔所需的秒数；`0` 表示瞬时出现。
    #[serde(default)]
    pub duration: f32,
    /// 笔刷参数。
    pub brush: BrushSpec,
    /// 笔触点，画布像素坐标。
    pub points: Vec<[f32; 2]>,
    /// 每个点的笔压，`0..=1`，与 `points` 一一对应。
    ///
    /// 缺省（或空列表）表示整笔用笔刷半径；一旦给出，压力只把笔尖半径缩到
    /// `radius * (0.2 + 0.8 * pressure)`，落点与间距都不变。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressures: Option<Vec<f32>>,
    /// 落在哪一层，从零开始；缺省为最底层。
    #[serde(default)]
    pub layer: usize,
}

/// 图层的混合方式，拼写与 `media.raster` 的合同一致。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, data_model::ToData, data_model::FromData)]
#[serde(rename_all = "kebab-case")]
pub enum LayerBlendSpec {
    /// 正常覆盖。
    #[default]
    Normal,
    /// 正片叠底。
    Multiply,
    /// 滤色。
    Screen,
    /// 相加。
    Add,
}

impl From<LayerBlendSpec> for BlendMode {
    fn from(value: LayerBlendSpec) -> Self {
        match value {
            LayerBlendSpec::Normal => Self::Normal,
            LayerBlendSpec::Multiply => Self::Multiply,
            LayerBlendSpec::Screen => Self::Screen,
            LayerBlendSpec::Add => Self::Add,
        }
    }
}

fn default_opacity() -> f32 {
    1.0
}

fn default_visible() -> bool {
    true
}

/// 一层的显示属性：名字、不透明度、可见性与混合方式。
///
/// 缺省与既有行为一致（`stroke-layer-N`、不透明度 1、可见、正常混合），
/// 所以不给 `layers` 的时间轴逐字节不变。
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct LayerSpec {
    /// 图层名；缺省沿用 `stroke-layer-N`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `0..=1`；缺省为 1。
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    /// 是否参与合成；缺省为可见。
    #[serde(default = "default_visible")]
    pub visible: bool,
    /// 混合方式；缺省正常。
    #[serde(default)]
    pub blend: LayerBlendSpec,
}

impl Default for LayerSpec {
    fn default() -> Self {
        Self { name: None, opacity: default_opacity(), visible: default_visible(), blend: LayerBlendSpec::default() }
    }
}

/// 一条完整的绘画过程：画布、背景与按记录顺序排列的笔触。
#[derive(Clone, Debug, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct StrokeTimeline {
    /// 画布宽。
    pub width: u32,
    /// 画布高。
    pub height: u32,
    /// 合成背景色，缺省透明。
    #[serde(default = "default_background")]
    pub background: String,
    /// 按记录顺序排列的笔触。
    #[serde(default)]
    pub strokes: Vec<StrokeRecord>,
    /// 每层的显示属性；缺项与缺省都按既有行为。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<LayerSpec>,
}

impl StrokeTimeline {
    /// 新建一条时间轴。
    #[must_use]
    pub fn new(width: u32, height: u32, background: impl Into<String>) -> Self {
        Self { width, height, background: background.into(), strokes: Vec::new(), layers: Vec::new() }
    }

    /// 最后一个笔触结束的时刻；空过程为零。
    #[must_use]
    pub fn end_seconds(&self) -> f32 {
        self.strokes.iter().map(|stroke| stroke.at + stroke.duration).fold(0.0, f32::max)
    }

    /// 参与合成的层数：已声明层与笔触引用层取较大者。
    ///
    /// 笔触允许落在尚未声明的层上，所以层数不能只看 `layers`；编辑层时的
    /// 下标范围也按这个数判定。
    #[must_use]
    pub fn layer_count(&self) -> usize {
        self.strokes.iter().map(|stroke| stroke.layer + 1).fold(self.layers.len(), usize::max)
    }

    /// 在 `at` 处插入一层，返回新层的下标。
    ///
    /// 原本在 `at` 及以上的笔触整体上移一层，因此每个笔触仍然画在它原来
    /// 那一层的内容上；新层自己没有笔触。`at` 超出已声明层时先用缺省属性
    /// 补齐中间的层，编辑后的时间轴显式声明全部层。
    ///
    /// # Errors
    /// `at` 超过当前层数、插入后越过层预算、或不透明度越界时，都是
    /// `invalid_input`，且时间轴不变。
    pub fn insert_layer(&mut self, at: usize, spec: LayerSpec) -> Result<usize, Error> {
        let count = self.layer_count();
        if at > count {
            return Err(Error::invalid_input(format!("cannot insert a layer at {at} in a project with {count} layers")));
        }
        if count + 1 > MAX_REPLAY_LAYERS {
            return Err(Error::invalid_input(format!("the project already has {count} layers, above the {MAX_REPLAY_LAYERS} layer budget")));
        }
        if !spec.opacity.is_finite() || !(0.0..=1.0).contains(&spec.opacity) {
            return Err(Error::invalid_input(format!("inserted layer opacity {} must be within 0..=1", spec.opacity)));
        }
        self.pad_layers(count);
        self.layers.insert(at, spec);
        for stroke in &mut self.strokes {
            if stroke.layer >= at {
                stroke.layer += 1;
            }
        }
        Ok(at)
    }

    /// 删除第 `at` 层连同它上面的笔触，返回被删掉的笔触数。
    ///
    /// 上层笔触整体下移一层。整层删除而不是留下无主笔触：层没了，画在它
    /// 上面的内容也不该在回放里出现。
    ///
    /// # Errors
    /// `at` 超出当前层数是 `invalid_input`，且时间轴不变。
    pub fn remove_layer(&mut self, at: usize) -> Result<usize, Error> {
        let count = self.layer_count();
        if at >= count {
            return Err(Error::invalid_input(format!("cannot remove layer {at} from a project with {count} layers")));
        }
        let before = self.strokes.len();
        self.strokes.retain(|stroke| stroke.layer != at);
        for stroke in &mut self.strokes {
            if stroke.layer > at {
                stroke.layer -= 1;
            }
        }
        if at < self.layers.len() {
            self.layers.remove(at);
        }
        Ok(before - self.strokes.len())
    }

    /// 把第 `from` 层移到 `to`（两者都是移动前的下标）。
    ///
    /// 层的显示属性与它上面的笔触一起移动，所以合成顺序按新位置决定，
    /// 而每一层的内容不变。
    ///
    /// # Errors
    /// 任一下标超出当前层数是 `invalid_input`，且时间轴不变。
    pub fn move_layer(&mut self, from: usize, to: usize) -> Result<(), Error> {
        let count = self.layer_count();
        if from >= count || to >= count {
            return Err(Error::invalid_input(format!("cannot move layer {from} to {to} in a project with {count} layers")));
        }
        if from == to {
            return Ok(());
        }
        self.pad_layers(count);
        let spec = self.layers.remove(from);
        self.layers.insert(to, spec);
        let mut order = (0..count).collect::<Vec<_>>();
        let moved = order.remove(from);
        order.insert(to, moved);
        for stroke in &mut self.strokes {
            stroke.layer = order
                .iter()
                .position(|old| *old == stroke.layer)
                .expect("a stroke layer index is always below the project layer count");
        }
        Ok(())
    }

    /// 把声明层补齐到 `count`，缺的层用缺省属性。
    ///
    /// 层编辑要让下标与 `layers` 一一对应，否则移动和删除会错位。
    fn pad_layers(&mut self, count: usize) {
        if self.layers.len() < count {
            self.layers.resize_with(count, LayerSpec::default);
        }
    }

    /// 校验整条记录，不画出任何像素。
    ///
    /// 与 [`StrokeTimeline::frame_at`] 共用同一份判定：读取工程时先过这一关，
    /// 非法记录不会进入编辑会话。
    ///
    /// # Errors
    /// 与 [`StrokeTimeline::frame_at`] 相同。
    pub fn validate(&self) -> Result<(), Error> {
        self.prepare().map(|_| ())
    }

    /// 本工程的 JSON 形式。
    ///
    /// 缺省值（背景透明、空层表、`pressures` 缺省）按合同省略，读取后再写
    /// 回逐字节一致，宿主可以直接比对两份工程。
    ///
    /// # Errors
    /// 序列化失败时是 `invalid_input`。
    pub fn to_json(&self) -> Result<String, Error> {
        data_text_json::data::to_json_string(&self.to_data())
            .map_err(|error| Error::invalid_input(format!("replay timeline cannot be written as JSON: {error}")))
    }

    /// 从 JSON 读取工程，读入即校验。
    ///
    /// # Errors
    /// JSON 结构不符合同，或 `validate` 拒绝的任何记录，都是 `invalid_input`。
    pub fn from_json(text: &str) -> Result<Self, Error> {
        let value = data_text_json::data::parse_data(text)
            .map_err(|error| Error::invalid_input(format!("replay timeline is not valid JSON: {error}")))?;
        let timeline = Self::from_data(&value)
            .map_err(|error| Error::invalid_input(format!("replay timeline is not valid JSON: {error}")))?;
        timeline.validate()?;
        Ok(timeline)
    }

    /// 校验整条记录，返回背景色与每笔解析好的笔刷。
    ///
    /// 顺序就是报错顺序：先时间预算、层预算与层属性，再逐笔检查时间、层号、
    /// 点列、压力与笔刷参数。尚未落笔的笔触同样要过这一关。
    fn prepare(&self) -> Result<(Rgba, Vec<Brush>), Error> {
        if self.strokes.len() > MAX_REPLAY_STROKES {
            return Err(Error::invalid_input(format!("replay has {} strokes, above the {MAX_REPLAY_STROKES} budget", self.strokes.len())));
        }
        if self.layers.len() > MAX_REPLAY_LAYERS {
            return Err(Error::invalid_input(format!(
                "replay declares {} layers, above the {MAX_REPLAY_LAYERS} layer budget",
                self.layers.len()
            )));
        }
        for (index, layer) in self.layers.iter().enumerate() {
            if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
                return Err(Error::invalid_input(format!("replay layer {index} opacity {} must be within 0..=1", layer.opacity)));
            }
        }
        let background = geometry::parse(&self.background)
            .ok_or_else(|| Error::invalid_input(format!("replay background `{}` is unreadable", self.background)))?;
        let mut brushes = Vec::with_capacity(self.strokes.len());
        for (index, stroke) in self.strokes.iter().enumerate() {
            if !stroke.at.is_finite() || stroke.at < 0.0 || !stroke.duration.is_finite() || stroke.duration < 0.0 {
                return Err(Error::invalid_input(format!("replay stroke {index} has a non-finite or negative time")));
            }
            if stroke.layer >= MAX_REPLAY_LAYERS {
                return Err(Error::invalid_input(format!(
                    "replay stroke {index} targets layer {}, above the {MAX_REPLAY_LAYERS} layer budget",
                    stroke.layer
                )));
            }
            if stroke.points.is_empty() {
                return Err(Error::invalid_input(format!("replay stroke {index} has no points")));
            }
            if stroke.points.iter().any(|point| !point[0].is_finite() || !point[1].is_finite()) {
                return Err(Error::invalid_input(format!("replay stroke {index} has a non-finite point")));
            }
            if let Some(pressures) = &stroke.pressures {
                validate_pressures(stroke.points.len(), pressures)
                    .map_err(|error| Error::invalid_input(format!("replay stroke {index}: {}", error.message)))?;
            }
            brushes.push(stroke.brush.resolve().map_err(|error| Error::invalid_input(format!("replay stroke {index}: {}", error.message)))?);
        }
        Ok((background, brushes))
    }

    /// 重建 `seconds` 时刻的画面。
    ///
    /// 先校验整条记录（含尚未落笔的笔触），再在干净文档上重放；因此非法
    /// 记录不会先输出一张看似正常的画。
    ///
    /// # Errors
    /// 时间非有限/为负、笔触过多、图层索引越界、笔刷参数或点列非法，都是
    /// `invalid_input`。
    pub fn frame_at(&self, seconds: f32) -> Result<Frame, Error> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(Error::invalid_input(format!("replay time {seconds} must be finite and non-negative")));
        }
        let (background, brushes) = self.prepare()?;
        let layers = self.layer_count();
        let mut doc = ImageDoc::new(self.width, self.height, background);
        for index in 0..layers.max(1) {
            doc.add_layer(format!("stroke-layer-{index}"));
        }
        for (index, spec) in self.layers.iter().enumerate() {
            let Some(entry) = doc.layer_entry(index)
            else {
                continue;
            };
            if let Some(name) = &spec.name {
                entry.name.clone_from(name);
            }
            entry.opacity = spec.opacity;
            entry.visible = spec.visible;
            entry.blend = spec.blend.into();
        }
        for (index, (stroke, brush)) in self.strokes.iter().zip(&brushes).enumerate() {
            if seconds < stroke.at {
                continue;
            }
            let fraction = if stroke.duration > 0.0 { ((seconds - stroke.at) / stroke.duration).min(1.0) } else { 1.0 };
            let Some(frame) = doc.layer_mut(stroke.layer)
            else {
                continue;
            };
            match &stroke.pressures {
                None => brush.stroke_progress(frame, &stroke.points, fraction),
                Some(pressures) => brush
                    .stroke_pressed_progress(frame, &stroke.points, pressures, fraction)
                    .map_err(|error| Error::invalid_input(format!("replay stroke {index}: {}", error.message)))?,
            }
        }
        Ok(doc.render())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse<T: FromData>(json: &str) -> T {
        let value = data_text_json::data::parse_data(json).expect("valid replay json");
        T::from_data(&value).expect("valid replay value")
    }

    fn brush() -> BrushSpec {
        BrushSpec { radius: 2.0, hardness: 1.0, color: "#ffffffff".into(), flow: 1.0, mode: BrushModeSpec::Paint, grain: 0.0, edge: 0.0 }
    }

    fn timeline() -> StrokeTimeline {
        let mut timeline = StrokeTimeline::new(16, 16, "#00000000");
        timeline.strokes.push(StrokeRecord {
            at: 0.0,
            duration: 1.0,
            brush: brush(),
            points: vec![[2.0, 8.0], [14.0, 8.0]],
            pressures: None,
            layer: 0,
        });
        timeline
    }

    fn lit(frame: &Frame) -> usize {
        frame.pixels.chunks_exact(4).filter(|pixel| pixel[3] > 0).count()
    }

    #[test]
    fn a_stroke_grows_with_time_and_repeats_exactly() {
        let timeline = timeline();
        assert_eq!(lit(&timeline.frame_at(0.0).unwrap()), 0, "nothing before the stroke starts");
        let quarter = lit(&timeline.frame_at(0.25).unwrap());
        let half = lit(&timeline.frame_at(0.5).unwrap());
        let full = lit(&timeline.frame_at(2.0).unwrap());
        assert!(quarter > 0 && quarter < half && half < full, "{quarter} < {half} < {full}");
        assert_eq!(timeline.frame_at(0.5).unwrap().pixels, timeline.frame_at(0.5).unwrap().pixels);
    }

    #[test]
    fn the_finished_replay_matches_direct_strokes() {
        let timeline = timeline();
        let mut doc = ImageDoc::new(16, 16, geometry::parse("#00000000").unwrap());
        let layer = doc.add_layer("ink");
        brush().resolve().unwrap().stroke(doc.layer_mut(layer).unwrap(), &[[2.0, 8.0], [14.0, 8.0]]);
        assert_eq!(timeline.frame_at(2.0).unwrap().pixels, doc.render().pixels);
    }

    #[test]
    fn erase_only_clears_its_own_layer() {
        let mut timeline = StrokeTimeline::new(16, 16, "#00000000");
        timeline.strokes.push(StrokeRecord {
            at: 0.0,
            duration: 0.0,
            brush: brush(),
            points: vec![[2.0, 8.0], [14.0, 8.0]],
            pressures: None,
            layer: 0,
        });
        timeline.strokes.push(StrokeRecord {
            at: 1.0,
            duration: 0.0,
            brush: BrushSpec { mode: BrushModeSpec::Erase, ..brush() },
            points: vec![[2.0, 8.0], [14.0, 8.0]],
            pressures: None,
            layer: 1,
        });
        let frame = timeline.frame_at(2.0).unwrap();
        assert!(lit(&frame) > 0, "the lower layer keeps its ink");
    }

    #[test]
    fn invalid_records_fail_before_any_frame_exists() {
        let error = timeline().frame_at(-1.0).err().expect("negative time");
        assert!(error.message.contains("non-negative"), "{error}");
        let mut empty = timeline();
        empty.strokes[0].points.clear();
        assert!(empty.frame_at(1.0).err().expect("empty points").message.contains("no points"));
        let mut colour = timeline();
        colour.strokes[0].brush.color = "$accent".into();
        assert!(colour.frame_at(1.0).err().expect("unreadable colour").message.contains("colour"));
        let mut deep = timeline();
        deep.strokes[0].layer = MAX_REPLAY_LAYERS;
        assert!(deep.frame_at(1.0).err().expect("layer budget").message.contains("layer budget"));
        // 未到落笔时刻的非法笔触也要提前报错，而不是留到它出现时才失败。
        let mut future = timeline();
        future.strokes.push(StrokeRecord {
            at: 5.0,
            duration: 0.0,
            brush: BrushSpec { radius: 0.0, ..brush() },
            points: vec![[0.0, 0.0]],
            pressures: None,
            layer: 0,
        });
        assert!(future.frame_at(0.0).err().expect("future stroke").message.contains("radius"));
    }

    #[test]
    fn the_end_time_covers_the_last_stroke() {
        let mut timeline = timeline();
        timeline.strokes.push(StrokeRecord { at: 2.0, duration: 0.5, ..timeline.strokes[0].clone() });
        assert!((timeline.end_seconds() - 2.5).abs() < 1e-6);
    }

    #[test]
    fn a_pressure_stream_reaches_the_replay_and_serves_full_pressure_unchanged() {
        let json = r##"{
            "width": 16,
            "height": 16,
            "strokes": [
                {"at": 0.0, "duration": 0.0,
                 "brush": {"radius": 2.0, "color": "#ffffffff"},
                 "points": [[2.0, 8.0], [14.0, 8.0]],
                 "pressures": [1.0, 0.25]}
            ]
        }"##;
        let timeline: StrokeTimeline = parse(json);
        assert_eq!(timeline.strokes[0].pressures.as_deref(), Some([1.0, 0.25].as_slice()));
        let mut plain = timeline.clone();
        plain.strokes[0].pressures = None;
        let mut full = timeline.clone();
        full.strokes[0].pressures = Some(vec![1.0, 1.0]);
        assert_eq!(full.frame_at(1.0).unwrap().pixels, plain.frame_at(1.0).unwrap().pixels);
        assert!(lit(&timeline.frame_at(1.0).unwrap()) < lit(&plain.frame_at(1.0).unwrap()), "收笔更细");
    }

    fn layer() -> LayerSpec {
        LayerSpec { name: None, opacity: 1.0, visible: true, blend: LayerBlendSpec::Normal }
    }

    fn alpha(frame: &Frame, x: u32, y: u32) -> u8 {
        frame.pixels[((y * frame.width + x) * 4 + 3) as usize]
    }

    #[test]
    fn layer_specs_control_visibility_and_opacity() {
        let timeline = timeline();
        let mut hidden = timeline.clone();
        hidden.layers = vec![LayerSpec { visible: false, ..layer() }];
        assert_eq!(alpha(&hidden.frame_at(1.0).unwrap(), 8, 8), 0, "隐藏的层不参与合成");

        let mut half = timeline.clone();
        half.layers = vec![LayerSpec { opacity: 0.5, ..layer() }];
        let faded = alpha(&half.frame_at(1.0).unwrap(), 8, 8);
        assert!(faded > 0 && faded < 255, "半透明层的 alpha 在中间：{faded}");
        assert_eq!(alpha(&timeline.frame_at(1.0).unwrap(), 8, 8), 255);
    }

    #[test]
    fn a_blend_mode_changes_the_composite() {
        let red =
            BrushSpec { radius: 6.0, hardness: 1.0, color: "#ff0000ff".into(), flow: 1.0, mode: BrushModeSpec::Paint, grain: 0.0, edge: 0.0 };
        let blue = BrushSpec { color: "#0000ffff".into(), ..red.clone() };
        let mut timeline = StrokeTimeline::new(16, 16, "#000000ff");
        timeline.strokes.push(StrokeRecord { at: 0.0, duration: 0.0, brush: red, points: vec![[8.0, 8.0]], pressures: None, layer: 0 });
        timeline.strokes.push(StrokeRecord { at: 0.0, duration: 0.0, brush: blue, points: vec![[8.0, 8.0]], pressures: None, layer: 1 });
        let normal = timeline.frame_at(1.0).unwrap();
        let mut multiply = timeline.clone();
        multiply.layers = vec![layer(), LayerSpec { blend: LayerBlendSpec::Multiply, ..layer() }];
        let multiplied = multiply.frame_at(1.0).unwrap();
        assert_ne!(normal.pixels, multiplied.pixels, "混合方式确实参与合成");
    }

    #[test]
    fn a_declared_layer_without_strokes_does_not_change_the_frame() {
        let plain = timeline();
        let mut declared = timeline();
        declared.layers = vec![layer(), LayerSpec { visible: false, ..layer() }];
        assert_eq!(declared.frame_at(1.0).unwrap().pixels, plain.frame_at(1.0).unwrap().pixels);
    }

    #[test]
    fn omitting_layers_keeps_the_wire_and_the_pixels() {
        let timeline = timeline();
        let json = timeline.to_json().unwrap();
        assert!(!json.contains("\"layers\""), "{json}");
        let parsed = StrokeTimeline::from_json(&json).unwrap();
        assert!(parsed.layers.is_empty());
        assert_eq!(parsed.frame_at(1.0).unwrap().pixels, timeline.frame_at(1.0).unwrap().pixels);
    }

    #[test]
    fn invalid_layer_specs_are_explicit() {
        let mut opacity = timeline();
        opacity.layers = vec![LayerSpec { opacity: 1.5, ..layer() }];
        assert!(opacity.frame_at(1.0).err().expect("opacity").message.contains("layer 0 opacity"));

        let mut budget = StrokeTimeline::new(4, 4, "#00000000");
        budget.layers = vec![layer(); MAX_REPLAY_LAYERS + 1];
        assert!(budget.frame_at(0.0).err().expect("layer budget").message.contains("layer budget"));
    }

    #[test]
    fn a_bad_pressure_list_fails_before_any_frame_exists() {
        let mut short = timeline();
        short.strokes[0].pressures = Some(vec![1.0]);
        assert!(short.frame_at(0.0).err().expect("short list").message.contains("pressure count"));
        let mut high = timeline();
        high.strokes[0].pressures = Some(vec![1.0, 2.0]);
        assert!(high.frame_at(0.0).err().expect("above one").message.contains("0..=1"));
        // 尚未落笔的笔触也要提前报错。
        let mut future = timeline();
        future.strokes.push(StrokeRecord {
            at: 5.0,
            duration: 0.0,
            brush: brush(),
            points: vec![[0.0, 0.0], [1.0, 1.0]],
            pressures: Some(vec![0.5]),
            layer: 0,
        });
        assert!(future.frame_at(0.0).err().expect("future pressures").message.contains("pressure count"));
    }

    /// 两层各一笔：下层红点、上层蓝点，都落在各自的位置上。
    fn two_layer_timeline() -> StrokeTimeline {
        let red = BrushSpec { radius: 4.0, hardness: 1.0, color: "#ff0000ff".into(), flow: 1.0, mode: BrushModeSpec::Paint, grain: 0.0, edge: 0.0 };
        let blue = BrushSpec { color: "#0000ffff".into(), ..red.clone() };
        let mut timeline = StrokeTimeline::new(16, 16, "#00000000");
        timeline.strokes.push(StrokeRecord { at: 0.0, duration: 0.0, brush: red, points: vec![[4.0, 8.0]], pressures: None, layer: 0 });
        timeline.strokes.push(StrokeRecord { at: 0.0, duration: 0.0, brush: blue, points: vec![[12.0, 8.0]], pressures: None, layer: 1 });
        timeline
    }

    #[test]
    fn inserting_a_layer_shifts_the_strokes_above_it() {
        let timeline = two_layer_timeline();
        let mut edited = timeline.clone();
        assert_eq!(edited.insert_layer(0, LayerSpec { visible: false, ..layer() }).unwrap(), 0);
        assert_eq!(edited.layer_count(), 3);
        assert_eq!(edited.strokes[0].layer, 1, "红层随内容上移一层");
        assert_eq!(edited.strokes[1].layer, 2, "蓝层随内容上移一层");
        // 新层既空又隐藏，画面与原来的逐字节一致。
        assert_eq!(edited.frame_at(0.0).unwrap().pixels, timeline.frame_at(0.0).unwrap().pixels);

        // 插在末尾只加一层，已有笔触原地不动。
        let mut appended = timeline.clone();
        appended.insert_layer(appended.layer_count(), LayerSpec::default()).unwrap();
        assert_eq!(appended.strokes[0].layer, 0);
        assert_eq!(appended.strokes[1].layer, 1);
        assert_eq!(appended.frame_at(0.0).unwrap().pixels, timeline.frame_at(0.0).unwrap().pixels);
    }

    #[test]
    fn removing_a_layer_takes_its_strokes_and_pulls_the_rest_down() {
        let mut edited = two_layer_timeline();
        assert_eq!(edited.remove_layer(0).unwrap(), 1, "下层那一笔随层删除");
        assert_eq!(edited.strokes.len(), 1);
        assert_eq!(edited.strokes[0].layer, 0, "上层降到最底");
        let frame = edited.frame_at(0.0).unwrap();
        assert_eq!(alpha(&frame, 12, 8), 255, "蓝层仍在");
        assert_eq!(alpha(&frame, 4, 8), 0, "红层随删除消失");
    }

    #[test]
    fn moving_a_layer_moves_its_content_and_the_composite_order() {
        let mut stacked = StrokeTimeline::new(16, 16, "#00000000");
        let red = BrushSpec { radius: 4.0, hardness: 1.0, color: "#ff0000ff".into(), flow: 1.0, mode: BrushModeSpec::Paint, grain: 0.0, edge: 0.0 };
        let blue = BrushSpec { color: "#0000ffff".into(), ..red.clone() };
        stacked.strokes.push(StrokeRecord { at: 0.0, duration: 0.0, brush: red, points: vec![[8.0, 8.0]], pressures: None, layer: 0 });
        stacked.strokes.push(StrokeRecord { at: 0.0, duration: 0.0, brush: blue, points: vec![[8.0, 8.0]], pressures: None, layer: 1 });
        let before = stacked.frame_at(0.0).unwrap();
        assert_eq!(&before.pixels[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 3], [0, 0, 255], "上层蓝压住红");

        let mut edited = stacked.clone();
        edited.move_layer(1, 0).unwrap();
        assert_eq!(edited.strokes[0].layer, 1);
        assert_eq!(edited.strokes[1].layer, 0);
        let after = edited.frame_at(0.0).unwrap();
        assert_eq!(&after.pixels[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 3], [255, 0, 0], "红层移到上面后压住蓝");
    }

    #[test]
    fn layer_edits_reject_out_of_range_indices_and_leave_the_timeline_alone() {
        let mut timeline = two_layer_timeline();
        let before = timeline.to_json().unwrap();
        assert!(timeline.insert_layer(3, LayerSpec::default()).err().expect("insert past the end").message.contains("cannot insert"));
        assert!(timeline.remove_layer(2).err().expect("remove past the end").message.contains("cannot remove"));
        assert!(timeline.move_layer(0, 2).err().expect("move past the end").message.contains("cannot move"));
        assert!(timeline.insert_layer(0, LayerSpec { opacity: 2.0, ..layer() }).err().expect("bad opacity").message.contains("opacity"));
        assert_eq!(timeline.to_json().unwrap(), before, "失败的编辑不改时间轴");

        let mut full = StrokeTimeline::new(4, 4, "#00000000");
        full.layers = vec![layer(); MAX_REPLAY_LAYERS];
        assert!(full.insert_layer(0, LayerSpec::default()).err().expect("layer budget").message.contains("layer budget"));
    }

    #[test]
    fn a_project_round_trips_through_json_with_its_pixels() {
        let timeline = two_layer_timeline();
        let json = timeline.to_json().unwrap();
        let parsed = StrokeTimeline::from_json(&json).unwrap();
        assert_eq!(parsed.frame_at(0.0).unwrap().pixels, timeline.frame_at(0.0).unwrap().pixels);
        assert_eq!(parsed.to_json().unwrap(), json, "二次写出逐字节一致");
    }

    #[test]
    fn loading_a_project_rejects_records_it_cannot_replay() {
        let mut broken = two_layer_timeline();
        broken.strokes[0].brush.radius = 0.0;
        let json = broken.to_json().unwrap();
        let error = StrokeTimeline::from_json(&json).err().expect("bad radius");
        assert!(error.message.contains("radius"), "{error}");
        assert!(StrokeTimeline::from_json("{\"width\": 4}").err().expect("missing height").message.contains("not valid JSON"));
    }
}
