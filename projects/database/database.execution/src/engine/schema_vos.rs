//! The VOS schema-document boundary of the engine.
//!
//! 本地 uses **VOS for DDL and query**. It does **not** invent a private schema
//! dialect. Database-truth documents stored by
//! [`crate::engine::Connection::ensure_schema`] are VOS source text; semantic
//! checking goes through `schema-input-vos` so 本地与分布式 / tooling stay
//! aligned with the `data.text` parser and the VOS semantic contract.
//!
//! This module owns everything that touches VOS *source text*: parsing,
//! identity allocation / binding / evolution, and contract resolution. The
//! language-neutral lowering from an already-resolved contract into execution
//! handles lives in [`crate::engine::catalog`], so a host that publishes a
//! contract directly (see [`crate::engine::Connection::install_catalog`])
//! never has to pass through a VOS document at all.

use crate::engine::catalog::{self, RenameMap};
use database_types::{Error, Result};
use schema_input_vos::{
    bind_identity, evolve_identity, resolve_contract_from_bound as vos_resolve_contract,
    types::{
        FieldIdentity, IDENTITY_HISTORY_FORMAT_VERSION, IDENTITY_MANIFEST_VERSION, IdentityBoundProjection, IdentityHistory, IdentityManifest,
        ResolvedContract, SchemaProjection, TypeIdentity, VariantIdentity,
    },
};

/// Parses a VOS document through `data.text` and returns its schema projection.
///
/// Rejects NUL bytes and enforces the VOS table-primary contract before the
/// projection becomes database truth.
pub(crate) fn project_schema(document: &str) -> Result<SchemaProjection> {
    if document.contains('\0') {
        return Err(Error::Schema { message: "VOS schema document must not contain NUL bytes".into() });
    }
    schema_input_vos::validate_schema(document).map_err(|message| Error::Schema { message })
}

/// Assigns durable identities to an unreleased projection in document order.
///
/// Type IDs start at `1`; field IDs are global and start at `1`; virtual slots
/// start at `0` per type. Used only for the first persistence of a schema.
pub(crate) fn allocate_initial_manifest(projection: &SchemaProjection) -> IdentityManifest {
    let mut next_field_id = 1_u64;
    let mut types = Vec::with_capacity(projection.types.len());
    for (index, projected) in projection.types.iter().enumerate() {
        let mut fields = Vec::with_capacity(projected.fields.len());
        for (slot, field) in projected.fields.iter().enumerate() {
            fields.push(FieldIdentity {
                canonical_name: field.canonical_name.clone(),
                field_id: next_field_id,
                virtual_field_index: Some(slot as u32),
            });
            next_field_id += 1;
        }
        let mut variants = Vec::with_capacity(projected.variants.len());
        for variant in &projected.variants {
            let mut payload = Vec::with_capacity(variant.fields.len());
            for field in &variant.fields {
                payload.push(FieldIdentity { canonical_name: field.canonical_name.clone(), field_id: next_field_id, virtual_field_index: None });
                next_field_id += 1;
            }
            variants.push(schema_types::VariantIdentity { discriminant: variant.discriminant, fields: payload });
        }
        types.push(TypeIdentity { canonical_path: projected.canonical_path.clone(), type_id: index as u64 + 1, kind: projected.kind, fields, variants });
    }
    IdentityManifest { format_version: IDENTITY_MANIFEST_VERSION.to_owned(), types }
}

