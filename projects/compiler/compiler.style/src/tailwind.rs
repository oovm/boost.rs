//! 工具类（Tailwind 兼容）规则求值与 CSS 发射。
//!
//! 纯标准库实现：主题由宿主投影为 [`ThemeInput`]，引擎把候选工具类求值成
//! [`CanonicalStyleModule`]，再以确定性顺序序列化为 CSS。未知工具类产生显式
//! 诊断，不静默丢弃。

use std::collections::HashMap;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// 主题键（路径段序列，如 `["colors", "action"]`）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ThemeKey {
    /// 路径段。
    pub path: Vec<String>,
}

impl ThemeKey {
    /// 由路径段构造键。
    pub fn from_path<I, S>(parts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self { path: parts.into_iter().map(Into::into).collect() }
    }
}

/// 颜色值。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ColorValue {
    /// CSS 颜色文本。
    pub css: String,
}

/// 长度值。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct LengthValue {
    /// CSS 长度文本。
    pub css: String,
}

/// 主题值类别。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "kind", content = "data"))]
pub enum ThemeValue {
    /// 颜色。
    Color(ColorValue),
    /// 长度。
    Length(LengthValue),
    /// 关键字。
    Keyword(String),
    /// 数值。
    Number(String),
}

impl ThemeValue {
    /// 取出 CSS 文本。
    pub fn css(&self) -> &str {
        match self {
            Self::Color(value) => &value.css,
            Self::Length(value) => &value.css,
            Self::Keyword(value) | Self::Number(value) => value,
        }
    }
}

/// 一条主题条目。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ThemeEntry {
    /// 主题键。
    pub key: ThemeKey,
    /// 主题值。
    pub value: ThemeValue,
}

/// 主题输入。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ThemeInput {
    /// 条目列表。
    pub entries: Vec<ThemeEntry>,
}

/// 源位置引用。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct SourceRef(pub String);

impl SourceRef {
    /// 构造源引用。
    pub fn new(source: impl Into<String>) -> Self {
        Self(source.into())
    }

    /// 取出源文本。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 一个候选工具类。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct CandidateInput {
    /// 候选工具类文本。
    pub token: String,
    /// 来源位置。
    pub source: SourceRef,
}

impl CandidateInput {
    /// 构造候选。
    pub fn new(token: impl Into<String>, source: SourceRef) -> Self {
        Self { token: token.into(), source }
    }
}

/// 引擎选项。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct EngineOptions {
    /// 是否收集统计信息。
    pub collect_stats: bool,
}

/// 编译请求。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct CompileRequest {
    /// 候选列表。
    pub candidates: Vec<CandidateInput>,
    /// 主题输入。
    pub theme: ThemeInput,
    /// 选项。
    pub options: EngineOptions,
}

/// 诊断级别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Severity {
    /// 错误。
    Error,
    /// 警告。
    Warning,
    /// 提示。
    Info,
}

/// 引擎诊断。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Diagnostic {
    /// 诊断代码（点分命名空间）。
    pub code: String,
    /// 级别。
    pub severity: Severity,
    /// 关联候选键。
    pub candidate_key: Option<String>,
    /// 诊断信息。
    pub message: String,
}

/// CSS 值类别。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum CssValue {
    /// 关键字。
    Keyword(String),
    /// 数值。
    Number(String),
    /// 比例。
    Ratio(String),
    /// 阴影。
    Shadow(String),
    /// 图像。
    Image(String),
    /// 原样文本。
    Raw(String),
    /// 长度。
    Length(LengthValue),
    /// 颜色。
    Color(ColorValue),
}

impl CssValue {
    /// 取出 CSS 文本。
    pub fn css(&self) -> &str {
        match self {
            Self::Keyword(value)
            | Self::Number(value)
            | Self::Ratio(value)
            | Self::Shadow(value)
            | Self::Image(value)
            | Self::Raw(value) => value,
            Self::Length(value) => &value.css,
            Self::Color(value) => &value.css,
        }
    }
}

/// 一条声明。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Declaration {
    /// 属性名。
    pub property: String,
    /// 属性值。
    pub value: CssValue,
    /// 是否 `!important`。
    pub important: bool,
}

/// `@media` 等 at-rule 条件。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct AtRuleCondition {
    /// at-rule 名称。
    pub name: String,
    /// at-rule 查询文本。
    pub query: String,
}

/// 选择器变换条件。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct SelectorCondition {
    /// 选择器后缀或含 `&` 的变换模板。
    pub transform: String,
}

/// 规则条件树。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ConditionTree {
    /// 无条件。
    None,
    /// 选择器条件。
    Selector(SelectorCondition),
    /// at-rule 条件。
    AtRule(AtRuleCondition),
    /// 复合条件。
    Compound(Vec<ConditionTree>),
}

/// 确定性排序键。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct OrderKey {
    /// 层。
    pub layer: u32,
    /// 变体秩。
    pub variant_rank: u32,
    /// 工具类秩。
    pub utility_rank: u32,
    /// 并列时按文本决定。
    pub tie: String,
}

/// 来源与序号。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Provenance {
    /// 来源。
    pub source: SourceRef,
    /// 候选序号。
    pub candidate_index: Option<usize>,
}

/// 规范规则。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct CanonicalRule {
    /// 候选键。
    pub candidate_key: String,
    /// 条件。
    pub conditions: ConditionTree,
    /// 声明列表。
    pub declarations: Vec<Declaration>,
    /// 排序键。
    pub order: OrderKey,
    /// 来源列表。
    pub provenance: Vec<Provenance>,
}

/// 规范样式模块。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct CanonicalStyleModule {
    /// 规则列表。
    pub rules: Vec<CanonicalRule>,
}

/// 编译响应。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct CompileResponse {
    /// 规范模块。
    pub module: CanonicalStyleModule,
    /// 诊断列表。
    pub diagnostics: Vec<Diagnostic>,
}

/// 工具类引擎。
#[derive(Clone, Debug, Default)]
pub struct Engine;

impl Engine {
    /// 创建引擎。
    pub fn new() -> Self {
        Self
    }

