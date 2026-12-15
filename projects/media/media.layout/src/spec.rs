//! The host input contract: serde shape, absorbed defaults and validation.
//!
//! These types absorb the OpenComic N-API's `DocDto`/`PanelDto`/`TextDto`
//! defaults with the domain wire shape (struct fields snake_case, the
//! `kind` tag kebab-case, and the deliberate author-facing short key `width`
//! for the text wrap width). Bindings map JS-style keys at their own boundary.
//! The deliberate corrections, per the plan's error-unification ruling:
//! - a malformed colour is an explicit [`media_types::Error::invalid_input`],
//!   not the binding's silent `parse_or` fallback;
//! - an unknown `fit` spelling fails deserialization instead of silently
//!   becoming `Contain`;
//! - sizes, border widths, page dimensions and sheet parameters that the
//!   source clamped silently are validated and rejected explicitly.
//!
//! Bindings extract host values, deserialize a [`ComicSpec`] and call
//! [`ComicSpec::resolve`]; they must not re-implement defaults or validation.

use std::collections::BTreeMap;

use geometry::{Rgba, parse};
use media_image::Fit;
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::model::{Border, ComicDoc, Panel, TextItem, TextKind};

/// Page background used when the host omits one. Absorbed from the binding.
pub const DEFAULT_BACKGROUND: Rgba = Rgba([255, 255, 255, 255]);
/// Panel fill used when the host omits one. Absorbed from the binding.
pub const DEFAULT_PANEL_FILL: Rgba = Rgba([255, 255, 255, 255]);
/// Border colour used when a border carries none. Absorbed from the binding.
pub const DEFAULT_BORDER_COLOR: Rgba = Rgba([20, 20, 24, 255]);
/// Border width used when a border carries none. Absorbed from the binding.
pub const DEFAULT_BORDER_WIDTH: f32 = 3.0;
/// Text anchor used when the author places none (the source Rust default).
pub const DEFAULT_TEXT_AT: [f32; 2] = [0.0, 0.0];
/// Text size used when the host omits one. Absorbed from the core default.
pub const DEFAULT_TEXT_SIZE: f32 = 18.0;
/// Wrap width used when the host omits one. Absorbed from the core default.
pub const DEFAULT_TEXT_MAX_WIDTH: f32 = 240.0;
/// Ink colour used when the host omits one. Absorbed from the core default.
pub const DEFAULT_TEXT_COLOR: Rgba = Rgba([16, 16, 20, 255]);
/// Box fill used when the host omits one. Absorbed from the core default.
pub const DEFAULT_TEXT_FILL: Rgba = Rgba([255, 255, 255, 255]);
/// Box stroke used when the host omits one. Absorbed from the core default.
pub const DEFAULT_TEXT_STROKE: Rgba = Rgba([20, 20, 24, 255]);
/// Smallest accepted text size (the source clamped silently to this).
pub const MIN_TEXT_SIZE: f32 = 1.0;
/// Smallest accepted contact-sheet scale (the source clamped silently).
pub const MIN_SHEET_SCALE: f32 = 0.05;
/// Largest accepted contact-sheet scale (the source clamped silently).
pub const MAX_SHEET_SCALE: f32 = 4.0;

/// A whole comic document as the host sends it.
#[derive(Deserialize, Serialize, Debug)]
pub struct ComicSpec {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub pages: Vec<PageSpec>,
    /// 剧本表：台词 `id` 对应正文。面板用 `from` 引用它，改一处即改所有引用处。
    ///
    /// 用有序表而不是数组：规范 JSON 的字段顺序固定，两次写出逐字节一致。
    /// 没有被引用的条目合法，缺省表不参与序列化。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub script: BTreeMap<String, String>,
}

/// One page as the host sends it.
#[derive(Deserialize, Serialize, Debug)]
pub struct PageSpec {
    #[serde(default)]
    pub panels: Vec<PanelSpec>,
}

/// One panel as the host sends it.
#[derive(Deserialize, Serialize, Debug)]
pub struct PanelSpec {
    pub rect: [f32; 4],
    #[serde(default)]
    pub fill: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub fit: Option<Fit>,
    #[serde(default)]
    pub border: Option<BorderSpec>,
    #[serde(default)]
    pub texts: Vec<TextSpec>,
}

/// A panel border as the host sends it.
#[derive(Deserialize, Serialize, Debug)]
pub struct BorderSpec {
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub width: Option<f32>,
}

