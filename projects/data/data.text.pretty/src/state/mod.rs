use std::{collections::HashMap, marker::PhantomData};

use data_text_core::language::Language;

use crate::document::PrinterConfig;

/// Generic value stored in formatter state and local configuration overrides.
#[derive(Debug, Clone, PartialEq)]
pub enum FormatValue {
    /// Null value.
    Null,
    /// Boolean value.
    Bool(bool),
    /// Signed integer value.
    Integer(i64),
    /// Floating-point value.
    Float(f64),
    /// String value.
    String(String),
    /// Ordered list of values.
    Array(Vec<FormatValue>),
    /// String-keyed map of values.
    Object(HashMap<String, FormatValue>),
}

/// Formatting state alias used by [`FormatRule`](crate::FormatRule) defaults.
pub type FormatState = DefaultFormatState;

/// Context passed through incremental-tree [`FormatRule`](crate::FormatRule) application.
#[derive(Debug, Clone)]
pub struct FormatContext<L: Language, C: Clone, S: Clone = FormatState> {
    /// Language-specific formatter configuration.
    pub config: C,
    /// Mutable formatting state (indent, overrides).
    pub state: S,
    /// Printer configuration for final document rendering.
    pub printer_config: PrinterConfig,
    _language: PhantomData<L>,
}

impl<L: Language, C: Clone, S: Default + Clone> FormatContext<L, C, S> {
    /// Creates a context with the given configuration, default state and printer config.
    pub fn new(config: C, printer_config: PrinterConfig) -> Self {
        Self { config, state: S::default(), printer_config, _language: PhantomData }
    }
}

/// Default formatting state implementation.
#[derive(Debug, Clone, Default)]
pub struct DefaultFormatState {
    /// Local configuration overrides.
    pub local_config: HashMap<String, FormatValue>,
    /// Custom state values.
    pub custom_state: HashMap<String, FormatValue>,
    /// Current indentation level.
    pub indent_level: usize,
    /// Whether to force single-line formatting.
    pub force_single_line: bool,
    /// Whether to align elements.
    pub align_elements: bool,
}
