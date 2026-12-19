//! HTML character-encoding detection for fetched bodies.
//!
//! The extractor owns the decoding step so `notedown-formats` always receives
//! UTF-8 bytes. Precedence follows the HTML standard's transport-level order:
//! BOM, `Content-Type` charset, `<meta>` charset, then UTF-8.

use crawler_types::FetchArtifact;

/// Why an HTML body could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DecodeError {
    /// The artifact has no inline body bytes.
    MissingBody,
    /// The selected encoding reported malformed byte sequences.
    Malformed {
        /// Encoding label that was applied.
        encoding: &'static str,
    },
}

impl DecodeError {
    /// Human-readable message used in the extract loss marker.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::MissingBody => "HTML body bytes are not inline and cannot be decoded".to_string(),
            Self::Malformed { encoding } => format!("HTML body contains malformed `{encoding}` byte sequences"),
        }
    }
}

/// Supported character encodings for fetched HTML.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    /// UTF-8.
    Utf8,
    /// Windows-1252 (the WHATWG replacement for ISO-8859-1 labels).
    Windows1252,
    /// UTF-16 little endian.
    Utf16Le,
    /// UTF-16 big endian.
    Utf16Be,
}

impl Encoding {
    /// HTML encoding label name reported in diagnostics.
    fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Windows1252 => "windows-1252",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
        }
    }

    /// Resolve a charset label using the WHATWG label set subset supported here.
    fn for_label(label: &str) -> Option<Self> {
        let normalized = label.trim_matches(|ch: char| ch.is_ascii_whitespace()).to_ascii_lowercase();
        match normalized.as_str() {
            "utf-8" | "utf8" | "unicode-1-1-utf-8" | "unicode11utf8" | "unicode20utf8" | "x-unicode20utf8" => Some(Self::Utf8),
            "windows-1252"
            | "cp1252"
            | "x-cp1252"
            | "iso-8859-1"
            | "iso8859-1"
            | "iso88591"
            | "iso_8859-1"
            | "iso_8859-1:1987"
            | "iso-ir-100"
            | "latin1"
            | "l1"
            | "ibm819"
            | "cp819"
            | "ansi_x3.4-1968"
            | "ascii"
            | "us-ascii"
            | "csisolatin1" => Some(Self::Windows1252),
            "utf-16" | "utf-16le" | "ucs-2" | "unicode" | "unicodefeff" => Some(Self::Utf16Le),
            "utf-16be" | "unicodefffe" => Some(Self::Utf16Be),
            _ => None,
        }
    }
}

/// Decode an HTML artifact into UTF-8 text using standard charset precedence.
pub(crate) fn decode_html(artifact: &FetchArtifact) -> Result<String, DecodeError> {
    let bytes = artifact.body_bytes().ok_or(DecodeError::MissingBody)?;
    decode_bytes(bytes, artifact.content_type.as_deref())
}

fn decode_bytes(bytes: &[u8], content_type: Option<&str>) -> Result<String, DecodeError> {
    if let Some((encoding, bom_len)) = bom_encoding(bytes) {
        return decode_with(encoding, &bytes[bom_len..]);
    }
    let encoding = content_type
        .and_then(charset_from_content_type)
        .and_then(|label| Encoding::for_label(&label))
        .or_else(|| meta_charset(bytes).and_then(|label| Encoding::for_label(&label)))
        .unwrap_or(Encoding::Utf8);
    decode_with(encoding, bytes)
}

/// Detect a byte-order mark and return the encoding plus its byte length.
fn bom_encoding(bytes: &[u8]) -> Option<(Encoding, usize)> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Some((Encoding::Utf8, 3));
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Some((Encoding::Utf16Le, 2));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Some((Encoding::Utf16Be, 2));
    }
    None
}

fn decode_with(encoding: Encoding, bytes: &[u8]) -> Result<String, DecodeError> {
    match encoding {
        Encoding::Utf8 => String::from_utf8(bytes.to_vec()).map_err(|_| DecodeError::Malformed { encoding: encoding.name() }),
        Encoding::Windows1252 => Ok(decode_windows_1252(bytes)),
        Encoding::Utf16Le => decode_utf16(bytes, true),
        Encoding::Utf16Be => decode_utf16(bytes, false),
    }
}

