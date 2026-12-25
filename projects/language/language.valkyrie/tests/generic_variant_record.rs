use language_valkyrie::compiler::hir::{CompilerSourceGroup, ValkyrieCompiler};

#[test]
fn generic_variant_record_has_a_distinct_declaration_and_instance_layout() {
    let primitives = CompilerSourceGroup::single_source("std.primitive", "std.primitive", include_str!("support/primitives.v"));
    let source = CompilerSourceGroup::single_source(
        "application",
        "application",
        r#"namespace application; using std.primitive.{i32};
            unite Entry<T> { Empty, [constructor] Pair { first: T, second: i32 } }
            micro select(entry: Entry<i32>) -> i32 {
                match entry { case Empty: return 0; case Pair(first, second): return first }
            }
            [export] micro observe(first: i32, second: i32) -> i32 {
                let entry: Entry<i32> = Pair(first, second); return select(entry)
            }
        "#,
    )
    .with_direct_dependencies(vec!["std.primitive".into()])
    .as_entry();
    let program = ValkyrieCompiler::default().compile_source_groups_to_program(&[primitives, source]).expect("canonical generic variant record");
    let linked = &program.mir_program().linked;
    let (nominal, payload) = linked.nominal_instances.iter().find(|(_, instance)| instance.fields.len() == 2).expect("two-field payload instance");
    assert_ne!(payload.declaration, payload.ty);
    let layout = linked.aggregate_layout_by_nominal[nominal];
    assert_eq!(linked.aggregate_layout_by_type[&payload.ty], layout);
    assert_eq!(linked.aggregate_layout_by_field[&payload.fields[0]], (layout, 0));
    assert_eq!(linked.aggregate_layout_by_field[&payload.fields[1]], (layout, 1));
}

#[test]
fn retained_open_sum_registers_payload_declaration_without_layout() {
    use compiler_types::{FieldId, Identifier, ItemId, NominalInstanceId, VariantId};
    use language_valkyrie::compiler::{
        emitter::pipeline::canonical_program_from_semantic_mir,
        mir::{MirSumDeclaration, MirSumVariant, ssa::{MirField, MirModule, type_identity_table}},
        types::hir::{GenericBinderId, GenericType, HirKind, ValkyrieType},
        valkyrie_mir::linked::NominalValueSemantics,
    };
    let sum = ItemId::from_index(0).unwrap();
    let payload = ItemId::from_index(1).unwrap();
    let parameter = GenericType {
        binder: Some(GenericBinderId { owner: sum, ordinal: 0 }),
        name: Identifier::new("T"),
        kind: HirKind::Type,
        bounds: Vec::new(),
    };
    let sum_types = vec![MirSumDeclaration {
        nominal: NominalInstanceId::from_index(0).unwrap(), declaration: Some(sum), name: "Entry".into(),
        is_unite: true, is_value_type: true, generics: vec![parameter.clone()],
        variants: vec![MirSumVariant {
            id: VariantId::from_index(0).unwrap(), declaration: Some(payload), name: "Pair".into(), tag: 0,
            fields: vec![
                MirField { id: FieldId::from_index(0).unwrap(), name: "first".into(), ty: ValkyrieType::Generic(parameter) },
                MirField { id: FieldId::from_index(1).unwrap(), name: "second".into(), ty: ValkyrieType::Integer32 { signed: true } },
            ],
            result_type: None,
        }],
    }];
    let types = type_identity_table(&[], &[], &[], &sum_types);
    let payload_type = types[&ValkyrieType::Nominal { declaration: payload, arguments: Vec::new(), primitive_identity: None }];
    let module = MirModule {
        name: "application".into(), functions: Vec::new(), structs: Vec::new(), imports: Vec::new(), external_calls: Vec::new(),
        exports: Vec::new(), entries: Vec::new(), callable_symbols: Default::default(), type_identities: types.into(),
        aggregate_layouts: Default::default(), sum_types, flags_types: Vec::new(), singleton_instances: Vec::new(),
        semantic_fragments: Vec::new(), diagnostics: Vec::new(),
    };
    let program = canonical_program_from_semantic_mir(&module).expect("payload declaration without a concrete sum instance");
    let linked = &program.linked;
    let record = linked.nominal_instances.values().find(|record| record.ty == payload_type).expect("payload declaration record");
    assert_eq!(record.declaration, payload_type);
    assert_eq!(record.semantics, NominalValueSemantics::Value);
    assert!(record.fields.is_empty());
    assert!(!linked.aggregate_layout_by_type.contains_key(&record.ty));
}
