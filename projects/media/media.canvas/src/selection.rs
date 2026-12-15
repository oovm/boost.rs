//! 选区：一张按像素覆盖度 `0..=255` 的灰度图，由形状并集、反选与羽化得到。
//!
//! 选区只描述「哪些像素被选中」，不携带工具状态与历史：同一份声明在同一
//! 尺寸的画布上总是得到同一张覆盖图，所以它既能当遮罩导出，也能直接参与
//! 局部调整。
//!
//! 合成顺序固定为 形状并集 → 羽化 → 反选：
//! - 并集按像素中心采样，重叠部分仍是 255，不做叠加也不会溢出；
//! - 羽化是归一化盒模糊，半径为零即原样，边缘按画布钳制；
//! - 反选在羽化之后做，得到的是「被羽化选区的补集」。

use serde::{Deserialize, Serialize};

use media_image::Frame;
use media_types::Error;

/// 羽化半径上限（像素）。再大也只是整张画布一个值，拒绝更省事。
pub const MAX_FEATHER: u32 = 512;

/// 一个选区形状，坐标为画布像素。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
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

    /// 逐像素取反 `255 - coverage`。
    pub fn invert(&mut self) {
        for value in &mut self.coverage {
            *value = 255 - *value;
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

/// 一份选区声明：画布尺寸、形状并集、可选羽化与反选。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SelectionSpec {
    pub width: u32,
    pub height: u32,
    /// 形状按声明顺序并入同一张覆盖图。
    #[serde(default)]
    pub shapes: Vec<SelectionShape>,
    /// 羽化半径（像素），缺省为零。
    #[serde(default)]
    pub feather: u32,
    /// 并集与羽化之后取反。
    #[serde(default)]
    pub invert: bool,
}

impl SelectionSpec {
    /// 校验并算出选区。
    ///
    /// # Errors
    /// 羽化超过 [`MAX_FEATHER`]、形状坐标非有限数，都是 `invalid_input`；
    /// 空形状列表是合法的空选区（配合 `invert` 就是全选）。
    pub fn resolve(&self) -> Result<Selection, Error> {
        if self.feather > MAX_FEATHER {
            return Err(Error::invalid_input(format!("selection feather {} is above the {MAX_FEATHER} pixel limit", self.feather)));
        }
        let mut selection = Selection::empty(self.width, self.height);
        for (index, shape) in self.shapes.iter().enumerate() {
            if let Some(value) = non_finite(shape) {
                return Err(Error::invalid_input(format!("selection shape {index}: coordinate {value} must be finite")));
            }
            selection.add(shape);
        }
        selection.feather(self.feather);
        if self.invert {
            selection.invert();
        }
        Ok(selection)
    }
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

    fn spec(shapes: Vec<SelectionShape>, feather: u32, invert: bool) -> SelectionSpec {
        SelectionSpec { width: 16, height: 16, shapes, feather, invert }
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
        let huge = SelectionSpec { width: 4, height: 4, shapes: Vec::new(), feather: MAX_FEATHER + 1, invert: false };
        assert!(huge.resolve().unwrap_err().message.contains("feather"));
        let bad = SelectionSpec {
            width: 4,
            height: 4,
            shapes: vec![SelectionShape::Rect { at: [f32::NAN, 0.0], size: [1.0, 1.0] }],
            feather: 0,
            invert: false,
        };
        assert!(bad.resolve().unwrap_err().message.contains("shape 0"));
        let empty = SelectionSpec { width: 4, height: 4, shapes: Vec::new(), feather: 0, invert: false };
        assert_eq!(empty.resolve().unwrap().selected(), 0);
        let everything = SelectionSpec { width: 4, height: 4, shapes: Vec::new(), feather: 0, invert: true };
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
        let spec: SelectionSpec = serde_json::from_str(json).unwrap();
        let selection = spec.resolve().unwrap();
        assert_eq!(selection.coverage_at(1, 4), 255);
        assert!(selection.coverage_at(6, 4) > 0);
        let unknown = json.replace("\"rect\"", "\"star\"");
        assert!(serde_json::from_str::<SelectionSpec>(&unknown).is_err());
    }
}
