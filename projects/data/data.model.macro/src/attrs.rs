//! `#[serde(...)]` / `#[data(...)]` 标注解析。

use syn::spanned::Spanned;
use syn::{Attribute, LitStr, Path, Token};

use crate::rename::RenameRule;

/// 容器级配置。
#[derive(Debug, Default)]
pub struct ContainerConfig {
    pub rename_all: Option<RenameRule>,
    pub rename_all_fields: Option<RenameRule>,
    pub tag: Option<String>,
    pub content: Option<String>,
    pub untagged: bool,
    pub transparent: bool,
    pub default: bool,
    pub deny_unknown_fields: bool,
    pub rename: Option<String>,
}

/// 字段级配置。
#[derive(Debug, Default)]
pub struct FieldConfig {
    pub rename: Option<String>,
    pub aliases: Vec<String>,
    pub default: Option<DefaultValue>,
    pub skip: bool,
    pub skip_serializing: bool,
    pub skip_deserializing: bool,
    pub skip_serializing_if: Option<Path>,
    pub flatten: bool,
    pub with: Option<Path>,
    pub serialize_with: Option<Path>,
    pub deserialize_with: Option<Path>,
}

/// 字段缺省值来源。
#[derive(Debug, Clone)]
pub enum DefaultValue {
    /// `#[serde(default)]`：使用 `Default::default()`。
    Flag,
    /// `#[serde(default = "path")]`：调用给定函数。
    Path(Path),
}

/// 变体级配置。
#[derive(Debug, Default)]
pub struct VariantConfig {
    pub rename: Option<String>,
    pub rename_all: Option<RenameRule>,
    pub skip: bool,
    pub aliases: Vec<String>,
}

fn is_model_attr(attr: &Attribute) -> bool {
    attr.path().is_ident("serde") || attr.path().is_ident("data")
}

fn parse_rule(lit: &LitStr) -> syn::Result<RenameRule> {
    RenameRule::parse(&lit.value()).ok_or_else(|| syn::Error::new(lit.span(), "unsupported rename_all rule"))
}

fn parse_path(lit: &LitStr) -> syn::Result<Path> {
    lit.parse::<Path>()
}

fn parse_string(lit: &LitStr) -> syn::Result<String> {
    Ok(lit.value())
}

impl ContainerConfig {
    /// 解析结构体 / 枚举上的容器标注。
    pub fn parse(attrs: &[Attribute]) -> syn::Result<Self> {
        let mut config = Self::default();
        for attr in attrs.iter().filter(|attr| is_model_attr(attr)) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename_all") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.rename_all = Some(parse_rule(&lit)?);
                } else if meta.path.is_ident("rename_all_fields") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.rename_all_fields = Some(parse_rule(&lit)?);
                } else if meta.path.is_ident("tag") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.tag = Some(parse_string(&lit)?);
                } else if meta.path.is_ident("content") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.content = Some(parse_string(&lit)?);
                } else if meta.path.is_ident("untagged") {
                    config.untagged = true;
                } else if meta.path.is_ident("transparent") {
                    config.transparent = true;
                } else if meta.path.is_ident("default") {
                    if meta.input.peek(Token![=]) {
                        return Err(meta.error("container-level default does not accept a path"));
                    }
                    config.default = true;
                } else if meta.path.is_ident("deny_unknown_fields") {
                    config.deny_unknown_fields = true;
                } else if meta.path.is_ident("rename") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.rename = Some(parse_string(&lit)?);
                } else {
                    return Err(meta.error("unsupported serde container attribute for data-model"));
                }
                Ok(())
            })?;
        }
        Ok(config)
    }
}

impl FieldConfig {
    /// 解析字段上的标注。
    pub fn parse(attrs: &[Attribute]) -> syn::Result<Self> {
        let mut config = Self::default();
        for attr in attrs.iter().filter(|attr| is_model_attr(attr)) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.rename = Some(parse_string(&lit)?);
                } else if meta.path.is_ident("alias") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.aliases.push(parse_string(&lit)?);
                } else if meta.path.is_ident("default") {
                    if meta.input.peek(Token![=]) {
                        let lit: LitStr = meta.value()?.parse()?;
                        config.default = Some(DefaultValue::Path(parse_path(&lit)?));
                    } else {
                        config.default = Some(DefaultValue::Flag);
                    }
                } else if meta.path.is_ident("skip") {
                    config.skip = true;
                } else if meta.path.is_ident("skip_serializing") {
                    config.skip_serializing = true;
                } else if meta.path.is_ident("skip_deserializing") {
                    config.skip_deserializing = true;
                } else if meta.path.is_ident("skip_serializing_if") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.skip_serializing_if = Some(parse_path(&lit)?);
                } else if meta.path.is_ident("flatten") {
                    config.flatten = true;
                } else if meta.path.is_ident("with") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.with = Some(parse_path(&lit)?);
                } else if meta.path.is_ident("serialize_with") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.serialize_with = Some(parse_path(&lit)?);
                } else if meta.path.is_ident("deserialize_with") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.deserialize_with = Some(parse_path(&lit)?);
                } else {
                    return Err(meta.error("unsupported serde field attribute for data-model"));
                }
                Ok(())
            })?;
        }
        Ok(config)
    }
}

impl VariantConfig {
    /// 解析枚举变体上的标注。
    pub fn parse(attrs: &[Attribute]) -> syn::Result<Self> {
        let mut config = Self::default();
        for attr in attrs.iter().filter(|attr| is_model_attr(attr)) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.rename = Some(parse_string(&lit)?);
                } else if meta.path.is_ident("rename_all") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.rename_all = Some(parse_rule(&lit)?);
                } else if meta.path.is_ident("skip") {
                    config.skip = true;
                } else if meta.path.is_ident("alias") {
                    let lit: LitStr = meta.value()?.parse()?;
                    config.aliases.push(parse_string(&lit)?);
                } else {
                    return Err(meta.error("unsupported serde variant attribute for data-model"));
                }
                Ok(())
            })?;
        }
        Ok(config)
    }
}

/// 结构体字段的线名。
pub fn field_wire_name(
    ident: &syn::Ident,
    field: &FieldConfig,
    field_rule: Option<RenameRule>,
) -> String {
    if let Some(rename) = &field.rename {
        return rename.clone();
    }
    let raw = ident.to_string();
    let raw = raw.strip_prefix("r#").unwrap_or(&raw);
    match field_rule {
        Some(rule) => rule.apply_to_field(raw),
        None => raw.to_owned(),
    }
}

/// 枚举变体的线名。
pub fn variant_wire_name(
    ident: &syn::Ident,
    variant: &VariantConfig,
    container: &ContainerConfig,
) -> String {
    if let Some(rename) = &variant.rename {
        return rename.clone();
    }
    let raw = ident.to_string();
    match container.rename_all {
        Some(rule) => rule.apply_to_variant(&raw),
        None => raw,
    }
}

/// 枚举变体内部字段的命名规则：变体自身 `rename_all` 优先，其次容器 `rename_all_fields`。
pub fn variant_field_rule(variant: &VariantConfig, container: &ContainerConfig) -> Option<RenameRule> {
    variant.rename_all.or(container.rename_all_fields)
}

/// 判断字段类型是否形如 `Option<...>`（用于缺省字段自动按 `None` 处理）。
pub fn is_option_type(ty: &syn::Type) -> bool {
    let syn::Type::Path(path) = ty else {
        return false;
    };
    path.path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "Option")
}
