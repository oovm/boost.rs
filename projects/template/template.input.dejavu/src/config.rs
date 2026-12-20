#![warn(missing_docs)]
//! DejaVu Configuration
//!
//! This crate provides configuration management for the DejaVu template engine.
//! Loading layers TOML files and `DEJAVU_*` environment variables over the
//! defaults.

use std::path::{Path, PathBuf};
use template_types::{DejavuError, DejavuResult};

use data_text_toml::ast::{TomlItem, TomlKey, TomlKeySegment, TomlValueNode};

/// Default `template_dir` value (used when all config sources omit it).
fn default_template_dir() -> PathBuf {
    PathBuf::from("./templates")
}

/// Main DejaVu configuration
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DejavuConfig {
    /// Template base directory
    pub template_dir: PathBuf,
}

impl Default for DejavuConfig {
    fn default() -> Self {
        Self { template_dir: default_template_dir() }
    }
}

impl DejavuConfig {
    /// Create a new configuration with default values
    pub fn new() -> Self {
        Self::default()
    }

    /// Load configuration from a TOML file
    pub fn load<P: Into<PathBuf>>(path: P) -> DejavuResult<Self> {
        let path = path.into();
        let text = std::fs::read_to_string(&path)?;
        let template_dir = parse_template_dir(&text)
            .map_err(|e| DejavuError::InvalidConfig(format!("failed to parse {}: {e}", path.display())))?
            .map(PathBuf::from)
            .unwrap_or_else(default_template_dir);
        Ok(Self { template_dir })
    }

    /// Load configuration from the default location.
    ///
    /// Uses `dejavu.toml` / `.dejavu.toml` (cwd) plus env vars prefixed with `DEJAVU_`.
    /// All sources absent → default kicks in (no error, returns `Self::default()`).
    /// Any source present but invalid (malformed TOML, wrong value type, …)
    /// → `DejavuError::InvalidConfig` propagated — never silently swallowed.
    pub fn load_default() -> DejavuResult<Self> {
        let mut config = Self::default();

        for candidate in ["dejavu.toml", ".dejavu.toml"] {
            let path = Path::new(candidate);
            if path.is_file() {
                let text = std::fs::read_to_string(path)?;
                if let Some(template_dir) = parse_template_dir(&text)
                    .map_err(|e| DejavuError::InvalidConfig(format!("failed to parse {}: {e}", path.display())))?
                {
                    config.template_dir = PathBuf::from(template_dir);
                }
            }
        }
        if let Ok(value) = std::env::var("DEJAVU_TEMPLATE_DIR") {
            config.template_dir = PathBuf::from(value);
        }

        Ok(config)
    }

    /// Save configuration to a TOML file
    pub fn save<P: Into<PathBuf>>(&self, path: P) -> DejavuResult<()> {
        let path = path.into();
        let content = format!("template_dir = \"{}\"\n", escape_toml_string(&self.template_dir.to_string_lossy()));
        std::fs::write(&path, content)?;
        Ok(())
    }
}

/// 读取顶层 `template_dir` 字符串；缺失时返回 `None`，类型不符时报错。
fn parse_template_dir(source: &str) -> Result<Option<String>, String> {
    let root = data_text_toml::parse(source).map_err(|error| error.to_string())?;
    for item in root.items {
        let TomlItem::KeyValue(pair) = item
        else {
            continue;
        };
        if key_text(&pair.key) != "template_dir" {
            continue;
        }
        return match pair.value {
            TomlValueNode::String(text) => Ok(Some(text.value)),
            other => Err(format!("`template_dir` must be a string, found {}", value_kind(&other))),
        };
    }
    Ok(None)
}

fn key_text(key: &TomlKey) -> String {
    key.segments
        .iter()
        .map(|segment| match segment {
            TomlKeySegment::Bare(bare) => bare.name.as_str(),
            TomlKeySegment::Quoted(quoted) => quoted.value.as_str(),
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn value_kind(value: &TomlValueNode) -> &'static str {
    match value {
        TomlValueNode::String(_) => "string",
        TomlValueNode::Integer(_) => "integer",
        TomlValueNode::Float(_) => "float",
        TomlValueNode::Boolean(_) => "boolean",
        TomlValueNode::DateTime(_) => "datetime",
        TomlValueNode::Array(_) => "array",
        TomlValueNode::InlineTable(_) => "table",
    }
}

fn escape_toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}