    /// 编译一批候选工具类。
    pub fn compile(&self, request: CompileRequest) -> CompileResponse {
        let theme = Theme::new(&request.theme);
        let mut rules = Vec::new();
        let mut diagnostics = Vec::new();
        for (index, candidate) in request.candidates.iter().enumerate() {
            let token = candidate.token.trim();
            if token.is_empty() {
                continue;
            }
            match compile_token(token, &theme) {
                Ok((conditions, declarations)) => rules.push(CanonicalRule {
                    candidate_key: token.to_string(),
                    conditions,
                    declarations,
                    order: OrderKey { layer: 3, variant_rank: 0, utility_rank: 0, tie: token.to_string() },
                    provenance: vec![Provenance { source: candidate.source.clone(), candidate_index: Some(index) }],
                }),
                Err(message) => {
                    let code = if message.contains("variant") { "tailwind::resolve::variant_unknown" } else { "tailwind::resolve::unknown_utility" };
                    diagnostics.push(Diagnostic { code: code.to_string(), severity: Severity::Error, candidate_key: Some(token.to_string()), message });
                }
            }
        }
        rules.sort_by(|left, right| {
            (&left.order.layer, &left.order.variant_rank, &left.order.utility_rank, &left.order.tie).cmp(&(
                &right.order.layer,
                &right.order.variant_rank,
                &right.order.utility_rank,
                &right.order.tie,
            ))
        });
        CompileResponse { module: CanonicalStyleModule { rules }, diagnostics }
    }
}

struct Theme {
    values: HashMap<String, String>,
}

