#![cfg(all(windows, target_arch = "x86_64"))]

use std::{fs, process::Command, time::SystemTime};

use package_manager_legion::product::{BuildOptions, build_project};

#[test]
fn node_word_buffers_transfer_complete_code_units() {
    let timestamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("legion-word-buffer-{}-{timestamp}", std::process::id()));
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
[x86_64_operator("u16.pack")] micro pack_units(values: [u16]): ◆u16 {}
[x86_64_operator("u16.unpack")] micro unpack_units(pointer: ◇u16, count: usize): [u16] {}
[x86_64_operator("array.get")] micro get_unit(values: [u16], index: usize): u16 {}
[x86_64_operator("array.length")] micro unit_count(values: [u16]): usize {}
[x86_64_operator("long.add")] micro add_addresses(left: usize, right: usize): usize {}
[x86_64_operator("memory.release")] micro release_buffer(pointer: ◆u8): unit {}
[export] micro read_packed(offset: i64) -> i64 {
    let values: [u16] = [55357 as u16, 56832 as u16];
    let buffer = pack_units(values);
    let address: usize = add_addresses(buffer as usize, offset as usize);
    let result = (address as ◇u16).◇;
    release_buffer(buffer as ◆u8);
    return result as i64
}
[export] micro read_empty() -> i64 {
    let values: [u16] = [];
    let buffer = pack_units(values);
    let result = (buffer as ◇u16).◇;
    release_buffer(buffer as ◆u8);
    return result as i64
}
[export] micro read_unpacked(index: i64) -> i64 {
    let values: [u16] = [65535 as u16, 65280 as u16];
    let buffer = pack_units(values);
    let unpacked = unpack_units(buffer as ◇u16, 2 as usize);
    release_buffer(buffer as ◆u8);
    return get_unit(unpacked, index as usize) as i64
}
[export] micro empty_unpacked_count() -> i64 {
    let values: [u16] = [65535 as u16];
    let buffer = pack_units(values);
    let unpacked = unpack_units(buffer as ◇u16, 0 as usize);
    release_buffer(buffer as ◆u8);
    return unit_count(unpacked) as i64
}"#;
    let outcome = build("valid", source);
    assert!(outcome.ok, "{:?}", outcome.error);
    let addon = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
    let runtime = Command::new("node")
        .args([
            "-e",
            r#"
const assert = require('node:assert/strict');
const addon = require(process.argv[1]);
for (const [offset, expected] of [[0n, 0xd83dn], [2n, 0xde00n], [4n, 0n]]) assert.equal(addon.readPacked(offset), expected);
assert.equal(addon.readEmpty(), 0n);
assert.equal(addon.readUnpacked(0n), 0xffffn);
assert.equal(addon.readUnpacked(1n), 0xff00n);
assert.equal(addon.emptyUnpackedCount(), 0n);
"#,
            addon.as_str(),
        ])
        .output()
        .expect("run Node");
    assert!(runtime.status.success(), "{}", String::from_utf8_lossy(&runtime.stderr));

    for (name, invalid_source, binding) in [
        ("wrong-pack-result", source.replace("pack_units(values: [u16]): ◆u16", "pack_units(values: [u16]): ◆u8"), "u16.pack"),
        (
            "wrong-unpack-input",
            source
                .replace("unpack_units(pointer: ◇u16", "unpack_units(pointer: ◇u8")
                .replace("unpack_units(buffer as ◇u16", "unpack_units(buffer as ◇u8"),
            "u16.unpack",
        ),
    ] {
        let outcome = build(name, &invalid_source);
        assert!(!outcome.ok && outcome.artifacts.is_empty(), "accepted invalid signature: {name}");
        let error = outcome.error.expect("binding diagnostic");
        assert!(error.contains(binding) && error.contains("u16 指针"), "{error}");
    }
}
