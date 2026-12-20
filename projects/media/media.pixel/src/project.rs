//! 可往返的像素工程：尺寸、调色板与从下到上的图层。
//!
//! 精灵、精灵表与图块场景都是「按操作重放」的输入；工程是它们的落盘形态：
//! 索引已经算好，存成十六进制串，读回来就是同一张画。这样编辑器保存的工程
//! 与命令行重放共用同一份导出路径，不出现两套渲染。
//!
//! 合同：
//! - 每层的 `indices` 行优先、每像素一字节，长度必须是 `width * height * 2`
//!   个十六进制字符；
//! - 合成按声明顺序自下而上，索引 `0` 是透明格，上层非零索引覆盖下层；
//! - 图层可见性与不透明度在展开时生效（颜色仍来自唯一调色板）；
//! - 调色板为空表示默认十六色，坏颜色是显式 `invalid_input`。

use data_model::{FromData, ToData};
use media_image::Bitmap;
use media_types::Error;

use crate::{
    canvas::PixelCanvas,
    palette::Palette,
    spec::{PixelOp, SpriteSpec, check_area},
};

fn default_opacity() -> f32 {
    1.0
}

fn default_visible() -> bool {
    true
}

/// 一层索引像素。
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct PixelLayer {
    /// 图层名。
    pub name: String,
    /// `0..=1`；缺省为 1。
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    /// 是否参与合成；缺省为可见。
    #[serde(default = "default_visible")]
    pub visible: bool,
    /// 每像素一字节的十六进制串，行优先。
    pub indices: String,
}

/// 一份可往返的像素工程。
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct PixelProject {
    /// 画布宽（索引像素）。
    pub width: u32,
    /// 画布高（索引像素）。
    pub height: u32,
    /// 调色板 hex；空表示默认十六色。
    #[serde(default)]
    pub palette: Vec<String>,
    /// 从下到上的图层。
    #[serde(default)]
    pub layers: Vec<PixelLayer>,
}

impl PixelProject {
    /// 把一份精灵描述重放成单层工程：索引已经算好，导出与 `render_sprite`
    /// 走同一条展开路径。
    ///
    /// # Errors
    /// 调色板不可读时是 `invalid_input`；操作本身按既有工具合同静默裁剪。
    pub fn from_spec(spec: &SpriteSpec) -> Result<Self, Error> {
        if !spec.palette.is_empty() {
            Palette::from_hex(&spec.palette)?;
        }
        let mut canvas = PixelCanvas::new(spec.width, spec.height);
        for op in &spec.ops {
            op.apply(&mut canvas);
        }
        Ok(Self {
            width: canvas.width,
            height: canvas.height,
            palette: spec.palette.clone(),
            layers: vec![PixelLayer { name: "sprite".to_string(), opacity: 1.0, visible: true, indices: to_hex(canvas.pixels()) }],
        })
    }

    /// 把工程展开成 RGBA 位图；`scale` 是最邻近导出倍率，小于 1 按 1 处理。
    ///
    /// # Errors
    /// 索引串长度或字符非法、不透明度越界、倍率溢出或面积超预算，都是
    /// `invalid_input`（信息里带层号）。
    pub fn to_bitmap(&self, scale: u32) -> Result<Bitmap, Error> {
        let width = self.width.max(1);
        let height = self.height.max(1);
        check_area(width, height)?;
        let palette = if self.palette.is_empty() { Palette::default() } else { Palette::from_hex(&self.palette)? };
        let cells = (width as usize) * (height as usize);
        let mut composite = vec![(0u8, 0u8); cells];
        for (index, layer) in self.layers.iter().enumerate() {
            if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
                return Err(Error::invalid_input(format!("layer {index} opacity {} must be within 0..=1", layer.opacity)));
            }
            if !layer.visible {
                continue;
            }
            let indices =
                from_hex(&layer.indices).map_err(|reason| Error::invalid_input(format!("layer {index} `{}` indices: {reason}", layer.name)))?;
            if indices.len() != cells {
                return Err(Error::invalid_input(format!(
                    "layer {index} `{}` has {} indices but the {width}x{height} canvas needs {cells}",
                    layer.name,
                    indices.len()
                )));
            }
            let alpha = (layer.opacity * 255.0).round() as u8;
            for (cell, value) in composite.iter_mut().zip(indices) {
                if value != 0 {
                    *cell = (value, alpha);
                }
            }
        }
        let factor = scale.max(1);
        let scaled_width =
            width.checked_mul(factor).ok_or_else(|| Error::invalid_input(format!("project scale {factor} overflows {width}x{height}")))?;
        let scaled_height =
            height.checked_mul(factor).ok_or_else(|| Error::invalid_input(format!("project scale {factor} overflows {width}x{height}")))?;
        check_area(scaled_width, scaled_height)?;
        let mut rgba = vec![0u8; (scaled_width as usize) * (scaled_height as usize) * 4];
        for y in 0..scaled_height {
            for x in 0..scaled_width {
                let cell = composite[((y / factor) * width + x / factor) as usize];
                let mut color = palette.color(cell.0);
                color[3] = ((u16::from(color[3]) * u16::from(cell.1)) / 255) as u8;
                let offset = ((y * scaled_width + x) as usize) * 4;
                rgba[offset..offset + 4].copy_from_slice(&color);
            }
        }
        Ok(Bitmap::new(scaled_width, scaled_height, rgba))
    }

    /// 工程 JSON。
    ///
    /// # Errors
    /// 序列化失败（只可能来自宿主注入的非法浮点）是 `invalid_input`。
    pub fn to_json(&self) -> Result<String, Error> {
        data_text_json::data::to_json_string(&self.to_data()).map_err(|error| Error::invalid_input(format!("project json: {error}")))
    }

    /// 读回工程 JSON。
    ///
    /// # Errors
    /// 形状不符是 `invalid_input`。
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let value = data_text_json::data::parse_data(json).map_err(|error| Error::invalid_input(format!("project json: {error}")))?;
        Self::from_data(&value).map_err(|error| Error::invalid_input(format!("project json: {error}")))
    }
}

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn from_hex(text: &str) -> Result<Vec<u8>, String> {
    if text.len() % 2 != 0 {
        return Err(format!("{} characters is not a whole number of bytes", text.len()));
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let high = digit(pair[0])?;
        let low = digit(pair[1])?;
        out.push((high << 4) | low);
    }
    Ok(out)
}

