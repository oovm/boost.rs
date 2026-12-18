//! 渲染错误：一切畸形输入都收敛为可呈现给用户的稳定错误码。

use std::fmt;

/// 一次页面渲染失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderError {
    code: String,
    message: String,
}

impl RenderError {
    /// 稳定错误码，例如 `page/out-of-range`。
    pub fn code(&self) -> &str {
        &self.code
    }

    /// 面向用户的说明文本。
    pub fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RenderError {}

impl From<data_binary_pdf::PdfError> for RenderError {
    fn from(error: data_binary_pdf::PdfError) -> Self {
        Self::new(error.code(), error.message().to_string())
    }
}

