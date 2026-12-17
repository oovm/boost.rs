//! Binary glTF (GLB) **container** for the `data.binary` family.
//!
//! A GLB is a twelve-byte header, a JSON chunk and an optional binary chunk.
//! Every chunk starts on a four-byte boundary, the JSON chunk is padded with
//! spaces and the binary chunk with zeroes, and the header states the total
//! length. That is all this crate knows: the JSON belongs to
//! `data-text-gltf`, and the binary buffer belongs to whoever filled it.
//!
//! ```
//! # fn main() -> Result<(), data_binary_glb::Error> {
//! let file = data_binary_glb::write(br#"{"asset":{"version":"2.0"}}"#, &[1, 2, 3, 4])?;
//! let chunks = data_binary_glb::read(&file)?;
//! assert_eq!(chunks.json_text()?, r#"{"asset":{"version":"2.0"}}"#);
//! assert_eq!(chunks.binary, Some(&[1u8, 2, 3, 4][..]));
//! # Ok(())
//! # }
//! ```

#![warn(missing_docs)]

mod error;

pub use error::Error;

/// The four bytes every GLB starts with.
pub const MAGIC: [u8; 4] = *b"glTF";
/// The only container version this crate reads and writes.
pub const VERSION: u32 = 2;
/// Chunk type of the JSON chunk, `JSON` little-endian.
pub const JSON_CHUNK_TYPE: u32 = 0x4E4F_534A;
/// Chunk type of the binary chunk, `BIN\0` little-endian.
pub const BINARY_CHUNK_TYPE: u32 = 0x004E_4942;
/// Bytes every chunk is padded to.
pub const CHUNK_ALIGNMENT: usize = 4;
/// Byte the JSON chunk is padded with.
pub const JSON_PADDING: u8 = b' ';
/// Byte the binary chunk is padded with.
pub const BINARY_PADDING: u8 = 0;
/// Size of the header before the first chunk.
pub const HEADER_LENGTH: usize = 12;
/// Size of one chunk header.
pub const CHUNK_HEADER_LENGTH: usize = 8;

/// The chunks a GLB carries, borrowed from the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunks<'a> {
    /// The JSON chunk exactly as stored, padding included.
    pub json: &'a [u8],
    /// The binary chunk exactly as stored, padding included.
    pub binary: Option<&'a [u8]>,
    /// Chunks of a type this crate does not define, in file order. The format
    /// tells a reader to ignore them, but they are handed back so a caller can
    /// report what it skipped instead of losing it silently.
    pub unknown: Vec<(u32, &'a [u8])>,
}

impl Chunks<'_> {
    /// The JSON chunk as text, with its trailing space padding removed.
    ///
    /// # Errors
    /// The chunk is not UTF-8, or stripping the padding leaves nothing.
    pub fn json_text(&self) -> Result<&str, Error> {
        let end = self.json.iter().rposition(|byte| *byte != JSON_PADDING).map_or(0, |index| index + 1);
        let text = std::str::from_utf8(&self.json[..end]).map_err(|_| Error::JsonNotUtf8)?;
        if text.is_empty() {
            return Err(Error::EmptyJsonChunk);
        }
        Ok(text)
    }
}

