//! Neutral authoring semantics shared by media products (54 · A1).
//!
//! A **definition** is immutable content with a stable [`DefinitionKey`] and a
//! monotonically increasing [`DefinitionRevision`]. A **use** is a placement of
//! one definition revision in a scene: it has its own stable [`UseId`], an
//! optional parent use, a local name and a visibility flag. Changing, copying
//! or rebinding one use never mutates another use or the shared definition.
//!
//! Domain crates keep their professional payloads (meshes, skeletons, voxel
//! grids, patterns) and embed these neutral identities instead of growing a
//! second revision/use family.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

pub mod evolution;
pub mod migration;
pub mod observation;
pub mod patch;
pub mod relation;
pub mod representation;

pub use evolution::{Evolution, EvolutionStep, RunState, replay};
pub use migration::{MigrationIssue, MigrationReport, diagnose};
pub use observation::{
    BackendSpec, CameraSnapshot, ObservationRequest, ObservationSession, ObservationTicket,
    ObservationTicketId, Observed, TimeCheckpoint, ViewKind, ViewSpec,
};
pub use patch::{ChannelKey, ImpactSet, PatchContribution, PatchId, PatchTable, TargetKey};
pub use relation::{
    Constraint, ConstraintGroup, ConstraintGroupId, ConstraintTable, Correspondence, CorrespondenceId,
    CorrespondencePair, MigrationConflict, PortAddress, PortName, PortTable, Relation, RelationId, RelationKind,
    RelationTable,
};
pub use representation::{CacheEntry, DerivedCache, RepresentationKey, RepresentationKind};

/// Stable cross-save identity of a definition.
///
/// The key is chosen once when the definition is created and survives saving,
/// re-opening, copying a use and moving the definition between catalogs. It is
/// never an array index or a display name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DefinitionKey(String);

impl DefinitionKey {
    /// Creates a key, refusing empty or whitespace-only text.
    ///
    /// # Errors
    /// Returns [`SemanticsError::InvalidKey`] when the key is empty after trim.
    pub fn try_new(text: impl Into<String>) -> Result<Self, SemanticsError> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(SemanticsError::new(
                SemanticsErrorCode::InvalidKey,
                "a definition key must not be empty",
            ));
        }
        Ok(Self(text))
    }

    /// The key text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DefinitionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Revision of one definition's content; starts at 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DefinitionRevision(u32);

impl DefinitionRevision {
    /// Revision one.
    #[must_use]
    pub const fn first() -> Self {
        Self(1)
    }

    /// Raw number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }

    /// Next revision.
    ///
    /// # Errors
    /// Refuses to wrap around `u32::MAX`.
    pub fn next(self) -> Result<Self, SemanticsError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or_else(|| {
                SemanticsError::new(
                    SemanticsErrorCode::RevisionOverflow,
                    "definition revision overflowed",
                )
            })
    }
}

/// Reference to one immutable definition revision.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DefinitionRef {
    /// Stable definition key.
    pub key: DefinitionKey,
    /// Pinned revision.
    pub revision: DefinitionRevision,
}

/// Stable identity of one use (placement). Never reused after removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UseId(u64);

impl UseId {
    /// Raw identity number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for UseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "use#{}", self.0)
    }
}

impl From<u64> for UseId {
    fn from(raw: u64) -> Self {
        Self(raw)
    }
}

/// One placement of a definition revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UseRecord {
    /// Stable use identity.
    pub id: UseId,
    /// Local display name; never used as identity.
    pub name: String,
    /// Parent use, when this use is nested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<UseId>,
    /// Pinned definition revision.
    pub definition: DefinitionRef,
    /// Whether observation should include this use and its descendants.
    pub visible: bool,
}

/// One immutable definition revision and its domain content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionEntry<C> {
    /// Neutral reference.
    pub reference: DefinitionRef,
    /// Domain payload; never mutated in place.
    pub content: C,
}

/// Every immutable revision ever published, indexed by stable key.
///
/// Publishing the same content again is still a new revision: revisions count
/// authored changes, not byte equality.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionCatalog<C> {
    entries: BTreeMap<DefinitionKey, Vec<DefinitionEntry<C>>>,
}

impl<C> Default for DefinitionCatalog<C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<C> DefinitionCatalog<C> {
    /// An empty catalog.
    #[must_use]
    pub fn new() -> Self {
        Self { entries: BTreeMap::new() }
    }