impl Theme {
    fn new(input: &ThemeInput) -> Self {
        let mut values = HashMap::new();
        for (keys, value) in default_theme() {
            values.insert(keys, value);
        }
        for entry in &input.entries {
            values.insert(entry.key.path.join("."), entry.value.css().to_string());
        }
        Self { values }
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    fn spacing(&self, token: &str) -> Option<String> {
        if let Some(arbitrary) = arbitrary_value(token) {
            return Some(arbitrary);
        }
        if let Some(value) = self.get(&format!("spacing.{token}")) {
            return Some(value.to_string());
        }
        // 允许命名长度键 `spacing.4` 被主题覆盖后回退到默认刻度。
        None
    }

    fn color(&self, token: &str) -> Option<String> {
        if let Some(arbitrary) = arbitrary_value(token) {
            return Some(arbitrary);
        }
        if let Some(value) = self.get(&format!("colors.{token}")) {
            return Some(value.to_string());
        }
        for namespace in ["color", "backgroundColor"] {
            if let Some(value) = self.get(&format!("{namespace}.{token}")) {
                return Some(value.to_string());
            }
        }
        None
    }

    fn size(&self, token: &str) -> Option<String> {
        if let Some(arbitrary) = arbitrary_value(token) {
            return Some(arbitrary);
        }
        if let Some(value) = self.spacing(token) {
            return Some(value);
        }
        if let Some(value) = self.get(&format!("size.{token}")) {
            return Some(value.to_string());
        }
        if let Some(percent) = fraction_percent(token) {
            return Some(percent);
        }
        None
    }
}

fn fraction_percent(token: &str) -> Option<String> {
    let (numerator, denominator) = token.split_once('/')?;
    let numerator: f64 = numerator.parse().ok()?;
    let denominator: f64 = denominator.parse().ok()?;
    if denominator == 0.0 {
        return None;
    }
    Some(format!("{}%", trim_number(numerator / denominator * 100.0)))
}

fn trim_number(value: f64) -> String {
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn arbitrary_value(token: &str) -> Option<String> {
    let inner = token.strip_prefix('[')?.strip_suffix(']')?;
    Some(inner.replace('_', " "))
}

fn default_theme() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let spacing = [
        ("0", "0px"), ("px", "1px"), ("0.5", "0.125rem"), ("1", "0.25rem"), ("1.5", "0.375rem"), ("2", "0.5rem"),
        ("2.5", "0.625rem"), ("3", "0.75rem"), ("3.5", "0.875rem"), ("4", "1rem"), ("5", "1.25rem"), ("6", "1.5rem"),
        ("7", "1.75rem"), ("8", "2rem"), ("9", "2.25rem"), ("10", "2.5rem"), ("11", "2.75rem"), ("12", "3rem"),
        ("14", "3.5rem"), ("16", "4rem"), ("20", "5rem"), ("24", "6rem"), ("28", "7rem"), ("32", "8rem"),
        ("36", "9rem"), ("40", "10rem"), ("44", "11rem"), ("48", "12rem"), ("52", "13rem"), ("56", "14rem"),
        ("60", "15rem"), ("64", "16rem"), ("72", "18rem"), ("80", "20rem"), ("96", "24rem"),
    ];
    for (key, value) in spacing {
        out.push((format!("spacing.{key}"), value.to_string()));
    }
    let colors = [
        ("inherit", "inherit"), ("current", "currentColor"), ("transparent", "transparent"), ("black", "#000000"),
        ("white", "#ffffff"), ("slate-500", "#64748b"), ("gray-50", "#f9fafb"), ("gray-100", "#f3f4f6"),
        ("gray-200", "#e5e7eb"), ("gray-300", "#d1d5db"), ("gray-400", "#9ca3af"), ("gray-500", "#6b7280"),
        ("gray-600", "#4b5563"), ("gray-700", "#374151"), ("gray-800", "#1f2937"), ("gray-900", "#111827"),
        ("red-50", "#fef2f2"), ("red-100", "#fee2e2"), ("red-200", "#fecaca"), ("red-300", "#fca5a5"),
        ("red-400", "#f87171"), ("red-500", "#ef4444"), ("red-600", "#dc2626"), ("red-700", "#b91c1c"),
        ("red-800", "#991b1b"), ("red-900", "#7f1d1d"), ("orange-500", "#f97316"), ("amber-500", "#f59e0b"),
        ("yellow-500", "#eab308"), ("lime-500", "#84cc16"), ("green-500", "#22c55e"), ("emerald-500", "#10b981"),
        ("teal-500", "#14b8a6"), ("cyan-500", "#06b6d4"), ("sky-500", "#0ea5e9"), ("blue-50", "#eff6ff"),
        ("blue-100", "#dbeafe"), ("blue-200", "#bfdbfe"), ("blue-300", "#93c5fd"), ("blue-400", "#60a5fa"),
        ("blue-500", "#3b82f6"), ("blue-600", "#2563eb"), ("blue-700", "#1d4ed8"), ("blue-800", "#1e40af"),
        ("blue-900", "#1e3a8a"), ("indigo-500", "#6366f1"), ("violet-500", "#8b5cf6"), ("purple-500", "#a855f7"),
        ("fuchsia-500", "#d946ef"), ("pink-500", "#ec4899"), ("rose-500", "#f43f5e"),
    ];
    for (key, value) in colors {
        out.push((format!("colors.{key}"), value.to_string()));
    }
    let radius = [
        ("rounded.none", "0px"), ("rounded.sm", "0.125rem"), ("rounded", "0.25rem"), ("rounded.md", "0.375rem"),
        ("rounded.lg", "0.5rem"), ("rounded.xl", "0.75rem"), ("rounded.2xl", "1rem"), ("rounded.3xl", "1.5rem"),
        ("rounded.full", "9999px"),
    ];
    for (key, value) in radius {
        out.push((key.to_string(), value.to_string()));
    }
    let font_sizes = [
        ("font-size.xs", "0.75rem"), ("font-size.sm", "0.875rem"), ("font-size.base", "1rem"),
        ("font-size.lg", "1.125rem"), ("font-size.xl", "1.25rem"), ("font-size.2xl", "1.5rem"),
        ("font-size.3xl", "1.875rem"), ("font-size.4xl", "2.25rem"), ("font-size.5xl", "3rem"),
        ("font-size.6xl", "3.75rem"),
    ];
    for (key, value) in font_sizes {
        out.push((key.to_string(), value.to_string()));
    }
    let font_weights = [
        ("font-weight.thin", "100"), ("font-weight.extralight", "200"), ("font-weight.light", "300"),
        ("font-weight.normal", "400"), ("font-weight.medium", "500"), ("font-weight.semibold", "600"),
        ("font-weight.bold", "700"), ("font-weight.extrabold", "800"), ("font-weight.black", "900"),
    ];
    for (key, value) in font_weights {
        out.push((key.to_string(), value.to_string()));
    }
    let line_heights = [
        ("line-height.none", "1"), ("line-height.tight", "1.25"), ("line-height.snug", "1.375"),
        ("line-height.normal", "1.5"), ("line-height.relaxed", "1.625"), ("line-height.loose", "2"),
    ];
    for (key, value) in line_heights {
        out.push((key.to_string(), value.to_string()));
    }
    let letter_spacings = [
        ("letter-spacing.tighter", "-0.05em"), ("letter-spacing.tight", "-0.025em"), ("letter-spacing.normal", "0em"),
        ("letter-spacing.wide", "0.025em"), ("letter-spacing.wider", "0.05em"), ("letter-spacing.widest", "0.1em"),
    ];
    for (key, value) in letter_spacings {
        out.push((key.to_string(), value.to_string()));
    }
    let screens = [("sm", "640px"), ("md", "768px"), ("lg", "1024px"), ("xl", "1280px"), ("2xl", "1536px")];
    for (key, value) in screens {
        out.push((format!("screens.{key}"), value.to_string()));
    }
    out
}

fn split_variants(token: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut bracket = 0i32;
    let bytes = token.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'[' => bracket += 1,
            b']' => bracket -= 1,
            b':' if bracket == 0 => {
                parts.push(&token[start..index]);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    parts.push(&token[start..]);
    parts
}

fn variant_condition(variant: &str, theme: &Theme) -> Option<ConditionTree> {
    let pseudo = match variant {
        "hover" => Some(":hover"),
        "focus" => Some(":focus"),
        "focus-visible" => Some(":focus-visible"),
        "focus-within" => Some(":focus-within"),
        "active" => Some(":active"),
        "disabled" => Some(":disabled"),
        "checked" => Some(":checked"),
        "visited" => Some(":visited"),
        "first" => Some(":first-child"),
        "last" => Some(":last-child"),
        "odd" => Some(":nth-child(odd)"),
        "even" => Some(":nth-child(even)"),
        "empty" => Some(":empty"),
        "target" => Some(":target"),
        "before" => Some("::before"),
        "after" => Some("::after"),
        "placeholder" => Some("::placeholder"),
        _ => None,
    };
    if let Some(transform) = pseudo {
        return Some(ConditionTree::Selector(SelectorCondition { transform: transform.to_string() }));
    }
    match variant {
        "dark" => Some(ConditionTree::AtRule(AtRuleCondition { name: "media".to_string(), query: "(prefers-color-scheme: dark)".to_string() })),
        "motion-safe" => Some(ConditionTree::AtRule(AtRuleCondition { name: "media".to_string(), query: "(prefers-reduced-motion: no-preference)".to_string() })),
        "motion-reduce" => Some(ConditionTree::AtRule(AtRuleCondition { name: "media".to_string(), query: "(prefers-reduced-motion: reduce)".to_string() })),
        "print" => Some(ConditionTree::AtRule(AtRuleCondition { name: "media".to_string(), query: "print".to_string() })),
        other => {
            let width = theme.get(&format!("screens.{other}"))?;
            Some(ConditionTree::AtRule(AtRuleCondition { name: "media".to_string(), query: format!("(min-width: {width})") }))
        }
    }
}

fn compile_token(token: &str, theme: &Theme) -> Result<(ConditionTree, Vec<Declaration>), String> {
    let segments = split_variants(token);
    let utility = *segments.last().unwrap_or(&"");
    let mut conditions = Vec::new();
    for &variant in &segments[..segments.len().saturating_sub(1)] {
        if variant == "group-hover" || variant == "peer-hover" {
            return Err(format!("unsupported variant '{variant}' for '{token}'"));
        }
        match variant_condition(variant, theme) {
            Some(condition) => conditions.push(condition),
            None => return Err(format!("unknown variant '{variant}' in '{token}'")),
        }
    }
    let condition = match conditions.len() {
        0 => ConditionTree::None,
        1 => conditions.remove(0),
        _ => ConditionTree::Compound(conditions),
    };
    let mut important = false;
    let mut body = utility;
    if let Some(rest) = body.strip_prefix('!') {
        important = true;
        body = rest;
    }
    let declarations = resolve_utility(body, theme, important)?;
    Ok((condition, declarations))
}

fn value_css(property: &str, value: &str) -> CssValue {
    if property.ends_with("color") || property == "fill" || property == "stroke" {
        return CssValue::Color(ColorValue { css: value.to_string() });
    }
    if value.starts_with('#') || value.starts_with("rgb") || value.starts_with("hsl") {
        return CssValue::Color(ColorValue { css: value.to_string() });
    }
    let length_like = value == "0"
        || value.starts_with("calc(")
        || value.starts_with("clamp(")
        || value.starts_with("var(")
        || value.starts_with('-')
        || value.starts_with('.')
        || value.chars().next().is_some_and(|ch| ch.is_ascii_digit());
    if length_like {
        CssValue::Length(LengthValue { css: value.to_string() })
    }
    else {
        CssValue::Keyword(value.to_string())
    }
}

fn decl(property: &str, value: &str, important: bool) -> Declaration {
    Declaration { property: property.to_string(), value: value_css(property, value), important }
}

fn spacing_value(token: &str, theme: &Theme) -> Option<String> {
    let (negative, name) = match token.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, token),
    };
    let raw = theme.spacing(name).or_else(|| match name {
        "auto" => Some("auto".to_string()),
        _ => None,
    })?;
    if !negative {
        return Some(raw);
    }
    if let Some(rest) = raw.strip_prefix('-') {
        return Some(rest.to_string());
    }
    if raw == "0" || raw == "0px" {
        return Some(raw);
    }
    Some(format!("-{raw}"))
}

