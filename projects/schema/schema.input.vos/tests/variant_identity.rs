//! Durable identity coverage for `unite` variant payload fields.

use schema_input_vos::{
    IdentityManifestProvider, bind_identity, evolve_identity, resolve_contract_from_bound, validate_schema,
};
use schema_types::{IDENTITY_HISTORY_FORMAT_VERSION, IDENTITY_MANIFEST_VERSION, IdentityBoundProjection, IdentityHistory};

const INITIAL: &str = "unite Contact {
    Email { address: utf8, label: utf8? },
    Sms { number: utf8, label: utf8? },
    None,
}
table Person { @@id: i64, contact: Contact? }
";

fn variant_field_id(manifest: &schema_types::IdentityManifest, type_name: &str, discriminant: i64, field: &str) -> u64 {
    manifest
        .types
        .iter()
        .find(|item| item.canonical_path.last().map(String::as_str) == Some(type_name))
        .and_then(|item| item.variants.iter().find(|variant| variant.discriminant == discriminant))
        .and_then(|variant| variant.fields.iter().find(|candidate| candidate.canonical_name == field))
        .unwrap_or_else(|| panic!("missing identity for {type_name} variant {discriminant} field {field}"))
        .field_id
}

fn empty_history() -> IdentityHistory {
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

#[test]
fn provider_preserves_variant_ids_across_rename_reorder_and_resolution() {
    let mut provider = IdentityManifestProvider::empty();
    let initial = validate_schema(INITIAL).expect("initial schema");
    let initial_manifest = provider.ensure(&initial).expect("allocate initial IDs");
    let address_id = variant_field_id(&initial_manifest, "Contact", 0, "address");
    let label_id = variant_field_id(&initial_manifest, "Contact", 0, "label");
    let sms_number_id = variant_field_id(&initial_manifest, "Contact", 1, "number");
    let sms_label_id = variant_field_id(&initial_manifest, "Contact", 1, "label");
    assert_ne!(label_id, sms_label_id, "same spelling in different variants still gets distinct IDs");
    assert_ne!(address_id, sms_number_id);
    assert!(initial_manifest.types.iter().all(|item| item
        .variants
        .iter()
        .flat_map(|variant| &variant.fields)
        .all(|field| field.field_id != 0 && field.virtual_field_index.is_none())));

    provider
        .rename_variant_field(&["Contact".to_owned()], 0, "address", "email")
        .expect("explicit payload rename");
    let reordered = validate_schema(
        "unite Contact {
            Email { label: utf8?, email: utf8 },
            Sms { number: utf8, label: utf8? },
            None,
        }
        table Person { @@id: i64, contact: Contact? }",
    )
    .expect("reordered schema");
    let reordered_manifest = provider.ensure(&reordered).expect("preserve IDs after rename/reorder");
    assert_eq!(variant_field_id(&reordered_manifest, "Contact", 0, "email"), address_id);
    assert_eq!(variant_field_id(&reordered_manifest, "Contact", 0, "label"), label_id);

    let bound = bind_identity(&reordered, &reordered_manifest).expect("bind variant IDs");
    let resolved = resolve_contract_from_bound(&bound).expect("resolve contract");
    resolved.validate().expect("strict resolved contract");
    let contact = resolved.types.iter().find(|item| item.canonical_path.last().map(String::as_str) == Some("Contact")).unwrap();
    let email = &contact.variants[0].fields.iter().find(|field| field.canonical_name == "email").unwrap();
    assert_eq!(email.field_id, address_id, "resolve keeps the durable payload ID");

    let history = evolve_identity(&empty_history(), bound).expect("initial evolution");
    let history_json = history.to_json().expect("history JSON");
    let restored = IdentityHistory::from_json(&history_json).expect("strict history roundtrip");
    assert_eq!(restored.snapshot, history.snapshot);
}

#[test]
fn provider_retires_removed_variant_fields_and_allocates_fresh_ids() {
    let mut provider = IdentityManifestProvider::empty();
    let initial = validate_schema(INITIAL).expect("initial schema");
    let initial_manifest = provider.ensure(&initial).expect("initial IDs");
    let removed_id = variant_field_id(&initial_manifest, "Contact", 1, "number");

    let changed = validate_schema(
        "unite Contact {
            Email { address: utf8, label: utf8? },
            Sms { code: utf8, label: utf8? },
            None,
        }
        table Person { @@id: i64, contact: Contact? }",
    )
    .expect("changed schema");
    let changed_manifest = provider.ensure(&changed).expect("reconcile removal and addition");
    let new_id = variant_field_id(&changed_manifest, "Contact", 1, "code");
    assert_ne!(new_id, removed_id);
    assert!(provider.retired_field_ids().contains(&removed_id));

    let bound = bind_identity(&changed, &changed_manifest).expect("bind changed manifest");
    // Verify retirement through a real previous snapshot.
    let initial_bound = bind_identity(&initial, &initial_manifest).expect("bind initial");
    let initial_history = evolve_identity(&empty_history(), initial_bound).expect("initial history");
    let changed_history = evolve_identity(&initial_history, bound).expect("evolve from active history");
    let tombstone = changed_history.retired_fields.iter().find(|field| field.field_id == removed_id).expect("payload tombstone");
    assert_eq!(tombstone.virtual_field_index, None);
    assert!(!changed_history.retired_fields.iter().any(|field| field.field_id == new_id));
}