    /// Publishes content as a new revision of `key` and returns its reference.
    ///
    /// # Errors
    /// Returns [`SemanticsErrorCode::RevisionOverflow`] when the key already
    /// sits at the maximum revision.
    pub fn publish(&mut self, key: DefinitionKey, content: C) -> Result<DefinitionRef, SemanticsError> {
        let revisions = self.entries.entry(key.clone()).or_default();
        let revision = match revisions.last() {
            Some(last) => last.reference.revision.next()?,
            None => DefinitionRevision::first(),
        };
        let reference = DefinitionRef { key, revision };
        revisions.push(DefinitionEntry { reference: reference.clone(), content });
        Ok(reference)
    }

    /// The newest revision of `key`, if any.
    #[must_use]
    pub fn latest(&self, key: &DefinitionKey) -> Option<DefinitionRevision> {
        self.entries.get(key)?.last().map(|entry| entry.reference.revision)
    }

    /// Looks up one pinned revision.
    #[must_use]
    pub fn get(&self, reference: &DefinitionRef) -> Option<&DefinitionEntry<C>> {
        self.entries
            .get(&reference.key)?
            .iter()
            .find(|entry| entry.reference.revision == reference.revision)
    }

    /// Every revision of one key in publication order.
    #[must_use]
    pub fn history(&self, key: &DefinitionKey) -> &[DefinitionEntry<C>] {
        self.entries.get(key).map_or(&[], Vec::as_slice)
    }

    /// Number of distinct keys.
    #[must_use]
    pub fn key_count(&self) -> usize {
        self.entries.len()
    }
}

/// Resident table of uses with monotonic identity allocation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UseTable {
    next_id: u64,
    uses: BTreeMap<UseId, UseRecord>,
}

impl Default for UseTable {
    fn default() -> Self {
        Self::new()
    }
}

impl UseTable {
    /// An empty table whose first allocated use is `use#1`.
    #[must_use]
    pub fn new() -> Self {
        Self { next_id: 1, uses: BTreeMap::new() }
    }

    fn allocate(&mut self) -> Result<UseId, SemanticsError> {
        let id = UseId(self.next_id);
        self.next_id = self.next_id.checked_add(1).ok_or_else(|| {
            SemanticsError::new(SemanticsErrorCode::UseIdOverflow, "use identity space exhausted")
        })?;
        Ok(id)
    }

    /// Adds a new use of `definition`.
    ///
    /// # Errors
    /// Refuses an unknown parent or an exhausted identity space.
    pub fn insert(
        &mut self,
        name: impl Into<String>,
        parent: Option<UseId>,
        definition: DefinitionRef,
    ) -> Result<UseId, SemanticsError> {
        if let Some(parent) = parent {
            self.require(parent)?;
        }
        let id = self.allocate()?;
        self.uses.insert(
            id,
            UseRecord { id, name: name.into(), parent, definition, visible: true },
        );
        Ok(id)
    }

    /// Duplicates a use: a fresh identity pinned to the same definition
    /// revision, under the same parent. Later edits to either use are isolated.
    ///
    /// # Errors
    /// Refuses an unknown source use.
    pub fn duplicate(&mut self, source: UseId) -> Result<UseId, SemanticsError> {
        let record = self.require(source)?.clone();
        let id = self.allocate()?;
        self.uses.insert(id, UseRecord { id, name: record.name, parent: record.parent, definition: record.definition, visible: record.visible });
        Ok(id)
    }

    /// Removes a leaf use. Its identity is retired and never handed out again.
    ///
    /// # Errors
    /// Refuses an unknown use or one that still has child uses.
    pub fn remove(&mut self, id: UseId) -> Result<UseRecord, SemanticsError> {
        self.require(id)?;
        if self.children(id).next().is_some() {
            return Err(SemanticsError::new(
                SemanticsErrorCode::HasChildren,
                format!("use {id} still has child uses; reparent or remove them first"),
            ));
        }
        Ok(self.uses.remove(&id).expect("checked above"))
    }

    /// Rebinds one use to another definition revision, leaving every other
    /// use (including duplicates) untouched.
    ///
    /// # Errors
    /// Refuses an unknown use.
    pub fn rebind(&mut self, id: UseId, definition: DefinitionRef) -> Result<DefinitionRef, SemanticsError> {
        let record = self.uses.get_mut(&id).ok_or_else(|| unknown_use(id))?;
        Ok(std::mem::replace(&mut record.definition, definition))
    }