fn resolve_utility(body: &str, theme: &Theme, important: bool) -> Result<Vec<Declaration>, String> {
    if let Some(inner) = body.strip_prefix('-') {
        let mut declarations = resolve_utility(inner, theme, important)?;
        for declaration in &mut declarations {
            let css = declaration.value.css().to_string();
            if css != "0" && !css.starts_with('-') && !css.starts_with("var(") {
                let negative = format!("-{css}");
                declaration.value = value_css(&declaration.property, &negative);
            }
        }
        return Ok(declarations);
    }
    // 关键字工具类
    let keyword: Option<(&str, &str)> = match body {
        "flex" => Some(("display", "flex")),
        "inline-flex" => Some(("display", "inline-flex")),
        "grid" => Some(("display", "grid")),
        "inline-grid" => Some(("display", "inline-grid")),
        "block" => Some(("display", "block")),
        "inline-block" => Some(("display", "inline-block")),
        "inline" => Some(("display", "inline")),
        "hidden" => Some(("display", "none")),
        "contents" => Some(("display", "contents")),
        "table" => Some(("display", "table")),
        "flex-row" => Some(("flex-direction", "row")),
        "flex-row-reverse" => Some(("flex-direction", "row-reverse")),
        "flex-col" => Some(("flex-direction", "column")),
        "flex-col-reverse" => Some(("flex-direction", "column-reverse")),
        "flex-wrap" => Some(("flex-wrap", "wrap")),
        "flex-wrap-reverse" => Some(("flex-wrap", "wrap-reverse")),
        "flex-nowrap" => Some(("flex-wrap", "nowrap")),
        "flex-1" => Some(("flex", "1 1 0%")),
        "flex-auto" => Some(("flex", "1 1 auto")),
        "flex-initial" => Some(("flex", "0 1 auto")),
        "flex-none" => Some(("flex", "none")),
        "grow" => Some(("flex-grow", "1")),
        "grow-0" => Some(("flex-grow", "0")),
        "shrink" => Some(("flex-shrink", "1")),
        "shrink-0" => Some(("flex-shrink", "0")),
        "items-start" => Some(("align-items", "flex-start")),
        "items-end" => Some(("align-items", "flex-end")),
        "items-center" => Some(("align-items", "center")),
        "items-baseline" => Some(("align-items", "baseline")),
        "items-stretch" => Some(("align-items", "stretch")),
        "justify-start" => Some(("justify-content", "flex-start")),
        "justify-end" => Some(("justify-content", "flex-end")),
        "justify-center" => Some(("justify-content", "center")),
        "justify-between" => Some(("justify-content", "space-between")),
        "justify-around" => Some(("justify-content", "space-around")),
        "justify-evenly" => Some(("justify-content", "space-evenly")),
        "content-start" => Some(("align-content", "flex-start")),
        "content-end" => Some(("align-content", "flex-end")),
        "content-center" => Some(("align-content", "center")),
        "content-between" => Some(("align-content", "space-between")),
        "content-around" => Some(("align-content", "space-around")),
        "self-auto" => Some(("align-self", "auto")),
        "self-start" => Some(("align-self", "flex-start")),
        "self-end" => Some(("align-self", "flex-end")),
        "self-center" => Some(("align-self", "center")),
        "self-stretch" => Some(("align-self", "stretch")),
        "relative" => Some(("position", "relative")),
        "absolute" => Some(("position", "absolute")),
        "fixed" => Some(("position", "fixed")),
        "sticky" => Some(("position", "sticky")),
        "static" => Some(("position", "static")),
        "overflow-hidden" => Some(("overflow", "hidden")),
        "overflow-auto" => Some(("overflow", "auto")),
        "overflow-clip" => Some(("overflow", "clip")),
        "overflow-visible" => Some(("overflow", "visible")),
        "overflow-x-auto" => Some(("overflow-x", "auto")),
        "overflow-x-hidden" => Some(("overflow-x", "hidden")),
        "overflow-y-auto" => Some(("overflow-y", "auto")),
        "overflow-y-hidden" => Some(("overflow-y", "hidden")),
        "italic" => Some(("font-style", "italic")),
        "not-italic" => Some(("font-style", "normal")),
        "underline" => Some(("text-decoration-line", "underline")),
        "no-underline" => Some(("text-decoration-line", "none")),
        "line-through" => Some(("text-decoration-line", "line-through")),
        "uppercase" => Some(("text-transform", "uppercase")),
        "lowercase" => Some(("text-transform", "lowercase")),
        "capitalize" => Some(("text-transform", "capitalize")),
        "normal-case" => Some(("text-transform", "none")),
        "text-left" => Some(("text-align", "left")),
        "text-center" => Some(("text-align", "center")),
        "text-right" => Some(("text-align", "right")),
        "text-justify" => Some(("text-align", "justify")),
        "text-start" => Some(("text-align", "start")),
        "text-end" => Some(("text-align", "end")),
        "whitespace-normal" => Some(("white-space", "normal")),
        "whitespace-nowrap" => Some(("white-space", "nowrap")),
        "whitespace-pre" => Some(("white-space", "pre")),
        "whitespace-pre-line" => Some(("white-space", "pre-line")),
        "whitespace-pre-wrap" => Some(("white-space", "pre-wrap")),
        "truncate" => Some(("text-overflow", "ellipsis")),
        "break-words" => Some(("overflow-wrap", "break-word")),
        "box-border" => Some(("box-sizing", "border-box")),
        "box-content" => Some(("box-sizing", "content-box")),
        "pointer-events-none" => Some(("pointer-events", "none")),
        "pointer-events-auto" => Some(("pointer-events", "auto")),
        "select-none" => Some(("user-select", "none")),
        "select-text" => Some(("user-select", "text")),
        "select-all" => Some(("user-select", "all")),
        "cursor-pointer" => Some(("cursor", "pointer")),
        "cursor-default" => Some(("cursor", "default")),
        "cursor-not-allowed" => Some(("cursor", "not-allowed")),
        "cursor-auto" => Some(("cursor", "auto")),
        "cursor-move" => Some(("cursor", "move")),
        "cursor-text" => Some(("cursor", "text")),
        "border-solid" => Some(("border-style", "solid")),
        "border-dashed" => Some(("border-style", "dashed")),
        "border-dotted" => Some(("border-style", "dotted")),
        "border-double" => Some(("border-style", "double")),
        "border-none" => Some(("border-style", "none")),
        "border-collapse" => Some(("border-collapse", "collapse")),
        "border-separate" => Some(("border-collapse", "separate")),
        "transition" => Some(("transition-property", "color, background-color, border-color, text-decoration-color, fill, stroke, opacity, box-shadow, transform, filter, backdrop-filter")),
        "transition-all" => Some(("transition-property", "all")),
        "transition-colors" => Some(("transition-property", "color, background-color, border-color, text-decoration-color, fill, stroke")),
        "transition-opacity" => Some(("transition-property", "opacity")),
        "transition-transform" => Some(("transition-property", "transform")),
        "transition-none" => Some(("transition-property", "none")),
        "ease-linear" => Some(("transition-timing-function", "linear")),
        "ease-in" => Some(("transition-timing-function", "cubic-bezier(0.4, 0, 1, 1)")),
        "ease-out" => Some(("transition-timing-function", "cubic-bezier(0, 0, 0.2, 1)")),
        "ease-in-out" => Some(("transition-timing-function", "cubic-bezier(0.4, 0, 0.2, 1)")),
        _ => None,
    };
    if let Some((property, value)) = keyword {
        return Ok(vec![decl(property, value, important)]);
    }
    if body == "sr-only" {
        return Ok(vec![
            decl("position", "absolute", important),
            decl("width", "1px", important),
            decl("height", "1px", important),
            decl("overflow", "hidden", important),
            decl("clip", "rect(0, 0, 0, 0)", important),
            decl("white-space", "nowrap", important),
        ]);
    }
    if body == "border" {
        return Ok(vec![decl("border-width", "1px", important), decl("border-style", "solid", important)]);
    }
    if body == "shadow" {
        return Ok(vec![decl("box-shadow", "0 1px 3px 0 rgb(0 0 0 / 0.1), 0 1px 2px -1px rgb(0 0 0 / 0.1)", important)]);
    }
    if let Some(value) = body.strip_prefix("shadow-") {
        let shadow = match value {
            "none" => Some("0 0 #0000"),
            "sm" => Some("0 1px 2px 0 rgb(0 0 0 / 0.05)"),
            "md" => Some("0 4px 6px -1px rgb(0 0 0 / 0.1), 0 2px 4px -2px rgb(0 0 0 / 0.1)"),
            "lg" => Some("0 10px 15px -3px rgb(0 0 0 / 0.1), 0 4px 6px -4px rgb(0 0 0 / 0.1)"),
            "xl" => Some("0 20px 25px -5px rgb(0 0 0 / 0.1), 0 8px 10px -6px rgb(0 0 0 / 0.1)"),
            "2xl" => Some("0 25px 50px -12px rgb(0 0 0 / 0.25)"),
            "inner" => Some("inset 0 2px 4px 0 rgb(0 0 0 / 0.05)"),
            _ => None,
        };
        if let Some(shadow) = shadow {
            return Ok(vec![decl("box-shadow", shadow, important)]);
        }
    }
    if let Some(rest) = body.strip_prefix("rounded") {
        let key = if rest.is_empty() { "rounded".to_string() } else { format!("rounded.{}", rest.trim_start_matches('-')) };
        if let Some(value) = theme.get(&key) {
            return Ok(vec![decl("border-radius", value, important)]);
        }
        if rest.is_empty() {
            return Ok(vec![decl("border-radius", "0.25rem", important)]);
        }
    }
    if let Some(rest) = body.strip_prefix("rounded-") {
        let (side, radius_token) = match rest.split_once('-') {
            Some((candidate, token)) if matches!(candidate, "t" | "r" | "b" | "l" | "tl" | "tr" | "br" | "bl") && !token.is_empty() && !token.chars().next().is_some_and(|c| c.is_ascii_digit()) => (Some(candidate), token),
            _ => (None, rest),
        };
        let key = if radius_token.is_empty() { "rounded".to_string() } else { format!("rounded.{radius_token}") };
        let value = theme.get(&key).or_else(|| if radius_token == "full" { Some("9999px") } else { None }).or_else(|| {
            if radius_token.starts_with('[') { arbitrary_value(radius_token).as_deref().map(|_| "0").map(|_| "") } else { None }
        });
        let value = if value == Some("") { arbitrary_value(radius_token) } else { value.map(str::to_string) };
        if let Some(value) = value {
            let property = match side {
                Some("t") => "border-top-left-radius", Some("r") => "border-top-right-radius", Some("b") => "border-bottom-right-radius",
                Some("l") => "border-bottom-left-radius", Some("tl") => "border-top-left-radius", Some("tr") => "border-top-right-radius",
                Some("br") => "border-bottom-right-radius", Some("bl") => "border-bottom-left-radius", _ => "border-radius",
            };
            return Ok(vec![decl(property, &value, important)]);
        }
    }
    // 间距 / 尺寸前缀工具类
    for (prefix, properties) in [
        ("p", &["padding"][..]),
        ("px", &["padding-left", "padding-right"][..]),
        ("py", &["padding-top", "padding-bottom"][..]),
        ("pt", &["padding-top"][..]),
        ("pr", &["padding-right"][..]),
        ("pb", &["padding-bottom"][..]),
        ("pl", &["padding-left"][..]),
        ("ps", &["padding-inline-start"][..]),
        ("pe", &["padding-inline-end"][..]),
        ("m", &["margin"][..]),
        ("mx", &["margin-left", "margin-right"][..]),
        ("my", &["margin-top", "margin-bottom"][..]),
        ("mt", &["margin-top"][..]),
        ("mr", &["margin-right"][..]),
        ("mb", &["margin-bottom"][..]),
        ("ml", &["margin-left"][..]),
        ("ms", &["margin-inline-start"][..]),
        ("me", &["margin-inline-end"][..]),
        ("gap", &["gap"][..]),
        ("gap-x", &["column-gap"][..]),
        ("gap-y", &["row-gap"][..]),
        ("w", &["width"][..]),
        ("h", &["height"][..]),
        ("min-w", &["min-width"][..]),
        ("min-h", &["min-height"][..]),
        ("max-w", &["max-width"][..]),
        ("max-h", &["max-height"][..]),
        ("top", &["top"][..]),
        ("right", &["right"][..]),
        ("bottom", &["bottom"][..]),
        ("left", &["left"][..]),
        ("inset", &["inset"][..]),
    ] {
        let Some(rest) = body.strip_prefix(prefix).and_then(|rest| rest.strip_prefix('-')) else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        let value = if matches!(prefix, "w" | "h" | "min-w" | "min-h" | "max-w" | "max-h") {
            match rest {
                "full" => Some("100%".to_string()),
                "screen" => Some(if prefix.ends_with('w') || prefix == "max-w" { "100vw".to_string() } else { "100vh".to_string() }),
                "auto" => Some("auto".to_string()),
                "fit" => Some("fit-content".to_string()),
                "min" => Some("min-content".to_string()),
                "max" => Some("max-content".to_string()),
                other => theme.size(other),
            }
        }
        else {
            spacing_value(rest, theme).or_else(|| if rest == "auto" { Some("auto".to_string()) } else { None })
        };
        if let Some(value) = value {
            return Ok(properties.iter().map(|property| decl(property, &value, important)).collect());
        }
    }
    // 颜色工具类
    for (prefix, property) in [
        ("bg", "background-color"),
        ("text", "color"),
        ("border", "border-color"),
        ("fill", "fill"),
        ("stroke", "stroke"),
    ] {
        if let Some(rest) = body.strip_prefix(prefix).and_then(|rest| rest.strip_prefix('-')) {
            if prefix == "text" {
                if let Some(size) = theme.get(&format!("font-size.{rest}")) {
                    return Ok(vec![decl("font-size", size, important)]);
                }
                if let Some(shadow) = arbitrary_value(rest) {
                    return Ok(vec![decl("color", &shadow, important)]);
                }
            }
            if prefix == "border" {
                if let Some(width) = match rest {
                    "0" => Some("0px"),
                    "2" => Some("2px"),
                    "4" => Some("4px"),
                    "8" => Some("8px"),
                    _ => None,
                } {
                    return Ok(vec![decl("border-width", width, important)]);
                }
            }
            if let Some(color) = theme.color(rest) {
                return Ok(vec![decl(property, &color, important)]);
            }
        }
    }
    // 字体粗细、行高、字距、冒暗度、层级、时长、列数等
    if let Some(rest) = body.strip_prefix("font-") {
        if let Some(weight) = theme.get(&format!("font-weight.{rest}")) {
            return Ok(vec![decl("font-weight", weight, important)]);
        }
        if rest == "sans" || rest == "serif" || rest == "mono" {
            return Ok(vec![decl("font-family", "var(--vmz-font-sans)", important)]);
        }
    }
    if let Some(rest) = body.strip_prefix("leading-") {
        if let Some(value) = theme.get(&format!("line-height.{rest}")) {
            return Ok(vec![decl("line-height", value, important)]);
        }
        if let Some(arbitrary) = arbitrary_value(rest) {
            return Ok(vec![decl("line-height", &arbitrary, important)]);
        }
        if let Some((number, unit)) = rest.split_once('/') {
            let _ = number;
            if let Some(value) = theme.size(unit) {
                return Ok(vec![decl("line-height", &value, important)]);
            }
        }
    }
    if let Some(rest) = body.strip_prefix("tracking-") {
        if let Some(value) = theme.get(&format!("letter-spacing.{rest}")) {
            return Ok(vec![decl("letter-spacing", value, important)]);
        }
    }
    if let Some(rest) = body.strip_prefix("opacity-") {
        if let Ok(number) = rest.parse::<f64>() {
            return Ok(vec![decl("opacity", &trim_number(number / 100.0), important)]);
        }
    }
    if let Some(rest) = body.strip_prefix("z-") {
        if rest == "auto" || rest.parse::<i64>().is_ok() {
            return Ok(vec![decl("z-index", rest, important)]);
        }
    }
    if let Some(rest) = body.strip_prefix("duration-") {
        if rest.chars().all(|ch| ch.is_ascii_digit()) {
            return Ok(vec![decl("transition-duration", &format!("{rest}ms"), important)]);
        }
    }
    if let Some(rest) = body.strip_prefix("grid-cols-") {
        if rest == "none" {
            return Ok(vec![decl("grid-template-columns", "none", important)]);
        }
        if let Ok(count) = rest.parse::<u32>() {
            return Ok(vec![decl("grid-template-columns", &format!("repeat({count}, minmax(0, 1fr))"), important)]);
        }
    }
    if let Some(rest) = body.strip_prefix("col-span-") {
        if let Ok(count) = rest.parse::<u32>() {
            return Ok(vec![decl("grid-column", &format!("span {count} / span {count}"), important)]);
        }
        if rest == "full" {
            return Ok(vec![decl("grid-column", "1 / -1", important)]);
        }
    }
    if let Some(rest) = body.strip_prefix("row-span-") {
        if let Ok(count) = rest.parse::<u32>() {
            return Ok(vec![decl("grid-row", &format!("span {count} / span {count}"), important)]);
        }
        if rest == "full" {
            return Ok(vec![decl("grid-row", "1 / -1", important)]);
        }
    }
    Err(format!("unknown utility '{body}'"))
}

