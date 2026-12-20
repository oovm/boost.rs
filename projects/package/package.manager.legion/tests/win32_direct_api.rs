//! 按需 C ABI 绑定复验：直接声明系统接口不会隐式引入 C 运行时。
//!
//! Win64 上以 `[c("kernel32", "GetCurrentProcessId")]` 对照 Node 进程 PID，
//! 同时检查 `.node` 的静态导入表只包含 Node 宿主与该系统 DLL。

use std::{fs, path::PathBuf, process::Command};

use package_manager_legion::product::{BuildOptions, BuildOutcome, build_project};

const PRIMITIVES: &str = concat!(
    "namespace std.primitive;\n",
    "[primitive(\"std::primitive::i64\")] structure i64 { }\n",
    "[primitive(\"std::primitive::u32\")] structure u32 { }\n",
);

const SOURCE: &str = r#"namespace app;

[c("kernel32", "GetCurrentProcessId")]
micro current_process_id(): u32

[export]
micro process_id() -> i64 {
    return app::current_process_id() as i64
}
"#;

const MANIFEST_TEMPLATE: &str = r#"{
    name: "app",
    artifact: "library",
    build: [
        { target: "%TARGET%" }
    ]
}
"#;

fn host_triple() -> String {
    package_manager_legion::legion::TargetResolver::for_build_host().expect("探测构建宿主").host().to_string()
}

fn build_node_library(prefix: &str, source: &str) -> (BuildOutcome, PathBuf) {
    build_node_library_with_primitives(prefix, source, PRIMITIVES)
}

