//! PDF 内容流解释器：图形状态机 + 路径构造 + 文字段输出。
//!
//! 坐标约定：解释器输出的节点坐标一律是场景坐标（y 向下、单位 pt），页面
//! 翻转与旋转矩阵在 `lib.rs` 里作为初始 CTM 注入。路径点直接烘焙进坐标；
//! 文字与图像节点保留各自的仿射矩阵。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use data_binary_pdf::filters;
use data_binary_pdf::object::{Dict, PdfObject, PdfStream};
use data_binary_pdf::parse::{PdfDocument, Parser, resolve_object};
use document_pdf::image_payload;
use plotter_scene::{NodeKind, ResourceRef, SceneNode, ShapeStyle, TextStyle};
use plotter_types::{Color, PathData, Point, Rect, Transform};

use crate::font::{self, FontKind, LoadedFont};
use crate::{CharBox, RenderLoss, TextRun};

/// 页面级渲染选项。
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunOptions {
    pub embed_images: bool,
}

/// 解释一页内容流的执行器。
pub(crate) struct Interpreter<'a> {
    document: &'a PdfDocument,
    options: RunOptions,
    /// 已按裁剪代际分组的根节点。
    groups: Vec<SceneNode>,
    /// 当前裁剪代际里已生成的节点。
    buffer: Vec<SceneNode>,
    active_clip: Option<Rect>,
    runs: Vec<TextRun>,
    losses: Vec<RenderLoss>,
    loss_seen: HashSet<String>,
    state: State,
    stack: Vec<State>,
    path: PathBuilder,
    font_cache: HashMap<u32, Rc<LoadedFont>>,
}

#[derive(Clone)]
struct State {
    ctm: Transform,
    clip: Option<Rect>,
    fill_space: ColorSpace,
    stroke_space: ColorSpace,
    fill_comps: Vec<f64>,
    stroke_comps: Vec<f64>,
    fill_color: Color,
    stroke_color: Color,
    line_width: f64,
    dash: Option<[f64; 2]>,
    fill_opacity: f64,
    stroke_opacity: f64,
    font: Option<Rc<LoadedFont>>,
    font_size: f64,
    char_spacing: f64,
    word_spacing: f64,
    h_scale: f64,
    leading: f64,
    rise: f64,
    render_mode: i64,
    text_matrix: Transform,
    line_matrix: Transform,
}

