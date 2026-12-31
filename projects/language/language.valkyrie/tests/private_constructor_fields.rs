use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

const LIBRARY: &str = r#"
namespace library;

class Marker { }

class Window {
    private payload: Marker
}

imply Window {
    micro make(value: Marker) -> Window {
        return Window { payload: value }
    }
}

class PublicWindow {
    payload: Marker
}
"#;

fn compile(app: &str) -> Result<(), String> {
    let library = CompilerSourceGroup::from_source_files(
        "library",
        "library",
        vec![CompilerSourceFile { path: "window.v".into(), source: LIBRARY.into() }],
        Vec::new(),
    );
    let app = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile { path: "app.v".into(), source: app.into() }],
        vec!["library".into()],
    )
    .as_entry();
    ValkyrieCompiler::default().compile_source_groups_to_program(&[library, app]).map(|_| ()).map_err(|error| error.to_string())
}

#[test]
fn owner_factory_and_public_aggregate_construction_work() {
    let app = r#"
namespace app;
using library.{Window, PublicWindow, Marker};
[export] micro make() -> Window { return Window::make(Marker { }) }
[export] micro make_public() -> PublicWindow { return PublicWindow { payload: Marker { } } }
"#;
    compile(app).expect("the owner factory and public constructor should be usable");
}

#[test]
fn dependency_brace_constructor_cannot_initialize_private_field() {
    let app = r#"
namespace app;
using library.{Window, Marker};
[export] micro make() -> Window { return Window { payload: Marker { } } }
"#;
    let error = compile(app).expect_err("a dependency cannot initialize a private field");
    assert!(error.contains("private field") && error.contains("payload") && error.contains("app.v"), "{error}");
}

#[test]
fn dependency_positional_constructor_cannot_initialize_private_field() {
    let app = r#"
namespace app;
using library.{Window, Marker};
[export] micro make() -> Window { return Window(Marker { }) }
"#;
    let error = compile(app).expect_err("positional construction cannot bypass private field visibility");
    assert!(error.contains("private field") && error.contains("payload") && error.contains("app.v"), "{error}");
}

#[test]
fn extending_an_imported_type_does_not_grant_its_private_constructor() {
    let app = r#"
namespace app;
using library.{Window, Marker};
imply Window {
    micro forge(value: Marker) -> Window { return Window { payload: value } }
}
[export] micro make() -> Window { return Window::forge(Marker { }) }
"#;
    let error = compile(app).expect_err("a foreign extension cannot grant itself private authority");
    assert!(error.contains("private field") && error.contains("payload") && error.contains("app.v"), "{error}");
}
