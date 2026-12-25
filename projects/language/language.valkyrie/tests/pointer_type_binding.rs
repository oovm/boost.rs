use language_valkyrie::compiler::hir::{CompilerSourceGroup, ValkyrieCompiler};

#[test]
fn binds_cast_pointee_under_pointer_reads_and_writes() {
    let primitives = CompilerSourceGroup::single_source("std.primitive", "std.primitive", include_str!("support/primitives.v"));
    let source = CompilerSourceGroup::single_source(
        "application",
        "application",
        r#"namespace application; using std.primitive.{u8, u32};
            [export] micro read(pointer: ◆u8) -> u32 {
                return (pointer as ◇u32).◇
            }
            [export] micro write(pointer: ◆u8, value: u32) {
                (pointer as ◆u32).◆ = value
            }
        "#,
    )
    .with_direct_dependencies(vec!["std.primitive".into()])
    .as_entry();
    ValkyrieCompiler::default().compile_source_groups_to_program(&[primitives, source]).expect("bound pointer read and write types");
}
