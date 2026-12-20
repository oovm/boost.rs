//! 选区：一张按像素覆盖度 `0..=255` 的灰度图，由形状并集、逐条运算、生长
//! 收缩、羽化与反选得到。
//!
//! 选区只描述「哪些像素被选中」，不携带工具状态与历史：同一份声明在同一
//! 尺寸的画布上总是得到同一张覆盖图，所以它既能当遮罩导出，也能直接参与
//! 局部调整。
//!
//! 合成顺序固定为 形状并集 → 逐条运算 → 生长 → 收缩 → 羽化 → 反选：
//! - 并集按像素中心采样，重叠部分仍是 255，不做叠加也不会溢出；
//! - 每条运算带一个形状与 `add`/`subtract`/`intersect`，按声明顺序作用在
//!   当前覆盖图上，所以先后次序是有意义的；
//! - 生长与收缩是方形窗的最大/最小滤波，画布外一律当作 0；
//! - 羽化是归一化盒模糊，半径为零即原样，边缘按画布钳制；
//! - 反选在羽化之后做，得到的是「被羽化选区的补集」。

use data_model::FromData;
use media_image::Frame;
use media_types::Error;

/// 羽化半径上限（像素）。再大也只是整张画布一个值，拒绝更省事。
pub const MAX_FEATHER: u32 = 512;

/// 生长与收缩的半径上限（像素），理由同 [`MAX_FEATHER`]。
pub const MAX_MORPH: u32 = 512;

/// 一个选区形状，坐标为画布像素。
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SelectionShape {
    /// 轴对齐矩形：左上角与尺寸，可用负数把形状推出去。
    Rect { at: [f32; 2], size: [f32; 2] },
    /// 椭圆：中心与两个半径；半径不大于零表示空集。
    Ellipse { center: [f32; 2], radii: [f32; 2] },
    /// 多边形：奇偶规则填充，至少三个点。
    Polygon { points: Vec<[f32; 2]> },
}

/// 一张选区画布：尺寸加逐像素覆盖度。
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    width: u32,
    height: u32,
    coverage: Vec<u8>,
}