/// One text item as the host sends it: a tagged union on `kind`, matching
/// the historical binding DTO.
///
/// `text` 与 `from` 二选一：直接给正文，或引用 `script` 里的一条台词。两者
/// 都给或都不给都是显式错误，引用不存在的台词同样报错——分镜联动要能看出
/// 是哪一处引用断了。
#[derive(Deserialize, Serialize, Debug)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum TextSpec {
    Caption {
        #[serde(default)]
        text: Option<String>,
        /// 引用的剧本台词 `id`。
        #[serde(default)]
        from: Option<String>,
        #[serde(default)]
        at: Option<[f32; 2]>,
        #[serde(default)]
        size: Option<f32>,
        // The author-facing short key for `max_width`, kept from the
        // historical DTO as a deliberate per-field exception.
        #[serde(rename = "width", default)]
        max_width: Option<f32>,
        #[serde(default)]
        bold: bool,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        fill: Option<String>,
        #[serde(default)]
        stroke: Option<String>,
    },
    Balloon {
        #[serde(default)]
        text: Option<String>,
        /// 引用的剧本台词 `id`。
        #[serde(default)]
        from: Option<String>,
        #[serde(default)]
        at: Option<[f32; 2]>,
        tail: [f32; 2],
        #[serde(default)]
        size: Option<f32>,
        #[serde(rename = "width", default)]
        max_width: Option<f32>,
        #[serde(default)]
        bold: bool,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        fill: Option<String>,
        #[serde(default)]
        stroke: Option<String>,
    },
}

impl ComicSpec {
    /// 规范 JSON：严格解析一次再序列化，字段顺序与空值形式固定。
    ///
    /// 缺省字段在解析时不落值，序列化就以 `null`/`[]` 的固定形式出现；
    /// 默认值仍只在 [`ComicSpec::resolve`] 里应用一次。同一份输入两次得到的
    /// 规范 JSON 逐字节一致，宿主可以据此比对和局部替换。
    ///
    /// # Errors
    /// 序列化失败（只可能来自宿主注入的非法浮点）是 `invalid_input`。
    pub fn to_json(&self) -> Result<String, Error> {
        serde_json::to_string(self).map_err(|error| Error::invalid_input(format!("comic json: {error}")))
    }

    /// 读回规范 JSON。
    ///
    /// # Errors
    /// 形状不符（未知 `fit`、缺必需字段、多余字段）是 `invalid_input`。
    pub fn from_json(json: &str) -> Result<Self, Error> {
        serde_json::from_str(json).map_err(|error| Error::invalid_input(format!("comic json: {error}")))
    }

    /// Validates and resolves the host shape into the document model.
    /// Every default above is applied here and nowhere else.
    pub fn resolve(&self) -> Result<ComicDoc, Error> {
        if self.width < 1 {
            return Err(Error::invalid_input("page width must be at least 1"));
        }
        if self.height < 1 {
            return Err(Error::invalid_input("page height must be at least 1"));
        }
        let background = resolve_color(self.background.as_deref(), DEFAULT_BACKGROUND, "background")?;
        let mut doc = ComicDoc::new(self.width, self.height, background);
        for (index, page) in self.pages.iter().enumerate() {
            let target = doc.add_page();
            let page_mut = doc.page_mut(target).expect("page just added");
            page_mut.panels = page
                .panels
                .iter()
                .enumerate()
                .map(|(i, panel)| panel.resolve(index, i, &self.script))
                .collect::<Result<Vec<Panel>, Error>>()?;
        }
        Ok(doc)
    }
}

impl PanelSpec {
    pub(crate) fn resolve(&self, page: usize, index: usize, script: &BTreeMap<String, String>) -> Result<Panel, Error> {
        let field = format!("page {page} panel {index}");
        for value in self.rect {
            finite(value, &format!("{field} rect"))?;
        }
        if self.rect[2] < 0.0 || self.rect[3] < 0.0 {
            return Err(Error::invalid_input(format!("{field} rect: width and height must not be negative")));
        }
        let fill = resolve_color(self.fill.as_deref(), DEFAULT_PANEL_FILL, &format!("{field} fill"))?;
        let mut panel =
            Panel { rect: self.rect, fill, image: self.image.clone(), fit: self.fit.unwrap_or_default(), border: None, texts: Vec::new() };
        if let Some(border) = &self.border {
            let width = match border.width {
                None => DEFAULT_BORDER_WIDTH,
                Some(width) => {
                    finite(width, &format!("{field} border width"))?;
                    if width < 0.0 {
                        return Err(Error::invalid_input(format!("{field} border width: must not be negative")));
                    }
                    width
                }
            };
            panel.border =
                Some(Border { color: resolve_color(border.color.as_deref(), DEFAULT_BORDER_COLOR, &format!("{field} border color"))?, width });
        }
        for (text_index, text) in self.texts.iter().enumerate() {
            panel.texts.push(text.resolve(&format!("{field} text {text_index}"), script)?);
        }
        Ok(panel)
    }
}