fn build_node_library_with_primitives(prefix: &str, source: &str, primitives: &str) -> (BuildOutcome, PathBuf) {
    let root = std::env::temp_dir().join(format!("legion-win32-direct-{prefix}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let source_dir = root.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(root.join("legions.von"), "{\n    name: \"win32-direct\",\n    members: []\n}\n").unwrap();
    fs::write(root.join("legion.von"), MANIFEST_TEMPLATE.replace("%TARGET%", &host_triple())).unwrap();
    fs::write(source_dir.join("main.v"), source).unwrap();
    fs::write(source_dir.join("core_primitive.v"), primitives).unwrap();
    let output_dir = root.join("dist").join("out");
    let outcome = build_project(&BuildOptions {
        project_dir: root.clone(),
        target: Some("node".to_string()),
        output_dir: Some(output_dir),
    });
    (outcome, root)
}

fn node_artifact(outcome: &BuildOutcome) -> PathBuf {
    outcome
        .artifacts
        .iter()
        .map(PathBuf::from)
        .find(|path| path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("node")))
        .unwrap_or_else(|| panic!("没有产出 `.node` 产物: {:?}", outcome.artifacts))
}

#[cfg(windows)]
#[test]
fn direct_kernel32_call_matches_node_process_id_without_crt_imports() {
    let (outcome, root) = build_node_library("pid", SOURCE);
    assert!(outcome.ok, "Node 扩展构建失败: {:?}", outcome.error);
    let artifact = node_artifact(&outcome);

    let script = r#"
const addon = require(process.argv[1]);
const { strictEqual } = require('node:assert/strict');
strictEqual(addon.processId(), BigInt(process.pid));
"#;
    let output = Command::new("node").args(["-e", script]).arg(&artifact).output().expect("run generated addon in Node");
    assert!(output.status.success(), "Node execution failed: {}", String::from_utf8_lossy(&output.stderr));

    let bytes = fs::read(&artifact).expect("读取 `.node` 产物");
    let image = data_binary_pe::pe::parse_pe(&bytes).expect("解析 PE 头");
    let imports = data_binary_pe::pe::read_imports(&image, &bytes).expect("读取静态导入表");
    let mut libraries: Vec<String> = imports.iter().map(|import| import.library.to_ascii_lowercase()).collect();
    libraries.sort();
    libraries.dedup();
    assert_eq!(
        libraries,
        vec!["kernel32.dll".to_string(), "node.exe".to_string()],
        "直接声明系统接口只能引入 Node 宿主与 kernel32，不得引入 C 运行时: {libraries:?}"
    );

    let _ = fs::remove_dir_all(root);
}

/// 直接 Win32 文件系统路径依赖的类型化桥：UTF-16 缓冲打包/解包与指针字节偏移。
/// 这里验证这些桥在真实 Win32 调用上可用，且不退回 u64 地址模拟。
const BRIDGE_PRIMITIVES: &str = concat!(
    "namespace std.primitive;\n",
    "[primitive(\"std::primitive::i32\")] structure i32 { }\n",
    "[primitive(\"std::primitive::i64\")] structure i64 { }\n",
    "[primitive(\"std::primitive::u8\")] structure u8 { }\n",
    "[primitive(\"std::primitive::u16\")] structure u16 { }\n",
    "[primitive(\"std::primitive::u32\")] structure u32 { }\n",
    "[primitive(\"std::primitive::u64\")] structure u64 { }\n",
    "type usize = u64;\n",
);

const BRIDGE_SOURCE: &str = r#"namespace app;

[x86_64_operator("memory.alloc")]
private micro alloc_bytes(size: usize): ◆u8 { }

[x86_64_operator("memory.release")]
private micro release_bytes(pointer: ◆u8): unit { }

[x86_64_operator("u16.pack")]
private micro pack_u16(values: [u16]): ◆u16 { }

[x86_64_operator("u16.unpack")]
private micro unpack_u16(pointer: ◇u16, length: usize): [u16] { }

[x86_64_operator("pointer.byte_offset")]
private micro offset_u16(pointer: ◆u16, offset: usize): ◆u16 { }

[x86_64_operator("array.length")]
private micro u16_array_length(values: [u16]): usize { }

[x86_64_operator("array.get")]
private micro u16_array_get(values: [u16], index: usize): u16 { }

[c("kernel32", "GetCurrentDirectoryW")]
micro get_current_directory_w(length: u32, buffer: ◆u16): u32

[c("kernel32", "lstrlenW")]
micro lstrlen_w(text: ◇u16): i32

[export]
micro current_directory_first_unit() -> i64 {
    let buffer: ◆u8 = alloc_bytes(520 as usize)
    let wide: ◆u16 = buffer as ◆u16
    let count: u32 = app::get_current_directory_w(260 as u32, wide)
    let first: u16 = wide.◇
    release_bytes(buffer)
    return first as i64
}

[export]
micro packed_utf16_length() -> i64 {
    let units: [u16] = [67 as u16, 58 as u16, 92 as u16]
    let packed: ◆u16 = pack_u16(units)
    let length: i32 = app::lstrlen_w(packed as ◇u16)
    release_bytes(packed as ◆u8)
    return length as i64
}

[export]
micro unpacked_utf16_length() -> i64 {
    let buffer: ◆u8 = alloc_bytes(4 as usize)
    let wide: ◆u16 = buffer as ◆u16
    wide.◆ = 65 as u16
    let second: ◆u16 = offset_u16(wide, 2 as usize)
    second.◆ = 66 as u16
    let units: [u16] = unpack_u16(wide as ◇u16, 2 as usize)
    let length: usize = u16_array_length(units)
    release_bytes(buffer)
    return length as i64
}

[export]
micro unpacked_utf16_first() -> i64 {
    let buffer: ◆u8 = alloc_bytes(4 as usize)
    let wide: ◆u16 = buffer as ◆u16
    wide.◆ = 65 as u16
    let second: ◆u16 = offset_u16(wide, 2 as usize)
    second.◆ = 66 as u16
    let units: [u16] = unpack_u16(wide as ◇u16, 2 as usize)
    let first: u16 = u16_array_get(units, 0 as usize)
    release_bytes(buffer)
    return first as i64
}
"#;

#[cfg(windows)]
#[test]
fn typed_utf16_bridge_calls_win32_without_address_integers() {
    let (outcome, root) = build_node_library_with_primitives("utf16-bridge", BRIDGE_SOURCE, BRIDGE_PRIMITIVES);
    assert!(outcome.ok, "Node 扩展构建失败: {:?}", outcome.error);
    let artifact = node_artifact(&outcome);
    let script = r#"
const path = require('node:path');
const { strictEqual, ok } = require('node:assert/strict');
const addonPath = path.resolve(process.argv[1]);
const before = new Set(process.report.getReport().sharedObjects.map(item => item.toLowerCase()));
const addon = require(addonPath);
const after = process.report.getReport().sharedObjects.map(item => item.toLowerCase());
const added = after.filter(item => !before.has(item));
const drive = addon.currentDirectoryFirstUnit();
ok(drive > 0n && drive < 0x10000n, `unexpected first UTF-16 unit: ${drive}`);
strictEqual(addon.packedUtf16Length(), 3n);
strictEqual(addon.unpackedUtf16Length(), 2n);
strictEqual(addon.unpackedUtf16First(), 65n);
console.log(JSON.stringify({added, addonPath: addonPath.toLowerCase()}));
"#;
    let output = Command::new("node").args(["-e", script]).arg(&artifact).output().expect("run generated addon in Node");
    assert!(output.status.success(), "Node execution failed: {}", String::from_utf8_lossy(&output.stderr));
    let report = String::from_utf8_lossy(&output.stdout);
    let report = report.trim();
    assert!(
        report.contains("\"added\":[") && report.contains("addonPath"),
        "Node 必须输出运行期加载模块报告: {report}"
    );
    let added_part = report.split("\"added\":").nth(1).unwrap_or_default();
    let added_part = added_part.split(']').next().unwrap_or_default();
    let added_count = added_part.matches(".dll").count() + added_part.matches(".node").count();
    assert!(added_count <= 1, "加载扩展不得额外引入运行期模块: {report}");
    assert!(!report.contains("interpreter_runtime_native"), "运行期不得加载解释器运行时: {report}");

    let bytes = fs::read(&artifact).expect("读取 `.node` 产物");
    let image = data_binary_pe::pe::parse_pe(&bytes).expect("解析 PE 头");
    let imports = data_binary_pe::pe::read_imports(&image, &bytes).expect("读取静态导入表");
    let delay = data_binary_pe::pe::read_delay_imports(&image, &bytes).expect("读取延迟导入表");
    let mut libraries: Vec<String> = imports.iter().map(|import| import.library.to_ascii_lowercase()).collect();
    libraries.sort();
    libraries.dedup();
    assert!(
        libraries.iter().all(|library| library == "node.exe" || library == "kernel32.dll"),
        "直接 Win32 桥产物只能导入 Node 宿主与 kernel32，实际: {libraries:?}"
    );
    assert!(delay.modules.is_empty(), "不得存在延迟加载运行时模块: {:?}", delay.modules);

    let _ = fs::remove_dir_all(root);
}
