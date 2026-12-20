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

use data_model::FromData;
use geometry::{Rgba, parse};
use media_image::Fit;
use media_types::Error;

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

/// 一份漫画文档允许的最大页数。
pub const MAX_PAGES: usize = 512;
/// 单页允许的最大面板数。
pub const MAX_PANELS: usize = 256;

/// A whole comic document as the host sends it.
#[derive(Clone, data_model::ToData, data_model::FromData, Debug)]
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

/// 一条文档编辑，按声明顺序作用在页与面板列表上。
///
/// 页与面板都是有序列表，插入与删除会挪动后续元素的下标，所以编辑器要把
/// 这些操作交给域层做，而不是自己在下标上加减。
#[derive(Clone, data_model::ToData, data_model::FromData, Debug)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ComicEdit {
    /// 在 `at` 处插入一页。
    InsertPage { at: usize, page: PageSpec },
    /// 删除第 `at` 页。
    RemovePage { at: usize },
    /// 把第 `from` 页移到 `to`。
    MovePage { from: usize, to: usize },
    /// 在第 `page` 页的 `at` 处插入一个面板。
    InsertPanel { page: usize, at: usize, panel: PanelSpec },
    /// 删除第 `page` 页的第 `at` 个面板。
    RemovePanel { page: usize, at: usize },
    /// 把第 `page` 页的第 `from` 个面板移到 `to`。
    MovePanel { page: usize, from: usize, to: usize },
}

/// One page as the host sends it.
#[derive(Clone, data_model::ToData, data_model::FromData, Debug)]
pub struct PageSpec {
    #[serde(default)]
    pub panels: Vec<PanelSpec>,
}

