//! Failure surface of the MQO reader.

/// Everything that can be structurally wrong with an MQO text file.
#[derive(Debug, boost_error::Error)]
pub enum Error {
    /// A line does not parse.
    #[error("line {line}: {detail}")]
    Line {
        /// One-based line number.
        line: usize,
        /// What the line says and what the format allows.
        detail: String,
    },

    /// A record names a vertex that does not exist.
    #[error("face references vertex {index}, but the object holds {count}")]
    VertexReference {
        /// Vertex index the face names.
        index: usize,
        /// Vertices the object holds.
        count: usize,
    },

    /// A record names a material that does not exist.
    #[error("face references material {index}, but {count} materials are declared")]
    MaterialReference {
        /// Material index the face names.
        index: usize,
        /// Materials declared in the document.
        count: usize,
    },

    /// The bytes are not an MQO document.
    #[error("bytes are not a Metasequoia MQO document")]
    NotMqo,
}
