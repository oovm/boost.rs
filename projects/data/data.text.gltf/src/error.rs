//! Failure surface of the glTF document model.

/// Everything that can be wrong with a glTF document or its JSON text.
///
/// The variants separate "the bytes are not JSON" from "the JSON is not a
/// document" and from "the document violates a constraint the format states",
/// so a caller can tell a truncated file from a broken reference.
#[derive(Debug, boost_error::Error)]
pub enum Error {
    /// The text is not valid JSON, or a field has the wrong JSON type.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),

    /// An index names an item that does not exist.
    #[error("{collection} index {index} is out of range (count {count})")]
    Reference {
        /// Collection the index addresses, named as the format names it.
        collection: &'static str,
        /// The index that was written.
        index: usize,
        /// How many items the collection holds.
        count: usize,
    },

    /// A rule the format states is not satisfied.
    #[error("{item}: {detail}")]
    Constraint {
        /// The item the rule applies to.
        item: String,
        /// What the document says and what the format requires instead.
        detail: String,
    },

    /// An accessor reads past the end of its buffer view.
    #[error("accessor {accessor} needs {needed} bytes at offset {offset} of buffer view {view}, which holds {available}")]
    AccessorBounds {
        /// Accessor index.
        accessor: usize,
        /// Buffer view index.
        view: usize,
        /// Byte offset inside the view.
        offset: usize,
        /// Bytes the accessor reads.
        needed: usize,
        /// Bytes the view holds.
        available: usize,
    },
}

impl Error {
    /// A constraint failure for one named item.
    pub(crate) fn constraint(item: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::Constraint { item: item.into(), detail: detail.into() }
    }

    /// An out-of-range reference.
    pub(crate) fn reference(collection: &'static str, index: usize, count: usize) -> Self {
        Self::Reference { collection, index, count }
    }
}