/// 转义候选键为 CSS 类名（不含前导 `.`）。
pub fn escape_class_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for (index, ch) in raw.chars().enumerate() {
        let safe = matches!(ch, 'a'..='z' | 'A'..='Z' | '_' | '-') || (ch.is_ascii_digit() && index > 0);
        if safe {
            out.push(ch);
        }
        else {
            out.push('\\');
            out.push(ch);
        }
    }
    out
}

/// 将规范模块序列化为 CSS 文本（每条规则一行）。
pub fn serialize_module(module: &CanonicalStyleModule) -> String {
    module.rules.iter().map(serialize_rule).collect::<Vec<_>>().join("\n")
}

/// 将单条规范规则序列化为 CSS 文本。
pub fn serialize_rule(rule: &CanonicalRule) -> String {
    let class = escape_class_name(&rule.candidate_key);
    let base_selector = format!(".{class}");
    let body = format_declarations(&rule.declarations);
    emit_under_conditions(&rule.conditions, &base_selector, &body)
}

fn format_declarations(declarations: &[Declaration]) -> String {
    declarations
        .iter()
        .map(|decl| {
            let value = decl.value.css();
            if decl.important {
                format!("{}:{}!important", decl.property, value)
            }
            else {
                format!("{}:{}", decl.property, value)
            }
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn emit_under_conditions(conditions: &ConditionTree, selector: &str, body: &str) -> String {
    match conditions {
        ConditionTree::None => format!("{selector}{{{body}}}"),
        ConditionTree::Selector(sel) => {
            let next = apply_selector_transform(selector, sel);
            format!("{next}{{{body}}}")
        }
        ConditionTree::AtRule(at) => {
            let inner = format!("{selector}{{{body}}}");
            wrap_at_rule(at, &inner)
        }
        ConditionTree::Compound(parts) => {
            let mut selector = selector.to_string();
            let mut at_rules: Vec<&AtRuleCondition> = Vec::new();
            flatten_conditions(parts, &mut selector, &mut at_rules);
            let mut css = format!("{selector}{{{body}}}");
            for at in at_rules.iter().rev() {
                css = wrap_at_rule(at, &css);
            }
            css
        }
    }
}

fn flatten_conditions<'a>(parts: &'a [ConditionTree], selector: &mut String, at_rules: &mut Vec<&'a AtRuleCondition>) {
    for part in parts {
        match part {
            ConditionTree::None => {}
            ConditionTree::Selector(sel) => {
                *selector = apply_selector_transform(selector, sel);
            }
            ConditionTree::AtRule(at) => at_rules.push(at),
            ConditionTree::Compound(inner) => flatten_conditions(inner, selector, at_rules),
        }
    }
}

fn apply_selector_transform(selector: &str, sel: &SelectorCondition) -> String {
    if sel.transform.contains('&') {
        sel.transform.replace('&', selector)
    }
    else {
        format!("{selector}{}", sel.transform)
    }
}

fn wrap_at_rule(at: &AtRuleCondition, inner: &str) -> String {
    if at.query.is_empty() {
        format!("@{}{{{inner}}}", at.name)
    }
    else {
        format!("@{} {}{{{inner}}}", at.name, at.query)
    }
}

/// 一条位于样式表注释与字符串之外的 `@tailwind` 指令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtTailwindSite {
    /// 指令起始 `@` 的字节偏移。
    pub start: usize,
    /// 指令结束（含 `{ ... }` 块或分号）后的字节偏移。
    pub end: usize,
    /// 指令拥有块时，花括号内部的字节范围。
    pub body: Option<(usize, usize)>,
}

/// 扫描样式表得到的 `@tailwind` 指令集合。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AtTailwindScan {
    /// 按源码顺序排列的有效指令。
    pub sites: Vec<AtTailwindSite>,
    /// 未闭合块对应的 `(marker_start, open_brace)`。
    pub unbalanced: Option<(usize, usize)>,
}

