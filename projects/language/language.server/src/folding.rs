//! Code folding contract: [`FoldingRangeKind`], [`FoldingRange`] and [`FoldingProvider`].
use core::range::Range;
use data_text_core::{language::Language, tree::RedNode};

/// Enum of folding range kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, data_model::ToData, data_model::FromData)]
#[data(rename_all = "lowercase")]
pub enum FoldingRangeKind {
    /// A comment block.
    Comment,
    /// An import section.
    Imports,
    /// A custom defined region.
    Region,
}

/// Represents a folding range in a document.
#[derive(Debug, Clone, data_model::ToData, data_model::FromData)]
pub struct FoldingRange {
    /// The span of the range to fold.
    #[data(with = "data_text_core::data_range")]
    pub range: Range<usize>,
    /// The kind of folding range (e.g., 'comment', 'imports').
    pub kind: Option<FoldingRangeKind>,
}

/// Trait for languages that support code folding.
pub trait FoldingProvider<L: Language> {
    /// Returns all folding ranges for the given document.
    fn folding_ranges(&self, root: &RedNode<L>) -> Vec<FoldingRange> {
        let _ = root;
        Vec::new()
    }
}
