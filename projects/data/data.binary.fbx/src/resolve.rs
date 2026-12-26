//! Resource resolution: package-relative URIs, separator/Unicode normalization
//! and basename ambiguity handling.
//!
//! A reference resolves by its full normalized package-relative path. Two stored
//! entries that share a basename under different directories are never merged
//! by basename: if the full path does not uniquely identify one entry, the
//! resolver reports ambiguity instead of guessing.

use std::collections::BTreeMap;

use data_binary_core::validate_portable_path;

use crate::error::{FbxError, FbxErrorCode};

/// Resolves a package-relative URI to its raw bytes.
pub trait ResourceResolver {
    /// Map a file-relative reference into the caller's resource namespace.
    fn reference_uri(&self, path: &str) -> Result<String, FbxError> {
        normalize_uri(path)
    }
    /// Return the bytes stored under `normalized_uri`, if present.
    fn resolve<'a>(&'a self, normalized_uri: &str) -> Option<&'a [u8]>;

    /// All normalized URIs this resolver holds, for ambiguity inspection.
    fn normalized_keys(&self) -> &[String];
}

/// Normalize a stored or requested FBX path to a package-relative URI.
///
/// Backslashes become forward slashes, `.` segments collapse, and `..`
/// traversal or absolute shapes are rejected. Unicode is preserved verbatim.
pub fn normalize_uri(path: &str) -> Result<String, FbxError> {
    if path.contains(':') || path.starts_with(['/', '\\']) {
        return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, "invalid absolute texture path").with_uri(path));
    }
    let portable = validate_portable_path(&path.replace('\\', "/"), false)
        .map_err(|violation| FbxError::fatal(FbxErrorCode::MalformedSegment, format!("invalid texture path: {violation}"))
            .with_uri(path))?;
    Ok(portable.display())
}

/// In-memory resolver backed by a path-to-bytes map.
///
/// Construction normalizes every stored key, so both forward and back slashes
/// and equivalent spellings map to the same entry.
#[derive(Debug, Default, Clone)]
pub struct MemoryResolver {
    entries: BTreeMap<String, Vec<u8>>,
    keys: Vec<String>,
    asset_directory: Option<String>,
}

impl MemoryResolver {
    /// Build from a raw path-to-bytes map; duplicate normalized keys are an
    /// ambiguity the caller reports rather than a silent overwrite.
    pub fn from_map(raw: BTreeMap<String, Vec<u8>>) -> Result<Self, FbxError> {
        let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut keys: Vec<String> = Vec::new();
        for (path, bytes) in raw {
            let normalized = normalize_uri(&path)?;
            if entries.insert(normalized.clone(), bytes).is_some() {
                return Err(FbxError::fatal(FbxErrorCode::AmbiguousResource, "duplicate normalized resource path")
                    .with_uri(normalized));
            }
            keys.push(normalized);
        }
        Ok(Self { entries, keys, asset_directory: None })
    }

    /// Use package-root keys and resolve references relative to this asset entry.
    pub fn with_asset_entry(mut self, entry: &str) -> Result<Self, FbxError> {
        let entry = normalize_uri(entry)?;
        self.asset_directory = Some(entry.rsplit_once('/').map_or("", |pair| pair.0).to_owned());
        Ok(self)
    }

    /// Empty resolver.
    pub fn new() -> Self {
        Self::default()
    }
}

impl ResourceResolver for MemoryResolver {
    fn reference_uri(&self, path: &str) -> Result<String, FbxError> {
        let Some(directory) = &self.asset_directory else { return normalize_uri(path) };
        let path = path.replace('\\', "/");
        if path.starts_with('/') || path.contains(':') || path.is_empty() {
            return normalize_uri(&path);
        }
        let mut parts: Vec<&str> = directory.split('/').filter(|part| !part.is_empty()).collect();
        for part in path.split('/') {
            match part {
                ".." if parts.pop().is_none() => return normalize_uri("../"),
                ".." | "." | "" => (),
                _ => { normalize_uri(part)?; parts.push(part); }
            }
        }
        normalize_uri(&parts.join("/"))
    }

    fn resolve(&self, normalized_uri: &str) -> Option<&[u8]> {
        self.entries.get(normalized_uri).map(Vec::as_slice)
    }

    fn normalized_keys(&self) -> &[String] {
        &self.keys
    }
}

/// Resolve a requested URI, detecting a basename collision when the full path
/// matches nothing but one or more stored entries share the basename.
///
/// Returns `Ok(Some(bytes))` on a unique full-path match, `Ok(None)` when the
/// entry is genuinely absent, and `Err(AmbiguousResource)` when a basename
/// match would be a guess.
pub fn resolve_disambiguated<'a>(
    resolver: &'a dyn ResourceResolver,
    normalized_uri: &str,
) -> Result<Option<&'a [u8]>, FbxError> {
    if let Some(bytes) = resolver.resolve(normalized_uri) {
        return Ok(Some(bytes));
    }
    let requested_base = basename(normalized_uri);
    let collisions: Vec<&str> = resolver
        .normalized_keys()
        .iter()
        .map(String::as_str)
        .filter(|key| basename(key) == requested_base)
        .collect();
    if collisions.len() > 1 {
        return Err(FbxError::fatal(FbxErrorCode::AmbiguousResource, "multiple resources share this basename; resolve by full path")
            .with_uri(normalized_uri));
    }
    Ok(None)
}

/// The final path component of a normalized URI.
fn basename(uri: &str) -> &str {
    uri.rsplit('/').next().unwrap_or(uri)
}

/// Generic reference-graph cycle detection over an explicit edge list.
///
/// Each edge is `(from, to)`. Returns the first cycle it finds as the chain of
/// node indices, or `Ok(())` when the graph is acyclic.
pub fn find_cycle(nodes: &[String], edges: &[(usize, usize)]) -> Result<(), Vec<usize>> {
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for &(from, to) in edges {
        if from < nodes.len() && to < nodes.len() {
            adjacency[from].push(to);
        }
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Visit {
        Unvisited,
        InStack,
        Done,
    }
    let mut state = vec![Visit::Unvisited; nodes.len()];
    let mut stack: Vec<usize> = Vec::new();

    fn dfs(
        node: usize,
        adjacency: &[Vec<usize>],
        state: &mut [Visit],
        stack: &mut Vec<usize>,
    ) -> Result<(), Vec<usize>> {
        state[node] = Visit::InStack;
        stack.push(node);
        for &next in &adjacency[node] {
            match state[next] {
                Visit::Unvisited => dfs(next, adjacency, state, stack)?,
                Visit::InStack => {
                    let start = stack.iter().position(|&value| value == next).unwrap_or(0);
                    return Err(stack[start..].to_vec());
                }
                Visit::Done => {}
            }
        }
        stack.pop();
        state[node] = Visit::Done;
        Ok(())
    }

    for node in 0..nodes.len() {
        if state[node] == Visit::Unvisited {
            dfs(node, &adjacency, &mut state, &mut stack)?;
        }
    }
    Ok(())
}
