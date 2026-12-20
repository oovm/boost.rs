//! Hover information contract: [`Hover`] and [`HoverProvider`].
use core::range::Range;
use data_text_core::{language::Language, tree::RedNode};

/// Represents hover information.
#[derive(Debug, Clone, data_model::ToData, data_model::FromData)]
pub struct Hover {
    /// The hover's content as a markdown string.
    pub contents: String,
    /// An optional span to which this hover applies.
    #[data(with = "data_text_core::data_range::option")]
    pub range: Option<Range<usize>>,
}

/// Trait for languages that support hover information.
pub trait HoverProvider<L: Language> {
    /// Returns hover information at the given range.
    fn hover(&self, root: &RedNode<L>, range: Range<usize>) -> Option<Hover>;
}