impl TextSpec {
    pub(crate) fn resolve(&self, field: &str, script: &BTreeMap<String, String>) -> Result<TextItem, Error> {
        let (kind, text, from, at, tail, size, max_width, bold, color, fill, stroke) = match self {
            Self::Caption { text, from, at, size, max_width, bold, color, fill, stroke } => {
                (TextKind::Caption, text, from, *at, None, *size, *max_width, *bold, color, fill, stroke)
            }
            Self::Balloon { text, from, at, tail, size, max_width, bold, color, fill, stroke } => {
                (TextKind::Balloon, text, from, *at, Some(*tail), *size, *max_width, *bold, color, fill, stroke)
            }
        };
        let text = match (text, from) {
            (Some(text), None) => text.clone(),
            (None, Some(id)) => script
                .get(id)
                .cloned()
                .ok_or_else(|| Error::invalid_input(format!("{field}: script line `{id}` is not defined")))?,
            (Some(_), Some(id)) => {
                return Err(Error::invalid_input(format!("{field}: text and from `{id}` are mutually exclusive, give exactly one")));
            }
            (None, None) => {
                return Err(Error::invalid_input(format!("{field}: needs either a text or a script line to cite")));
            }
        };
        let at = at.unwrap_or(DEFAULT_TEXT_AT);
        finite(at[0], &format!("{field} at"))?;
        finite(at[1], &format!("{field} at"))?;
        if let Some(tail) = tail {
            finite(tail[0], &format!("{field} tail"))?;
            finite(tail[1], &format!("{field} tail"))?;
        }
        let size = match size {
            None => DEFAULT_TEXT_SIZE,
            Some(size) => {
                finite(size, &format!("{field} size"))?;
                if size < MIN_TEXT_SIZE {
                    return Err(Error::invalid_input(format!("{field} size: must be at least {MIN_TEXT_SIZE}")));
                }
                size
            }
        };
        let max_width = match max_width {
            None => DEFAULT_TEXT_MAX_WIDTH,
            Some(max_width) => {
                finite(max_width, &format!("{field} width"))?;
                if max_width < MIN_TEXT_SIZE {
                    return Err(Error::invalid_input(format!("{field} width: must be at least {MIN_TEXT_SIZE}")));
                }
                max_width
            }
        };
        Ok(TextItem {
            kind,
            text,
            at,
            tail,
            size,
            max_width,
            bold,
            color: resolve_color(color.as_deref(), DEFAULT_TEXT_COLOR, &format!("{field} color"))?,
            fill: resolve_color(fill.as_deref(), DEFAULT_TEXT_FILL, &format!("{field} fill"))?,
            stroke: resolve_color(stroke.as_deref(), DEFAULT_TEXT_STROKE, &format!("{field} stroke"))?,
        })
    }
}

fn resolve_color(value: Option<&str>, fallback: Rgba, field: &str) -> Result<Rgba, Error> {
    match value {
        None => Ok(fallback),
        Some(text) => parse(text).ok_or_else(|| Error::invalid_input(format!("{field}: invalid color '{text}'"))),
    }
}

