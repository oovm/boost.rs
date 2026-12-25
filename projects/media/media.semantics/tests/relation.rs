use media_semantics::{
    Constraint, ConstraintTable, CorrespondencePair, PortName, RelationKind, RelationTable, SemanticsErrorCode,
    TargetKey, UseId,
};

fn port(text: &str) -> PortName {
    PortName::try_new(text).expect("port")
}

#[test]
fn relation_requires_declared_ports_and_explicit_correspondence() {
    let mut table = RelationTable::new();
    let use_a = UseId::from(1);
    let use_b = UseId::from(2);
    let from = table.declare_port(use_a, port("socket")).expect("socket");
    let to = table.declare_port(use_b, port("plug")).expect("plug");

    let undeclared = media_semantics::PortAddress { use_id: use_a, port: port("ghost") };
    assert_eq!(
        table.connect(RelationKind::Attach, undeclared, to.clone(), None).unwrap_err().code(),
        SemanticsErrorCode::UnknownPort
    );

    let map = table
        .add_correspondence(from.clone(), to.clone(), vec![CorrespondencePair { source: 0, target: 4 }])
        .expect("correspondence");
    let relation = table.connect(RelationKind::SurfaceCover, from.clone(), to.clone(), Some(map)).expect("connect");
    let resolved = table.resolve_unique(&from, &RelationKind::SurfaceCover).expect("unique");
    assert_eq!(resolved.id, relation);
    assert_eq!(resolved.correspondence, Some(map));
    let stored = table.correspondence(map).expect("stored");
    assert_eq!(stored.pairs, vec![CorrespondencePair { source: 0, target: 4 }], "迁移只信显式对应，不按顺序");
}

#[test]
fn ambiguous_relation_is_refused_with_complete_conflict_list() {
    let mut table = RelationTable::new();
    let use_a = UseId::from(1);
    let use_b = UseId::from(2);
    let use_c = UseId::from(3);
    let from = table.declare_port(use_a, port("socket")).expect("socket");
    let to_b = table.declare_port(use_b, port("plug")).expect("plug b");
    let to_c = table.declare_port(use_c, port("plug")).expect("plug c");

    let first = table.connect(RelationKind::Attach, from.clone(), to_b.clone(), None).expect("first attach");
    let custom = table
        .connect(RelationKind::Custom("attachment".to_owned()), from.clone(), to_b.clone(), None)
        .expect("custom kind is independent");
    assert_ne!(first, custom);

    let error = table.connect(RelationKind::Attach, from.clone(), to_c.clone(), None).unwrap_err();
    assert_eq!(error.code(), SemanticsErrorCode::AmbiguousRelation);
    let conflict = table.migration_conflict(&from, &RelationKind::Attach);
    assert!(!conflict.ambiguous, "正常提交后只有一个候选");
    assert_eq!(conflict.candidates, vec![first]);
    assert_eq!(table.resolve_unique(&from, &RelationKind::Attach).unwrap().id, first);
    assert_eq!(
        table.rebind_unique(&from, &RelationKind::Attach, to_c.clone()).expect("explicit rebind"),
        first
    );
    assert_eq!(table.resolve_unique(&from, &RelationKind::Attach).unwrap().to, to_c);

    // 旧数据迁移可带入多个候选；提交解析必须拒绝并给完整清单，直到显式退役多余候选。
    let mut legacy = RelationTable::new();
    let from = legacy.declare_port(use_a, port("socket")).expect("socket");
    let to_b = legacy.declare_port(use_b, port("plug")).expect("plug b");
    let to_c = legacy.declare_port(use_c, port("plug")).expect("plug c");
    let one = legacy.import_candidate(RelationKind::Skeleton, from.clone(), to_b, None).expect("legacy one");
    let two = legacy.import_candidate(RelationKind::Skeleton, from.clone(), to_c, None).expect("legacy two");
    let conflict = legacy.migration_conflict(&from, &RelationKind::Skeleton);
    assert!(conflict.ambiguous);
    assert_eq!(conflict.candidates, vec![one, two]);
    assert_eq!(
        legacy.resolve_unique(&from, &RelationKind::Skeleton).unwrap_err().code(),
        SemanticsErrorCode::AmbiguousRelation
    );
    legacy.retire(two).expect("explicit retire");
    assert_eq!(legacy.resolve_unique(&from, &RelationKind::Skeleton).expect("unique").id, one);
}

#[test]
fn duplicate_port_declaration_is_refused_and_constraint_groups_store_targets() {
    let mut table = RelationTable::new();
    let use_a = UseId::from(1);
    let _ = table.declare_port(use_a, port("socket")).expect("socket");
    assert_eq!(
        table.declare_port(use_a, port("socket")).unwrap_err().code(),
        SemanticsErrorCode::DuplicatePort
    );

    let mut constraints = ConstraintTable::new();
    let target = TargetKey::try_new("cell/0,0,0").expect("target");
    let group = constraints
        .create_group("grid-bounds", vec![Constraint { target: target.clone(), rule: "inside-grid" }])
        .expect("group");
    assert_eq!(constraints.group(group).expect("stored").constraints[0].target, target);
}

#[test]
fn missing_correspondence_and_missing_relation_are_explicit() {
    let mut table = RelationTable::new();
    let from = table.declare_port(UseId::from(1), port("a")).expect("a");
    let to = table.declare_port(UseId::from(2), port("b")).expect("b");
    assert_eq!(
        table.resolve_unique(&from, &RelationKind::Attach).unwrap_err().code(),
        SemanticsErrorCode::UnknownRelation
    );
    let missing = media_semantics::CorrespondenceId::from(99_u64);
    assert_eq!(
        table.connect(RelationKind::Attach, from, to, Some(missing)).unwrap_err().code(),
        SemanticsErrorCode::UnknownCorrespondence
    );
}