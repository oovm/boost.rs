//! Printable-string extraction from a byte window.
//!
//! ASCII extraction reuses the scanner behind [`crate::BinarySession::strings`];
//! this module adds the UTF-16LE mode that the Windows tools repeat, plus an
//! explicit window and hit budget.

use crate::{Result, StringHit, StringsReport, scan_strings_bounded};
use serde::{Deserialize, Serialize};

/// How [`extract`] reads printable runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextMode {
    /// One printable byte per character.
    Ascii,
    /// Two little-endian bytes per character, as stored by Windows wide strings.
    Utf16Le,
}

impl TextMode {
    /// Stable lower-case name used in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ascii => "ascii",
            Self::Utf16Le => "utf16le",
        }
    }
}

/// Inputs of one [`extract`] call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextOptions {
    /// Unit width used to read printable runs.
    pub mode: TextMode,
    /// Minimum run length; values below `1` are treated as `1`.
    pub min_length: usize,
    /// Maximum number of hits; `null` means unlimited.
    pub limit: Option<usize>,
    /// First byte of the window, counted from the start of the buffer.
    pub offset: u64,
    /// Window size in bytes; `null` runs to the end of the buffer.
    pub length: Option<u64>,
}

impl TextOptions {
    /// Builds bounded options over the whole buffer.
    pub fn new(mode: TextMode, min_length: usize) -> Self {
        Self { mode, min_length, limit: Some(100), offset: 0, length: None }
    }
}

/// Extracts printable runs from one window of `bytes`.
///
/// Hits carry absolute offsets, so a non-zero [`TextOptions::offset`] is added to
/// every reported offset. In UTF-16LE mode a trailing odd byte is ignored.
/// The window must lie inside `bytes`; otherwise the returned error carries the
/// stable `binary/range` code.
pub fn extract(bytes: &[u8], options: &TextOptions) -> Result<StringsReport> {
    let data = crate::dump::window(bytes, options.offset, options.length)?;
    let minimum = options.min_length.max(1);
    let (mut hits, total) = match options.mode {
        TextMode::Ascii => scan_strings_bounded(data, minimum, options.limit),
        TextMode::Utf16Le => scan_utf16_bounded(data, minimum, options.limit),
    };
    for hit in &mut hits {
        hit.offset += options.offset;
    }
    let truncated = options.limit.is_some_and(|limit| total > limit);
    Ok(StringsReport { hits, total, truncated })
}

fn scan_utf16_bounded(bytes: &[u8], min_len: usize, limit: Option<usize>) -> (Vec<StringHit>, usize) {
    let minimum = min_len.max(1);
    let unit_count = bytes.len() / 2;
    let mut hits = Vec::new();
    let mut total = 0usize;
    let mut start: Option<usize> = None;
    let mut retain = |begin: usize, end: usize, hits: &mut Vec<StringHit>| {
        if end - begin < minimum {
            return;
        }
        if limit.is_none_or(|limit| total < limit) {
            push_utf16_hit(hits, bytes, begin, end);
        }
        total += 1;
    };
    for index in 0..unit_count {
        let unit = u16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]]);
        let printable = (0x20..=0x7e).contains(&unit);
        match (printable, start) {
            (true, None) => start = Some(index),
            (false, Some(begin)) => {
                retain(begin, index, &mut hits);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(begin) = start {
        retain(begin, unit_count, &mut hits);
    }
    (hits, total)
}

fn push_utf16_hit(hits: &mut Vec<StringHit>, bytes: &[u8], begin: usize, end: usize) {
    let units = bytes[begin * 2..end * 2].as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect::<Vec<_>>();
    hits.push(StringHit { offset: (begin * 2) as u64, length: ((end - begin) * 2) as u64, value: String::from_utf16_lossy(&units) });
}
