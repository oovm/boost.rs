//! 与 serde `rename_all` 行为一致的命名规则。

/// 支持的命名规则子集。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameRule {
    /// 原样。
    None,
    /// 全小写。
    Lower,
    /// 全大写。
    Upper,
    /// 大驼峰。
    Pascal,
    /// 小驼峰。
    Camel,
    /// 下划线。
    Snake,
    /// 大写加下划线。
    ScreamingSnake,
    /// 短横线。
    Kebab,
    /// 大写短横线。
    ScreamingKebab,
}

impl RenameRule {
    /// 解析 `#[serde(rename_all = "...")]` 的取值。
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "lowercase" => Self::Lower,
            "UPPERCASE" => Self::Upper,
            "PascalCase" => Self::Pascal,
            "camelCase" => Self::Camel,
            "snake_case" => Self::Snake,
            "SCREAMING_SNAKE_CASE" => Self::ScreamingSnake,
            "kebab-case" => Self::Kebab,
            "SCREAMING-KEBAB-CASE" => Self::ScreamingKebab,
            _ => return None,
        })
    }

    /// 应用于枚举变体名。
    pub fn apply_to_variant(self, variant: &str) -> String {
        match self {
            Self::None | Self::Pascal => variant.to_owned(),
            Self::Lower => variant.to_ascii_lowercase(),
            Self::Upper => variant.to_ascii_uppercase(),
            Self::Camel => {
                let mut chars = variant.chars();
                match chars.next() {
                    Some(first) => first.to_ascii_lowercase().to_string() + chars.as_str(),
                    None => String::new(),
                }
            }
            Self::Snake => {
                let mut out = String::with_capacity(variant.len() + 4);
                for (index, ch) in variant.char_indices() {
                    if ch.is_uppercase() {
                        if index > 0 {
                            out.push('_');
                        }
                        for lower in ch.to_lowercase() {
                            out.push(lower);
                        }
                    } else {
                        out.push(ch);
                    }
                }
                out
            }
            Self::ScreamingSnake => self.apply_to_variant_snake(variant).to_ascii_uppercase(),
            Self::Kebab => self.apply_to_variant_snake(variant).replace('_', "-"),
            Self::ScreamingKebab => self.apply_to_variant_snake(variant).to_ascii_uppercase().replace('_', "-"),
        }
    }

    fn apply_to_variant_snake(self, variant: &str) -> String {
        Self::Snake.apply_to_variant(variant)
    }

    /// 应用于结构体字段名（Rust 侧通常为 snake_case）。
    pub fn apply_to_field(self, field: &str) -> String {
        match self {
            Self::None | Self::Lower | Self::Snake => field.to_owned(),
            Self::Upper | Self::ScreamingSnake => field.to_ascii_uppercase(),
            Self::Pascal => {
                let mut out = String::with_capacity(field.len());
                let mut capitalize = true;
                for ch in field.chars() {
                    if ch == '_' {
                        capitalize = true;
                        continue;
                    }
                    if capitalize {
                        out.extend(ch.to_uppercase());
                        capitalize = false;
                    } else {
                        out.push(ch);
                    }
                }
                out
            }
            Self::Camel => {
                let pascal = Self::Pascal.apply_to_field(field);
                let mut chars = pascal.chars();
                match chars.next() {
                    Some(first) => first.to_ascii_lowercase().to_string() + chars.as_str(),
                    None => String::new(),
                }
            }
            Self::Kebab => field.replace('_', "-"),
            Self::ScreamingKebab => field.to_ascii_uppercase().replace('_', "-"),
        }
    }
}
