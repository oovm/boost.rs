//! Failure surface of the binary glTF container.

/// Everything that can be structurally wrong with a GLB.
///
/// Each variant names a byte position or a declared length, so a caller can
/// tell a truncated download from a file that is not a GLB at all.
#[derive(Debug, boost_error::Error)]
pub enum Error {
    /// The file ends before a header or chunk it declares.
    #[error("truncated at byte {offset}: need {need} bytes, have {have}")]
    Truncated {
        /// Byte where the missing data was expected.
        offset: usize,
        /// Bytes the structure needs.
        need: usize,
        /// Bytes that are present.
        have: usize,
    },

    /// The first four bytes are not `glTF`.
    #[error("magic is {0:?}, not \"glTF\"")]
    WrongMagic([u8; 4]),

    /// The container version is not the one this crate defines.
    #[error("container version {0} is not supported (only 2)")]
    UnsupportedVersion(u32),

    /// The header's total length disagrees with the bytes present.
    #[error("header declares {declared} bytes but the file holds {actual}")]
    LengthMismatch {
        /// Length the header states.
        declared: usize,
        /// Length of the bytes handed in.
        actual: usize,
    },

    /// A chunk length is not a multiple of the four-byte alignment.
    #[error("chunk {kind:#010x} declares {length} bytes, which is not a multiple of four")]
    ChunkAlignment {
        /// Chunk type that carries the length.
        kind: u32,
        /// Length the chunk states.
        length: usize,
    },

    /// A chunk reaches past the end of the file.
    #[error("chunk {kind:#010x} at byte {offset} declares {length} bytes but only {available} remain")]
    ChunkBeyondEnd {
        /// Chunk type.
        kind: u32,
        /// Byte where the chunk header starts.
        offset: usize,
        /// Length the chunk states.
        length: usize,
        /// Bytes present after the chunk header.
        available: usize,
    },

    /// No chunk is a JSON chunk.
    #[error("no JSON chunk: the first chunk of a GLB must be JSON")]
    MissingJsonChunk,

    /// A JSON chunk appears after another chunk.
    #[error("the JSON chunk starts at byte {offset}, but a GLB must open with it")]
    JsonChunkNotFirst {
        /// Byte where the misplaced chunk starts.
        offset: usize,
    },

    /// A chunk type this container defines appears twice.
    #[error("chunk {kind:#010x} appears more than once")]
    DuplicateChunk {
        /// Chunk type that repeats.
        kind: u32,
    },

    /// The JSON chunk is empty or carries only padding.
    #[error("the JSON chunk is empty")]
    EmptyJsonChunk,

    /// The JSON chunk is not UTF-8.
    #[error("the JSON chunk is not UTF-8")]
    JsonNotUtf8,

    /// The packed file does not fit the header's 32-bit length.
    #[error("the packed file would be {length} bytes, which a GLB header cannot state")]
    TooLarge {
        /// Length the pack would have.
        length: usize,
    },
}
