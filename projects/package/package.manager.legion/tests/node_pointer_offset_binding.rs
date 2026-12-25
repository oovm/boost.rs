#![cfg(all(windows, target_arch = "x86_64"))]

use package_manager_legion::product::{BuildOptions, build_project};
use std::{fs, process::Command, time::SystemTime};

#[test]
fn node_pointer_offsets_use_bytes_and_preserve_the_pointer_contract() {
    let timestamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("legion-pointer-offset-{}-{timestamp}", std::process::id()));
    fs::create_dir_all(root.join("source")).unwrap();
    fs::write(
        root.join("legion.von"),
        r#"{ name: "application", version: "workspace", artifact: "library", build: [{ target: "x86_64-pc-windows-msvc" }] }"#,
    )
    .unwrap();
    let source = r#"namespace application;
using std.primitive;
[x86_64_operator("u16.pack")] micro pack_units(values: [u16]): ◆u16 {}
[x86_64_operator("pointer.byte_offset")] micro offset_pointer(pointer: ◇u16, length: usize): ◇u16 {}
[x86_64_operator("memory.release")] micro release_buffer(pointer: ◆u8): unit {}
[export] micro read_unit(offset: i64) -> i64 {
    let values: [u16] = [55357 as u16, 56832 as u16];
    let buffer = pack_units(values);
    let pointer = offset_pointer(buffer as ◇u16, offset as usize);
    let result = (pointer as ◇u16).◇;
    release_buffer(buffer as ◆u8);
    return result as i64
}"#;
    let build = |name: &str, input: &str| {
        fs::write(root.join("source/main.v"), input).unwrap();
        build_project(&BuildOptions { project_dir: root.clone(), target: Some("node".into()), output_dir: Some(root.join(name)) })
    };
    let outcome = build("valid", source);
    assert!(outcome.ok, "{:?}", outcome.error);
    let addon = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
    let runtime = Command::new("node")
        .args(["-e", "const a = require('node:assert/strict'); const n = require(process.argv[1]); for (const [offset, value] of [[0n, 0xd83dn], [2n, 0xde00n], [4n, 0n]]) a.equal(n.readUnit(offset), value);", addon.as_str()])
        .output().expect("run Node");
    assert!(runtime.status.success(), "{}", String::from_utf8_lossy(&runtime.stderr));
    for (name, signature) in
        [("changed-pointee", "length: usize): ◇u8"), ("increased-permissions", "length: usize): ◆u16"), ("signed-offset", "length: i64): ◇u16")]
    {
        let input = source.replace("length: usize): ◇u16", signature);
        let input = if name == "signed-offset" { input.replace("offset as usize", "offset") } else { input };
        let outcome = build(name, &input);
        assert!(!outcome.ok && outcome.artifacts.is_empty(), "accepted invalid pointer contract: {name}");
        let error = outcome.error.expect("binding diagnostic");
        assert!(error.contains("pointer.byte_offset") && error.contains("指针类型"), "{error}");
    }
}
