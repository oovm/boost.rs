//! Migration diagnostics for uses pinned to definition revisions (54 · A1).

use serde::{Deserialize, Serialize};

use crate::{DefinitionCatalog, DefinitionKey, DefinitionRevision, UseId, UseTable};

/// Why a use cannot be resolved cleanly against the current catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MigrationIssue {
    /// The pinned definition key is absent from the catalog.
    MissingDefinition {
        /// Offending use.
        use_id: UseId,
        /// Missing definition key.
        key: DefinitionKey,
    },
    /// The pinned revision exists but is older than the newest published one.
    StaleRevision {
        /// Offending use.
        use_id: UseId,
        /// Definition key.
        key: DefinitionKey,
        /// Revision the use pins.
        pinned: DefinitionRevision,
        /// Newest published revision.
        latest: DefinitionRevision,
    },
    /// The use names a parent that is no longer present in the table.
    OrphanParent {
        /// Offending use.
        use_id: UseId,
        /// Missing parent identity.
        parent: UseId,
    },
}

/// Result of checking every use before or after loading a scene.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    /// Issues in deterministic use-identity order; empty means clean.
    pub issues: Vec<MigrationIssue>,
}

impl MigrationReport {
    /// Whether every use resolves to an existing revision with no orphan.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }

    /// Uses whose definition is missing entirely.
    pub fn missing(&self) -> impl Iterator<Item = (UseId, &DefinitionKey)> {
        self.issues.iter().filter_map(|issue| match issue {
            MigrationIssue::MissingDefinition { use_id, key } => Some((*use_id, key)),
            _ => None,
        })
    }

    /// Uses pinned to an older revision than the catalog's latest.
    pub fn stale(&self) -> impl Iterator<Item = (UseId, &DefinitionKey, DefinitionRevision, DefinitionRevision)> {
        self.issues.iter().filter_map(|issue| match issue {
            MigrationIssue::StaleRevision { use_id, key, pinned, latest } => {
                Some((*use_id, key, *pinned, *latest))
            }
            _ => None,
        })
    }
}

/// Checks uses against immutable definitions without mutating either side.
///
/// Stale revisions are reported, never silently upgraded: a caller chooses
/// whether to rebind a use explicitly.
#[must_use]
pub fn diagnose<C>(uses: &UseTable, catalog: &DefinitionCatalog<C>) -> MigrationReport {
    let mut issues = Vec::new();
    for record in uses.iter() {
        if let Some(parent) = record.parent {
            if uses.get(parent).is_none() {
                issues.push(MigrationIssue::OrphanParent { use_id: record.id, parent });
            }
        }
        if catalog.get(&record.definition).is_none() {
            issues.push(MigrationIssue::MissingDefinition {
                use_id: record.id,
                key: record.definition.key.clone(),
            });
            continue;
        }
        if let Some(latest) = catalog.latest(&record.definition.key) {
            if latest > record.definition.revision {
                issues.push(MigrationIssue::StaleRevision {
                    use_id: record.id,
                    key: record.definition.key.clone(),
                    pinned: record.definition.revision,
                    latest,
                });
            }
        }
    }
    MigrationReport { issues }
}