/// `@apply` 指令中的一个工具类 token 及其字节偏移。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyToken {
    /// 工具类文本（如 `px-4`）。
    pub token: String,
    /// 相对被扫描块的起始字节偏移。
    pub start: usize,
    /// 相对被扫描块的结束字节偏移。
    pub end: usize,
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' || byte >= 0x80
}

fn skip_quoted(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index = (index + 2).min(bytes.len());
            continue;
        }
        if bytes[index] == quote {
            return index + 1;
        }
        index += 1;
    }
    bytes.len()
}

fn skip_block_comment(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 2;
    while index + 1 < bytes.len() {
        if bytes[index] == b'*' && bytes[index + 1] == b'/' {
            return index + 2;
        }
        index += 1;
    }
    bytes.len()
}

fn skip_line_comment(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 2;
    while index < bytes.len() && bytes[index] != b'\n' {
        index += 1;
    }
    index
}

fn find_matching_brace(source: &str, open_index: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    if bytes.get(open_index) != Some(&b'{') {
        return None;
    }
    let mut depth = 0i32;
    let mut parens = 0usize;
    let mut brackets = 0usize;
    let mut index = open_index;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index = skip_block_comment(bytes, index);
            continue;
        }
        if byte == b'/'
            && bytes.get(index + 1) == Some(&b'/')
            && parens == 0
            && brackets == 0
        {
            index = skip_line_comment(bytes, index);
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            index = skip_quoted(bytes, index);
            continue;
        }
        match byte {
            b'(' => parens += 1,
            b')' => parens = parens.saturating_sub(1),
            b'[' => brackets += 1,
            b']' => brackets = brackets.saturating_sub(1),
            b'{' if parens == 0 && brackets == 0 => depth += 1,
            b'}' if parens == 0 && brackets == 0 => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// 扫描 `@tailwind` 指令，跳过注释、引号字符串以及标识符相邻的近似写法
/// （如 `@tailwindcss`、`foo@tailwind`）。
pub fn scan_at_tailwind(source: &str) -> AtTailwindScan {
    let bytes = source.as_bytes();
    let mut out = AtTailwindScan::default();
    let mut index = 0usize;
    let mut parens = 0usize;
    let mut brackets = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index = skip_block_comment(bytes, index);
            continue;
        }
        if byte == b'/'
            && bytes.get(index + 1) == Some(&b'/')
            && parens == 0
            && brackets == 0
        {
            index = skip_line_comment(bytes, index);
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            index = skip_quoted(bytes, index);
            continue;
        }
        match byte {
            b'(' => {
                parens += 1;
                index += 1;
                continue;
            }
            b')' => {
                parens = parens.saturating_sub(1);
                index += 1;
                continue;
            }
            b'[' => {
                brackets += 1;
                index += 1;
                continue;
            }
            b']' => {
                brackets = brackets.saturating_sub(1);
                index += 1;
                continue;
            }
            _ => {}
        }
        if byte == b'@' && source[index..].starts_with("@tailwind") {
            let after = index + "@tailwind".len();
            let prev_ok = index == 0
                || (!is_ident_byte(bytes[index - 1]) && bytes[index - 1] != b'@');
            let next_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
            if prev_ok && next_ok {
                let mut cursor = after;
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if cursor < bytes.len() && bytes[cursor] == b'{' {
                    match find_matching_brace(source, cursor) {
                        Some(close) => {
                            out.sites.push(AtTailwindSite {
                                start: index,
                                end: close + 1,
                                body: Some((cursor + 1, close)),
                            });
                            index = close + 1;
                            continue;
                        }
                        None => {
                            out.unbalanced = Some((index, cursor));
                            break;
                        }
                    }
                }
                if cursor < bytes.len() && bytes[cursor] == b';' {
                    out.sites.push(AtTailwindSite {
                        start: index,
                        end: cursor + 1,
                        body: None,
                    });
                    index = cursor + 1;
                    continue;
                }
                let mut end = cursor;
                while end < bytes.len() && bytes[end] != b';' && bytes[end] != b'\n' {
                    end += 1;
                }
                let end = if end < bytes.len() && bytes[end] == b';' { end + 1 } else { after };
                out.sites.push(AtTailwindSite { start: index, end, body: None });
                index = end;
                continue;
            }
            index = after;
            continue;
        }
        index += 1;
    }
    out
}