impl Default for State {
    fn default() -> Self {
        Self {
            ctm: Transform::IDENTITY,
            clip: None,
            fill_space: ColorSpace::Gray,
            stroke_space: ColorSpace::Gray,
            fill_comps: vec![0.0],
            stroke_comps: vec![0.0],
            fill_color: Color::BLACK,
            stroke_color: Color::BLACK,
            line_width: 1.0,
            dash: None,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            font: None,
            font_size: 12.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            h_scale: 1.0,
            leading: 0.0,
            rise: 0.0,
            render_mode: 0,
            text_matrix: Transform::IDENTITY,
            line_matrix: Transform::IDENTITY,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColorSpace {
    Gray,
    Rgb,
    Cmyk,
    Unsupported,
}

#[derive(Clone, Copy)]
enum Segment {
    Line(Point),
    Cubic(Point, Point, Point),
}

#[derive(Default)]
struct PathBuilder {
    subpaths: Vec<(Point, Vec<Segment>)>,
    start: Option<Point>,
    cursor: Point,
    rect_only: bool,
    subpath_count: usize,
}

impl<'a> Interpreter<'a> {
    pub(crate) fn new(document: &'a PdfDocument, options: RunOptions, root: Transform, page_clip: Rect) -> Self {
        let state = State { ctm: root, clip: Some(page_clip), ..State::default() };
        Self {
            document,
            options,
            groups: Vec::new(),
            buffer: Vec::new(),
            active_clip: Some(page_clip),
            runs: Vec::new(),
            losses: Vec::new(),
            loss_seen: HashSet::new(),
            state,
            stack: Vec::new(),
            path: PathBuilder::default(),
            font_cache: HashMap::new(),
        }
    }

    /// 执行一段内容流字节。
    pub(crate) fn run(&mut self, bytes: &[u8], resources: Option<&Dict>) {
        let mut parser = Parser::new(bytes);
        let mut operands: Vec<PdfObject> = Vec::new();
        while let Some(token) = font::next_token(&mut parser) {
            let Ok(token) = token else { break };
            match token {
                font::Token::Object(object) => {
                    if operands.len() >= 512 {
                        break;
                    }
                    operands.push(object);
                }
                font::Token::Operator(operator) => {
                    self.operator(&operator, &operands, resources);
                    operands.clear();
                }
            }
        }
    }

    /// 收束所有节点，返回按裁剪分组的根节点。
    pub(crate) fn finish(mut self) -> (Vec<SceneNode>, Vec<TextRun>, Vec<RenderLoss>) {
        self.flush_group();
        (self.groups, self.runs, self.losses)
    }

    fn flush_group(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let children = std::mem::take(&mut self.buffer);
        let mut node = SceneNode::group(children);
        node.clip = self.active_clip;
        self.groups.push(node);
    }

    fn set_clip(&mut self, clip: Option<Rect>) {
        if clip == self.active_clip {
            self.state.clip = clip;
            return;
        }
        self.flush_group();
        self.active_clip = clip;
        self.state.clip = clip;
    }

    pub(crate) fn loss(&mut self, code: &str, message: impl std::fmt::Display) {
        if self.loss_seen.insert(code.to_string()) {
            self.losses.push(RenderLoss { code: code.to_string(), message: message.to_string() });
        }
    }

    fn operator(&mut self, operator: &str, operands: &[PdfObject], resources: Option<&Dict>) {
        match operator {
            "q" => self.stack.push(self.state.clone()),
            "Q" => {
                if let Some(previous) = self.stack.pop() {
                    let clip_changed = previous.clip != self.state.clip;
                    self.state = previous;
                    if clip_changed {
                        self.set_clip(self.state.clip);
                    }
                }
            }
            "cm" => {
                if let Some(matrix) = matrix_of(operands) {
                    self.state.ctm = matrix.then(self.state.ctm);
                }
            }
            "w" => {
                if let Some([width]) = nums::<1>(operands) {
                    self.state.line_width = width.max(0.0);
                }
            }
            "d" => self.set_dash(operands),
            "gs" => self.ext_g_state(operands, resources),
            "G" => self.set_gray(true, operands),
            "g" => self.set_gray(false, operands),
            "RG" => self.set_rgb(true, operands),
            "rg" => self.set_rgb(false, operands),
            "K" => self.set_cmyk(true, operands),
            "k" => self.set_cmyk(false, operands),
            "CS" => self.set_space(true, operands),
            "cs" => self.set_space(false, operands),
            "SC" | "SCN" => self.set_comps(true, operands),
            "sc" | "scn" => self.set_comps(false, operands),
            "m" => {
                if let Some([x, y]) = nums::<2>(operands) {
                    let point = Point::new(x, y);
                    self.path.start = Some(point);
                    self.path.cursor = point;
                    self.path.subpath_count = self.path.subpaths.len();
                }
            }
            "l" => {
                if let Some([x, y]) = nums::<2>(operands) {
                    self.push_segment(Segment::Line(Point::new(x, y)));
                }
            }
            "c" => {
                if let Some([x1, y1, x2, y2, x3, y3]) = nums::<6>(operands) {
                    self.push_segment(Segment::Cubic(Point::new(x1, y1), Point::new(x2, y2), Point::new(x3, y3)));
                }
            }
            "v" => {
                if let Some([x2, y2, x3, y3]) = nums::<4>(operands) {
                    let first = self.path.cursor;
                    self.push_segment(Segment::Cubic(first, Point::new(x2, y2), Point::new(x3, y3)));
                }
            }
            "y" => {
                if let Some([x1, y1, x3, y3]) = nums::<4>(operands) {
                    let second = self.path.cursor;
                    self.push_segment(Segment::Cubic(Point::new(x1, y1), second, Point::new(x3, y3)));
                }
            }
            "h" => self.close_subpath(),
            "re" => self.rectangle(operands),
            "n" => self.path = PathBuilder::default(),
            "S" => self.paint(false, true, false),
            "s" => {
                self.close_subpath();
                self.paint(false, true, false);
            }
            "f" | "F" => self.paint(true, false, false),
            "f*" => self.paint(true, false, true),
            "B" => self.paint(true, true, false),
            "B*" => self.paint(true, true, true),
            "b" => {
                self.close_subpath();
                self.paint(true, true, false);
            }
            "b*" => {
                self.close_subpath();
                self.paint(true, true, true);
            }
            "W" | "W*" => self.clip_path(),
            "BT" => {
                self.state.text_matrix = Transform::IDENTITY;
                self.state.line_matrix = Transform::IDENTITY;
            }
            "ET" => {}
            "Tf" => self.set_font(operands, resources),
            "Tc" => {
                if let Some([value]) = nums::<1>(operands) {
                    self.state.char_spacing = value;
                }
            }
            "Tw" => {
                if let Some([value]) = nums::<1>(operands) {
                    self.state.word_spacing = value;
                }
            }
            "Tz" => {
                if let Some([value]) = nums::<1>(operands) {
                    self.state.h_scale = value / 100.0;
                }
            }
            "TL" => {
                if let Some([value]) = nums::<1>(operands) {
                    self.state.leading = value;
                }
            }
            "Tr" => {
                if let Some([value]) = nums::<1>(operands) {
                    self.state.render_mode = value as i64;
                }
            }
            "Ts" => {
                if let Some([value]) = nums::<1>(operands) {
                    self.state.rise = value;
                }
            }
            "Td" => {
                if let Some([x, y]) = nums::<2>(operands) {
                    let move_ = Transform::translate(x, y);
                    self.state.line_matrix = move_.then(self.state.line_matrix);
                    self.state.text_matrix = self.state.line_matrix;
                }
            }
            "TD" => {
                if let Some([x, y]) = nums::<2>(operands) {
                    self.state.leading = -y;
                    let move_ = Transform::translate(x, y);
                    self.state.line_matrix = move_.then(self.state.line_matrix);
                    self.state.text_matrix = self.state.line_matrix;
                }
            }
            "Tm" => {
                if let Some(matrix) = matrix_of(operands) {
                    self.state.text_matrix = matrix;
                    self.state.line_matrix = matrix;
                }
            }
            "T*" => self.next_line(),
            "Tj" => {
                if let Some(bytes) = string_operand(operands) {
                    self.show(&[ShowItem::Text(bytes)]);
                }
            }
            "TJ" => {
                if let Some(items) = array_operand(operands) {
                    let mut show_items = Vec::new();
                    for item in items {
                        match item {
                            PdfObject::String(bytes) => show_items.push(ShowItem::Text(bytes.clone())),
                            other => {
                                if let Some(value) = font::number(other) {
                                    show_items.push(ShowItem::Adjust(value));
                                }
                            }
                        }
                    }
                    self.show(&show_items);
                }
            }
            "'" => {
                self.next_line();
                if let Some(bytes) = string_operand(operands) {
                    self.show(&[ShowItem::Text(bytes)]);
                }
            }
            "\"" => {
                if let Some([aw, ac]) = nums::<2>(operands) {
                    self.state.word_spacing = aw;
                    self.state.char_spacing = ac;
                }
                self.next_line();
                if let Some(bytes) = operands.last().and_then(|value| match value {
                    PdfObject::String(bytes) => Some(bytes.as_slice()),
                    _ => None,
                }) {
                    self.show(&[ShowItem::Text(bytes.to_vec())]);
                }
            }
            "Do" => {
                if let Some(PdfObject::Name(name)) = operands.first() {
                    let name = name.clone();
                    self.do_xobject(&name, resources);
                }
            }
            "BI" => self.loss("content/inline-image-unsupported", "BI 内联图像暂不支持，已跳过"),
            "sh" => self.loss("content/shading-unsupported", "shading 图案暂不支持，已跳过"),
            _ => {}
        }
    }

    fn push_segment(&mut self, segment: Segment) {
        let end = match segment {
            Segment::Line(to) => to,
            Segment::Cubic(_, _, to) => to,
        };
        if self.path.start.is_none() {
            self.path.start = Some(self.path.cursor);
        }
        let subpath = self.path.subpaths.last_mut();
        match subpath {
            Some((_, segments)) => segments.push(segment),
            None => self.path.subpaths.push((self.path.cursor, vec![segment])),
        }
        self.path.cursor = end;
    }

    fn close_subpath(&mut self) {
        if let Some((start, _)) = self.path.subpaths.last().map(|subpath| (subpath.0, &subpath.1)) {
            let cursor = self.path.cursor;
            if (start.x - cursor.x).abs() > 1e-9 || (start.y - cursor.y).abs() > 1e-9 {
                if let Some((_, segments)) = self.path.subpaths.last_mut() {
                    segments.push(Segment::Line(start));
                }
            }
            self.path.cursor = start;
        }
    }

    fn rectangle(&mut self, operands: &[PdfObject]) {
        let Some([x, y, width, height]) = nums::<4>(operands) else { return };
        let a = Point::new(x, y);
        let b = Point::new(x + width, y + height);
        self.path.start = Some(a);
        self.path.cursor = a;
        let top = Point::new(a.x, b.y);
        let right = Point::new(b.x, a.y);
        self.path.subpaths.push((
            a,
            vec![Segment::Line(right), Segment::Line(b), Segment::Line(top), Segment::Line(a)],
        ));
        self.path.rect_only = true;
    }

    /// 把当前路径烘焙成设备坐标下的 `PathData`。
    fn path_data(&self) -> Option<(PathData, Vec<Point>)> {
        if self.path.subpaths.is_empty() {
            return None;
        }
        let mut data = PathData::new();
        let mut points = Vec::new();
        for (start, segments) in &self.path.subpaths {
            let device_start = self.state.ctm.apply_point(*start);
            data = data.move_to(device_start);
            points.push(device_start);
            for segment in segments {
                match *segment {
                    Segment::Line(to) => {
                        let device = self.state.ctm.apply_point(to);
                        data = data.line_to(device);
                        points.push(device);
                    }
                    Segment::Cubic(c1, c2, to) => {
                        let (c1, c2, to) = (
                            self.state.ctm.apply_point(c1),
                            self.state.ctm.apply_point(c2),
                            self.state.ctm.apply_point(to),
                        );
                        data = data.cubic_to(c1, c2, to);
                        points.extend([c1, c2, to]);
                    }
                }
            }
        }
        Some((data, points))
    }

    fn paint(&mut self, fill: bool, stroke: bool, even_odd: bool) {
        if even_odd && fill {
            self.loss("fill/evenodd-approximate", "f* 的 even-odd 填充规则以 nonzero 近似");
        }
        let Some((data, points)) = self.path_data() else {
            self.path = PathBuilder::default();
            return;
        };
        let scale = matrix_scale(self.state.ctm);
        let mut style = ShapeStyle::default();
        if fill {
            style.fill = Some(self.state.fill_color);
            style.opacity = self.state.fill_opacity;
        }
        if stroke {
            style.stroke = Some(self.state.stroke_color);
            style.stroke_width = (self.state.line_width * scale).max(0.01);
            style.dash = self.state.dash.map(|[on, off]| [on * scale, off * scale]);
            if !fill {
                style.opacity = self.state.stroke_opacity;
            }
        }
        let node = SceneNode::new(NodeKind::Path { path: data, style });
        let _ = &points;
        self.buffer.push(node);
        self.path = PathBuilder::default();
    }

    fn clip_path(&mut self) {
        let Some((_, points)) = self.path_data() else {
            self.path = PathBuilder::default();
            return;
        };
        if !self.path.rect_only || self.path.subpath_count > 1 {
            self.loss("clip/path-approximate", "非矩形裁剪路径以包围盒近似");
        }
        let rect = hull_rect(&points);
        let next = match self.state.clip {
            Some(existing) => intersect(existing, rect),
            None => Some(rect),
        };
        self.set_clip(next);
        self.path = PathBuilder::default();
    }

    fn set_dash(&mut self, operands: &[PdfObject]) {
        let Some(PdfObject::Array(items)) = operands.first() else {
            self.state.dash = None;
            return;
        };
        let array = items.first().and_then(|value| value.as_array()).unwrap_or(&[]);
        let mut values = Vec::new();
        for item in array {
            if let Some(value) = font::number(item) {
                values.push(value);
            }
        }
        if values.is_empty() {
            self.state.dash = None;
        }
        else {
            if values.len() > 2 {
                self.loss("stroke/dash-approximate", "多段虚线以第一段近似");
            }
            let on = values[0].max(0.0);
            let off = values.get(1).copied().unwrap_or(on).max(0.0);
            self.state.dash = Some([on, off]);
        }
    }

    fn ext_g_state(&mut self, operands: &[PdfObject], resources: Option<&Dict>) {
        let Some(PdfObject::Name(name)) = operands.first() else { return };
        let Some(resources) = resources else { return };
        let Some(entry) = resources.get("ExtGState").and_then(|value| resolve_object(&self.document.objects, value).ok()).and_then(PdfObject::as_dict).and_then(|dict| dict.get(name.as_str())) else {
            return;
        };
        let Ok(PdfObject::Dictionary(dict)) = resolve_object(&self.document.objects, entry) else { return };
        if let Some(width) = font::resolved_number(self.document, dict.get("LW")) {
            self.state.line_width = width.max(0.0);
        }
        if let Some([on, off]) = dash_pair(self.document, dict.get("D")) {
            self.state.dash = Some([on, off]);
        }
        if let Some(opacity) = font::resolved_number(self.document, dict.get("CA")) {
            self.state.stroke_opacity = opacity.clamp(0.0, 1.0);
        }
        if let Some(opacity) = font::resolved_number(self.document, dict.get("ca")) {
            self.state.fill_opacity = opacity.clamp(0.0, 1.0);
        }
        if dict.contains_key("SMask") {
            self.loss("opacity/smask-unsupported", "ExtGState 软掩膜暂不支持，已忽略");
        }
        if let Some(items) = dict.get("Font").and_then(|value| resolve_object(&self.document.objects, value).ok()).and_then(PdfObject::as_array) {
            if let (Some(PdfObject::Name(name)), Some(size)) = (items.first(), items.get(1).and_then(font::number)) {
                self.apply_font(name, size, Some(resources));
            }
        }
    }

    fn set_gray(&mut self, stroke: bool, operands: &[PdfObject]) {
        let Some([value]) = nums::<1>(operands) else { return };
        let space = ColorSpace::Gray;
        self.apply_color(stroke, space, vec![value.clamp(0.0, 1.0)]);
    }

    fn set_rgb(&mut self, stroke: bool, operands: &[PdfObject]) {
        let Some([r, g, b]) = nums::<3>(operands) else { return };
        let space = ColorSpace::Rgb;
        self.apply_color(stroke, space, vec![r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)]);
    }

    fn set_cmyk(&mut self, stroke: bool, operands: &[PdfObject]) {
        let Some([c, m, y, k]) = nums::<4>(operands) else { return };
        let space = ColorSpace::Cmyk;
        self.apply_color(stroke, space, vec![c, m, y, k].into_iter().map(|value| value.clamp(0.0, 1.0)).collect());
    }

    fn set_space(&mut self, stroke: bool, operands: &[PdfObject]) {
        let Some(name) = operands.first() else { return };
        let space = self.resolve_space(name);
        if space == ColorSpace::Unsupported {
            self.loss("color/space-unsupported", "当前颜色空间（如 Pattern/Separation/DeviceN）无法解析，沿用上一个颜色");
        }
        if stroke {
            self.state.stroke_space = space;
        }
        else {
            self.state.fill_space = space;
        }
    }

    fn set_comps(&mut self, stroke: bool, operands: &[PdfObject]) {
        let mut values = Vec::new();
        for operand in operands {
            match operand {
                PdfObject::Integer(value) => values.push(*value as f64),
                PdfObject::Real(value) => values.push(*value),
                PdfObject::Name(_) => {
                    self.loss("color/tint-unsupported", "带 tint 参数的颜色算子无法解析，沿用上一个颜色");
                    return;
                }
                _ => {}
            }
        }
        if values.is_empty() {
            return;
        }
        let space = if stroke { self.state.stroke_space } else { self.state.fill_space };
        self.apply_color(stroke, space, values);
    }

    fn apply_color(&mut self, stroke: bool, space: ColorSpace, comps: Vec<f64>) {
        let Some(color) = resolve_color(space, &comps) else {
            self.loss("color/components-unsupported", "颜色分量与当前颜色空间不匹配，沿用上一个颜色");
            return;
        };
        if stroke {
            self.state.stroke_space = space;
            self.state.stroke_comps = comps;
            self.state.stroke_color = color;
        }
        else {
            self.state.fill_space = space;
            self.state.fill_comps = comps;
            self.state.fill_color = color;
        }
    }

    fn resolve_space(&self, value: &PdfObject) -> ColorSpace {
        let Ok(resolved) = resolve_object(&self.document.objects, value) else { return ColorSpace::Unsupported };
        match resolved {
            PdfObject::Name(name) => match name.as_str() {
                "DeviceGray" | "G" => ColorSpace::Gray,
                "DeviceRGB" | "RGB" => ColorSpace::Rgb,
                "DeviceCMYK" | "CMYK" => ColorSpace::Cmyk,
                _ => ColorSpace::Unsupported,
            },
            PdfObject::Array(items) => {
                let Some(family) = items.first().and_then(|value| resolve_object(&self.document.objects, value).ok()).and_then(PdfObject::as_name).map(|name| name.to_string()) else {
                    return ColorSpace::Unsupported;
                };
                match family.as_str() {
                    "CalGray" => ColorSpace::Gray,
                    "CalRGB" => ColorSpace::Rgb,
                    "ICCBased" => {
                        let components = items
                            .get(1)
                            .and_then(|value| resolve_object(&self.document.objects, value).ok())
                            .and_then(|value| match value {
                                PdfObject::Stream(stream) => font::number(stream.dict.get("N").unwrap_or(&PdfObject::Integer(3))),
                                _ => None,
                            })
                            .unwrap_or(3.0);
                        match components as i64 {
                            1 => ColorSpace::Gray,
                            3 => ColorSpace::Rgb,
                            4 => ColorSpace::Cmyk,
                            _ => ColorSpace::Unsupported,
                        }
                    }
                    _ => ColorSpace::Unsupported,
                }
            }
            _ => ColorSpace::Unsupported,
        }
    }

    fn set_font(&mut self, operands: &[PdfObject], resources: Option<&Dict>) {
        let Some(PdfObject::Name(name)) = operands.first() else { return };
        let Some(size) = operands.get(1).and_then(font::number) else { return };
        self.apply_font(name, size, resources);
    }

    fn apply_font(&mut self, name: &str, size: f64, resources: Option<&Dict>) {
        self.state.font_size = size;
        let Some(resources) = resources else {
            self.state.font = None;
            return;
        };
        let Some(entry) = resources.get("Font").and_then(|value| resolve_object(&self.document.objects, value).ok()).and_then(PdfObject::as_dict).and_then(|dict| dict.get(name)) else {
            self.state.font = None;
            return;
        };
        let key = match entry {
            PdfObject::Reference(number, _) => *number,
            _ => u32::MAX,
        };
        let loaded = if let Some(cached) = self.font_cache.get(&key) {
            Rc::clone(cached)
        }
        else {
            let loaded = Rc::new(font::load_font(self.document, entry));
            if key != u32::MAX {
                self.font_cache.insert(key, Rc::clone(&loaded));
            }
            loaded
        };
        self.state.font = Some(loaded);
    }

    fn next_line(&mut self) {
        let move_ = Transform::translate(0.0, -self.state.leading);
        self.state.line_matrix = move_.then(self.state.line_matrix);
        self.state.text_matrix = self.state.line_matrix;
    }

    fn show(&mut self, items: &[ShowItem]) {
        let Some(loaded) = self.state.font.clone() else {
            self.loss("text/no-font", "Tj/TJ 出现在未选择字体之后，文字被跳过");
            return;
        };
        if let Some((code, message)) = loaded.unsupported.clone() {
            self.loss(code, message);
            return;
        }
        let size = self.state.font_size;
        if !(size.is_finite() && size > 0.0) {
            self.loss("text/size-invalid", "字体大小非法，文字被跳过");
            return;
        }

        // 逐字符推进：位置在文本空间累积，节点矩阵把字形精确放到设备空间。
        let mut x = 0.0f64;
        let mut run_text = String::new();
        let mut chars: Vec<CharBox> = Vec::new();

        for item in items {
            match item {
                ShowItem::Adjust(value) => {
                    x -= value / 1000.0 * self.state.h_scale;
                }
                ShowItem::Text(bytes) => {
                    let decoded = self.decode_glyphs(&loaded, bytes);
                    for glyph in decoded {
                        let advance = glyph.width * self.state.h_scale
                            + self.state.char_spacing
                            + if glyph.ch == ' ' { self.state.word_spacing } else { 0.0 };
                        // 记录字符几何（文本空间矩形经 Tm×CTM 映射为设备包围盒）。
                        let bbox = self.char_bbox(x, x + advance, size, &loaded);
                        chars.push(CharBox { ch: glyph.ch.to_string(), bbox });
                        run_text.push(glyph.ch);
                        if let Some(node) = self.text_node(glyph.ch, x, size, &loaded) {
                            self.buffer.push(node);
                        }
                        x += advance;
                    }
                }
            }
        }

        if run_text.is_empty() {
            return;
        }
        let bbox = union_bboxes(&chars);
        let mode = self.state.render_mode;
        if matches!(mode, 4..=7) {
            self.loss("text/render-mode-unsupported", "渲染模式 4-7（描边入路径/裁剪）暂不支持，仅记录几何");
        }
        if matches!(mode, 1 | 2) {
            self.loss("text/render-mode-approximate", "描边文字以填充近似");
        }
        self.runs.push(TextRun {
            text: run_text,
            bbox: bbox.unwrap_or([0.0, 0.0, 0.0, 0.0]),
            font_size: size,
            color: self.state.fill_color.to_css(),
            invisible: mode == 3,
            chars,
        });
    }

    fn decode_glyphs(&mut self, loaded: &LoadedFont, bytes: &[u8]) -> Vec<Glyph> {
        let mut glyphs = Vec::new();
        match &loaded.kind {
            FontKind::Simple { encoding, widths, missing_em } => {
                for byte in bytes {
                    let Some(ch) = encoding.decode(*byte) else {
                        self.loss("text/byte-unmapped", format!("简单字体 {} 的字节 0x{byte:02X} 无法还原", loaded.base_name.as_deref().unwrap_or("?")));
                        continue;
                    };
                    // 控制字节不产生可见节点，也不推进。
                    if ch.is_control() {
                        continue;
                    }
                    let width = widths.get(&u32::from(*byte)).copied().unwrap_or(*missing_em);
                    glyphs.push(Glyph { ch, width });
                }
            }
            FontKind::Identity { widths, to_unicode } => {
                if bytes.len() % 2 != 0 {
                    self.loss("text/cid-truncated", "Identity-H 字符串长度为奇数，末尾字节被丢弃");
                }
                for pair in bytes.chunks_exact(2) {
                    let cid = (u32::from(pair[0]) << 8) | u32::from(pair[1]);
                    let width = widths.width_em(cid);
                    let Some(text) = to_unicode.as_ref().and_then(|map| map.get(&cid).cloned()) else {
                        continue;
                    };
                    let Some(ch) = text.chars().next() else { continue };
                    glyphs.push(Glyph { ch, width });
                }
            }
            FontKind::Unusable => {}
        }
        glyphs
    }

    fn char_bbox(&self, x0: f64, x1: f64, size: f64, loaded: &LoadedFont) -> [f64; 4] {
        let base = self.state.text_matrix.then(self.state.ctm);
        let top = self.state.rise + loaded.ascent_em * size;
        let bottom = self.state.rise + loaded.descent_em * size;
        let corners = [
            base.apply_point(Point::new(x0, top)),
            base.apply_point(Point::new(x1, top)),
            base.apply_point(Point::new(x0, bottom)),
            base.apply_point(Point::new(x1, bottom)),
        ];
        let rect = hull_rect(&corners);
        [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height]
    }

    fn text_node(&self, ch: char, x: f64, size: f64, loaded: &LoadedFont) -> Option<SceneNode> {
        if self.state.render_mode == 3 || matches!(self.state.render_mode, 4..=7) {
            return None;
        }
        let transform = Transform::scale(self.state.h_scale, 1.0)
            .then(Transform::translate(x, self.state.rise))
            .then(self.state.text_matrix)
            .then(self.state.ctm);
        let mut style = TextStyle { font_size: size, fill: Some(self.state.fill_color), opacity: self.state.fill_opacity, ..TextStyle::default() };
        if let Some(name) = &loaded.base_name {
            style.font_family = Some(suggest_family(name));
        }
        let mut node = SceneNode::new(NodeKind::Text { position: Point::ZERO, text: ch.to_string(), style });
        node.transform = transform;
        Some(node)
    }

    fn do_xobject(&mut self, name: &str, resources: Option<&Dict>) {
        let Some(entry) = resources
            .and_then(|resources| resources.get("XObject"))
            .and_then(|value| resolve_object(&self.document.objects, value).ok())
            .and_then(PdfObject::as_dict)
            .and_then(|dict| dict.get(name))
        else {
            self.loss("xobject/missing", format!("XObject /{name} 不在当前资源里"));
            return;
        };
        let Ok(PdfObject::Stream(stream)) = resolve_object(&self.document.objects, entry) else {
            self.loss("xobject/unreadable", format!("XObject /{name} 不是流"));
            return;
        };
        match stream.dict.get("Subtype").and_then(PdfObject::as_name) {
            Some("Image") => self.image_node(name, stream),
            Some("Form") => self.form_node(name, stream, resources),
            _ => self.loss("xobject/subtype-unsupported", format!("XObject /{name} 子类型不受支持")),
        }
    }

    fn image_node(&mut self, name: &str, stream: &PdfStream) {
        if !self.options.embed_images {
            self.loss("image/not-embedded", "图像未内嵌（embed_images=false）");
            return;
        }
        let payload = match image_payload(self.document, stream) {
            Ok(payload) => payload,
            Err(failure) => {
                self.loss("image/undecodable", format!("图像 /{name} 无法解码：{}", failure.message));
                return;
            }
        };
        if let Some(loss) = &payload.loss {
            self.loss("image/partial", format!("图像 /{name} 部分降级：{loss}"));
        }
        let encoded = data_encoding::representation::Base64::standard().encode_text(&payload.bytes);
        let href = format!("data:{};base64,{encoded}", payload.mime);
        let mut node = SceneNode::new(NodeKind::Image {
            rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            resource: ResourceRef::new(href).with_mime(payload.mime),
            opacity: self.state.fill_opacity,
        });
        node.transform = self.state.ctm;
        self.buffer.push(node);
    }

    fn form_node(&mut self, name: &str, stream: &PdfStream, fallback: Option<&Dict>) {
        let Ok(bytes) = filters::decode(stream, &self.document.objects) else {
            self.loss("form/undecodable", format!("Form /{name} 的内容流无法解码"));
            return;
        };
        let bbox = array_numbers(stream.dict.get("BBox").and_then(|value| resolve_object(&self.document.objects, value).ok()))
            .filter(|values| values.len() == 4)
            .unwrap_or_else(|| self.document.pages.first().map(|page| page.media_box.to_vec()).unwrap_or_else(|| vec![0.0, 0.0, 612.0, 792.0]));
        let [llx, lly, urx, ury] = [bbox[0], bbox[1], bbox[2], bbox[3]];
        let width = (urx - llx).max(0.0);
        let height = (ury - lly).max(0.0);
        let matrix = array_numbers(stream.dict.get("Matrix").and_then(|value| resolve_object(&self.document.objects, value).ok()))
            .filter(|values| values.len() == 6)
            .map(|values| Transform::new(values[0], values[1], values[2], values[3], values[4], values[5]))
            .unwrap_or(Transform::IDENTITY);
        let ctm = Transform::scale(width, height)
            .then(Transform::translate(-llx, -lly))
            .then(matrix)
            .then(self.state.ctm);
        let corners = [
            ctm.apply_point(Point::new(llx, lly)),
            ctm.apply_point(Point::new(urx, lly)),
            ctm.apply_point(Point::new(llx, ury)),
            ctm.apply_point(Point::new(urx, ury)),
        ];
        let form_clip = match self.state.clip {
            Some(existing) => intersect(existing, hull_rect(&corners)),
            None => Some(hull_rect(&corners)),
        };

        let inner_resources = stream.dict.get("Resources").and_then(|value| resolve_object(&self.document.objects, value).ok()).and_then(PdfObject::as_dict).or(fallback);

        let saved = self.state.clone();
        let saved_path = std::mem::take(&mut self.path);
        self.state.ctm = ctm;
        self.state.clip = form_clip;
        self.run(&bytes, inner_resources);
        self.state = saved;
        self.path = saved_path;
    }
}

struct Glyph {
    ch: char,
    width: f64,
}

enum ShowItem {
    Text(Vec<u8>),
    Adjust(f64),
}

fn nums<const N: usize>(operands: &[PdfObject]) -> Option<[f64; N]> {
    let mut values = [0.0f64; N];
    for (index, slot) in values.iter_mut().enumerate() {
        *slot = font::number(operands.get(index)?)?;
    }
    Some(values)
}

fn matrix_of(operands: &[PdfObject]) -> Option<Transform> {
    let [a, b, c, d, e, f] = nums::<6>(operands)?;
    Some(Transform::new(a, b, c, d, e, f))
}

fn string_operand(operands: &[PdfObject]) -> Option<Vec<u8>> {
    operands.last().and_then(|value| match value {
        PdfObject::String(bytes) => Some(bytes.clone()),
        _ => None,
    })
}

fn array_operand<'a>(operands: &'a [PdfObject]) -> Option<&'a [PdfObject]> {
    operands.last().and_then(|value| match value {
        PdfObject::Array(items) => Some(items.as_slice()),
        _ => None,
    })
}