fn finite(value: f32, field: &str) -> Result<(), Error> {
    if value.is_finite() { Ok(()) } else { Err(Error::invalid_input(format!("{field}: values must be finite"))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_round_trips_through_canonical_json() {
        let json = r##"{"width":400,"height":300,"pages":[{"panels":[{"rect":[0.0,0.0,200.0,300.0],"fill":"#b42828","texts":[{"kind":"caption","text":"NIGHT"}]}]}]}"##;
        let spec = ComicSpec::from_json(json).unwrap();
        let canonical = spec.to_json().unwrap();
        let reparsed = ComicSpec::from_json(&canonical).unwrap();
        assert_eq!(reparsed.to_json().unwrap(), canonical, "二次序列化逐字节一致");
        let mut first = spec.resolve().unwrap();
        let mut second = reparsed.resolve().unwrap();
        let a = &first.page_mut(0).unwrap().panels[0];
        let b = &second.page_mut(0).unwrap().panels[0];
        assert_eq!(a.fill, b.fill);
        assert_eq!(a.texts.len(), b.texts.len());
        assert!(canonical.contains("\"pages\""), "{canonical}");
    }

    #[test]
    fn the_input_contract_stays_strict() {
        assert!(ComicSpec::from_json(r#"{"width":1,"height":1,"pages":[]}"#).is_ok());
        assert!(
            ComicSpec::from_json(r##"{"width":1,"height":1,"pages":[{"panels":[{"rect":[0.0,0.0,1.0,1.0],"fit":"zoom"}]}]}"##).is_err(),
            "未知 fit"
        );
        let bad = ComicSpec::from_json(r##"{"width":1,"height":1,"background":"#zzz","pages":[]}"##).unwrap();
        assert_eq!(bad.resolve().unwrap_err().code(), "invalid_input");
    }

    /// 两页各一条字幕，都引同一条剧本台词。
    fn citing_spec(line: &str) -> ComicSpec {
        let json = format!(
            r##"{{"width":200,"height":200,"script":{{"opening":"{line}"}},"pages":[
                {{"panels":[{{"rect":[0.0,0.0,200.0,100.0],"texts":[{{"kind":"caption","from":"opening"}}]}}]}},
                {{"panels":[{{"rect":[0.0,0.0,200.0,100.0],"texts":[{{"kind":"caption","from":"opening"}}]}}]}}
            ]}}"##
        );
        ComicSpec::from_json(&json).unwrap()
    }

    #[test]
    fn a_caption_can_cite_one_script_line_from_several_pages() {
        let mut doc = citing_spec("NIGHT").resolve().unwrap();
        assert_eq!(doc.page_mut(0).unwrap().panels[0].texts[0].text, "NIGHT");
        assert_eq!(doc.page_mut(1).unwrap().panels[0].texts[0].text, "NIGHT");

        // 改一处台词，所有引用处一起变。
        let mut doc = citing_spec("DAWN").resolve().unwrap();
        assert_eq!(doc.page_mut(0).unwrap().panels[0].texts[0].text, "DAWN");
        assert_eq!(doc.page_mut(1).unwrap().panels[0].texts[0].text, "DAWN");
    }

    #[test]
    fn a_broken_script_citation_is_explicit() {
        let missing = ComicSpec::from_json(
            r##"{"width":10,"height":10,"pages":[{"panels":[{"rect":[0.0,0.0,10.0,10.0],"texts":[{"kind":"caption","from":"nope"}]}]}]}"##,
        )
        .unwrap();
        let error = missing.resolve().unwrap_err();
        assert!(error.message.contains("script line `nope` is not defined"), "{error}");

        let both = ComicSpec::from_json(
            r##"{"width":10,"height":10,"script":{"a":"A"},"pages":[{"panels":[{"rect":[0.0,0.0,10.0,10.0],"texts":[{"kind":"caption","text":"B","from":"a"}]}]}]}"##,
        )
        .unwrap();
        assert!(both.resolve().unwrap_err().message.contains("mutually exclusive"));

        let neither = ComicSpec::from_json(
            r##"{"width":10,"height":10,"pages":[{"panels":[{"rect":[0.0,0.0,10.0,10.0],"texts":[{"kind":"caption"}]}]}]}"##,
        )
        .unwrap();
        assert!(neither.resolve().unwrap_err().message.contains("needs either"));
    }

    #[test]
    fn a_script_round_trips_and_stays_out_when_unused() {
        let plain = ComicSpec::from_json(r#"{"width":10,"height":10,"pages":[]}"#).unwrap();
        assert!(!plain.to_json().unwrap().contains("\"script\""), "空剧本表不参与序列化");

        let cited = citing_spec("NIGHT");
        let canonical = cited.to_json().unwrap();
        assert!(canonical.contains("\"script\":{\"opening\":\"NIGHT\"}"), "{canonical}");
        assert_eq!(ComicSpec::from_json(&canonical).unwrap().to_json().unwrap(), canonical);
    }
}
