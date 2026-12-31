//! The distribution's standard library declaration environment.

use compiler_types::compiler_input::{CompilerSourceFile, CompilerSourceGroup};

mod distribution {
    include!("../../foundation/sources.rs");
}

pub(crate) const FOUNDATION_GROUP: &str = "valkyrie:foundation";
const FOUNDATION_SOURCE_PREFIX: &str = "source/foundation/";
const WORKSPACE_FOUNDATION_PREFIX: &str = "valkyrie:workspace-foundation:";

pub(crate) fn is_foundation_group(key: &str) -> bool {
    key == FOUNDATION_GROUP || workspace_foundation_owner(key).is_some()
}

pub(crate) fn workspace_foundation_owner(key: &str) -> Option<&str> {
    key.strip_prefix(WORKSPACE_FOUNDATION_PREFIX)
}

/// Mount the distribution's declaration source once, before application groups.
/// Workspace std can supply the same source files. A workspace and distribution
/// with different sources must be updated together before they can be compiled.
pub fn mount_foundation(groups: &mut Vec<CompilerSourceGroup>) -> Result<(), FoundationError> {
    if groups.iter().any(|group| is_foundation_group(&group.dependency_key)) {
        return Err(FoundationError::ReservedIdentity);
    }
    let mut files = Vec::with_capacity(distribution::SOURCES.len());
    for &(path, source) in distribution::SOURCES {
        files.push(CompilerSourceFile { path: format!("{FOUNDATION_SOURCE_PREFIX}{path}"), source: source.into() });
    }
    let mut workspace_owner = None;
    for (index, group) in groups.iter().enumerate().filter(|(_, group)| group.name == "std") {
        if workspace_owner.replace(index).is_some() {
            return Err(FoundationError::AmbiguousWorkspaceOwner);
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
    let foundation = if let Some(owner) = workspace_owner {
        // The distribution is a compatibility check. Compile the actual
        // workspace bytes and retain their source package in the split key.
        let group = &mut groups[owner];
        let (foundation, remaining) = std::mem::take(&mut group.sources).into_iter()
            .partition(|file| file.path.starts_with(FOUNDATION_SOURCE_PREFIX));
        group.sources = remaining;
        let key = format!("{WORKSPACE_FOUNDATION_PREFIX}{}", group.dependency_key);
        CompilerSourceGroup::from_source_files(&key, "std", foundation, Vec::new())
    } else {
        CompilerSourceGroup::from_source_files(FOUNDATION_GROUP, "std", files, Vec::new())
    };
    for group in groups.iter_mut() {
        group.direct_dependencies.insert(0, foundation.dependency_key.clone());
    }
    groups.insert(0, foundation);
    Ok(())
}

/// An incompatible workspace or an attempt to supply a reserved group identity.
#[derive(Debug, PartialEq, Eq)]
pub enum FoundationError {
    /// Caller supplied the reserved foundation dependency identity.
    ReservedIdentity,
    /// The standard library has no foundation source files.
    MissingWorkspaceSources,
    /// More than one workspace group claims the foundation sources.
    AmbiguousWorkspaceOwner,
    /// A workspace foundation file differs from the distribution.
    WorkspaceSourceMismatch(String),
}

impl std::fmt::Display for FoundationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReservedIdentity => write!(formatter, "source input supplies the reserved Valkyrie foundation identity"),
            Self::AmbiguousWorkspaceOwner => write!(formatter, "more than one workspace std supplies foundation sources"),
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
        let mut source = distribution.remove(0);
        source.sources[0].source = source.sources[0].source.lines().collect::<Vec<_>>().join("\r\n") + "\r\n";
        let expected = source.sources.clone();
        let mut workspace = vec![CompilerSourceGroup::from_source_files("workspace/stdlib", "std", source.sources, Vec::new())];
        workspace.push(CompilerSourceGroup::single_source("app", "app", "[export] micro value() -> bool { return true }").as_entry());
        mount_foundation(&mut workspace).unwrap();
        assert_eq!(workspace[0].sources, expected);
        assert!(workspace[1].sources.is_empty());
        let split = workspace[0].dependency_key.clone();
        assert_eq!(workspace_foundation_owner(&split), Some("workspace/stdlib"));
        assert_eq!(workspace[1].direct_dependencies, [split.clone()]);
        assert_eq!(workspace[2].direct_dependencies, [split]);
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