/// 移除样式表中的全部 `@tailwind` 指令（含块体），保留其余内容与偏移后的顺序。
pub fn strip_at_tailwind(source: &str) -> String {
    let scan = scan_at_tailwind(source);
    if scan.sites.is_empty() {
        return source.to_string();
    }
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0usize;
    for site in scan.sites {
        if site.start < cursor || site.start > source.len() || site.end > source.len() {
            continue;
        }
        out.push_str(&source[cursor..site.start]);
        cursor = site.end;
    }
    out.push_str(&source[cursor..]);
    out
}

fn push_apply_tokens(chunk: &str, base: usize, out: &mut Vec<ApplyToken>) {
    let bytes = chunk.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index = skip_block_comment(bytes, index);
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            index = skip_line_comment(bytes, index);
            continue;
        }
        let start = index;
        let mut parens = 0usize;
        let mut brackets = 0usize;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
                break;
            }
            if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
                break;
            }
            if byte == b'"' || byte == b'\'' {
                index = skip_quoted(bytes, index);
                continue;
            }
            if byte.is_ascii_whitespace() && parens == 0 && brackets == 0 {
                break;
            }
            match byte {
                b'(' => parens += 1,
                b')' => parens = parens.saturating_sub(1),
                b'[' => brackets += 1,
                b']' => brackets = brackets.saturating_sub(1),
                _ => {}
            }
            index += 1;
        }
        if index > start {
            out.push(ApplyToken {
                token: chunk[start..index].to_string(),
                start: base + start,
                end: base + index,
            });
        }
    }
}