fn array_numbers(value: Option<&PdfObject>) -> Option<Vec<f64>> {
    let items = value?.as_array()?;
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        values.push(font::number(item)?);
    }
    Some(values)
}

fn dash_pair(document: &PdfDocument, value: Option<&PdfObject>) -> Option<[f64; 2]> {
    let items = value.and_then(|value| resolve_object(&document.objects, value).ok()).and_then(PdfObject::as_array)?;
    let array = items.first()?.as_array()?;
    let on = font::number(array.first()?)?.max(0.0);
    let off = array.get(1).and_then(font::number).unwrap_or(on).max(0.0);
    Some([on, off])
}

fn matrix_scale(matrix: Transform) -> f64 {
    let determinant = matrix.a() * matrix.d() - matrix.b() * matrix.c();
    determinant.abs().sqrt().max(1e-6)
}

fn hull_rect(points: &[Point]) -> Rect {
    let mut min_x = f64::MAX;
    let mut min_y = f64::MAX;
    let mut max_x = f64::MIN;
    let mut max_y = f64::MIN;
    for point in points {
        if !point.x.is_finite() || !point.y.is_finite() {
            continue;
        }
        min_x = min_x.min(point.x);
        min_y = min_y.min(point.y);
        max_x = max_x.max(point.x);
        max_y = max_y.max(point.y);
    }
    if min_x > max_x || min_y > max_y {
        return Rect::new(0.0, 0.0, 0.0, 0.0);
    }
    Rect::from_points(Point::new(min_x, min_y), Point::new(max_x, max_y))
}

