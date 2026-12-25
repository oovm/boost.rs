use media_semantics::{
    DefinitionCatalog, DefinitionKey, DefinitionRef, DefinitionRevision, MigrationIssue,
    SemanticsErrorCode, UseId, UseTable, diagnose,
};

fn key(text: &str) -> DefinitionKey {
    DefinitionKey::try_new(text).expect("valid key")
}

#[test]
fn duplicate_use_shares_definition_and_stays_isolated() {
    let mut catalog = DefinitionCatalog::new();
    let first = catalog.publish(key("body"), "mesh-a").expect("publish");
    let mut uses = UseTable::new();
    let a = uses.insert("A", None, first.clone()).expect("insert A");
    let b = uses.insert("B", None, first).expect("insert B");
    let copy = uses.duplicate(a).expect("duplicate");

    assert_ne!(a, copy);
    assert_eq!(uses.get(a).unwrap().definition, uses.get(b).unwrap().definition);
    assert_eq!(uses.get(copy).unwrap().definition, uses.get(a).unwrap().definition);

    let second = catalog.publish(key("body"), "mesh-b").expect("publish");
    uses.rebind(a, second.clone()).expect("rebind A");
    assert_eq!(uses.get(a).unwrap().definition, second);
    assert_eq!(uses.get(b).unwrap().definition.revision, DefinitionRevision::first());
    assert_eq!(uses.get(copy).unwrap().definition.revision, DefinitionRevision::first());
}

#[test]
fn remove_refuses_parent_with_children_and_never_reuses_identity() {
    let mut catalog = DefinitionCatalog::new();
    let def = catalog.publish(key("brick"), "grid").expect("publish");
    let mut uses = UseTable::new();
    let parent = uses.insert("root", None, def.clone()).expect("root");
    let child = uses.insert("child", Some(parent), def).expect("child");

    assert_eq!(uses.remove(parent).unwrap_err().code(), SemanticsErrorCode::HasChildren);
    uses.remove(child).expect("remove leaf");
    let fresh = uses.insert("fresh", None, uses.get(parent).unwrap().definition.clone()).expect("insert");
    assert!(fresh.get() > child.get());
    assert!(uses.get(child).is_none());
}

#[test]
fn reparent_rejects_cycles_and_path_is_root_first() {
    let mut catalog = DefinitionCatalog::new();
    let def = catalog.publish(key("part"), "payload").expect("publish");
    let mut uses = UseTable::new();
    let root = uses.insert("root", None, def.clone()).expect("root");
    let mid = uses.insert("mid", Some(root), def.clone()).expect("mid");
    let leaf = uses.insert("leaf", Some(mid), def.clone()).expect("leaf");

    assert_eq!(uses.reparent(root, Some(leaf)).unwrap_err().code(), SemanticsErrorCode::Cycle);
    assert_eq!(uses.path(leaf).expect("path"), vec![root, mid, leaf]);

    let other = uses.insert("other", None, def).expect("other");
    uses.reparent(leaf, Some(other)).expect("reparent");
    assert_eq!(uses.path(leaf).expect("path"), vec![other, leaf]);
    assert!(uses.children(mid).next().is_none());
}

#[test]
fn stale_and_missing_definitions_are_reported_not_silently_upgraded() {
    let mut catalog = DefinitionCatalog::new();
    let v1 = catalog.publish(key("brick"), "v1").expect("publish");
    let mut uses = UseTable::new();
    let a = uses.insert("A", None, v1.clone()).expect("A");
    let missing = DefinitionRef { key: key("ghost"), revision: DefinitionRevision::first() };
    let b = uses.insert("B", None, missing).expect("B");
    let v2 = catalog.publish(key("brick"), "v2").expect("publish");

    let report = diagnose(&uses, &catalog);
    assert!(!report.is_clean());
    let stale: Vec<_> = report.stale().collect();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].0, a);
    assert_eq!(stale[0].3, v2.revision);
    assert_eq!(report.missing().count(), 1);
    assert!(report.issues.iter().any(|issue| matches!(issue, MigrationIssue::MissingDefinition { use_id, .. } if *use_id == b)));
    assert_eq!(uses.get(a).unwrap().definition, v1, "diagnosis must not mutate the use");
}

#[test]
fn uses_survive_json_reopen_and_keep_identities() {
    let mut catalog = DefinitionCatalog::new();
    let def = catalog.publish(key("part"), "payload").expect("publish");
    let mut uses = UseTable::new();
    let a = uses.insert("A", None, def).expect("A");
    let b = uses.insert("B", Some(a), uses.get(a).unwrap().definition.clone()).expect("B");
    let text = serde_json::to_string(&uses).expect("encode");
    let reopened: UseTable = serde_json::from_str(&text).expect("decode");
    assert_eq!(reopened, uses);
    assert_eq!(reopened.path(b).expect("path"), vec![a, b]);
    let next = {
        let mut copy = reopened;
        copy.insert("C", None, copy.get(a).unwrap().definition.clone()).expect("C")
    };
    assert!(next.get() > b.get(), "next identity continues after reopen");
}

#[test]
fn invalid_keys_and_unknown_uses_have_stable_codes() {
    assert_eq!(DefinitionKey::try_new("  ").unwrap_err().code(), SemanticsErrorCode::InvalidKey);
    let mut uses = UseTable::new();
    let missing = UseId::from(999_u64);
    assert_eq!(uses.remove(missing).unwrap_err().code(), SemanticsErrorCode::UnknownUse);
}