/// One panel as the host sends it.
#[derive(Clone, data_model::ToData, data_model::FromData, Debug)]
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
#[derive(Clone, data_model::ToData, data_model::FromData, Debug)]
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
#[derive(Clone, data_model::ToData, data_model::FromData, Debug)]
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
    /// 插入一页，返回新页下标；后续页整体后移。
    ///
    /// # Errors
    /// `at` 超过当前页数或插入后越过页预算，都是 `invalid_input`。
    pub fn insert_page(&mut self, at: usize, page: PageSpec) -> Result<usize, Error> {
        if at > self.pages.len() {
            return Err(Error::invalid_input(format!("cannot insert a page at {at} in a document with {} pages", self.pages.len())));
        }
        if self.pages.len() + 1 > MAX_PAGES {
            return Err(Error::invalid_input(format!("the document already has {} pages, above the {MAX_PAGES} page budget", self.pages.len())));
        }
        self.pages.insert(at, page);
        Ok(at)
    }

    /// 删除第 `at` 页，返回被删的那一页。
    ///
    /// # Errors
    /// `at` 越界是 `invalid_input`。
    pub fn remove_page(&mut self, at: usize) -> Result<PageSpec, Error> {
        if at >= self.pages.len() {
            return Err(Error::invalid_input(format!("cannot remove page {at} from a document with {} pages", self.pages.len())));
        }
        Ok(self.pages.remove(at))
    }

    /// 把第 `from` 页移到 `to`（都是移动前的下标）。
    ///
    /// # Errors
    /// 任一越界都是 `invalid_input`。
    pub fn move_page(&mut self, from: usize, to: usize) -> Result<(), Error> {
        if from >= self.pages.len() || to >= self.pages.len() {
            return Err(Error::invalid_input(format!(
                "cannot move page {from} to {to} in a document with {} pages",
                self.pages.len()
            )));
        }
        if from != to {
            let page = self.pages.remove(from);
            self.pages.insert(to, page);
        }
        Ok(())
    }

    /// 在第 `page` 页插入一个面板，返回新面板下标；后续面板整体后移。
    ///
    /// # Errors
    /// 页号越界、`at` 超过该页面板块数、或插入后越过面板预算，都是
    /// `invalid_input`。
    pub fn insert_panel(&mut self, page: usize, at: usize, panel: PanelSpec) -> Result<usize, Error> {
        let target = self.page_mut(page, "insert a panel into")?;
        if at > target.panels.len() {
            return Err(Error::invalid_input(format!(
                "cannot insert a panel at {at} on page {page} which has {} panels",
                target.panels.len()
            )));
        }
        if target.panels.len() + 1 > MAX_PANELS {
            return Err(Error::invalid_input(format!(
                "page {page} already has {} panels, above the {MAX_PANELS} panel budget",
                target.panels.len()
            )));
        }
        target.panels.insert(at, panel);
        Ok(at)
    }

    /// 删除第 `page` 页的第 `at` 个面板，返回被删的那个。
    ///
    /// # Errors
    /// 页号或面板下标越界是 `invalid_input`。
    pub fn remove_panel(&mut self, page: usize, at: usize) -> Result<PanelSpec, Error> {
        let target = self.page_mut(page, "remove a panel from")?;
        if at >= target.panels.len() {
            return Err(Error::invalid_input(format!("cannot remove panel {at} from page {page} which has {} panels", target.panels.len())));
        }
        Ok(target.panels.remove(at))
    }

    /// 把第 `page` 页的第 `from` 个面板移到 `to`（都是移动前的下标）。
    ///
    /// # Errors
    /// 页号或任一下标越界是 `invalid_input`。
    pub fn move_panel(&mut self, page: usize, from: usize, to: usize) -> Result<(), Error> {
        let target = self.page_mut(page, "move a panel on")?;
        if from >= target.panels.len() || to >= target.panels.len() {
            return Err(Error::invalid_input(format!(
                "cannot move panel {from} to {to} on page {page} which has {} panels",
                target.panels.len()
            )));
        }
        if from != to {
            let panel = target.panels.remove(from);
            target.panels.insert(to, panel);
        }
        Ok(())
    }

    /// 按声明顺序应用一批编辑；任何一条失败都不改动文档。
    ///
    /// # Errors
    /// 任一条编辑越界或越过预算，都是 `invalid_input`，且原文档逐字节不变。
    pub fn apply_all(&mut self, edits: &[ComicEdit]) -> Result<(), Error> {
        let mut next = self.clone();
        for (index, edit) in edits.iter().enumerate() {
            next.apply(edit).map_err(|error| Error::invalid_input(format!("edit {index}: {}", error.message)))?;
        }
        *self = next;
        Ok(())
    }

    /// 应用一条编辑。
    ///
    /// # Errors
    /// 与对应的页/面板方法相同。
    pub fn apply(&mut self, edit: &ComicEdit) -> Result<(), Error> {
        match edit {
            ComicEdit::InsertPage { at, page } => self.insert_page(*at, page.clone()).map(|_| ()),
            ComicEdit::RemovePage { at } => self.remove_page(*at).map(|_| ()),
            ComicEdit::MovePage { from, to } => self.move_page(*from, *to),
            ComicEdit::InsertPanel { page, at, panel } => self.insert_panel(*page, *at, panel.clone()).map(|_| ()),
            ComicEdit::RemovePanel { page, at } => self.remove_panel(*page, *at).map(|_| ()),
            ComicEdit::MovePanel { page, from, to } => self.move_panel(*page, *from, *to),
        }
    }

    fn page_mut(&mut self, page: usize, action: &str) -> Result<&mut PageSpec, Error> {
        let count = self.pages.len();
        self.pages.get_mut(page).ok_or_else(|| Error::invalid_input(format!("cannot {action} page {page} in a document with {count} pages")))
    }

    /// 规范 JSON：严格解析一次再序列化，字段顺序与空值形式固定。
    ///
    /// 缺省字段在解析时不落值，序列化就以 `null`/`[]` 的固定形式出现；
    /// 默认值仍只在 [`ComicSpec::resolve`] 里应用一次。同一份输入两次得到的
    /// 规范 JSON 逐字节一致，宿主可以据此比对和局部替换。
    ///
    /// # Errors
    /// 序列化失败（只可能来自宿主注入的非法浮点）是 `invalid_input`。
    pub fn to_json(&self) -> Result<String, Error> {
        data_text_json::data::to_json_string(&data_model::ToData::to_data(self))
            .map_err(|error| Error::invalid_input(format!("comic json: {error}")))
    }

    /// 读回规范 JSON。
    ///
    /// # Errors
    /// 形状不符（未知 `fit`、缺必需字段、多余字段）是 `invalid_input`。
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let value = data_text_json::data::parse_data(json).map_err(|error| Error::invalid_input(format!("comic json: {error}")))?;
        Self::from_data(&value).map_err(|error| Error::invalid_input(format!("comic json: {error}")))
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

    fn parse<T: FromData>(json: &str) -> T {
        let value = data_text_json::data::parse_data(json).expect("valid json");
        T::from_data(&value).expect("valid value")
    }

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

    /// 三页，每页一个面板，面板矩形的 x 就是页号，便于识别顺序。
    fn three_pages() -> ComicSpec {
        let json = r##"{"width":100,"height":100,"pages":[
            {"panels":[{"rect":[0.0,0.0,10.0,10.0]}]},
            {"panels":[{"rect":[1.0,0.0,10.0,10.0]}]},
            {"panels":[{"rect":[2.0,0.0,10.0,10.0]}]}
        ]}"##;
        ComicSpec::from_json(json).unwrap()
    }

    fn first_panel_x(spec: &ComicSpec, page: usize) -> f32 {
        spec.pages[page].panels[0].rect[0]
    }

    #[test]
    fn pages_insert_remove_and_move_with_the_rest_following() {
        let mut spec = three_pages();
        let page: PageSpec = parse(r#"{"panels":[{"rect":[9.0,0.0,10.0,10.0]}]}"#);
        assert_eq!(spec.insert_page(1, page).unwrap(), 1);
        assert_eq!(spec.pages.len(), 4);
        assert_eq!(first_panel_x(&spec, 1), 9.0, "新页落在指定位置");
        assert_eq!(first_panel_x(&spec, 2), 1.0, "原第 1 页后移");

        let removed = spec.remove_page(2).unwrap();
        assert_eq!(removed.panels[0].rect[0], 1.0, "删除返回被删的那一页");
        assert_eq!(first_panel_x(&spec, 2), 2.0, "后面的页前移补位");

        spec.move_page(2, 0).unwrap();
        assert_eq!(first_panel_x(&spec, 0), 2.0);
        assert_eq!(first_panel_x(&spec, 1), 0.0);
        assert_eq!(first_panel_x(&spec, 2), 9.0, "末页移到最前，其余顺次后移");
    }

    #[test]
    fn panels_insert_remove_and_move_inside_one_page() {
        let mut spec = three_pages();
        let panel: PanelSpec = parse(r#"{"rect":[7.0,0.0,5.0,5.0]}"#);
        assert_eq!(spec.insert_panel(0, 0, panel).unwrap(), 0);
        assert_eq!(spec.pages[0].panels.len(), 2);
        assert_eq!(spec.pages[0].panels[0].rect[0], 7.0);
        assert_eq!(spec.pages[0].panels[1].rect[0], 0.0);

        let removed = spec.remove_panel(0, 0).unwrap();
        assert_eq!(removed.rect[0], 7.0);
        assert_eq!(spec.pages[0].panels.len(), 1);

        let second: PanelSpec = parse(r#"{"rect":[8.0,0.0,5.0,5.0]}"#);
        spec.insert_panel(0, 1, second).unwrap();
        spec.move_panel(0, 1, 0).unwrap();
        assert_eq!(spec.pages[0].panels[0].rect[0], 8.0);
        assert_eq!(spec.pages[0].panels[1].rect[0], 0.0);
    }

    #[test]
    fn a_batch_of_edits_applies_in_order_and_rolls_back_on_failure() {
        let mut spec = three_pages();
        let edits: Vec<ComicEdit> = parse(
            r##"[
                {"kind":"remove-page","at":0},
                {"kind":"insert-panel","page":0,"at":1,"panel":{"rect":[4.0,0.0,5.0,5.0]}}
            ]"##,
        );
        spec.apply_all(&edits).unwrap();
        assert_eq!(spec.pages.len(), 2);
        assert_eq!(spec.pages[0].panels.len(), 2, "删除首页之后插面板落在新的首页");

        let mut broken = three_pages();
        let before = broken.to_json().unwrap();
        let edits: Vec<ComicEdit> = parse(
            r##"[
                {"kind":"remove-page","at":0},
                {"kind":"remove-page","at":9}
            ]"##,
        );
        let error = broken.apply_all(&edits).unwrap_err();
        assert!(error.message.contains("edit 1"), "{error}");
        assert_eq!(broken.to_json().unwrap(), before, "整批失败不改文档");

        assert!(
            data_text_json::data::parse_data(r#"[{"kind":"duplicate-page"}]"#).and_then(|value| Vec::<ComicEdit>::from_data(&value)).is_err(),
            "未知编辑拼写"
        );
    }

    #[test]
    fn page_and_panel_budgets_are_enforced() {
        let mut spec = three_pages();
        assert!(spec.insert_page(4, PageSpec { panels: Vec::new() }).unwrap_err().message.contains("cannot insert"));
        assert!(spec.remove_page(3).unwrap_err().message.contains("cannot remove"));
        assert!(spec.move_page(0, 3).unwrap_err().message.contains("cannot move"));
        assert!(spec.insert_panel(3, 0, PanelSpec { rect: [0.0; 4], fill: None, image: None, fit: None, border: None, texts: Vec::new() })
            .unwrap_err()
            .message
            .contains("cannot insert a panel into page 3"));

        let mut full = ComicSpec::from_json(r#"{"width":8,"height":8,"pages":[]}"#).unwrap();
        for _ in 0..MAX_PAGES {
            full.pages.push(PageSpec { panels: Vec::new() });
        }
        assert!(full.insert_page(0, PageSpec { panels: Vec::new() }).unwrap_err().message.contains("page budget"));
    }
}
