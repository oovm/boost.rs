//! 跨语言 `RewriteTheory` manifest 加载（与外部理论清单格式对齐）。

use compiler_optimize::{
    FutamuraProjectionFamily, RewriteEquation, RewritePhase, RewriteRule, RewriteTheory, TermRewrite, parse_pattern, qualified_from_dotted,
};
use compiler_types::{CapabilityTag, Identifier};
use data_text_json::ast::{JsonObject, JsonValueNode};

/// Manifest v1 根对象。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteTheoryManifestV1 {
    /// 片段名。
    pub fragment: String,
    /// 规则列表。
    pub rules: Vec<RewriteTheoryRuleEntryV1>,
    /// 等式列表。
    pub equations: Vec<RewriteTheoryEquationEntryV1>,
    /// 显式结构化项级重写（优先于 rules/equations 中的 pattern 推断）。
    pub term_rewrites: Vec<RewriteTheoryTermRewriteEntryV1>,
}

/// 单条规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteTheoryRuleEntryV1 {
    /// 规则名称。
    pub name: String,
    /// 左侧模式文本。
    pub left: String,
    /// 右侧替换文本。
    pub right: String,
    /// 适用重写阶段名。
    pub phase: String,
    /// 所需能力标签。
    pub capabilities: Vec<String>,
}

/// 单条等式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteTheoryEquationEntryV1 {
    /// 左侧模式文本。
    pub left: String,
    /// 右侧模式文本。
    pub right: String,
    /// 适用重写阶段名。
    pub phase: String,
    /// 所需能力标签。
    pub capabilities: Vec<String>,
}

/// 单条显式结构化重写。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteTheoryTermRewriteEntryV1 {
    /// 重写名称。
    pub name: String,
    /// 左侧结构化项文本。
    pub left: String,
    /// 右侧结构化项文本。
    pub right: String,
    /// 适用重写阶段名。
    pub phase: String,
    /// 所需能力标签。
    pub capabilities: Vec<String>,
}

impl RewriteTheoryManifestV1 {
    /// 从 JSON 文本解析 manifest。
    pub fn from_json(text: &str) -> Result<Self, String> {
        let root = data_text_json::parse(text)?;
        let object = root.as_object().ok_or_else(|| "manifest root must be an object".to_string())?;
        let fragment = required_string(object, "fragment")?;
        let rules = parse_entries(object, "rules", parse_rule)?;
        let equations = parse_entries(object, "equations", parse_equation)?;
        let term_rewrites = parse_entries(object, "term_rewrites", parse_term_rewrite)?;
        Ok(Self { fragment, rules, equations, term_rewrites })
    }

    /// 转为 `RewriteTheory`。
    pub fn to_rewrite_theory(&self) -> RewriteTheory {
        let mut theory = RewriteTheory::default();
        let projection = match self.fragment.as_str() {
            "graphic" | "neural" => vec![FutamuraProjectionFamily::Gpu],
            _ => vec![FutamuraProjectionFamily::Gpu],
        };
        for rule in &self.rules {
            theory.register(RewriteRule {
                name: Identifier::new(&rule.name),
                phase: parse_phase(&rule.phase),
                required_capabilities: rule.capabilities.iter().map(|cap| CapabilityTag::new(cap)).collect(),
                allowed_projection_families: projection.clone(),
            });
            register_manifest_entry(&mut theory, &rule.name, &rule.left, &rule.right, &rule.phase, &rule.capabilities);
        }
        for equation in &self.equations {
            register_manifest_entry(
                &mut theory,
                &format!("equation.{}", equation.left),
                &equation.left,
                &equation.right,
                &equation.phase,
                &equation.capabilities,
            );
        }
        for rewrite in &self.term_rewrites {
            if let Some(term_rewrite) =
                term_rewrite_from_strings(&rewrite.name, &rewrite.left, &rewrite.right, &rewrite.phase, &rewrite.capabilities)
            {
                theory.register_term_rewrite(term_rewrite);
            }
        }
        theory
    }
}

fn register_manifest_entry(theory: &mut RewriteTheory, name: &str, left: &str, right: &str, phase: &str, capabilities: &[String]) {
    if let Some(term_rewrite) = term_rewrite_from_strings(name, left, right, phase, capabilities) {
        theory.register_term_rewrite(term_rewrite);
        return;
    }
    theory.equate(RewriteEquation {
        left: qualified_from_dotted(left),
        right: qualified_from_dotted(right),
        phase: parse_phase(phase),
        required_capabilities: capabilities.iter().map(|cap| cap.as_str().into()).collect(),
    });
}

fn looks_like_term_pattern(value: &str) -> bool {
    value.contains('(') || value.contains('?')
}

