//! Printable-string extraction from a byte window.
//!
//! ASCII extraction reuses the scanner behind [`crate::BinarySession::strings`];
//! this module adds the UTF-16LE mode that the Windows tools repeat, plus an
//! explicit window and hit budget.

use std::ops::Range;

use crate::{Result, StringHit, StringsReport, dump::window};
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

    fn unit_width(self) -> usize {
        match self {
            Self::Ascii => 1,
            Self::Utf16Le => 2,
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

/// One printable run produced by [`runs`].
///
/// The run retains its byte range and decodes text only when [`TextRun::decode`]
/// is called. Consumers can merge streams and apply paging without allocating a
/// `String` for runs they discard.
#[derive(Debug, Clone)]
pub struct TextRun<'a> {
    data: &'a [u8],
    mode: TextMode,
    range: Range<usize>,
    offset: u64,
}

impl TextRun<'_> {
    /// Absolute byte offset of the run in the original buffer.
    pub fn offset(&self) -> u64 {
        self.offset + self.range.start as u64
    }

    /// Run length in bytes.
    pub fn length(&self) -> u64 {
        self.range.len() as u64
    }

    /// Decodes the retained run.
    pub fn decode(&self) -> String {
        let bytes = &self.data[self.range.clone()];
        match self.mode {
            TextMode::Ascii => String::from_utf8_lossy(bytes).into_owned(),
            TextMode::Utf16Le => {
                let units = bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect::<Vec<_>>();
                String::from_utf16_lossy(&units)
            }
        }
    }

    pub(crate) fn hit(&self) -> StringHit {
        StringHit { offset: self.offset(), length: self.length(), value: self.decode() }
    }
}

/// Iterator over printable runs in one window.
pub struct TextRuns<'a> {
    data: &'a [u8],
    mode: TextMode,
    minimum: usize,
    offset: u64,
    units: usize,
    index: usize,
    start: Option<usize>,
    finished: bool,
}

impl<'a> TextRuns<'a> {
    fn new(data: &'a [u8], mode: TextMode, minimum: usize, offset: u64) -> Self {
        let units = data.len() / mode.unit_width();
        Self { data, mode, minimum: minimum.max(1), offset, units, index: 0, start: None, finished: false }
    }

    fn printable(&self, index: usize) -> bool {
        match self.mode {
            TextMode::Ascii => (0x20..=0x7e).contains(&self.data[index]),
            TextMode::Utf16Le => {
                let offset = index * 2;
                let unit = u16::from_le_bytes([self.data[offset], self.data[offset + 1]]);
                (0x20..=0x7e).contains(&unit)
            }
        }
    }

    fn run(&self, begin: usize, end: usize) -> TextRun<'a> {
        let range = match self.mode {
            TextMode::Ascii => begin..end,
            TextMode::Utf16Le => begin * 2..end * 2,
        };
        TextRun { data: self.data, mode: self.mode, range, offset: self.offset }
    }
}

impl<'a> Iterator for TextRuns<'a> {
    type Item = TextRun<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        loop {
            if self.index == self.units {
                self.finished = true;
                if let Some(begin) = self.start.take()
                    && self.units - begin >= self.minimum
                {
                    return Some(self.run(begin, self.units));
                }
                return None;
            }
            let index = self.index;
            self.index += 1;
            if self.printable(index) {
                if self.start.is_none() {
                    self.start = Some(index);
                }
            }
            else if let Some(begin) = self.start.take()
                && index - begin >= self.minimum
            {
                return Some(self.run(begin, index));
            }
        }
    }
}

/// Creates a lazy run iterator over one validated byte window.
pub fn runs(bytes: &[u8], mode: TextMode, min_length: usize, offset: u64, length: Option<u64>) -> Result<TextRuns<'_>> {
    let data = window(bytes, offset, length)?;
    Ok(TextRuns::new(data, mode, min_length, offset))
}

/// Extracts printable runs from one window of `bytes`.
///
/// Hits carry absolute offsets, so a non-zero [`TextOptions::offset`] is added to
/// every reported offset. In UTF-16LE mode a trailing odd byte is ignored.
/// The window must lie inside `bytes`; otherwise the returned error carries the
/// stable `binary/range` code.
pub fn extract(bytes: &[u8], options: &TextOptions) -> Result<StringsReport> {
    let runs = runs(bytes, options.mode, options.min_length, options.offset, options.length)?;
    let mut hits = Vec::new();
    let mut total = 0usize;
    for run in runs {
        if options.limit.is_none_or(|limit| total < limit) {
            hits.push(run.hit());
        }
        total += 1;
    }
    let truncated = options.limit.is_some_and(|limit| total > limit);
    Ok(StringsReport { hits, total, truncated })
}
