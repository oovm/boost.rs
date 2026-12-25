#![cfg(all(windows, target_arch = "x86_64"))]

use std::{fs, process::Command, time::SystemTime};

use package_manager_legion::product::{BuildOptions, build_project};

#[test]
fn node_null_pointer_binding_preserves_the_declared_pointer_type() {
    let timestamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("legion-null-pointer-{}-{timestamp}", std::process::id()));
    fs::create_dir_all(root.join("source")).unwrap();
    fs::write(
        root.join("legion.von"),
        r#"{ name: "application", version: "workspace", artifact: "library", build: [{ target: "x86_64-pc-windows-msvc" }] }"#,
    )
    .unwrap();
    let source_path = root.join("source/main.v");
    let build = |name: &str, source: &str| {
        fs::write(&source_path, source).unwrap();
        build_project(&BuildOptions { project_dir: root.clone(), target: Some("node".into()), output_dir: Some(root.join(name)) })
    };
    let source = r#"namespace application;
using std.primitive;
[x86_64_operator("pointer.null")] micro read_only_pointer(): ◇u8 {}
[x86_64_operator("pointer.null")] micro writable_pointer(): ◆u16 {}
[export] micro observe_read_only() -> i64 { return read_only_pointer() as i64 }
[export] micro observe_writable() -> i64 { return writable_pointer() as i64 }"#;
    let outcome = build("valid", source);
    assert!(outcome.ok, "{:?}", outcome.error);
    let addon = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
    let runtime = Command::new("node")
        .args(["-e", "const assert = require('node:assert/strict'); const addon = require(process.argv[1]); assert.equal(addon.observeReadOnly(), 0n); assert.equal(addon.observeWritable(), 0n);", addon.as_str()])
        .output()
        .expect("run Node");
    assert!(runtime.status.success(), "{}", String::from_utf8_lossy(&runtime.stderr));

    let integer_result = source.replace("read_only_pointer(): ◇u8", "read_only_pointer(): usize");
    let nonzero_arity = source
        .replace("read_only_pointer(): ◇u8", "read_only_pointer(value: usize): ◇u8")
        .replace("return read_only_pointer()", "return read_only_pointer(0 as usize)");
    for (name, invalid_source) in [("integer-result", integer_result), ("nonzero-arity", nonzero_arity)] {
        let outcome = build(name, &invalid_source);
        assert!(!outcome.ok && outcome.artifacts.is_empty(), "accepted invalid pointer.null signature: {name}");
        let error = outcome.error.expect("binding diagnostic");
        assert!(error.contains("pointer.null") && error.contains("要求零实参且返回原始指针"), "{error}");
    }
}
