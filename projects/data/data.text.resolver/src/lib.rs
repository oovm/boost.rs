#![warn(missing_docs)]
#![doc = include_str!("readme.md")]

use data_text_symbols::SymbolInformation;
use std::{collections::HashMap, path::PathBuf};
use boost_url::Url;

use std::sync::{Mutex, RwLock};

/// Trait for resolving module imports to file URIs.
pub trait ModuleResolver: Send + Sync {
    /// Resolve an import path relative to a base URI.
    fn resolve(&self, base_uri: &str, import_path: &str) -> Option<String>;
}

/// A standard resolver that handles relative and absolute file paths.
pub struct StandardResolver {
    /// The list of root directories to search for modules.
    root_dirs: RwLock<Vec<PathBuf>>,
}

impl StandardResolver {
    /// Creates a new standard resolver with the given root directories.
    pub fn new(root_dirs: Vec<PathBuf>) -> Self {
        Self { root_dirs: RwLock::new(root_dirs) }
    }

    /// Update the root directories used for resolution.
    pub fn set_root_dirs(&self, root_dirs: Vec<PathBuf>) {
        if let Ok(mut dirs) = self.root_dirs.write() {
            *dirs = root_dirs;
        }
    }
}

impl ModuleResolver for StandardResolver {
    fn resolve(&self, base_uri: &str, import_path: &str) -> Option<String> {
        let root_dirs = self.root_dirs.read().ok()?;

        if let Ok(base_url) = Url::parse(base_uri) {
            if let Ok(base_path) = base_url.to_file_path() {
                let base_dir = base_path.parent()?;
                let resolved_path = base_dir.join(import_path);

                if resolved_path.exists() {
                    return Url::from_file_path(resolved_path).ok().map(|u| u.to_string());
                }
            }
        }

        // Try root directories (like PYTHONPATH or node_modules logic)
        for root in root_dirs.iter() {
            let resolved_path = root.join(import_path);
            if resolved_path.exists() {
                return Url::from_file_path(resolved_path).ok().map(|u| u.to_string());
            }
        }

        None
    }
}

/// Global symbol table that stores symbols across the entire workspace.
pub struct GlobalSymbolTable {
    /// Map of URI to symbols defined in that file.
    file_symbols: Mutex<HashMap<String, Vec<SymbolInformation>>>,
    /// Map of fully qualified name to symbol information.
    qualified_symbols: Mutex<HashMap<String, SymbolInformation>>,
}

impl GlobalSymbolTable {
    /// Creates a new, empty `GlobalSymbolTable`.
    pub fn new() -> Self {
        Self { file_symbols: Mutex::new(HashMap::new()), qualified_symbols: Mutex::new(HashMap::new()) }
    }

    /// Add or update symbols for a file.
    pub fn update_file_symbols(&self, uri: String, symbols: Vec<SymbolInformation>) {
        let mut file_symbols = self.file_symbols.lock().unwrap_or_else(|error| error.into_inner());
        let mut qualified_symbols = self.qualified_symbols.lock().unwrap_or_else(|error| error.into_inner());
        // Remove old qualified symbols for this file
        if let Some(old_symbols) = file_symbols.remove(&uri) {
            for sym in old_symbols {
                let fqn = self.make_qualified_name(&sym);
                qualified_symbols.remove(&fqn);
            }
        }

        // Add new symbols
        for sym in &symbols {
            let fqn = self.make_qualified_name(sym);
            qualified_symbols.insert(fqn, sym.clone());
        }
        file_symbols.insert(uri, symbols);
    }

    fn make_qualified_name(&self, sym: &SymbolInformation) -> String {
        match &sym.container_name {
            Some(container) => format!("{}::{}", container, sym.name),
            None => sym.name.clone(),
        }
    }

    /// Lookup a symbol by its fully qualified name.
    pub fn lookup(&self, fqn: &str) -> Option<SymbolInformation> {
        let qualified_symbols = self.qualified_symbols.lock().unwrap_or_else(|error| error.into_inner());
        qualified_symbols.get(fqn).cloned()
    }

    /// Get all symbols defined in a specific file.
    pub fn query_file(&self, uri: &str) -> Vec<SymbolInformation> {
        let file_symbols = self.file_symbols.lock().unwrap_or_else(|error| error.into_inner());
        file_symbols.get(uri).cloned().unwrap_or_default()
    }

    /// Find all symbols matching a query (for workspace/symbol).
    pub fn query(&self, query: &str) -> Vec<SymbolInformation> {
        let qualified_symbols = self.qualified_symbols.lock().unwrap_or_else(|error| error.into_inner());
        qualified_symbols.iter().filter(|(key, _)| key.contains(query)).map(|(_, value)| value.clone()).collect()
    }
}

impl Default for GlobalSymbolTable {
    fn default() -> Self {
        Self::new()
    }
}