fn intersect(left: Rect, right: Rect) -> Option<Rect> {
    let x = left.x.max(right.x);
    let y = left.y.max(right.y);
    let right_edge = left.right().min(right.right());
    let bottom = left.bottom().min(right.bottom());
    if right_edge <= x || bottom <= y {
        return None;
    }
    Some(Rect::new(x, y, right_edge - x, bottom - y))
}

fn union_bboxes(chars: &[CharBox]) -> Option<[f64; 4]> {
    let mut iter = chars.iter();
    let first = iter.next()?.bbox;
    let mut bbox = first;
    for char in iter {
        bbox[0] = bbox[0].min(char.bbox[0]);
        bbox[1] = bbox[1].min(char.bbox[1]);
        bbox[2] = bbox[2].max(char.bbox[2]);
        bbox[3] = bbox[3].max(char.bbox[3]);
    }
    Some(bbox)
}

fn resolve_color(space: ColorSpace, comps: &[f64]) -> Option<Color> {
    match space {
        ColorSpace::Gray if comps.len() == 1 => {
            let value = (comps[0].clamp(0.0, 1.0) * 255.0).round() as u8;
            Some(Color::rgb(value, value, value))
        }
        ColorSpace::Rgb if comps.len() == 3 => Some(Color::rgb(
            (comps[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            (comps[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            (comps[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        )),
        ColorSpace::Cmyk if comps.len() == 4 => {
            let c = comps[0].clamp(0.0, 1.0);
            let m = comps[1].clamp(0.0, 1.0);
            let y = comps[2].clamp(0.0, 1.0);
            let k = comps[3].clamp(0.0, 1.0);
            Some(Color::rgb(
                (255.0 * (1.0 - c) * (1.0 - k)).round().clamp(0.0, 255.0) as u8,
                (255.0 * (1.0 - m) * (1.0 - k)).round().clamp(0.0, 255.0) as u8,
                (255.0 * (1.0 - y) * (1.0 - k)).round().clamp(0.0, 255.0) as u8,
            ))
        }
        _ => None,
    }
}

/// 把 PDF 字体名映射到常见的系统字体族提示；渲染器不保证字形一致，
/// 只保证推进宽度来自文档本身。
fn suggest_family(base_name: &str) -> String {
    let trimmed = base_name.split('+').next_back().unwrap_or(base_name);
    let lowered = trimmed.to_ascii_lowercase();
    if lowered.contains("times") || lowered.contains("serif") {
        "serif".to_string()
    }
    else if lowered.contains("courier") || lowered.contains("mono") {
        "monospace".to_string()
    }
    else {
        "sans-serif".to_string()
    }
}