/// Packs a JSON document and a binary buffer into one GLB.
///
/// The JSON is padded with spaces and the binary buffer with zeroes until both
/// are a multiple of four bytes, which is what the format requires. An empty
/// binary buffer writes no binary chunk at all.
///
/// # Errors
/// The JSON chunk is empty, or the packed file would not fit the header's
/// 32-bit length.
pub fn write(json: &[u8], binary: &[u8]) -> Result<Vec<u8>, Error> {
    if json.is_empty() {
        return Err(Error::EmptyJsonChunk);
    }
    let mut json_padded = json.to_vec();
    pad(&mut json_padded, JSON_PADDING);
    let mut binary_padded = binary.to_vec();
    pad(&mut binary_padded, BINARY_PADDING);
    let binary_chunk = if binary_padded.is_empty() { 0 } else { CHUNK_HEADER_LENGTH + binary_padded.len() };
    let total = HEADER_LENGTH + CHUNK_HEADER_LENGTH + json_padded.len() + binary_chunk;
    let total = u32::try_from(total).map_err(|_| Error::TooLarge { length: total })?;
    let mut file = Vec::with_capacity(total as usize);
    file.extend_from_slice(&MAGIC);
    file.extend_from_slice(&VERSION.to_le_bytes());
    file.extend_from_slice(&total.to_le_bytes());
    file.extend_from_slice(&(json_padded.len() as u32).to_le_bytes());
    file.extend_from_slice(&JSON_CHUNK_TYPE.to_le_bytes());
    file.extend_from_slice(&json_padded);
    if !binary_padded.is_empty() {
        file.extend_from_slice(&(binary_padded.len() as u32).to_le_bytes());
        file.extend_from_slice(&BINARY_CHUNK_TYPE.to_le_bytes());
        file.extend_from_slice(&binary_padded);
    }
    Ok(file)
}

/// Reads the chunks of one GLB, checking every length against the bytes that
/// are actually present.
///
/// # Errors
/// A truncated header or chunk, a wrong magic or version, a declared length
/// that disagrees with the file, a chunk that is not four-byte aligned or
/// reaches past the end, a first chunk that is not JSON, or a second JSON or
/// binary chunk.
pub fn read(bytes: &[u8]) -> Result<Chunks<'_>, Error> {
    if bytes.len() < HEADER_LENGTH {
        return Err(Error::Truncated { offset: 0, need: HEADER_LENGTH, have: bytes.len() });
    }
    let mut magic = [0u8; 4];
    magic.copy_from_slice(&bytes[..4]);
    if magic != MAGIC {
        return Err(Error::WrongMagic(magic));
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes"));
    if version != VERSION {
        return Err(Error::UnsupportedVersion(version));
    }
    let declared = u32::from_le_bytes(bytes[8..12].try_into().expect("four bytes")) as usize;
    if declared != bytes.len() {
        return Err(Error::LengthMismatch { declared, actual: bytes.len() });
    }
    let mut json: Option<&[u8]> = None;
    let mut binary: Option<&[u8]> = None;
    let mut unknown = Vec::new();
    let mut offset = HEADER_LENGTH;
    while offset < bytes.len() {
        if bytes.len() - offset < CHUNK_HEADER_LENGTH {
            return Err(Error::Truncated { offset, need: CHUNK_HEADER_LENGTH, have: bytes.len() - offset });
        }
        let length = u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("four bytes")) as usize;
        let kind = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().expect("four bytes"));
        if length % CHUNK_ALIGNMENT != 0 {
            return Err(Error::ChunkAlignment { kind, length });
        }
        let start = offset + CHUNK_HEADER_LENGTH;
        let end = start.checked_add(length).filter(|end| *end <= bytes.len()).ok_or(Error::ChunkBeyondEnd {
            kind,
            offset,
            length,
            available: bytes.len() - start,
        })?;
        let data = &bytes[start..end];
        match kind {
            JSON_CHUNK_TYPE => {
                if json.is_some() {
                    return Err(Error::DuplicateChunk { kind });
                }
                if offset != HEADER_LENGTH {
                    return Err(Error::JsonChunkNotFirst { offset });
                }
                json = Some(data);
            }
            BINARY_CHUNK_TYPE => {
                if binary.is_some() {
                    return Err(Error::DuplicateChunk { kind });
                }
                binary = Some(data);
            }
            _ => unknown.push((kind, data)),
        }
        offset = end;
    }
    let Some(json) = json else {
        return Err(Error::MissingJsonChunk);
    };
    Ok(Chunks { json, binary, unknown })
}