impl Selection {
    /// 全不选。
    #[must_use]
    pub fn empty(width: u32, height: u32) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        Self { width, height, coverage: vec![0; (width as usize) * (height as usize)] }
    }

    /// 全选。
    #[must_use]
    pub fn all(width: u32, height: u32) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        Self { width, height, coverage: vec![255; (width as usize) * (height as usize)] }
    }

    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// 覆盖度，行优先；越界读回 0。
    #[must_use]
    pub fn coverage_at(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.coverage[(y * self.width + x) as usize]
    }

    /// 原样的覆盖图。
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.coverage
    }

    /// 覆盖度非零的像素数。
    #[must_use]
    pub fn selected(&self) -> usize {
        self.coverage.iter().filter(|value| **value > 0).count()
    }

    /// 把覆盖度写成遮罩帧：白色 RGB 加覆盖度 alpha。
    ///
    /// 这是选区进入现有调整管线的唯一出口——遮罩的通道语义与其它遮罩
    /// 完全一致（alpha 即覆盖）。
    #[must_use]
    pub fn to_frame(&self) -> Frame {
        let mut frame = Frame::new(self.width, self.height);
        for (pixel, coverage) in frame.pixels.chunks_exact_mut(4).zip(&self.coverage) {
            pixel.copy_from_slice(&[255, 255, 255, *coverage]);
        }
        frame
    }

    /// 把一个形状并进选区：覆盖到的地方置为 255。
    pub fn add(&mut self, shape: &SelectionShape) {
        for y in 0..self.height {
            for x in 0..self.width {
                if contains(shape, x as f32 + 0.5, y as f32 + 0.5) {
                    self.coverage[(y * self.width + x) as usize] = 255;
                }
            }
        }
    }

    /// 逐个像素取反 `255 - coverage`。
    pub fn invert(&mut self) {
        for value in &mut self.coverage {
            *value = 255 - *value;
        }
    }

    /// 覆盖度非零的像素包围盒，两端都含；空选区是 `None`。
    #[must_use]
    pub fn bounds(&self) -> Option<([u32; 2], [u32; 2])> {
        let mut min = [u32::MAX; 2];
        let mut max = [0_u32; 2];
        let mut any = false;
        for y in 0..self.height {
            for x in 0..self.width {
                if self.coverage[(y * self.width + x) as usize] == 0 {
                    continue;
                }
                any = true;
                min[0] = min[0].min(x);
                min[1] = min[1].min(y);
                max[0] = max[0].max(x);
                max[1] = max[1].max(y);
            }
        }
        any.then_some((min, max))
    }

    /// 并集：逐像素取较大的覆盖度。
    ///
    /// # Errors
    /// 两张选区尺寸不同是 `invalid_input`，且本选区不变。
    pub fn union(&mut self, other: &Selection) -> Result<(), Error> {
        self.same_size(other)?;
        for (value, other) in self.coverage.iter_mut().zip(&other.coverage) {
            *value = (*value).max(*other);
        }
        Ok(())
    }

    /// 交集：按覆盖度相乘，两端都满覆盖才是满覆盖。
    ///
    /// # Errors
    /// 与 [`Selection::union`] 相同。
    pub fn intersect(&mut self, other: &Selection) -> Result<(), Error> {
        self.same_size(other)?;
        for (value, other) in self.coverage.iter_mut().zip(&other.coverage) {
            *value = scale(*value, *other);
        }
        Ok(())
    }

    /// 差集：扣掉另一张选区覆盖的部分。
    ///
    /// # Errors
    /// 与 [`Selection::union`] 相同。
    pub fn subtract(&mut self, other: &Selection) -> Result<(), Error> {
        self.same_size(other)?;
        for (value, other) in self.coverage.iter_mut().zip(&other.coverage) {
            *value = scale(*value, 255 - *other);
        }
        Ok(())
    }

    /// 生长：方形窗取最大值，最多 `radius` 像素。
    ///
    /// 画布外当作 0，所以边缘只会向外长到画布边为止。
    pub fn grow(&mut self, radius: u32) {
        self.morph(radius.min(MAX_MORPH), true);
    }

    /// 收缩：方形窗取最小值，最多 `radius` 像素。
    ///
    /// 画布外当作 0，所以贴边的选区会先被画布边啃掉一圈。
    pub fn shrink(&mut self, radius: u32) {
        self.morph(radius.min(MAX_MORPH), false);
    }

    fn morph(&mut self, radius: u32, dilate: bool) {
        let radius = radius as usize;
        if radius == 0 {
            return;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let mut horizontal = vec![0u8; self.coverage.len()];
        extent_pass(&self.coverage, &mut horizontal, width, height, radius, true, dilate);
        extent_pass(&horizontal, &mut self.coverage, width, height, radius, false, dilate);
    }

    /// 与另一张选区做布尔运算的共同前提：尺寸一致。
    fn same_size(&self, other: &Selection) -> Result<(), Error> {
        if self.width != other.width || self.height != other.height {
            return Err(Error::invalid_input(format!(
                "selection sizes {}x{} and {}x{} differ, Boolean operations need the same canvas",
                self.width, self.height, other.width, other.height
            )));
        }
        Ok(())
    }

    /// 用一条形状运算更新覆盖度：形状内按满覆盖参与布尔运算。
    pub(crate) fn apply_shape(&mut self, shape: &SelectionShape, op: SelectionOpKind) {
        let mut mask = Selection::empty(self.width, self.height);
        mask.add(shape);
        match op {
            SelectionOpKind::Add => {
                for (value, mask) in self.coverage.iter_mut().zip(&mask.coverage) {
                    *value = (*value).max(*mask);
                }
            }
            SelectionOpKind::Subtract => {
                for (value, mask) in self.coverage.iter_mut().zip(&mask.coverage) {
                    *value = scale(*value, 255 - *mask);
                }
            }
            SelectionOpKind::Intersect => {
                for (value, mask) in self.coverage.iter_mut().zip(&mask.coverage) {
                    *value = scale(*value, *mask);
                }
            }
        }
    }

    /// 归一化盒模糊羽化；半径为零是空操作。
    pub fn feather(&mut self, radius: u32) {
        let radius = radius.min(MAX_FEATHER) as usize;
        if radius == 0 {
            return;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let mut horizontal = vec![0u8; self.coverage.len()];
        box_pass(&self.coverage, &mut horizontal, width, height, radius, true);
        box_pass(&horizontal, &mut self.coverage, width, height, radius, false);
    }
}

/// 两个 `0..=255` 系数的乘积，四舍五入回 `0..=255`。
fn scale(a: u8, b: u8) -> u8 {
    ((u32::from(a) * u32::from(b) + 127) / 255) as u8
}

/// 一条形状运算的种类，拼写与合同一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq, data_model::ToData, data_model::FromData)]
#[serde(rename_all = "lowercase")]
pub enum SelectionOpKind {
    /// 并入。
    Add,
    /// 扣掉。
    Subtract,
    /// 只留相交部分。
    Intersect,
}

/// 一条作用在形状上的选区运算。
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct SelectionOpSpec {
    pub op: SelectionOpKind,
    pub shape: SelectionShape,
}

/// 一份选区声明：画布尺寸、形状并集、逐条运算、生长收缩、可选羽化与反选。
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct SelectionSpec {
    pub width: u32,
    pub height: u32,
    /// 形状按声明顺序并入同一张覆盖图。
    #[serde(default)]
    pub shapes: Vec<SelectionShape>,
    /// 在并集之后按声明顺序作用的运算。
    #[serde(default)]
    pub ops: Vec<SelectionOpSpec>,
    /// 生长半径（像素），缺省为零。
    #[serde(default)]
    pub grow: u32,
    /// 收缩半径（像素），缺省为零；先长后缩，顺序固定。
    #[serde(default)]
    pub shrink: u32,
    /// 羽化半径（像素），缺省为零。
    #[serde(default)]
    pub feather: u32,
    /// 形状、运算、生长收缩与羽化之后取反。
    #[serde(default)]
    pub invert: bool,
}

impl SelectionSpec {
    /// 校验并算出选区。
    ///
    /// 顺序固定：形状并集 → 逐条运算 → 生长 → 收缩 → 羽化 → 反选。
    ///
    /// # Errors
    /// 羽化或生长收缩半径超过上限、形状或运算的坐标非有限数，都是
    /// `invalid_input`；空形状列表是合法的空选区（配合 `invert` 就是全选）。
    pub fn resolve(&self) -> Result<Selection, Error> {
        if self.feather > MAX_FEATHER {
            return Err(Error::invalid_input(format!("selection feather {} is above the {MAX_FEATHER} pixel limit", self.feather)));
        }
        if self.grow > MAX_MORPH {
            return Err(Error::invalid_input(format!("selection grow {} is above the {MAX_MORPH} pixel limit", self.grow)));
        }
        if self.shrink > MAX_MORPH {
            return Err(Error::invalid_input(format!("selection shrink {} is above the {MAX_MORPH} pixel limit", self.shrink)));
        }
        let mut selection = Selection::empty(self.width, self.height);
        for (index, shape) in self.shapes.iter().enumerate() {
            if let Some(value) = non_finite(shape) {
                return Err(Error::invalid_input(format!("selection shape {index}: coordinate {value} must be finite")));
            }
            selection.add(shape);
        }
        for (index, step) in self.ops.iter().enumerate() {
            if let Some(value) = non_finite(&step.shape) {
                return Err(Error::invalid_input(format!("selection op {index}: coordinate {value} must be finite")));
            }
            selection.apply_shape(&step.shape, step.op);
        }
        selection.grow(self.grow);
        selection.shrink(self.shrink);
        selection.feather(self.feather);
        if self.invert {
            selection.invert();
        }
        Ok(selection)
    }
}

/// 一次可分离的方形窗极值：`horizontal` 为真时沿行，否则沿列。
///
/// 生长与收缩各跑一趟行、一趟列，两趟都取对称窗（左右各 `radius`）。
fn extent_pass(source: &[u8], target: &mut [u8], width: usize, height: usize, radius: usize, horizontal: bool, dilate: bool) {
    let (major, minor) = if horizontal { (width, height) } else { (height, width) };
    for line in 0..minor {
        let pixels: Vec<u8> = (0..major)
            .map(|index| if horizontal { source[line * width + index] } else { source[index * width + line] })
            .collect();
        let values = symmetric_extreme(&pixels, radius, dilate);
        for (index, value) in values.into_iter().enumerate() {
            if horizontal {
                target[line * width + index] = value;
            }
            else {
                target[index * width + line] = value;
            }
        }
    }
}

/// 对称窗极值：先向前取尾窗，再反向取一次尾窗，两次合起来就是左右各
/// `radius` 的窗口。
///
/// 收缩在窗口伸出画布时取 0（画布外没有选区），所以贴边的像素先被啃掉；
/// 生长在同样情况下不受影响，因为 0 永远不是最大值。
fn symmetric_extreme(line: &[u8], radius: usize, dilate: bool) -> Vec<u8> {
    let mut forward = trailing_extreme(line, radius, dilate);
    forward.reverse();
    let mut backward = trailing_extreme(&forward, radius, dilate);
    backward.reverse();
    if !dilate {
        for (index, value) in backward.iter_mut().enumerate() {
            if index < radius || index + radius >= line.len() {
                *value = 0;
            }
        }
    }
    backward
}

/// 尾窗极值：位置 `i` 取 `i-radius..=i` 的最值，用单调队列做到线性时间。
fn trailing_extreme(line: &[u8], radius: usize, dilate: bool) -> Vec<u8> {
    let mut out = vec![0u8; line.len()];
    let mut window: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    for index in 0..line.len() {
        while let Some(&back) = window.back() {
            let keep = if dilate { line[back] > line[index] } else { line[back] < line[index] };
            if keep {
                break;
            }
            window.pop_back();
        }
        window.push_back(index);
        while let Some(&front) = window.front() {
            if front + radius < index {
                window.pop_front();
            }
            else {
                break;
            }
        }
        out[index] = line[*window.front().expect("the window always holds the current index")];
    }
    out
}

/// 形状里的第一个非有限分量，供错误信息指出位置。
fn non_finite(shape: &SelectionShape) -> Option<f32> {
    let values: Vec<f32> = match shape {
        SelectionShape::Rect { at, size } => vec![at[0], at[1], size[0], size[1]],
        SelectionShape::Ellipse { center, radii } => vec![center[0], center[1], radii[0], radii[1]],
        SelectionShape::Polygon { points } => points.iter().flat_map(|point| [point[0], point[1]]).collect(),
    };
    values.into_iter().find(|value| !value.is_finite())
}

fn contains(shape: &SelectionShape, x: f32, y: f32) -> bool {
    match shape {
        SelectionShape::Rect { at, size } => {
            size[0] > 0.0 && size[1] > 0.0 && x >= at[0] && x < at[0] + size[0] && y >= at[1] && y < at[1] + size[1]
        }
        SelectionShape::Ellipse { center, radii } => {
            if radii[0] <= 0.0 || radii[1] <= 0.0 {
                return false;
            }
            let dx = (x - center[0]) / radii[0];
            let dy = (y - center[1]) / radii[1];
            dx * dx + dy * dy <= 1.0
        }
        SelectionShape::Polygon { points } => {
            if points.len() < 3 {
                return false;
            }
            let mut inside = false;
            let mut previous = points.len() - 1;
            for current in 0..points.len() {
                let (xi, yi) = (points[current][0], points[current][1]);
                let (xj, yj) = (points[previous][0], points[previous][1]);
                if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                    inside = !inside;
                }
                previous = current;
            }
            inside
        }
    }
}

