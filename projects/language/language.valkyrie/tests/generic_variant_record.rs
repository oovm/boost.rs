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