/// Pads a chunk until its length is a multiple of the chunk alignment.
fn pad(bytes: &mut Vec<u8>, byte: u8) {
    while bytes.len() % CHUNK_ALIGNMENT != 0 {
        bytes.push(byte);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A four-byte-aligned JSON chunk whose text is easy to eyeball.
    const JSON: &[u8] = br#"{"asset":{"version":"2.0"}}"#;

    #[test]
    fn a_written_file_reads_back_to_its_two_chunks() {
        let file = write(JSON, &[1, 2, 3, 4]).expect("a glb");
        assert_eq!(&file[..4], b"glTF", "magic");
        assert_eq!(u32::from_le_bytes(file[4..8].try_into().unwrap()), VERSION);
        assert_eq!(u32::from_le_bytes(file[8..12].try_into().unwrap()) as usize, file.len(), "declared length is the file's");
        assert_eq!(file.len() % CHUNK_ALIGNMENT, 0, "the whole file is aligned");
        let chunks = read(&file).expect("chunks");
        assert_eq!(chunks.json_text().expect("json"), std::str::from_utf8(JSON).unwrap());
        assert_eq!(chunks.binary, Some(&[1u8, 2, 3, 4][..]));
        assert!(chunks.unknown.is_empty());
    }

    #[test]
    fn the_json_chunk_is_padded_with_spaces_and_the_binary_chunk_with_zeroes() {
        let file = write(b"{}", &[7, 8, 9, 10, 11]).expect("a glb");
        let json_length = u32::from_le_bytes(file[12..16].try_into().unwrap()) as usize;
        assert_eq!(json_length, 4, "two bytes pad to four");
        assert_eq!(&file[20..24], b"{}  ", "the JSON chunk carries spaces");
        let binary_start = 20 + json_length;
        let binary_length = u32::from_le_bytes(file[binary_start..binary_start + 4].try_into().unwrap()) as usize;
        assert_eq!(binary_length, 8, "five bytes pad to eight");
        assert_eq!(&file[binary_start + 8..binary_start + 16], &[7, 8, 9, 10, 11, 0, 0, 0], "the binary chunk carries zeroes");
        let chunks = read(&file).expect("chunks");
        assert_eq!(chunks.binary.map(|bytes| bytes.len()), Some(8), "padding is part of the chunk");
    }

    #[test]
    fn an_empty_binary_buffer_writes_one_chunk() {
        let file = write(JSON, &[]).expect("a glb");
        let chunks = read(&file).expect("chunks");
        assert_eq!(chunks.binary, None, "no binary data, no binary chunk");
    }

    #[test]
    fn a_truncated_header_is_refused() {
        let error = read(b"glTF\x02\x00\x00\x00").expect_err("eight bytes");
        assert!(matches!(error, Error::Truncated { need: 12, have: 8, .. }), "{error}");
    }

    #[test]
    fn a_wrong_magic_or_version_is_refused() {
        let mut file = write(JSON, &[]).expect("a glb");
        file[0] = b'G';
        let error = read(&file).expect_err("not a glb");
        assert!(matches!(error, Error::WrongMagic(_)), "{error}");
        let mut file = write(JSON, &[]).expect("a glb");
        file[4] = 1;
        let error = read(&file).expect_err("version one");
        assert!(matches!(error, Error::UnsupportedVersion(1)), "{error}");
    }

    #[test]
    fn a_declared_length_that_disagrees_with_the_file_is_refused() {
        let mut file = write(JSON, &[]).expect("a glb");
        let declared = file.len() as u32 - 4;
        file[8..12].copy_from_slice(&declared.to_le_bytes());
        let error = read(&file).expect_err("a lie");
        assert!(matches!(error, Error::LengthMismatch { declared: 44, actual: 48 }), "{error}");
        file.truncate(file.len() - 8);
        let error = read(&file).expect_err("eight bytes missing");
        assert!(matches!(error, Error::LengthMismatch { declared: 44, actual: 40 }), "{error}");
    }

    #[test]
    fn a_chunk_that_reaches_past_the_file_is_refused() {
        let mut file = write(JSON, &[1, 2, 3, 4]).expect("a glb");
        file.truncate(file.len() - 4);
        let declared = file.len() as u32;
        file[8..12].copy_from_slice(&declared.to_le_bytes());
        let error = read(&file).expect_err("the binary chunk lost its payload");
        assert!(matches!(error, Error::ChunkBeyondEnd { available: 0, length: 4, .. }), "{error}");
    }

    #[test]
    fn an_unaligned_chunk_is_refused() {
        let mut file = write(JSON, &[]).expect("a glb");
        let length = 3u32;
        file[12..16].copy_from_slice(&length.to_le_bytes());
        let error = read(&file).expect_err("three is not aligned");
        assert!(matches!(error, Error::ChunkAlignment { length: 3, .. }), "{error}");
    }

    #[test]
    fn a_missing_or_duplicate_json_chunk_is_refused() {
        let file = write(JSON, &[]).expect("a glb");
        // Relabel the JSON chunk as an unknown one.
        let mut relabelled = file.clone();
        relabelled[16..20].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        let error = read(&relabelled).expect_err("no json");
        assert!(matches!(error, Error::MissingJsonChunk), "{error}");
        // A second JSON chunk after the first.
        let chunks = read(&file).expect("chunks");
        let json_length = chunks.json.len();
        let mut duplicated = file.clone();
        let total = duplicated.len() as u32 + 8 + json_length as u32;
        duplicated[8..12].copy_from_slice(&total.to_le_bytes());
        duplicated.extend_from_slice(&(json_length as u32).to_le_bytes());
        duplicated.extend_from_slice(&JSON_CHUNK_TYPE.to_le_bytes());
        duplicated.extend_from_slice(chunks.json);
        let error = read(&duplicated).expect_err("two json chunks");
        assert!(matches!(error, Error::DuplicateChunk { kind: JSON_CHUNK_TYPE }), "{error}");
    }

    #[test]
    fn a_json_chunk_must_come_first() {
        let mut json = JSON.to_vec();
        while json.len() % CHUNK_ALIGNMENT != 0 {
            json.push(JSON_PADDING);
        }
        let mut chunks = Vec::new();
        chunks.extend_from_slice(&4u32.to_le_bytes());
        chunks.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        chunks.extend_from_slice(&[0u8; 4]);
        chunks.extend_from_slice(&(json.len() as u32).to_le_bytes());
        chunks.extend_from_slice(&JSON_CHUNK_TYPE.to_le_bytes());
        chunks.extend_from_slice(&json);
        let mut file = Vec::new();
        file.extend_from_slice(&MAGIC);
        file.extend_from_slice(&VERSION.to_le_bytes());
        file.extend_from_slice(&((HEADER_LENGTH + chunks.len()) as u32).to_le_bytes());
        file.extend_from_slice(&chunks);
        let error = read(&file).expect_err("json second");
        assert!(matches!(error, Error::JsonChunkNotFirst { offset: 24 }), "{error}");
    }

    #[test]
    fn unknown_chunks_are_handed_back_instead_of_swallowed() {
        let mut file = write(JSON, &[]).expect("a glb");
        let json_length = u32::from_le_bytes(file[12..16].try_into().unwrap()) as usize;
        let extra = {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&4u32.to_le_bytes());
            bytes.extend_from_slice(&0x1234_5678u32.to_le_bytes());
            bytes.extend_from_slice(&[9, 9, 9, 9]);
            bytes
        };
        file.extend_from_slice(&extra);
        let total = file.len() as u32;
        file[8..12].copy_from_slice(&total.to_le_bytes());
        let chunks = read(&file).expect("chunks");
        assert_eq!(chunks.json.len(), json_length);
        assert_eq!(chunks.unknown, vec![(0x1234_5678, &[9u8, 9, 9, 9][..])]);
    }

    #[test]
    fn an_empty_json_chunk_is_refused() {
        assert!(matches!(write(b"", &[]), Err(Error::EmptyJsonChunk)));
        let error = Chunks { json: b"    ", binary: None, unknown: Vec::new() }.json_text().expect_err("only padding");
        assert!(matches!(error, Error::EmptyJsonChunk), "{error}");
        let error = Chunks { json: &[0xFF, 0x20], binary: None, unknown: Vec::new() }.json_text().expect_err("not utf-8");
        assert!(matches!(error, Error::JsonNotUtf8), "{error}");
    }
}