/// Rebuilds an identity manifest from a durable identity snapshot.
pub(crate) fn manifest_from_snapshot(snapshot: &IdentityBoundProjection) -> IdentityManifest {
    IdentityManifest {
        format_version: snapshot.manifest_version.clone(),
        types: snapshot
            .types
            .iter()
            .map(|item| TypeIdentity {
                canonical_path: item.canonical_path.clone(),
                type_id: item.type_id,
                kind: item.kind,
                fields: item
                    .fields
                    .iter()
                    .map(|field| FieldIdentity {
                        canonical_name: field.canonical_name.clone(),
                        field_id: field.field_id,
                        virtual_field_index: field.virtual_field_index,
                    })
                    .collect(),
                variants: item
                    .variants
                    .iter()
                    .map(|variant| schema_types::VariantIdentity {
                        discriminant: variant.discriminant,
                        fields: variant
                            .fields
                            .iter()
                            .map(|field| FieldIdentity { canonical_name: field.canonical_name.clone(), field_id: field.field_id, virtual_field_index: None })
                            .collect(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// Builds an empty identity history used as the base for a first publication.
pub(crate) fn empty_history() -> IdentityHistory {
    IdentityHistory {
        format_version: IDENTITY_HISTORY_FORMAT_VERSION.to_owned(),
        manifest_version: IDENTITY_MANIFEST_VERSION.to_owned(),
        revision: 0,
        layout_epoch: 0,
        snapshot: IdentityBoundProjection { manifest_version: IDENTITY_MANIFEST_VERSION.to_owned(), types: Vec::new() },
        retired_types: Vec::new(),
        retired_fields: Vec::new(),
    }
}

/// Binds an explicit identity manifest to a projection.
pub(crate) fn bind(projection: &SchemaProjection, manifest: &IdentityManifest) -> Result<IdentityBoundProjection> {
    bind_identity(projection, manifest)
        .map_err(|diagnostics| Error::Schema { message: format!("VOS identity binding failed: {diagnostics:?}") })
}

/// Applies an explicitly bound snapshot to durable identity history.
pub(crate) fn evolve(previous: &IdentityHistory, current: IdentityBoundProjection) -> Result<IdentityHistory> {
    evolve_identity(previous, current)
        .map_err(|diagnostics| Error::Schema { message: format!("VOS identity evolution failed: {diagnostics:?}") })
}

/// Resolves an already-bound projection into the strict 本地引擎-consumed contract.
pub(crate) fn resolve_contract(bound: &IdentityBoundProjection) -> Result<ResolvedContract> {
    let contract =
        vos_resolve_contract(bound).map_err(|diagnostics| Error::Schema { message: format!("VOS name resolution failed: {diagnostics:?}") })?;
    database_query::local::validate_contract_types(&contract)?;
    Ok(contract)
}

fn validate_renames(snapshot: &IdentityBoundProjection, renames: &RenameMap) -> Result<()> {
    for old_type in renames.types.keys() {
        if !snapshot.types.iter().any(|item| item.canonical_path.last() == Some(old_type)) {
            return Err(Error::Schema { message: format!("rename map refers to unknown type `{old_type}`") });
        }
    }
    for path in renames.fields.keys() {
        let known = snapshot.types.iter().any(|item| {
            item.canonical_path.last() == Some(&path.type_name) && item.fields.iter().any(|field| field.canonical_name == path.field_name)
        });
        if !known {
            return Err(Error::Schema { message: format!("rename map refers to unknown field `{}.{}`", path.type_name, path.field_name) });
        }
    }
    for path in renames.variant_fields.keys() {
        let known = snapshot.types.iter().any(|item| {
            item.canonical_path.last() == Some(&path.type_name)
                && item.variants.iter().any(|variant| {
                    variant.canonical_name == path.variant_name
                        && variant.fields.iter().any(|field| field.canonical_name == path.field_name)
                })
        });
        if !known {
            return Err(Error::Schema {
                message: format!(
                    "rename map refers to unknown variant field `{}.{}.{}`",
                    path.type_name, path.variant_name, path.field_name
                ),
            });
        }
    }
    for path in renames.fields.keys() {
        if snapshot.types.iter().any(|item| {
            item.canonical_path.last() == Some(&path.type_name)
                && item.variants.iter().flat_map(|variant| &variant.fields).any(|field| field.canonical_name == path.field_name)
        }) && !snapshot.types.iter().any(|item| {
            item.canonical_path.last() == Some(&path.type_name)
                && item.fields.iter().any(|field| field.canonical_name == path.field_name)
        }) {
            let matches = snapshot
                .types
                .iter()
                .filter(|item| item.canonical_path.last() == Some(&path.type_name))
                .flat_map(|item| item.variants.iter())
                .filter(|variant| variant.fields.iter().any(|field| field.canonical_name == path.field_name))
                .count();
            if matches != 1 {
                return Err(Error::Schema {
                    message: format!(
                        "ambiguous legacy field rename `{}.{}` across variants; use variant_fields with an explicit variant",
                        path.type_name, path.field_name
                    ),
                });
            }
        }
    }
    Ok(())
}

fn next_durable_id(ids: impl Iterator<Item = u64>) -> u64 {
    ids.max().map_or(1, |max| max + 1)
}

fn next_slot(slots: impl Iterator<Item = u32>) -> u32 {
    slots.max().map_or(0, |max| max + 1)
}

/// Builds an identity manifest for a migration, preserving durable identities.
///
/// Types and fields keep their `type_id` / `field_id` when their name matches a
/// previous identity, either directly or through `renames`. Everything else
/// receives a fresh identity above every active or retired one, and new fields
/// take the next unused virtual slot for their type.
pub(crate) fn migration_manifest(history: &IdentityHistory, projection: &SchemaProjection, renames: &RenameMap) -> Result<IdentityManifest> {
    let snapshot = &history.snapshot;
    validate_renames(snapshot, renames)?;

    let mut next_type_id =
        next_durable_id(snapshot.types.iter().map(|item| item.type_id).chain(history.retired_types.iter().map(|item| item.type_id)));
    let active_field_ids = snapshot
        .types
        .iter()
        .flat_map(|item| item.fields.iter().map(|field| field.field_id).chain(item.variants.iter().flat_map(|variant| variant.fields.iter().map(|field| field.field_id))))
        .collect::<Vec<_>>();
    let mut next_field_id = next_durable_id(active_field_ids.into_iter().chain(history.retired_fields.iter().map(|field| field.field_id)));

    let mut types = Vec::with_capacity(projection.types.len());
    for projected in &projection.types {
        let projected_name =
            projected.canonical_path.last().cloned().ok_or_else(|| Error::Schema { message: "VOS type has an empty canonical path".into() })?;
        let previous = snapshot.types.iter().find(|item| {
            item.canonical_path
                .last()
                .map(|name| renames.type_target(name).unwrap_or(name.as_str()))
                .is_some_and(|target| target == projected_name)
        });
        let (type_id, previous_type) = match previous {
            Some(previous) => (previous.type_id, Some(previous)),
            None => {
                let assigned = next_type_id;
                next_type_id += 1;
                (assigned, None)
            }
        };
        let mut slot =
            next_slot(
                previous_type.iter().flat_map(|previous| previous.fields.iter()).filter_map(|field| field.virtual_field_index).chain(
                    history.retired_fields.iter().filter(|field| field.type_id == type_id).filter_map(|field| field.virtual_field_index),
                ),
            );
        let mut fields = Vec::with_capacity(projected.fields.len());
        let mut used_field_ids = std::collections::BTreeSet::new();
        let mut used_slots = std::collections::BTreeSet::new();
        for field in &projected.fields {
            let previous_field = previous_type.and_then(|previous| {
                previous.fields.iter().find(|candidate| {
                    let previous_name = candidate.canonical_name.as_str();
                    let type_name = previous.canonical_path.last().map(String::as_str).unwrap_or_default();
                    let target = renames.field_target(type_name, previous_name).unwrap_or(previous_name);
                    target == field.canonical_name
                        && !used_field_ids.contains(&candidate.field_id)
                        && candidate.virtual_field_index.is_none_or(|slot| !used_slots.contains(&slot))
                })
            });
            let identity = match previous_field {
                Some(previous_field) => {
                    used_field_ids.insert(previous_field.field_id);
                    used_slots.extend(previous_field.virtual_field_index);
                    FieldIdentity {
                        canonical_name: field.canonical_name.clone(),
                        field_id: previous_field.field_id,
                        virtual_field_index: previous_field.virtual_field_index,
                    }
                }
                None => {
                    let assigned_slot = slot;
                    let identity = FieldIdentity {
                        canonical_name: field.canonical_name.clone(),
                        field_id: next_field_id,
                        virtual_field_index: Some(assigned_slot),
                    };
                    next_field_id += 1;
                    slot += 1;
                    used_field_ids.insert(identity.field_id);
                    used_slots.insert(assigned_slot);
                    identity
                }
            };
            fields.push(identity);
        }
        let mut variants = Vec::with_capacity(projected.variants.len());
        for variant in &projected.variants {
            let previous_variant = previous_type.and_then(|previous| {
                previous.variants.iter().find(|candidate| candidate.discriminant == variant.discriminant)
            });
            let previous_variant_name = previous_variant.map(|variant| variant.canonical_name.as_str()).unwrap_or_default();
            let type_name = previous_type
                .map(|previous| previous.canonical_path.last().map(String::as_str).unwrap_or_default())
                .unwrap_or_default();
            let mut payload = Vec::with_capacity(variant.fields.len());
            let mut used_field_ids = std::collections::BTreeSet::new();
            for field in &variant.fields {
                let previous_field = previous_variant.and_then(|previous| {
                    previous.fields.iter().find(|candidate| {
                        let previous_name = candidate.canonical_name.as_str();
                        let ordinary_name = previous_type.is_some_and(|previous| {
                            previous.fields.iter().any(|field| field.canonical_name == previous_name)
                        });
                        let legacy_target = (!ordinary_name).then(|| renames.field_target(type_name, previous_name)).flatten();
                        let target = renames
                            .variant_field_target(type_name, previous_variant_name, previous_name)
                            .or(legacy_target)
                            .unwrap_or(previous_name);
                        target == field.canonical_name && !used_field_ids.contains(&candidate.field_id)
                    })
                });
                let field_id = match previous_field {
                    Some(previous) => {
                        used_field_ids.insert(previous.field_id);
                        previous.field_id
                    }
                    None => {
                        let assigned = next_field_id;
                        next_field_id += 1;
                        assigned
                    }
                };
                payload.push(FieldIdentity { canonical_name: field.canonical_name.clone(), field_id, virtual_field_index: None });
            }
            variants.push(VariantIdentity { discriminant: variant.discriminant, fields: payload });
        }
        types.push(TypeIdentity { canonical_path: projected.canonical_path.clone(), type_id, kind: projected.kind, fields, variants });
    }
    Ok(IdentityManifest { format_version: IDENTITY_MANIFEST_VERSION.to_owned(), types })
}

/// Initial execution-facing catalog built from one validated VOS document.
///
/// This assigns a new identity set from document order. It is a fresh-document
/// projection, not a persisted identity ledger or migration. Rebuilding after
/// source reordering must not be used to replace deployed identities.
#[allow(dead_code)] // 保留为 VOS 文档边界的便捷入口，durable 路径不经过它
pub(crate) fn execution_catalog(document: &str) -> Result<catalog::ExecutionCatalog> {
    let projection = project_schema(document)?;
    let manifest = allocate_initial_manifest(&projection);
    let bound = bind(&projection, &manifest)?;
    let contract = resolve_contract(&bound)?;
    catalog::execution_catalog_from_resolved_contract(&contract)
}

const VERSION_PRAGMA: &str = "// @yydb-schema-version:";

/// Optional schema version declared in leading `//` comments.
///
/// Format: `// @yydb-schema-version: <u32>` before the first non-comment line.
pub(crate) fn document_version(document: &str) -> Option<u32> {
    for line in document.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(VERSION_PRAGMA) {
            return rest.trim().parse().ok();
        }
        if !line.is_empty() && !line.starts_with("//") {
            break;
        }
    }
    None
}

/// Version used when a schema is first persisted (`1` unless [`document_version`] is set).
pub(crate) fn initial_version(document: &str) -> u32 {
    document_version(document).unwrap_or(1)
}

/// Validate that an optional document pragma matches the expected migration target.
pub(crate) fn validate_migration_version(document: &str, expected: u32) -> Result<()> {
    if let Some(declared) = document_version(document) {
        if declared != expected {
            return Err(Error::Schema { message: format!("document declares schema version {declared}, migration expects {expected}") });
        }
    }
    Ok(())
}

/// Validate a schema document before it becomes database truth.
///
/// Uses `data.text` parsing and VOS semantic projection before persistence.
#[allow(dead_code)] // 保留为 VOS 文档边界的独立校验入口，ensure_schema 已覆盖持久化路径
pub(crate) fn validate_document(document: &str) -> Result<()> {
    if document.contains('\0') {
        return Err(Error::Schema { message: "VOS schema document must not contain NUL bytes".into() });
    }
    schema_input_vos::validate_schema(document).map(|_| ()).map_err(|message| Error::Schema { message })
}
