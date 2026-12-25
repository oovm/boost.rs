use language_valkyrie::compiler::hir::{CompilerSourceGroup, ValkyrieCompiler};

#[test]
fn layout_retains_transitive_field_identity_without_widening_imports() {
    let payload = CompilerSourceGroup::single_source(
        "payload",
        "payload",
        "namespace payload; public class Payload { value: i64 }",
    );
    let wrapper = CompilerSourceGroup::single_source(
        "wrapper",
        "wrapper",
        "namespace wrapper;
         using payload.{Payload};
         public class Wrapper { nested: Payload }
         public micro create() -> Wrapper { return Wrapper { nested: Payload { value: 42 } } }
         public micro read(wrapper: Wrapper) -> i64 { return wrapper.nested.value }",
    )
    .with_direct_dependencies(vec!["payload".into()]);
    let entry = |source| {
        CompilerSourceGroup::single_source("application", "application", source)
            .with_direct_dependencies(vec!["wrapper".into()])
            .as_entry()
    };
    let compiler = ValkyrieCompiler::default();
    let application = entry(
        "namespace application;
         using wrapper.{create, read};
         [export] micro observe() -> i64 { return read(create()) }",
    );
    compiler.compile_source_groups_to_program(&[payload.clone(), wrapper.clone(), application]).expect("transitive field layout");

    let application = entry(
        "namespace application;
         using payload.{Payload};
         [export] micro observe() -> i64 { return Payload { value: 42 }.value }",
    );
    assert!(compiler.compile_source_groups_to_program(&[payload, wrapper, application]).is_err(), "layout facts must not grant visibility");
}