fn term_rewrite_from_strings(name: &str, left: &str, right: &str, phase: &str, capabilities: &[String]) -> Option<TermRewrite> {
    if !looks_like_term_pattern(left) && !looks_like_term_pattern(right) {
        return None;
    }
    let left_pattern = parse_pattern(left).ok()?;
    let right_pattern = parse_pattern(right).ok()?;
    Some(
        TermRewrite::new(name, left_pattern, right_pattern, parse_phase(phase))
            .with_capabilities(capabilities.iter().map(|cap| cap.as_str().into()).collect()),
    )
}

fn parse_phase(value: &str) -> RewritePhase {
    match value {
        "local" | "normalize" => RewritePhase::Normalize,
        "algebraic" | "saturate" => RewritePhase::Saturate,
        "cleanup" | "fusion" | "pre-projection" => RewritePhase::PreProjection,
        _ => RewritePhase::Normalize,
    }
}

fn required_string(object: &JsonObject, key: &str) -> Result<String, String> {
    object
        .get(key)
        .and_then(JsonValueNode::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("`{key}` must be a string"))
}

fn string_array(object: &JsonObject, key: &str) -> Result<Vec<String>, String> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(Vec::new()),
        Some(value) => {
            let array = value.as_array().ok_or_else(|| format!("`{key}` must be an array"))?;
            array
                .elements
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| format!("`{key}` entries must be strings"))
                })
                .collect()
        }
    }
}

fn parse_entries<T>(
    object: &JsonObject,
    key: &str,
    parse: fn(&JsonObject, usize) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    let Some(value) = object.get(key) else {
        return Ok(Vec::new());
    };
    if matches!(value, JsonValueNode::Null(_)) {
        return Ok(Vec::new());
    }
    let array = value.as_array().ok_or_else(|| format!("`{key}` must be an array"))?;
    array
        .elements
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let entry = item
                .as_object()
                .ok_or_else(|| format!("`{key}[{index}]` must be an object"))?;
            parse(entry, index)
        })
        .collect()
}

fn parse_rule(object: &JsonObject, index: usize) -> Result<RewriteTheoryRuleEntryV1, String> {
    Ok(RewriteTheoryRuleEntryV1 {
        name: required_string(object, "name").map_err(|error| format!("rules[{index}].{error}"))?,
        left: required_string(object, "left").map_err(|error| format!("rules[{index}].{error}"))?,
        right: required_string(object, "right").map_err(|error| format!("rules[{index}].{error}"))?,
        phase: required_string(object, "phase").map_err(|error| format!("rules[{index}].{error}"))?,
        capabilities: string_array(object, "capabilities")
            .map_err(|error| format!("rules[{index}].{error}"))?,
    })
}

fn parse_equation(object: &JsonObject, index: usize) -> Result<RewriteTheoryEquationEntryV1, String> {
    Ok(RewriteTheoryEquationEntryV1 {
        left: required_string(object, "left")
            .map_err(|error| format!("equations[{index}].{error}"))?,
        right: required_string(object, "right")
            .map_err(|error| format!("equations[{index}].{error}"))?,
        phase: required_string(object, "phase")
            .map_err(|error| format!("equations[{index}].{error}"))?,
        capabilities: string_array(object, "capabilities")
            .map_err(|error| format!("equations[{index}].{error}"))?,
    })
}

fn parse_term_rewrite(
    object: &JsonObject,
    index: usize,
) -> Result<RewriteTheoryTermRewriteEntryV1, String> {
    Ok(RewriteTheoryTermRewriteEntryV1 {
        name: required_string(object, "name")
            .map_err(|error| format!("term_rewrites[{index}].{error}"))?,
        left: required_string(object, "left")
            .map_err(|error| format!("term_rewrites[{index}].{error}"))?,
        right: required_string(object, "right")
            .map_err(|error| format!("term_rewrites[{index}].{error}"))?,
        phase: required_string(object, "phase")
            .map_err(|error| format!("term_rewrites[{index}].{error}"))?,
        capabilities: string_array(object, "capabilities")
            .map_err(|error| format!("term_rewrites[{index}].{error}"))?,
    })
}

/// 内置 graphic manifest（与 C# 导出默认值对齐）。
pub fn builtin_graphic_manifest() -> RewriteTheoryManifestV1 {
    RewriteTheoryManifestV1::from_json(include_str!("../schemas/graphic.rewrite-theory.v1.json"))
        .expect("graphic manifest")
}

/// 内置 neural manifest（与 C# 导出默认值对齐）。
pub fn builtin_neural_manifest() -> RewriteTheoryManifestV1 {
    RewriteTheoryManifestV1::from_json(include_str!("../schemas/neural.rewrite-theory.v1.json"))
        .expect("neural manifest")
}
