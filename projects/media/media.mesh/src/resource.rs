//! Relative resource resolution for exchanged model files.
//!
//! glTF, OBJ/MTL, STL and MQO reference companion files (buffers, textures,
//! material libraries) by a text URI that is relative to the document that
//! names it. This module turns that URI into the bytes the importer actually
//! reads, applying the same rules to every format:
//!
//! - forward and backward slashes are equivalent;
//! - percent-encoded UTF-8 segments are decoded;
//! - `.` and `..` segments are collapsed;
//! - the match is on the whole normalized path, never on the basename;
//! - two entries that share a basename in different directories are an
//!   ambiguity, not a guess, and are refused with both paths named.
//!
//! A resource set is built once from a host-supplied path-to-bytes map. The
//! host is responsible for reading the bytes from disk; this layer never
//! opens a file, fetches a network URL or invokes an external process.

use std::collections::BTreeMap;

use media_types::Error;

/// Companion resources an importer may read, indexed by normalized relative path.
#[derive(Clone, Debug, Default)]
pub struct ResourceSet {
    /// Normalized relative path to raw bytes, in insertion order.
    entries: Vec<(String, Vec<u8>)>,
}

impl ResourceSet {
    /// Builds a set from a raw path-to-bytes map.
    ///
    /// Every key is normalized the same way a referenced URI is, so a host
    /// may hand over either forward or backslash paths, encoded or plain.
    pub fn from_map(resources: &BTreeMap<String, Vec<u8>>) -> Self {
        let mut entries = Vec::with_capacity(resources.len());
        for (path, bytes) in resources {
            entries.push((normalize(path), bytes.clone()));
        }
        Self { entries }
    }

    /// Resolves one referenced URI to its bytes.
    ///
    /// # Errors
    /// An absolute network or `file:` URI, an inline `data:` URI, a
    /// percent-encoding that is not valid UTF-8, a missing resource, or a
    /// basename match that is ambiguous across directories.
    pub fn resolve(&self, uri: &str) -> Result<&[u8], Error> {
        let reference = uri.trim();
        if reference.is_empty() {
            return Err(Error::invalid_input("resource uri is empty"));
        }
        if let Some(rest) = reference.strip_prefix("data:") {
            return Err(Error::invalid_input(format!(
                "inline data uri is not carried as an external resource (`{}`)",
                truncate(rest, 24)
            )));
        }
        if reference.contains("://") {
            return Err(Error::invalid_input(format!(
                "absolute resource uri `{reference}` cannot be fetched offline; only relative companion files are read"
            )));
        }
        let without_query = match reference.split_once('#') {
            Some((before, _)) => before,
            None => reference,
        };
        let without_query = match without_query.split_once('?') {
            Some((before, _)) => before,
            None => without_query,
        };
        let decoded = percent_decode(without_query)?;
        let normalized = normalize(&decoded);
        if normalized.is_empty() {
            return Err(Error::invalid_input(format!("resource uri `{uri}` resolves to an empty path")));
        }
        if let Some((_, bytes)) = self.entries.iter().find(|(path, _)| *path == normalized) {
            return Ok(bytes);
        }
        // No whole-path match. Refuse to guess by basename; if several entries
        // share that basename in different directories the failure is an
        // ambiguity, otherwise it is a plain missing resource.
        let target_basename = basename(&normalized);
        let collisions: Vec<&str> = self
            .entries
            .iter()
            .filter(|(path, _)| basename(path) == target_basename)
            .map(|(path, _)| path.as_str())
            .collect();
        if collisions.len() > 1 {
            return Err(Error::invalid_input(format!(
                "resource `{uri}` matches several entries by name: {}",
                collisions.join(", ")
            ))
            .with_context("resource", uri.to_owned()));
        }
        Err(Error::invalid_input(format!("resource `{uri}` is missing from the companion files"))
            .with_context("resource", uri.to_owned()))
    }

    /// Whether the set holds no resources at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Decodes percent escapes into UTF-8 text.
fn percent_decode(input: &str) -> Result<String, Error> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let (Some(high), Some(low)) = (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2])) else {
                return Err(Error::invalid_input(format!("resource uri `{input}` has a malformed percent escape")));
            };
            out.push(high << 4 | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).map_err(|_| Error::invalid_input(format!("resource uri `{input}` is not valid UTF-8 after decoding")))
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Normalizes a relative path: slashes, dot segments and leading separators.
fn normalize(input: &str) -> String {
    let unified = input.replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    for segment in unified.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    segments.join("/")
}

/// The last path component, used only to report basename collisions.
fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn truncate(input: &str, limit: usize) -> &str {
    input.get(..limit.min(input.len())).unwrap_or(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
        pairs.iter().map(|(path, bytes)| (path.to_string(), bytes.to_vec())).collect()
    }

    #[test]
    fn resolves_an_exact_relative_path() {
        let set = ResourceSet::from_map(&map(&[("textures/checker.png", b"png")]));
        assert_eq!(set.resolve("textures/checker.png").expect("found"), b"png");
    }

    #[test]
    fn accepts_backslashes_dot_segments_and_percent_encoding() {
        let set = ResourceSet::from_map(&map(&[("textures/模型/checker.png", b"png")]));
        assert_eq!(set.resolve("textures\\模型\\checker.png").expect("backslash"), b"png");
        assert_eq!(set.resolve("textures/./模型/../模型/checker.png").expect("dot segments"), b"png");
        assert_eq!(
            set.resolve("textures/%E6%A8%A1%E5%9E%8B/checker.png").expect("percent encoded"),
            b"png"
        );
    }

    #[test]
    fn refuses_a_basename_guess_when_the_name_shares_a_directory() {
        let set = ResourceSet::from_map(&map(&[("textures/checker.png", b"one"), ("icons/checker.png", b"two")]));
        let err = set.resolve("checker.png").expect_err("ambiguous");
        assert!(err.message.contains("several entries"), "{}", err.message);
        assert!(err.message.contains("textures/checker.png"));
        assert!(err.message.contains("icons/checker.png"));
        // The exact path still wins and is not confused by the collision.
        assert_eq!(set.resolve("textures/checker.png").expect("exact"), b"one");
    }

    #[test]
    fn reports_a_plain_missing_resource() {
        let set = ResourceSet::from_map(&map(&[("textures/checker.png", b"png")]));
        let err = set.resolve("textures/other.png").expect_err("missing");
        assert!(err.message.contains("missing"), "{}", err.message);
    }

    #[test]
    fn rejects_inline_data_and_absolute_uris() {
        let set = ResourceSet::default();
        assert!(set.resolve("data:image/png;base64,AAAA").is_err());
        assert!(set.resolve("https://example.com/checker.png").is_err());
        assert!(set.resolve("file:///checker.png").is_err());
    }

    #[test]
    fn rejects_malformed_percent_encoding() {
        let set = ResourceSet::default();
        assert!(set.resolve("textures/checker%2.png").is_err());
    }
}
