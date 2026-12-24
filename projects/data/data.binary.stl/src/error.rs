//! Failure surface of the STL reader.

/// Everything that can be structurally wrong with an STL file.
///
/// Each variant names a byte offset, a declared count or a source line, so a
/// truncated download, a count that disagrees with the length and a non-finite
/// coordinate are distinguishable instead of collapsing into one error.
#[derive(Debug, boost_error::Error)]
pub enum Error {
    /// The file ends before a record the header or facet declares.
    #[error("truncated at byte {offset}: need {need} bytes, have {have}")]
    Truncated {
        /// Byte where the missing data was expected.
        offset: usize,
        /// Bytes the structure needs.
        need: usize,
        /// Bytes that are present.
        have: usize,
    },

    /// The binary count disagrees with the file length.
    #[error("binary header declares {count} triangles, which needs {expected} bytes, but the file holds {actual}")]
    LengthMismatch {
        /// Triangle count the header states.
        count: u32,
        /// Byte length the records require.
        expected: usize,
        /// Bytes the file holds.
        actual: usize,
    },

    /// A coordinate or normal component is NaN or infinite.
    #[error("triangle {index} has a non-finite coordinate or normal")]
    NonFinite {
        /// Zero-based triangle index.
        index: usize,
    },

    /// An ASCII facet does not carry three vertices.
    #[error("line {line}: facet {index} has {count} vertices, expected three")]
    AsciiFacetVertices {
        /// One-based source line.
        line: usize,
        /// Zero-based facet index.
        index: usize,
        /// Vertices actually written.
        count: usize,
    },

    /// An ASCII facet opens without a matching `endfacet`.
    #[error("line {line}: facet {index} is not closed before the end of the file")]
    AsciiFacetUnclosed {
        /// One-based source line.
        line: usize,
        /// Zero-based facet index.
        index: usize,
    },

    /// The bytes are neither a valid binary STL nor an ASCII STL.
    #[error("bytes are not a recognizable STL file")]
    NotStl,
}
