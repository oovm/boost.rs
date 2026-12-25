//! The distribution's standard library declaration environment.

use compiler_types::compiler_input::{CompilerSourceFile, CompilerSourceGroup};

mod distribution {
    include!("../../foundation/sources.rs");
}

pub(crate) const FOUNDATION_GROUP: &str = "valkyrie:foundation";
const FOUNDATION_SOURCE_PREFIX: &str = "source/foundation/";

/// Mount the distribution's declaration source once, before application groups.
/// Workspace std can supply the same source files. A workspace and distribution
/// with different sources must be updated together before they can be compiled.
pub fn mount_foundation(groups: &mut Vec<CompilerSourceGroup>) -> Result<(), FoundationError> {
    if groups.iter().any(|group| group.dependency_key == FOUNDATION_GROUP) {
        return Err(FoundationError::ReservedIdentity);
    }
    let mut files = Vec::with_capacity(distribution::SOURCES.len());
    for &(path, source) in distribution::SOURCES {
        files.push(CompilerSourceFile { path: format!("{FOUNDATION_SOURCE_PREFIX}{path}"), source: source.into() });
    }
    for group in groups.iter() {
        if group.name != "std" {
            continue;
        }
        let workspace = group.sources.iter().filter(|file| file.path.starts_with(FOUNDATION_SOURCE_PREFIX)).collect::<Vec<_>>();
        if workspace.is_empty() {
            return Err(FoundationError::MissingWorkspaceSources);
        }
        for file in &files {
            let matches = workspace.iter().find(|input| input.path == file.path);
            if !matches.is_some_and(|input| input.source.lines().eq(file.source.lines())) {
                return Err(FoundationError::WorkspaceSourceMismatch(file.path.clone()));
            }
        }
        if let Some(extra) = workspace.iter().find(|input| !files.iter().any(|file| file.path == input.path)) {
            return Err(FoundationError::WorkspaceSourceMismatch(extra.path.clone()));
        }
    }
    for group in groups.iter_mut() {
        if group.name == "std" {
            group.sources.retain(|file| !file.path.starts_with(FOUNDATION_SOURCE_PREFIX));
        }
        group.direct_dependencies.insert(0, FOUNDATION_GROUP.into());
    }
    groups.insert(0, CompilerSourceGroup::from_source_files(FOUNDATION_GROUP, "std", files, Vec::new()));
    Ok(())
}

/// An incompatible workspace or an attempt to supply a reserved group identity.
#[derive(Debug, PartialEq, Eq)]
pub enum FoundationError {
    /// Caller supplied the reserved foundation dependency identity.
    ReservedIdentity,
    /// The standard library has no foundation source files.
    MissingWorkspaceSources,
    /// A workspace foundation file differs from the distribution.
    WorkspaceSourceMismatch(String),
}

impl std::fmt::Display for FoundationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReservedIdentity => write!(formatter, "source input supplies the reserved Valkyrie foundation identity"),
            Self::MissingWorkspaceSources => write!(formatter, "workspace std is missing the distribution foundation sources"),
            Self::WorkspaceSourceMismatch(path) => write!(formatter, "workspace std and the compiler distribution disagree on {path}"),
        }
    }
}

impl std::error::Error for FoundationError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_library_and_application_share_one_foundation_owner() {
        let mut distribution = Vec::new();
        mount_foundation(&mut distribution).unwrap();
        let source = distribution.remove(0);
        let mut workspace = vec![CompilerSourceGroup::from_source_files("workspace/stdlib", "std", source.sources, Vec::new())];
        workspace.push(CompilerSourceGroup::single_source("app", "app", "[export] micro value() -> bool { return true }").as_entry());
        mount_foundation(&mut workspace).unwrap();
        assert!(!workspace[0].sources.is_empty());
        assert!(workspace[1].sources.is_empty());
        assert_eq!(workspace[1].direct_dependencies, [FOUNDATION_GROUP]);
        assert_eq!(workspace[2].direct_dependencies, [FOUNDATION_GROUP]);
        assert_eq!(mount_foundation(&mut workspace), Err(FoundationError::ReservedIdentity));
    }

    #[test]
    fn rejects_inconsistent_workspace_without_mutating_it() {
        let mut distribution = Vec::new();
        mount_foundation(&mut distribution).unwrap();
        let mut group = distribution.remove(0);
        group.dependency_key = "workspace/stdlib".into();
        let path = group.sources[0].path.clone();
        group.sources[0].source.push_str("structure Different { }\n");
        let mut groups = vec![group.clone()];
        assert_eq!(mount_foundation(&mut groups), Err(FoundationError::WorkspaceSourceMismatch(path)));
        assert_eq!(groups, [group]);
    }
}