/// 一次可分离盒模糊：`horizontal` 为真时沿行，否则沿列。
fn box_pass(source: &[u8], target: &mut [u8], width: usize, height: usize, radius: usize, horizontal: bool) {
    let window = (2 * radius + 1) as u64;
    let (major, minor) = if horizontal { (width, height) } else { (height, width) };
    for line in 0..minor {
        let at = |index: usize| -> u64 { u64::from(if horizontal { source[line * width + index] } else { source[index * width + line] }) };
        let clamp = |index: isize| -> usize { index.clamp(0, (major - 1) as isize) as usize };
        let mut sum: u64 = (0..window as usize).map(|offset| at(clamp(offset as isize - radius as isize))).sum();
        for index in 0..major {
            let value = (sum / window) as u8;
            if horizontal {
                target[line * width + index] = value;
            }
            else {
                target[index * width + line] = value;
            }
            sum -= at(clamp(index as isize - radius as isize));
            sum += at(clamp(index as isize + radius as isize + 1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse<T: FromData>(json: &str) -> T {
        try_parse(json).expect("valid selection json")
    }

    fn try_parse<T: FromData>(json: &str) -> Result<T, data_model::DataError> {
        let value = data_text_json::data::parse_data(json)?;
        T::from_data(&value)
    }

    fn spec(shapes: Vec<SelectionShape>, feather: u32, invert: bool) -> SelectionSpec {
        SelectionSpec { width: 16, height: 16, shapes, ops: Vec::new(), grow: 0, shrink: 0, feather, invert }
    }

    #[test]
    fn a_rect_covers_its_interior_and_clips_at_the_canvas_edge() {
        let selection = spec(vec![SelectionShape::Rect { at: [4.0, 4.0], size: [8.0, 8.0] }], 0, false).resolve().unwrap();
        assert_eq!(selection.coverage_at(4, 4), 255);
        assert_eq!(selection.coverage_at(11, 11), 255);
        assert_eq!(selection.coverage_at(3, 8), 0);
        assert_eq!(selection.coverage_at(12, 8), 0);
        assert_eq!(selection.selected(), 64);
        let clipped = spec(vec![SelectionShape::Rect { at: [-8.0, -8.0], size: [20.0, 20.0] }], 0, false).resolve().unwrap();
        assert_eq!(clipped.coverage_at(0, 0), 255, "越界部分被画布裁掉");
        assert_eq!(clipped.selected(), 12 * 12);
    }

    #[test]
    fn an_ellipse_covers_its_centre_and_refuses_a_degenerate_radius() {
        let selection = spec(vec![SelectionShape::Ellipse { center: [8.0, 8.0], radii: [6.0, 3.0] }], 0, false).resolve().unwrap();
        assert_eq!(selection.coverage_at(8, 8), 255);
        assert_eq!(selection.coverage_at(0, 0), 0);
        assert_eq!(selection.coverage_at(14, 8), 0, "长轴端点外不再覆盖");
        let flat = spec(vec![SelectionShape::Ellipse { center: [8.0, 8.0], radii: [0.0, 4.0] }], 0, false).resolve().unwrap();
        assert_eq!(flat.selected(), 0);
    }

    #[test]
    fn a_polygon_uses_the_even_odd_rule() {
        let triangle = SelectionShape::Polygon { points: vec![[8.0, 2.0], [14.0, 14.0], [2.0, 14.0]] };
        let selection = spec(vec![triangle], 0, false).resolve().unwrap();
        assert_eq!(selection.coverage_at(8, 10), 255, "重心在三角形内");
        assert_eq!(selection.coverage_at(0, 0), 0);
        let flat = spec(vec![SelectionShape::Polygon { points: vec![[1.0, 1.0], [2.0, 2.0]] }], 0, false).resolve().unwrap();
        assert_eq!(flat.selected(), 0, "少于三个点是空集");
    }

    #[test]
    fn overlapping_shapes_union_without_saturating_and_invert_flips() {
        let both = spec(
            vec![SelectionShape::Rect { at: [0.0, 0.0], size: [10.0, 10.0] }, SelectionShape::Rect { at: [5.0, 5.0], size: [10.0, 10.0] }],
            0,
            false,
        )
        .resolve()
        .unwrap();
        assert_eq!(both.coverage_at(7, 7), 255, "重叠仍是满覆盖");
        assert_eq!(both.selected(), 100 + 100 - 25);
        let mut flipped = both.clone();
        flipped.invert();
        assert_eq!(flipped.coverage_at(7, 7), 0);
        let twice = spec(vec![SelectionShape::Rect { at: [0.0, 0.0], size: [10.0, 10.0] }], 0, true).resolve().unwrap();
        assert_eq!(twice.coverage_at(0, 0), 0);
        assert_eq!(twice.coverage_at(15, 15), 255);
    }

    #[test]
    fn feather_softens_the_edge_and_zero_radius_is_identity() {
        let hard = spec(vec![SelectionShape::Rect { at: [4.0, 0.0], size: [8.0, 16.0] }], 0, false).resolve().unwrap();
        let softened = spec(vec![SelectionShape::Rect { at: [4.0, 0.0], size: [8.0, 16.0] }], 2, false).resolve().unwrap();
        assert_eq!(softened.coverage_at(0, 8), 0, "远处仍不选");
        let edge = softened.coverage_at(4, 8);
        assert!(edge > 0 && edge < 255, "边缘被摊成中间值，得到 {edge}");
        assert_eq!(hard.coverage_at(4, 8), 255);
        assert_eq!(softened.coverage_at(8, 8), 255, "内部保持满覆盖");
        assert!(softened.selected() > hard.selected(), "羽化让边缘像素也被部分选中");
    }

    #[test]
    fn the_mask_frame_carries_the_coverage_in_alpha() {
        let selection = spec(vec![SelectionShape::Rect { at: [4.0, 4.0], size: [8.0, 8.0] }], 0, false).resolve().unwrap();
        let frame = selection.to_frame();
        assert_eq!((frame.width, frame.height), (16, 16));
        let inside = ((4 * 16 + 4) * 4) as usize;
        assert_eq!(&frame.pixels[inside..inside + 4], &[255, 255, 255, 255]);
        let outside = ((0 * 16 + 0) * 4) as usize;
        assert_eq!(&frame.pixels[outside..outside + 4], &[255, 255, 255, 0]);
    }

    #[test]
    fn invalid_specs_are_explicit_and_the_empty_one_is_legal() {
        let bare = |shapes: Vec<SelectionShape>| SelectionSpec {
            width: 4,
            height: 4,
            shapes,
            ops: Vec::new(),
            grow: 0,
            shrink: 0,
            feather: 0,
            invert: false,
        };
        let huge = SelectionSpec { feather: MAX_FEATHER + 1, ..bare(Vec::new()) };
        assert!(huge.resolve().unwrap_err().message.contains("feather"));
        let bad = bare(vec![SelectionShape::Rect { at: [f32::NAN, 0.0], size: [1.0, 1.0] }]);
        assert!(bad.resolve().unwrap_err().message.contains("shape 0"));
        let empty = bare(Vec::new());
        assert_eq!(empty.resolve().unwrap().selected(), 0);
        let everything = SelectionSpec { invert: true, ..bare(Vec::new()) };
        assert_eq!(everything.resolve().unwrap().selected(), 16);
    }

    #[test]
    fn the_wire_takes_kebab_case_shapes() {
        let json = r##"{
            "width": 8, "height": 8,
            "shapes": [
                {"kind": "rect", "at": [0.0, 0.0], "size": [4.0, 8.0]},
                {"kind": "ellipse", "center": [6.0, 4.0], "radii": [2.0, 2.0]}
            ],
            "feather": 1,
            "invert": false
        }"##;
        let spec: SelectionSpec = parse(json);
        let selection = spec.resolve().unwrap();
        assert_eq!(selection.coverage_at(1, 4), 255);
        assert!(selection.coverage_at(6, 4) > 0);
        let unknown = json.replace("\"rect\"", "\"star\"");
        assert!(try_parse::<SelectionSpec>(&unknown).is_err());
    }

    #[test]
    fn a_bounds_box_wraps_the_selected_pixels() {
        let selection = spec(vec![SelectionShape::Rect { at: [4.0, 6.0], size: [3.0, 2.0] }], 0, false).resolve().unwrap();
        assert_eq!(selection.bounds(), Some(([4, 6], [6, 7])));
        assert_eq!(spec(Vec::new(), 0, false).resolve().unwrap().bounds(), None);
    }

    #[test]
    fn boolean_operations_compose_two_selections() {
        let left = spec(vec![SelectionShape::Rect { at: [0.0, 0.0], size: [10.0, 16.0] }], 0, false).resolve().unwrap();
        let right = spec(vec![SelectionShape::Rect { at: [5.0, 0.0], size: [10.0, 16.0] }], 0, false).resolve().unwrap();

        let mut union = left.clone();
        union.union(&right).unwrap();
        assert_eq!(union.selected(), 15 * 16, "并集覆盖两块的整个宽度");

        let mut intersection = left.clone();
        intersection.intersect(&right).unwrap();
        assert_eq!(intersection.selected(), 5 * 16, "只有中缝那 5 列两边都选");
        assert_eq!(intersection.coverage_at(7, 8), 255);

        let mut difference = left.clone();
        difference.subtract(&right).unwrap();
        assert_eq!(difference.selected(), 5 * 16, "左侧独有的 5 列留下");
        assert_eq!(difference.coverage_at(7, 8), 0);
    }

    #[test]
    fn a_size_mismatch_is_rejected_without_touching_the_selection() {
        let mut small = Selection::all(4, 4);
        let other = Selection::all(8, 4);
        let error = small.union(&other).err().expect("size mismatch");
        assert!(error.message.contains("differ"), "{error}");
        assert_eq!(small.selected(), 16, "被拒的并集不改本选区");
        assert!(small.intersect(&other).is_err());
        assert!(small.subtract(&other).is_err());
    }

    #[test]
    fn growing_expands_and_shrinking_pulls_the_edge_in() {
        let base = spec(vec![SelectionShape::Rect { at: [6.0, 6.0], size: [4.0, 4.0] }], 0, false).resolve().unwrap();
        let mut grown = base.clone();
        grown.grow(1);
        assert_eq!(grown.bounds(), Some(([5, 5], [10, 10])), "四周各长一格");
        assert_eq!(grown.selected(), 36);
        assert_eq!(base.coverage_at(5, 5), 0, "原选区不动");

        let mut shrunk = grown.clone();
        shrunk.shrink(1);
        assert_eq!(shrunk.selected(), base.selected(), "缩回来与原来一样");

        let mut border = Selection::all(8, 8);
        border.shrink(1);
        assert_eq!(border.selected(), 36, "贴边的一圈被画布外啃掉");

        let mut untouched = base.clone();
        untouched.grow(0);
        untouched.shrink(0);
        assert_eq!(untouched.pixels(), base.pixels(), "零半径是空操作");
    }

    #[test]
    fn declared_operations_run_in_order_before_the_morphology() {
        let json = r##"{
            "width": 16, "height": 16,
            "shapes": [{"kind": "rect", "at": [2.0, 2.0], "size": [12.0, 12.0]}],
            "ops": [
                {"op": "subtract", "shape": {"kind": "rect", "at": [2.0, 2.0], "size": [6.0, 6.0]}},
                {"op": "intersect", "shape": {"kind": "rect", "at": [4.0, 4.0], "size": [10.0, 10.0]}}
            ]
        }"##;
        let spec: SelectionSpec = parse(json);
        let selection = spec.resolve().unwrap();
        assert_eq!(selection.coverage_at(3, 3), 0, "先扣掉左上角");
        assert_eq!(selection.coverage_at(8, 8), 255, "再只留右下相交的部分");
        assert_eq!(selection.coverage_at(13, 13), 255);
        assert_eq!(selection.coverage_at(14, 14), 0);

        let grown: SelectionSpec = parse(r#"{"width":16,"height":16,"shapes":[],"grow":2}"#);
        assert_eq!(grown.resolve().unwrap().selected(), 0, "生长不会凭空长出覆盖");
        let flipped: SelectionSpec = parse(r#"{"width":16,"height":16,"shapes":[],"grow":2,"invert":true}"#);
        assert_eq!(flipped.resolve().unwrap().selected(), 256, "反选在生长之后，空集变全选");

        let over: SelectionSpec = parse(r#"{"width":4,"height":4,"grow":513}"#);
        assert!(over.resolve().unwrap_err().message.contains("grow"));
        let over: SelectionSpec = parse(r#"{"width":4,"height":4,"shrink":513}"#);
        assert!(over.resolve().unwrap_err().message.contains("shrink"));
        let bad = try_parse::<SelectionSpec>(
            r##"{"width":4,"height":4,"ops":[{"op":"add","shape":{"kind":"rect","at":[0.0,0.0],"size":[1.0,1.0]}},{"op":"star","shape":{"kind":"rect","at":[0.0,0.0],"size":[1.0,1.0]}}]}"##,
        );
        assert!(bad.is_err(), "未知运算拼写");
    }
}
