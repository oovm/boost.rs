#![cfg(all(windows, target_arch = "x86_64"))]

use package_manager_legion::product::{BuildOptions, build_project};
use std::{fs, process::Command, time::SystemTime};

#[test]
fn object_import_requires_reference_semantics_and_preserves_aliases() {
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("object-runtime-{}-{stamp}", std::process::id()));
    fs::create_dir_all(root.join("source")).unwrap();
    fs::write(root.join("legions.von"), r#"{ name: "isolated", members: [] }"#).unwrap();
    fs::write(root.join("legion.von"), r#"{ name: "application", version: "workspace", artifact: "library", build: [{ target: "x86_64-pc-windows-msvc" }] }"#).unwrap();
    let source = r#"namespace application;
using std.primitive;
class Cell { value: i64 }
[runtime("object/v0", "same_object")] micro unrelated_name(a: Cell, b: Cell): bool
micro relay(a: Cell) -> Cell { return a }
[export] micro probe(v: i64) -> i64 {
    let a = Cell { value: v }
    let b = Cell { value: v }
    if unrelated_name(a, b) { return 1 }
    if unrelated_name(relay(a), a) { return 42 }
    return 2
}
"#;
    let build = |name: &str, input: &str| {
        fs::write(root.join("source/main.v"), input).unwrap();
        build_project(&BuildOptions { project_dir: root.clone(), target: Some("node".into()), output_dir: Some(root.join(name)) })
    };
    let result = build("valid", source);
    assert!(result.ok, "{:?}", result.error);
    let addon = result.artifacts.iter().find(|path| path.ends_with(".node")).unwrap();
    let status = Command::new("node").args(["-e", "require('node:assert/strict').equal(require(process.argv[1]).probe(7n),42n)", addon]).status().unwrap();
    assert!(status.success());
    for (name, input, diagnostic) in [
        ("value", source.replace("class Cell", "structure Cell"), "two references"),
        ("missing", source.replace("object/v0", "object/unknown"), "unresolved runtime export"),
    ] {
        let result = build(name, &input);
        assert!(!result.ok && result.artifacts.is_empty());
        assert!(result.error.as_deref().unwrap().contains(diagnostic), "{:?}", result.error);
    }
}
