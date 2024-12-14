//! Valkyrie 语言前端诊断错误（语法与 lowering 边界）。
//!
//! 由 `data.text` 前端与 HIR lowering 产出，不依赖 `vcc-data` parser 类型。
use std::{
    fmt::{Display, Formatter},
    ops::Range,
};

/// Valkyrie 前端解析与 lowering 错误。
#[derive(Debug)]
pub enum ParseError {
    /// 文件读取失败。
    Io(std::io::Error),
    /// 语法或 lowering 失败。
    Invalid {
        /// 错误消息。
        message: String,
        /// 可选源码范围。
        span: Option<Range<usize>>,
    },
}

impl ParseError {
    /// 将 `data.text` 解析错误映射为前端 `ParseError`（保留 `source_offset`）。
    pub fn from_oak(error: data_text_core::TextError) -> Self {
        let message = error.to_string();
        if let Some(start) = error.source_offset() {
            Self::Invalid { message, span: Some(start..start.saturating_add(1)) }
        }
        else {
            Self::Invalid { message, span: None }
        }
    }

    /// 本错误的稳定机器码，由变体固定（不读取任何 i18n / 翻译 key）。
    ///
    /// `Invalid` 的细分分类见 [`Self::code_for_text_error`]；`Io` 只在本入口读取失败时产生。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "valkyrie.frontend.parse.io",
            Self::Invalid { .. } => "valkyrie.frontend.parse.syntax",
        }
    }

    /// `data.text` 错误种类对应的稳定机器码。
    ///
    /// 码字符串与改造前按 i18n key 拼接的结果逐一相同，但由错误种类枚举变体固定，
    /// 展示用 key 不再参与机器码派生。
    pub fn code_for_text_error(error: &data_text_core::TextError) -> &'static str {
        use data_text_core::TextErrorKind;
        match error.kind() {
            TextErrorKind::IoError { .. } => "valkyrie.frontend.parse.io",
            TextErrorKind::SyntaxError { .. } => "valkyrie.frontend.parse.syntax",
            TextErrorKind::UnexpectedCharacter { .. } => "valkyrie.frontend.parse.unexpected_character",
            TextErrorKind::UnexpectedToken { .. } => "valkyrie.frontend.parse.unexpected_token",
            TextErrorKind::UnexpectedEof { .. } => "valkyrie.frontend.parse.unexpected_eof",
            TextErrorKind::CustomError { .. } => "valkyrie.frontend.parse.custom",
            TextErrorKind::InvalidTheme { .. } => "valkyrie.frontend.parse.invalid_theme",
            TextErrorKind::UnsupportedFormat { .. } => "valkyrie.frontend.parse.unsupported_format",
            TextErrorKind::ColorParseError { .. } => "valkyrie.frontend.parse.color_parse",
            TextErrorKind::FormatError { .. } => "valkyrie.frontend.parse.format",
            TextErrorKind::SemanticError { .. } => "valkyrie.frontend.parse.semantic",
            TextErrorKind::ProtocolError { .. } => "valkyrie.frontend.parse.protocol",
            TextErrorKind::ExpectedToken { .. } => "valkyrie.frontend.parse.expected_token",
            TextErrorKind::ExpectedName { .. } => "valkyrie.frontend.parse.expected_name",
            TextErrorKind::TrailingCommaNotAllowed { .. } => "valkyrie.frontend.parse.trailing_comma_not_allowed",
            TextErrorKind::TestFailure { .. } => "valkyrie.frontend.parse.test_failure",
            TextErrorKind::TestRegenerated { .. } => "valkyrie.frontend.parse.test_regenerated",
            TextErrorKind::SerdeError { .. } => "valkyrie.frontend.parse.serde",
            TextErrorKind::DeserializeError { .. } => "valkyrie.frontend.parse.deserialize",
            TextErrorKind::XmlError { .. } => "valkyrie.frontend.parse.xml",
            TextErrorKind::ZipError { .. } => "valkyrie.frontend.parse.zip",
            TextErrorKind::ParseError { .. } => "valkyrie.frontend.parse.parse",
            TextErrorKind::InternalError { .. } => "valkyrie.frontend.parse.internal",
        }
    }

    /// `data.text` 错误种类携带的稳定结构化参数（只暴露变体自身拥有的数据）。
    pub fn args_for_text_error(error: &data_text_core::TextError) -> Vec<(String, compiler_types::DiagnosticArg)> {
        use compiler_types::DiagnosticArg;
        use data_text_core::TextErrorKind;
        match error.kind() {
            TextErrorKind::UnexpectedCharacter { character, .. } => {
                vec![("character".to_string(), DiagnosticArg::String(character.to_string()))]
            }
            TextErrorKind::UnexpectedToken { token, .. } => vec![("token".to_string(), DiagnosticArg::String(token.clone()))],
            TextErrorKind::ExpectedToken { expected, .. } => {
                vec![("expected".to_string(), DiagnosticArg::String(expected.clone()))]
            }
            TextErrorKind::ExpectedName { name_kind, .. } => {
                vec![("name_kind".to_string(), DiagnosticArg::String(name_kind.clone()))]
            }
            _ => Vec::new(),
        }
    }
}

impl Clone for ParseError {
    fn clone(&self) -> Self {
        match self {
            Self::Io(error) => Self::Io(std::io::Error::new(error.kind(), error.to_string())),
            Self::Invalid { message, span } => Self::Invalid { message: message.clone(), span: span.clone() },
        }
    }
}

impl Display for ParseError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => Display::fmt(error, f),
            Self::Invalid { message, .. } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ParseError {}

impl From<std::io::Error> for ParseError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<data_text_core::TextError> for ParseError {
    fn from(value: data_text_core::TextError) -> Self {
        Self::from_oak(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use compiler_types::DiagnosticArg;
    use data_text_core::{TextError, TextErrorKind};

    /// 已对外的机器码是独立期望值：不得随 i18n key 或变体重命名漂移。
    #[test]
    fn text_error_codes_are_pinned_by_kind() {
        let syntax = TextError::new(TextErrorKind::SyntaxError { message: "bad".into(), offset: 1, source_ref: None });
        assert_eq!(ParseError::code_for_text_error(&syntax), "valkyrie.frontend.parse.syntax");

        let token = TextError::unexpected_token("}", 5, None);
        assert_eq!(ParseError::code_for_text_error(&token), "valkyrie.frontend.parse.unexpected_token");
        assert_eq!(
            ParseError::args_for_text_error(&token),
            vec![("token".to_string(), DiagnosticArg::String("}".into()))]
        );
    }

    #[test]
    fn parse_error_codes_are_fixed_by_variant() {
        let invalid = ParseError::Invalid { message: "x".into(), span: None };
        assert_eq!(invalid.code(), "valkyrie.frontend.parse.syntax");
        assert_eq!(ParseError::Io(std::io::Error::other("x")).code(), "valkyrie.frontend.parse.io");
    }
}