/// WHATWG windows-1252 decoding table for the 0x80..=0x9F range.
const WINDOWS_1252_HIGH: [u16; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x008D, 0x017D, 0x008F,
    0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
];

fn decode_windows_1252(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for &byte in bytes {
        let code = if (0x80..=0x9F).contains(&byte) { WINDOWS_1252_HIGH[(byte - 0x80) as usize] } else { u16::from(byte) };
        text.push(char::from_u32(u32::from(code)).unwrap_or('\u{FFFD}'));
    }
    text
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Result<String, DecodeError> {
    if bytes.len() % 2 != 0 {
        return Err(DecodeError::Malformed { encoding: if little_endian { "UTF-16LE" } else { "UTF-16BE" } });
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| if little_endian { u16::from_le_bytes([pair[0], pair[1]]) } else { u16::from_be_bytes([pair[0], pair[1]]) })
        .collect();
    String::from_utf16(&units).map_err(|_| {
        DecodeError::Malformed { encoding: if little_endian { "UTF-16LE" } else { "UTF-16BE" } }
    })
}

/// Extract a `charset` parameter from a `Content-Type` value.
fn charset_from_content_type(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let after = lower.split_once("charset")?.1;
    parameter_value(after, &[';', ','])
}

/// Scan the first 1024 bytes for a `<meta>` charset declaration.
fn meta_charset(bytes: &[u8]) -> Option<String> {
    let window = &bytes[..bytes.len().min(1024)];
    let lower = String::from_utf8_lossy(window).to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(offset) = lower[cursor..].find("<meta") {
        let start = cursor + offset;
        let Some(end) = lower[start..].find('>')
        else {
            break;
        };
        let tag = &lower[start..start + end];
        if let Some(label) = charset_attribute(tag) {
            return Some(label);
        }
        cursor = start + end + 1;
    }
    None
}

fn charset_attribute(tag: &str) -> Option<String> {
    parameter_value(tag.split_once("charset")?.1, &['>', '/'])
}

/// Parse the value after a `charset` token.
///
/// Accepts an optional opening quote and stops at a closing quote, a listed
/// terminator, or ASCII whitespace. The caller passes ASCII-lowercased input.
fn parameter_value(after: &str, terminators: &[char]) -> Option<String> {
    let after = after.trim_start().strip_prefix('=')?.trim_start();
    let after = after.strip_prefix(['"', '\'']).unwrap_or(after);
    let end = after.find(|ch: char| ch == '"' || ch == '\'' || ch.is_ascii_whitespace() || terminators.contains(&ch)).unwrap_or(after.len());
    let label = after[..end].trim_matches(|ch| ch == '"' || ch == '\'');
    (!label.is_empty()).then(|| label.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bom_overrides_content_type_and_meta() {
        let bytes = b"\xEF\xBB\xBF<html><head><meta charset=\"iso-8859-1\"></head></html>";
        let text = decode_bytes(bytes, Some("text/html; charset=iso-8859-1")).expect("utf8 bom wins");
        assert!(text.starts_with("<html>"));
    }

    #[test]
    fn content_type_charset_overrides_meta() {
        let html: &[u8] = b"<html><head><meta charset=\"utf-8\"></head><body>caf\xE9</body></html>";
        let text = decode_bytes(html, Some("text/html; charset=windows-1252")).expect("transport charset wins");
        assert!(text.contains("café"), "{text}");
        assert_eq!(charset_from_content_type("text/html; charset=ISO-8859-1"), Some("iso-8859-1".into()));
    }

    #[test]
    fn meta_charset_is_used_without_transport_charset() {
        let html: &[u8] = b"<html><head><meta charset=\"windows-1252\"></head><body>caf\xE9</body></html>";
        let text = decode_bytes(html, Some("text/html")).expect("meta decode");
        assert!(text.contains("café"), "{text}");
    }

    #[test]
    fn defaults_to_utf8_and_rejects_malformed_bytes() {
        let text = decode_bytes("<html><body>plain</body></html>".as_bytes(), None).expect("default utf8");
        assert!(text.contains("plain"));
        let error = decode_bytes(b"<html>\xFF\x80</html>", None).expect_err("invalid utf8");
        assert!(matches!(error, DecodeError::Malformed { encoding: "UTF-8" }));
    }
}