    /// Moves `id` under `parent` (or to the root when `None`), refusing cycles
    /// and unknown identities.
    ///
    /// # Errors
    /// Refuses an unknown use, an unknown parent, or a parent that is `id` or
    /// one of its descendants.
    pub fn reparent(&mut self, id: UseId, parent: Option<UseId>) -> Result<(), SemanticsError> {
        self.require(id)?;
        if let Some(parent) = parent {
            self.require(parent)?;
            if parent == id || self.ancestors(parent).any(|ancestor| ancestor == id) {
                return Err(SemanticsError::new(
                    SemanticsErrorCode::Cycle,
                    format!("reparenting {id} under {parent} would create a cycle"),
                ));
            }
        }
        self.uses.get_mut(&id).expect("checked above").parent = parent;
        Ok(())
    }

    /// Sets the local name and visibility of a use.
    ///
    /// # Errors
    /// Refuses an unknown use.
    pub fn update_presentation(&mut self, id: UseId, name: Option<String>, visible: Option<bool>) -> Result<(), SemanticsError> {
        let record = self.uses.get_mut(&id).ok_or_else(|| unknown_use(id))?;
        if let Some(name) = name {
            record.name = name;
        }
        if let Some(visible) = visible {
            record.visible = visible;
        }
        Ok(())
    }

    /// One use by identity.
    #[must_use]
    pub fn get(&self, id: UseId) -> Option<&UseRecord> {
        self.uses.get(&id)
    }

    /// All uses in identity order.
    pub fn iter(&self) -> impl Iterator<Item = &UseRecord> {
        self.uses.values()
    }

    /// Number of live uses.
    #[must_use]
    pub fn len(&self) -> usize {
        self.uses.len()
    }

    /// Whether the table holds no uses.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.uses.is_empty()
    }

    /// Direct children of `id` in identity order.
    pub fn children(&self, id: UseId) -> impl Iterator<Item = &UseRecord> {
        self.uses.values().filter(move |record| record.parent == Some(id))
    }

    /// The parent chain of `id`, nearest first. Stops at a missing parent.
    pub fn ancestors(&self, id: UseId) -> impl Iterator<Item = UseId> + '_ {
        let mut cursor = self.uses.get(&id).and_then(|record| record.parent);
        std::iter::from_fn(move || {
            let current = cursor?;
            cursor = self.uses.get(&current).and_then(|record| record.parent);
            Some(current)
        })
    }

    /// Root-first path from the top-level ancestor down to `id`.
    ///
    /// # Errors
    /// Refuses an unknown use.
    pub fn path(&self, id: UseId) -> Result<Vec<UseId>, SemanticsError> {
        self.require(id)?;
        let mut path = vec![id];
        path.extend(self.ancestors(id));
        path.reverse();
        Ok(path)
    }

    fn require(&self, id: UseId) -> Result<&UseRecord, SemanticsError> {
        self.uses.get(&id).ok_or_else(|| unknown_use(id))
    }
}

fn unknown_use(id: UseId) -> SemanticsError {
    SemanticsError::new(SemanticsErrorCode::UnknownUse, format!("no use with identity {id}"))
}

/// Stable error codes shared by bindings and hosts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticsErrorCode {
    /// Empty or whitespace definition key.
    InvalidKey,
    /// Unknown use identity.
    UnknownUse,
    /// Use still has children.
    HasChildren,
    /// Reparent would create a cycle.
    Cycle,
    /// Revision or identity counter exhausted.
    RevisionOverflow,
    /// Use identity counter exhausted.
    UseIdOverflow,
    /// Invalid, duplicate or missing contribution operation.
    InvalidPatch,
    /// Invalid or duplicate port declaration.
    InvalidPort,
    /// Port declared twice on one use.
    DuplicatePort,
    /// Port address was never declared.
    UnknownPort,
    /// Correspondence or relation target identity absent.
    UnknownCorrespondence,
    /// No relation candidate exists for a unique lookup.
    UnknownRelation,
    /// More than one candidate relation exists; explicit choice is required.
    AmbiguousRelation,
    /// Observation session was closed.
    SessionClosed,
    /// Ticket belongs to a different observation session.
    ForeignSession,
    /// Ticket revision is not the current revision.
    StaleRevision,
    /// Observation request is malformed (empty/duplicate channels, negative time).
    InvalidObservationRequest,
    /// A declared output channel is missing.
    MissingChannel,
    /// An undeclared output channel was produced.
    UnexpectedChannel,
    /// Evolution step is invalid (time backward, empty channel, non-finite weight).
    InvalidEvolution,
}

/// Neutral semantics failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticsError {
    code: SemanticsErrorCode,
    message: String,
}

impl SemanticsError {
    /// Builds an error.
    #[must_use]
    pub fn new(code: SemanticsErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    /// Stable machine code.
    #[must_use]
    pub fn code(&self) -> SemanticsErrorCode {
        self.code
    }

    /// Human-readable detail.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for SemanticsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for SemanticsError {}