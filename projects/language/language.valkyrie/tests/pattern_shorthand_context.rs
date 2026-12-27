use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

fn compile(dep: &str, app: &str) -> Result<(), String> {
    let dep_group = CompilerSourceGroup::from_source_files(
        "dep",
        "dep",
        vec![CompilerSourceFile { path: "dep.v".into(), source: dep.into() }],
        Vec::new(),
    );
    let app_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile { path: "main.v".into(), source: app.into() }],
        vec!["dep".into()],
    )
    .as_entry();
    language_valkyrie::compiler::diagnostics::pending::clear_pending_diagnostics();
    ValkyrieCompiler::default()
        .compile_source_groups_to_program(&[dep_group, app_group])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn shorthand_record_pattern_binds_and_narrows_duplicate_union_variant() {
    let dep = "namespace dep;\nunite R { Resolved { x: bool } UnknownField { field: bool, value: bool } }\nunite P { Plan { x: bool } UnknownField { field: bool, value: bool } }\n";
    let app = "namespace app;\nusing dep.{R, P, Resolved, UnknownField, Plan};\n[test]\nmicro `main`() -> unit { let p: P = g(Resolved { x: true }); return () }\nmicro g(r: R) -> P {\n    match r {\n        case Resolved { x }:\n            return Plan { x: x }\n        case UnknownField { field, value: bad_value }:\n            return UnknownField { field: field, value: true }\n    }\n}\n";
    assert_eq!(compile(dep, app), Ok(()));
}

#[test]
fn duplicate_union_variant_without_context_stays_ambiguous() {
    let dep = "namespace dep;\nunite A { Foo { x: bool } Bar }\nunite B { Foo { x: bool } Baz }\n";
    let app = "namespace app;\nusing dep.{A, B, Foo};\n[test]\nmicro `main`() -> unit { Foo { x: true }\n            return () }\n";
    let error = compile(dep, app).expect_err("duplicate variant constructor without context must stay unresolved");
    assert!(error.contains("unresolved constructor `Foo`"), "unexpected error: {error}");
}