/// 扫描 `@apply` 指令中的工具类 token 及字节偏移，跳过注释与引号字符串。
pub fn scan_apply_tokens(block: &str) -> Vec<ApplyToken> {
    let bytes = block.as_bytes();
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index = skip_block_comment(bytes, index);
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            index = skip_line_comment(bytes, index);
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            index = skip_quoted(bytes, index);
            continue;
        }
        if byte == b'@' && block[index..].starts_with("@apply") {
            let after = index + "@apply".len();
            let prev_ok = index == 0
                || (!is_ident_byte(bytes[index - 1]) && bytes[index - 1] != b'@');
            let next_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
            if prev_ok && next_ok {
                let mut end = after;
                let mut parens = 0usize;
                let mut brackets = 0usize;
                while end < bytes.len() {
                    let current = bytes[end];
                    if current == b'/' && bytes.get(end + 1) == Some(&b'*') {
                        end = skip_block_comment(bytes, end);
                        continue;
                    }
                    if current == b'/' && bytes.get(end + 1) == Some(&b'/') {
                        end = skip_line_comment(bytes, end);
                        continue;
                    }
                    if current == b'"' || current == b'\'' {
                        end = skip_quoted(bytes, end);
                        continue;
                    }
                    match current {
                        b'(' => parens += 1,
                        b')' => parens = parens.saturating_sub(1),
                        b'[' => brackets += 1,
                        b']' => brackets = brackets.saturating_sub(1),
                        b';' | b'}' if parens == 0 && brackets == 0 => break,
                        _ => {}
                    }
                    end += 1;
                }
                push_apply_tokens(&block[after..end], after, &mut out);
                index = if end < bytes.len() && bytes[end] == b';' { end + 1 } else { end };
                continue;
            }
        }
        index += 1;
    }
    out
}

/// 收集一个块内所有 `@apply` 指令的工具类文本。
pub fn apply_tokens_in_block(block: &str) -> Vec<String> {
    scan_apply_tokens(block).into_iter().map(|token| token.token).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_theme_overrides_and_variants() {
        let theme = ThemeInput {
            entries: vec![
                ThemeEntry { key: ThemeKey::from_path(["spacing", "4"]), value: ThemeValue::Length(LengthValue { css: "2rem".into() }) },
                ThemeEntry { key: ThemeKey::from_path(["colors", "action"]), value: ThemeValue::Color(ColorValue { css: "#3366ff".into() }) },
            ],
        };
        let response = Engine::new().compile(CompileRequest {
            candidates: vec![
                CandidateInput::new("px-4", SourceRef::new("a")),
                CandidateInput::new("bg-action", SourceRef::new("a")),
                CandidateInput::new("hover:bg-action", SourceRef::new("a")),
                CandidateInput::new("md:p-4", SourceRef::new("a")),
                CandidateInput::new("bg-nope", SourceRef::new("a")),
            ],
            theme,
            options: EngineOptions::default(),
        });
        assert_eq!(response.diagnostics.len(), 1);
        assert_eq!(response.diagnostics[0].candidate_key.as_deref(), Some("bg-nope"));
        let css = serialize_module(&response.module);
        assert!(css.contains(".px-4{padding-left:2rem;padding-right:2rem}"), "{css}");
        assert!(css.contains(".bg-action{background-color:#3366ff}"), "{css}");
        assert!(css.contains(r".hover\:bg-action:hover{background-color:#3366ff}"), "{css}");
        assert!(css.contains("@media (min-width: 768px){.md\\:p-4{padding:2rem}}"), "{css}");
    }

    #[test]
    fn escapes_variant_and_arbitrary_class_names() {
        assert_eq!(escape_class_name("hover:bg-red-500"), r"hover\:bg-red-500");
        assert_eq!(escape_class_name("p-[1.5rem]"), r"p-\[1\.5rem\]");
    }

    #[test]
    fn scans_at_tailwind_and_apply_outside_comments_and_strings() {
        let style = "/* @tailwind { .c { @apply p-9; } } */\n\
                     .a::before { content: \"@tailwind { @apply p-8; }\"; }\n\
                     @tailwindcss { .x { @apply p-7; } }\n\
                     @tailwind base;\n\
                     @tailwind { .chip { @apply rounded /* note */ px-2; } }\n";
        let scan = scan_at_tailwind(style);
        assert!(scan.unbalanced.is_none());
        assert_eq!(scan.sites.len(), 2, "{scan:?}");
        let (body_start, body_end) = scan.sites[1].body.expect("body");
        assert_eq!(
            apply_tokens_in_block(&style[body_start..body_end]),
            vec!["rounded", "px-2"]
        );
        let stripped = strip_at_tailwind(style);
        assert!(!stripped.contains(".chip"), "{stripped}");
        assert!(!stripped.contains("@tailwind base;"), "{stripped}");
        assert!(stripped.contains("/* @tailwind { .c { @apply p-9; } } */"));
        assert!(stripped.contains("\"@tailwind { @apply p-8; }\""));
        assert!(stripped.contains("@tailwindcss"));
    }

    #[test]
    fn apply_token_offsets_are_relative_to_scanned_block() {
        let block = ".chip { @apply rounded /* note */ px-2; }";
        let tokens = scan_apply_tokens(block);
        assert_eq!(
            tokens.iter().map(|t| t.token.as_str()).collect::<Vec<_>>(),
            vec!["rounded", "px-2"]
        );
        for token in &tokens {
            assert_eq!(&block[token.start..token.end], token.token);
        }
    }

    #[test]
    fn reports_unbalanced_at_tailwind_block() {
        let source = ".a { color: red; }\n@tailwind {\n .x { color: blue; }";
        let scan = scan_at_tailwind(source);
        assert!(scan.sites.is_empty());
        assert_eq!(scan.unbalanced, Some((19, 29)));
    }
}