fn digit(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        other => Err(format!("`{}` is not a hex digit", other as char)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::render_sprite;

    fn sprite() -> SpriteSpec {
        let value = data_text_json::data::parse_data(
            r##"{
                "width": 2, "height": 2,
                "palette": ["#00000000", "#ff0000", "#0000ff"],
                "ops": [
                    {"kind": "pixel", "x": 0, "y": 0, "index": 1},
                    {"kind": "rect", "at": [0, 1], "size": [2, 1], "index": 2, "filled": true}
                ]
            }"##,
        )
        .expect("valid sprite json");
        SpriteSpec::from_data(&value).expect("sprite parses")
    }

    fn pixel(bitmap: &Bitmap, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * bitmap.width + x) as usize) * 4;
        bitmap.rgba[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn a_sprite_round_trips_through_the_project() {
        let spec = sprite();
        let direct = render_sprite(&spec).unwrap();
        let project = PixelProject::from_spec(&spec).unwrap();
        let json = project.to_json().unwrap();
        let parsed = PixelProject::from_json(&json).unwrap();
        assert_eq!(parsed, project, "工程 JSON 往返保持相等");
        let rebuilt = parsed.to_bitmap(1).unwrap();
        assert_eq!((rebuilt.width, rebuilt.height), (direct.width, direct.height));
        assert_eq!(rebuilt.rgba, direct.rgba, "同一份索引与调色板展开成同一张图");
        assert_eq!(parsed.to_json().unwrap(), json, "序列化是确定性的");
    }

    #[test]
    fn the_export_scale_repeats_whole_pixels() {
        let project = PixelProject::from_spec(&sprite()).unwrap();
        let scaled = project.to_bitmap(3).unwrap();
        assert_eq!((scaled.width, scaled.height), (6, 6));
        for y in 0..3 {
            for x in 0..3 {
                assert_eq!(pixel(&scaled, x, y), [255, 0, 0, 255], "({x}, {y})");
            }
        }
        assert_eq!(pixel(&scaled, 5, 5), [0, 0, 255, 255]);
    }

    #[test]
    fn layers_composite_bottom_up_and_zero_is_empty() {
        let mut project = PixelProject::from_spec(&sprite()).unwrap();
        project.layers.push(PixelLayer { name: "ink".to_string(), opacity: 1.0, visible: true, indices: "02000000".to_string() });
        let bitmap = project.to_bitmap(1).unwrap();
        assert_eq!(pixel(&bitmap, 0, 0), palette_pixel("#0000ff"), "上层非零索引覆盖下层");
        assert_eq!(pixel(&bitmap, 1, 0), [0, 0, 0, 0], "上层 0 号格与下层透明都留空");
        assert_eq!(pixel(&bitmap, 0, 1), palette_pixel("#0000ff"), "上层的 0 号格透出下层");
        project.layers[1].visible = false;
        assert_eq!(pixel(&project.to_bitmap(1).unwrap(), 0, 0), palette_pixel("#ff0000"), "隐藏的层不参与合成");
    }

    fn palette_pixel(hex: &str) -> [u8; 4] {
        crate::palette::parse_hex(hex).unwrap()
    }

    #[test]
    fn opacity_scales_the_expanded_alpha() {
        let mut project = PixelProject::from_spec(&sprite()).unwrap();
        project.layers[0].opacity = 0.5;
        let bitmap = project.to_bitmap(1).unwrap();
        let half = pixel(&bitmap, 0, 0);
        assert_eq!(half[0], 255);
        assert_eq!(half[3], 128, "alpha 按不透明度缩放：{}", half[3]);
    }

    #[test]
    fn broken_projects_are_explicit_errors() {
        let mut project = PixelProject::from_spec(&sprite()).unwrap();
        project.layers[0].indices = "abc".to_string();
        assert!(project.to_bitmap(1).unwrap_err().message.contains("indices"));
        let mut project = PixelProject::from_spec(&sprite()).unwrap();
        project.layers[0].indices = "00zz".to_string();
        assert!(project.to_bitmap(1).unwrap_err().message.contains("hex"));
        let mut project = PixelProject::from_spec(&sprite()).unwrap();
        project.layers[0].indices = "0000".to_string();
        let short = project.to_bitmap(1).unwrap_err();
        assert!(short.message.contains("needs 4"), "{short}");
        let mut project = PixelProject::from_spec(&sprite()).unwrap();
        project.layers[0].opacity = 1.5;
        assert!(project.to_bitmap(1).unwrap_err().message.contains("layer 0 opacity"));
        let mut project = PixelProject::from_spec(&sprite()).unwrap();
        project.palette = vec!["#nope".to_string()];
        assert!(project.to_bitmap(1).unwrap_err().message.contains("colour"));
        let mut project = PixelProject::from_spec(&sprite()).unwrap();
        project.layers[0].indices = "0".repeat(1);
        assert!(project.to_bitmap(1).unwrap_err().message.contains("indices"));
        assert!(PixelProject::from_json(r#"{"width":1}"#).is_err(), "缺字段就是反序列化错误");
    }
}
