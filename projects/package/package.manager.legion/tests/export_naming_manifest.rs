//! 导出命名合同的端到端验收：语言侧冻结源码名，各目标所有者按自己的命名合同投影，
//! 投影结果与源码名一起进入 `run-contracts.txt` 的 `library_exports`。
//!
//! 覆盖：
//! - 普通 DLL（c-abi）：公开名就是源码名，`case:` 注解在本 lane 被忽略；
//! - Node 扩展（node-api）：无注解源码名自动 camelCase 投影，有注解用注解名；
//! - wasm library：有注解用注解名，无注解用源码名；
//! - Node 投影碰撞（`foo_bar` 与 `fooBar`）：构建失败且诊断同时列出两处源码名，
//!   普通 DLL 同源工程不失败。

use std::{fs, path::PathBuf};

use package_manager_legion::{
    legion::cmds::run::ExecutionManifest,
    product::{BuildOptions, BuildOutcome, build_project},
};

const PRIMITIVES: &str = concat!(
    "namespace std.primitive;\n",
    "[primitive(\"std::primitive::i32\")] structure i32 { }\n",
    "[primitive(\"std::primitive::i64\")] structure i64 { }\n",
);

/// 无注解 `move_zeroes` + `case: "camelCase"` 注解的 `two_sum`。
const LIB_SOURCE: &str = r#"namespace app;

[export]
micro move_zeroes(x: i64) -> i64 {
    return x
}

[export(case: "camelCase")]
micro two_sum(a: i64, b: i64) -> i64 {
    return a
}
"#;

/// 数组形参导出：托管 lane 的入口 ABI 事实不再被 argv 编组能力限制。
/// 入口仍然冻结签名，只是不生成 argv launcher。
const ARRAY_SOURCE: &str = r#"namespace app;

[export]
micro first_or_zero(xs: [i64]) -> i64 {
    return 0
}
"#;

/// 普通共享库的窄整型载体：`i32` 标量与 `[i32]` 数组按结构标签进入清单，
/// 不退化为 `[i32]` 这类 Display 文本。
const NARROW_SOURCE: &str = r#"namespace app;

[export]
micro narrow_pair(x: i32, xs: [i32]) -> i32 {
    return x
}
"#;

/// `foo_bar` 与 `fooBar` 在 Node camelCase 投影下撞同一公开名。
const COLLISION_SOURCE: &str = r#"namespace app;

[export]
micro foo_bar(x: i64) -> i64 {
    return x
}

[export]
micro fooBar(x: i64) -> i64 {
    return x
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

/// manifest 的 `build.target` 只能是平台身份；`native` / `node` / `python` 是
/// 请求层占位符，经 `BuildOptions.target`（作者面目标标签）由 `TargetResolver`
/// 展开，不再被平台身份解析直接探测本机。占位符请求对应的 manifest 字段写
/// 构建宿主的真实三元组。
fn host_triple() -> String {
    package_manager_legion::legion::TargetResolver::for_build_host().expect("探测构建宿主").host().to_string()
}

/// manifest 的平台身份字段：占位符请求展开为构建宿主三元组，显式目标原样写入。
fn manifest_target_for(target: &str) -> String {
    if matches!(target, "node" | "python" | "native") { host_triple() } else { target.to_string() }
}

fn build_library(prefix: &str, source: &str, target: &str) -> (BuildOutcome, PathBuf) {
    build_library_with_manifest_target(prefix, source, &manifest_target_for(target), target)
}

fn build_library_with_manifest_target(prefix: &str, source: &str, manifest_target: &str, target: &str) -> (BuildOutcome, PathBuf) {
    let root = std::env::temp_dir().join(format!("legion-export-naming-{prefix}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let source_dir = root.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(
        root.join("legions.von"),
        r#"{
    name: "export-naming",
    members: []
}
"#,
    )
    .unwrap();
    fs::write(root.join("legion.von"), MANIFEST_TEMPLATE.replace("%TARGET%", manifest_target)).unwrap();
    fs::write(source_dir.join("main.v"), source).unwrap();
    fs::write(source_dir.join("core_primitive.v"), PRIMITIVES).unwrap();
    let output_dir = root.join("dist").join("out");
    let outcome = build_project(&BuildOptions { project_dir: root.clone(), target: Some(target.to_string()), output_dir: Some(output_dir) });
    (outcome, root)
}

fn build_library_with_name(prefix: &str, project_name: &str, source: &str, target: &str) -> (BuildOutcome, PathBuf) {
    let manifest_target = manifest_target_for(target);
    let root = std::env::temp_dir().join(format!("legion-export-naming-{prefix}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let source_dir = root.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(
        root.join("legions.von"),
        r#"{
    name: "export-naming",
    members: []
}
"#,
    )
    .unwrap();
    let manifest = MANIFEST_TEMPLATE.replace("%TARGET%", &manifest_target).replace("name: \"app\"", &format!("name: \"{project_name}\""));
    fs::write(root.join("legion.von"), manifest).unwrap();
    fs::write(source_dir.join("main.v"), source).unwrap();
    fs::write(source_dir.join("core_primitive.v"), PRIMITIVES).unwrap();
    let output_dir = root.join("dist").join("out");
    let outcome = build_project(&BuildOptions { project_dir: root.clone(), target: Some(target.to_string()), output_dir: Some(output_dir) });
    (outcome, root)
}

#[test]
fn linux_library_declares_the_source_import_dependency() {
    let source = r#"namespace app;

[c("libc.so.6", "abs")]
micro absolute(value: i32): i32

[export]
micro foreign_abs(value: i64) -> i64 {
    return app::absolute(value as i32) as i64
}
"#;
    let (outcome, root) = build_library("linux-c-import", source, "x86_64-unknown-linux-gnu");
    assert!(outcome.ok, "ELF library build failed: {:?}", outcome.error);
    let artifact = outcome.artifacts.iter().find(|path| path.ends_with(".so")).expect("shared object");
    let bytes = fs::read(artifact).expect("read emitted ELF");
    let dynamic = data_binary_pe::elf::read_dynamic(&bytes).expect("read dynamic segment");
    assert_eq!(dynamic.needed, ["libc.so.6"]);
    let _ = fs::remove_dir_all(root);
}

#[cfg(all(target_arch = "x86_64", any(windows, all(target_os = "linux", target_env = "gnu"))))]
#[test]
fn node_extension_calls_a_declared_c_import() {
    let library = if cfg!(windows) { "msvcrt" } else { "libc.so.6" };
    let source = r#"namespace app;

[c("%LIBRARY%", "abs")]
micro absolute(value: i32): i32

[export]
micro foreign_abs(value: i64) -> i64 {
    return app::absolute(value as i32) as i64
}
"#
    .replace("%LIBRARY%", library);
    let (outcome, root) = build_library("node-c-import", &source, "node");
    assert!(outcome.ok, "Node extension build failed: {:?}", outcome.error);
    let artifact = outcome.artifacts.iter().find(|path| path.ends_with(".node")).expect("generated Node extension");
    let platform_tag = if cfg!(windows) { "win32-x64-msvc" } else { "linux-x64-gnu" };
    assert!(artifact.ends_with(&format!(".{platform_tag}.node")), "Node extension must carry resolved platform tag: {artifact}");
    let result = std::process::Command::new("node")
        .args([
            "-e",
            "const a = require(process.argv[1]); const eq = require('node:assert/strict').strictEqual; eq(a.foreignAbs(-42n), 42n); eq(a.foreignAbs(17n), 17n);",
        ])
        .arg(artifact)
        .output()
        .expect("run generated addon in Node");
    assert!(result.status.success(), "Node execution failed: {}", String::from_utf8_lossy(&result.stderr));
    let _ = fs::remove_dir_all(root);
}

#[cfg(all(target_arch = "x86_64", any(windows, all(target_os = "linux", target_env = "gnu"))))]
#[test]
fn node_extension_separates_product_base_name_from_package_name() {
    let root = std::env::temp_dir().join(format!("legion-product-naming-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let source_dir = root.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(root.join("legions.von"), "{\n    name: \"legion-product-naming\",\n    members: []\n}\n").unwrap();
    fs::write(
        root.join("legion.von"),
        format!(
            "{{\n    name: \"legion.node\",\n    product: \"legion\",\n    artifact: \"library\",\n    build: [\n        {{ target: \"{}\" }}\n    ]\n}}\n",
            host_triple()
        ),
    )
    .unwrap();
    fs::write(source_dir.join("main.v"), LIB_SOURCE).unwrap();
    fs::write(source_dir.join("core_primitive.v"), PRIMITIVES).unwrap();
    let output_dir = root.join("dist").join("out");
    let outcome = build_project(&BuildOptions {
        project_dir: root.clone(),
        target: Some("node".to_string()),
        output_dir: Some(output_dir),
    });
    assert!(outcome.ok, "Node extension build failed: {:?}", outcome.error);
    let platform_tag = if cfg!(windows) { "win32-x64-msvc" } else { "linux-x64-gnu" };
    let expected_name = format!("legion.{platform_tag}.node");
    let artifact = outcome.artifacts.iter().find(|path| path.ends_with(&expected_name)).expect("product-named Node extension");
    assert!(!artifact.ends_with("legion.node.node"), "package name must not leak into artifact file name");
    let _ = fs::remove_dir_all(root);
}

#[cfg(all(target_arch = "x86_64", any(windows, all(target_os = "linux", target_env = "gnu"))))]
#[test]
fn node_extension_writes_counted_utf8_to_redirected_stdout() {
    let source = r#"namespace app;

[x86_64_operator("console.write")]
micro write_console(handle: i64, text: utf8): unit

[export]
micro print_text(text: utf8): i64 {
    app::write_console(%HANDLE%, text)
    return 17
}
"#
    .replace("%HANDLE%", if cfg!(windows) { "-11" } else { "1" });
    let (outcome, root) = build_library("node-console-bytes", &source, "node");
    assert!(outcome.ok, "Node extension build failed: {:?}", outcome.error);
    let artifact = outcome.artifacts.iter().find(|path| path.ends_with(".node")).expect("generated Node extension");
    let result = std::process::Command::new("node")
        .args([
            "-e",
            "const a = require(process.argv[1]); const { strictEqual } = require('node:assert/strict'); strictEqual(a.printText(String.fromCodePoint(0x4e2d, 0x1f600, 0, 0x7a)), 17n);",
        ])
        .arg(artifact)
        .output()
        .expect("run generated addon in Node");
    assert!(result.status.success(), "Node execution failed: {}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(result.stdout, "中😀\0z".as_bytes());
    let _ = fs::remove_dir_all(root);
}

#[cfg(all(target_arch = "x86_64", any(windows, all(target_os = "linux", target_env = "gnu"))))]
#[test]
fn node_extension_packs_utf8_slots_into_contiguous_bytes() {
    let source = r#"namespace app;

[export]
micro echo_text(text: utf8) -> utf8 {
    return text
}
"#;
    let (outcome, root) = build_library("node-pack-bytes", source, "node");
    assert!(outcome.ok, "Node extension build failed: {:?}", outcome.error);
    let artifact = outcome.artifacts.iter().find(|path| path.ends_with(".node")).expect("generated Node extension");
    let script = r#"
const { echoText } = require(process.argv[1]);
const { strictEqual } = require('node:assert/strict');
for (const text of ['', 'ASCII', String.fromCodePoint(0x4e2d, 0x1f600, 0, 0x7a)]) strictEqual(echoText(text), text);
"#;
    let result = std::process::Command::new("node").args(["-e", script]).arg(artifact).output().expect("run generated addon in Node");
    assert!(result.status.success(), "Node execution failed: {}", String::from_utf8_lossy(&result.stderr));
    let _ = fs::remove_dir_all(root);
}

fn manifest_at(outcome: &BuildOutcome) -> ExecutionManifest {
    let artifact = PathBuf::from(outcome.artifacts.first().expect("库交付至少有一个产物"));
    let dir = artifact.parent().expect("产物在输出目录内");
    ExecutionManifest::read_from_output_dir(dir).expect("读取 run-contracts.txt").expect("库构建必须写出 execution manifest")
}

fn export_of(manifest: &ExecutionManifest, source_name: &str) -> package_manager_legion::legion::cmds::run::LibraryExportIndexEntry {
    manifest
        .library_exports
        .iter()
        .find(|export| export.source_name == source_name)
        .unwrap_or_else(|| panic!("清单缺少源码名 `{source_name}` 的导出: {:?}", manifest.library_exports))
        .clone()
}

#[cfg(windows)]
#[test]
fn plain_dll_export_index_uses_source_names_and_ignores_case_annotation() {
    let (outcome, root) = build_library("dll", LIB_SOURCE, "x86_64-pc-windows-msvc");
    assert!(outcome.ok, "普通库构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let move_zeroes = export_of(&manifest, "move_zeroes");
    assert_eq!(move_zeroes.logical_name, "move_zeroes", "C ABI 公开名就是源码名");
    assert_eq!(move_zeroes.abi, "c-abi");
    assert!(move_zeroes.signature_available, "C ABI 导出带冻结签名");
    assert_eq!(move_zeroes.parameters, vec!["i64".to_string()], "C ABI 清单记录冻结形参载体");
    assert_eq!(move_zeroes.parameter_names, vec!["x".to_string()], "C ABI 清单记录形参声明名，供按名绑定");
    assert_eq!(move_zeroes.returns, "i64", "C ABI 清单记录冻结返回载体");
    assert!(move_zeroes.module_name.is_empty(), "C ABI 不依赖模块名，清单不填 module_name");
    let two_sum = export_of(&manifest, "two_sum");
    assert_eq!(two_sum.logical_name, "two_sum", "C ABI 忽略 `case:` 注解改名");
    assert_eq!(two_sum.abi, "c-abi");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn node_extension_export_index_projects_camel_case_and_honors_annotation() {
    let (outcome, root) = build_library("node", LIB_SOURCE, "node");
    assert!(outcome.ok, "Node 扩展构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let move_zeroes = export_of(&manifest, "move_zeroes");
    assert_eq!(move_zeroes.logical_name, "moveZeroes", "Node 无注解时按 camelCase 投影源码名");
    assert_eq!(move_zeroes.abi, "node-api");
    assert!(move_zeroes.signature_available, "Node-API 导出带冻结签名");
    assert_eq!(move_zeroes.parameters, vec!["i64".to_string()], "Node-API 清单记录冻结形参载体");
    assert_eq!(move_zeroes.parameter_names, vec!["x".to_string()], "Node-API 清单记录形参声明名");
    assert_eq!(move_zeroes.returns, "i64", "Node-API 清单记录冻结返回载体");
    assert!(move_zeroes.module_name.is_empty(), "Node-API 不依赖模块名，清单不填 module_name");
    let two_sum = export_of(&manifest, "two_sum");
    assert_eq!(two_sum.logical_name, "twoSum", "Node 有注解时用注解名（兼容旧行为）");
    assert_eq!(two_sum.abi, "node-api");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn wasm_library_export_index_applies_annotation_contract() {
    let (outcome, root) = build_library("wasm", LIB_SOURCE, "wasm32-unknown-unknown");
    assert!(outcome.ok, "wasm 库构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let move_zeroes = export_of(&manifest, "move_zeroes");
    assert_eq!(move_zeroes.logical_name, "move_zeroes", "wasm 无注解时导出源码名");
    assert_eq!(move_zeroes.abi, "wasm");
    assert!(move_zeroes.signature_available, "wasm 导出已带冻结载体签名");
    assert_eq!(move_zeroes.parameters, vec!["i64".to_string()], "wasm 清单记录冻结形参载体");
    assert_eq!(move_zeroes.parameter_names, vec!["x".to_string()], "wasm 清单记录形参声明名");
    assert_eq!(move_zeroes.returns, "i64", "wasm 清单记录冻结返回载体");
    let two_sum = export_of(&manifest, "two_sum");
    assert_eq!(two_sum.logical_name, "twoSum", "wasm 有注解时导出注解名");
    assert_eq!(two_sum.abi, "wasm");
    let _ = fs::remove_dir_all(&root);
}

/// CPython：工程名 `leetcode-multiply-strings` 归一化为可导入模块名，
/// 文件名前缀、`PyInit_` 与清单 `module_name` 同源；导出名保留源码名。
#[cfg(windows)]
#[test]
fn cpython_export_index_freezes_normalized_module_name() {
    let (outcome, root) = build_library_with_name("python", "leetcode-multiply-strings", LIB_SOURCE, "python");
    assert!(outcome.ok, "CPython 扩展构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let move_zeroes = export_of(&manifest, "move_zeroes");
    assert_eq!(manifest.project_name, "leetcode-multiply-strings", "清单保留题库工程名");
    assert_eq!(move_zeroes.abi, "cpython");
    assert_eq!(move_zeroes.module_name, "leetcode_multiply_strings", "清单冻结归一化模块名");
    assert!(
        move_zeroes.physical_artifact.starts_with("leetcode_multiply_strings."),
        "产物文件名以同一模块名为前缀: {}",
        move_zeroes.physical_artifact
    );
    assert_eq!(move_zeroes.logical_name, "move_zeroes", "CPython 保留源码名，不自动 snake_case");
    assert!(move_zeroes.signature_available);
    assert_eq!(move_zeroes.parameters, vec!["i64".to_string()]);
    assert_eq!(move_zeroes.parameter_names, vec!["x".to_string()]);
    let two_sum = export_of(&manifest, "two_sum");
    assert_eq!(two_sum.logical_name, "two_sum", "CPython 忽略 `case:` 注解");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn native_library_export_index_projects_lane_carrier_vocabulary() {
    let (outcome, root) = build_library("native-carrier", NARROW_SOURCE, "native");
    assert!(outcome.ok, "native 库构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let export = export_of(&manifest, "narrow_pair");
    assert_eq!(export.abi, "c-abi");
    assert_eq!(export.parameters, vec!["i32".to_string(), "i32[]".to_string()], "native 清单按精确语言类型与结构数组标签记录形参载体");
    assert_eq!(export.parameter_names, vec!["x".to_string(), "xs".to_string()], "native 清单按声明顺序记录形参名");
    assert_eq!(export.returns, "i32");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn node_projection_collision_fails_with_both_source_names() {
    let (outcome, root) = build_library("collision-node", COLLISION_SOURCE, "node");
    assert!(!outcome.ok, "投影碰撞必须写出前拒绝: {:?}", outcome.artifacts);
    let error = outcome.error.unwrap_or_default();
    assert!(error.contains("foo_bar"), "诊断应列出源码名 foo_bar：{error}");
    assert!(error.contains("fooBar"), "诊断应列出源码名 fooBar：{error}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn collision_sources_still_build_for_plain_library() {
    // 普通库按源码名导出：`foo_bar` 与 `fooBar` 是两个不同 C ABI 符号，不碰撞。
    let (outcome, root) = build_library("collision-dll", COLLISION_SOURCE, "x86_64-unknown-linux-gnu");
    assert!(outcome.ok, "普通库源码名合同不应碰撞: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    assert_eq!(manifest.library_exports.len(), 2);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn jvm_library_export_index_projects_managed_signature() {
    let (outcome, root) = build_library("jvm", LIB_SOURCE, "jvm");
    assert!(outcome.ok, "JVM 库构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let move_zeroes = export_of(&manifest, "move_zeroes");
    assert_eq!(move_zeroes.abi, "jvm-managed");
    assert!(move_zeroes.signature_available, "JVM managed ABI 导出带冻结签名");
    assert_eq!(move_zeroes.parameters, vec!["i64".to_string()], "JVM 清单记录冻结形参载体");
    assert_eq!(move_zeroes.parameter_names, vec!["x".to_string()], "JVM 清单记录形参声明名");
    assert_eq!(move_zeroes.returns, "i64", "JVM 清单记录冻结返回载体");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn clr_library_export_index_projects_managed_signature() {
    let (outcome, root) = build_library("clr", LIB_SOURCE, "clr");
    assert!(outcome.ok, "CLR 库构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let move_zeroes = export_of(&manifest, "move_zeroes");
    assert_eq!(move_zeroes.abi, "clr-managed");
    assert!(move_zeroes.signature_available, "CLR managed ABI 导出带冻结签名");
    assert_eq!(move_zeroes.parameters, vec!["i64".to_string()], "CLR 清单记录冻结形参载体");
    assert_eq!(move_zeroes.parameter_names, vec!["x".to_string()], "CLR 清单记录形参声明名");
    assert_eq!(move_zeroes.returns, "i64", "CLR 清单记录冻结返回载体");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn jvm_array_parameter_export_projects_frozen_carrier_without_argv_launcher() {
    let (outcome, root) = build_library("jvm-array", ARRAY_SOURCE, "jvm");
    assert!(outcome.ok, "JVM 数组形参库构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let export = export_of(&manifest, "first_or_zero");
    assert_eq!(export.abi, "jvm-managed");
    assert!(export.signature_available, "数组形参入口仍是合法库 ABI 事实");
    assert_eq!(export.parameters, vec!["i64[]".to_string()], "JVM 清单冻结数组载体");
    assert_eq!(export.parameter_names, vec!["xs".to_string()], "JVM 清单记录形参声明名");
    assert_eq!(export.returns, "i64");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn clr_array_parameter_export_projects_frozen_carrier_without_argv_launcher() {
    let (outcome, root) = build_library("clr-array", ARRAY_SOURCE, "clr");
    assert!(outcome.ok, "CLR 数组形参库构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let export = export_of(&manifest, "first_or_zero");
    assert_eq!(export.abi, "clr-managed");
    assert!(export.signature_available, "数组形参入口仍是合法库 ABI 事实");
    assert_eq!(export.parameters, vec!["i64[]".to_string()], "CLR 清单冻结数组载体");
    assert_eq!(export.parameter_names, vec!["xs".to_string()], "CLR 清单记录形参声明名");
    assert_eq!(export.returns, "i64");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ovm_library_export_index_projects_contract_signature() {
    let (outcome, root) = build_library("ovm", LIB_SOURCE, "ovm");
    assert!(outcome.ok, "OVM 库构建失败: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    let move_zeroes = export_of(&manifest, "move_zeroes");
    assert_eq!(move_zeroes.abi, "ovm");
    assert!(move_zeroes.signature_available, "OVM ABI 合同导出带冻结签名");
    assert_eq!(move_zeroes.parameters, vec!["i64".to_string()], "OVM 清单记录冻结形参载体");
    assert_eq!(move_zeroes.parameter_names, vec!["x".to_string()], "OVM 清单记录形参声明名");
    assert_eq!(move_zeroes.returns, "i64", "OVM 清单记录冻结返回载体");
    let _ = fs::remove_dir_all(&root);
}

#[test]
#[ignore = "requires wasm-tools and Wasmtime with component invocation"]
fn wasi_library_is_invoked_through_its_component_export() {
    let source = LIB_SOURCE.replace(
        "micro two_sum(a: i64, b: i64) -> i64 {\n    return a",
        "micro two_sum(a: i64, b: i64, take_left: bool) -> i64 {\n    if take_left { return a }\n    return b",
    );
    let (outcome, root) = build_library("wasi-component", &source, "wasip2");
    assert!(outcome.ok, "WASI library build failed: {:?}", outcome.error);
    let manifest = manifest_at(&outcome);
    assert!(manifest.run_contracts.is_empty(), "library must not have a command entry");
    let export = export_of(&manifest, "two_sum");
    assert!(export.physical_artifact.ends_with(".wasi"), "{export:?}");
    assert_eq!(export.logical_name, "two-sum");
    assert_eq!(export.abi, "wasi-component");
    assert_eq!(export.parameters, ["s64", "s64", "bool"]);
    assert_eq!(export.parameter_names, ["a", "b", "take-left"]);
    assert_eq!(export.returns, "s64");

    let output_dir = PathBuf::from(outcome.output_dir.as_deref().unwrap());
    let component = output_dir.join(&export.physical_artifact);
    let wit = fs::read_to_string(component.with_extension("component.wit")).unwrap();
    assert!(wit.contains("world library") && !wit.contains("wasi:cli/run"), "{wit}");
    assert!(wit.contains("export %two-sum: func(%a: s64, %b: s64, %take-left: bool) -> s64;"), "{wit}");
    assert!(export.abi_digest.starts_with("sha256-") && export.abi_digest.len() == 71);
    let inspected = std::process::Command::new("wasm-tools").args(["component", "wit"]).arg(&component).output().unwrap();
    assert!(inspected.status.success(), "{}", String::from_utf8_lossy(&inspected.stderr));
    let actual_wit = String::from_utf8(inspected.stdout).unwrap();
    assert!(actual_wit.contains("export two-sum: func(a: s64, b: s64, take-left: bool) -> s64;"), "{actual_wit}");
    assert!(!actual_wit.contains("wasi:cli/run"), "{actual_wit}");

    for (args, expected) in [("-42, 17, true", "-42"), ("0, 9007199254740993, false", "9007199254740993")] {
        let invocation = format!("{}({args})", export.logical_name);
        let output = std::process::Command::new("wasmtime")
            .args(["run", "-W", "gc", "--invoke", &invocation])
            .arg(&component)
            .output()
            .expect("launch Wasmtime");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success(), "stdout={stdout:?} stderr={}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(stdout.trim(), expected);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn wasi_library_rejects_unsupported_export_types_before_packaging() {
    let (outcome, root) = build_library("wasi-list-abi", ARRAY_SOURCE, "wasip2");
    fs::remove_dir_all(root).unwrap();
    assert!(!outcome.ok);
    let error = outcome.error.expect("failed build must report its cause");
    assert!(error.contains("parameter 0: WASI library has no Canonical ABI projection"), "{error}");
}

#[test]
fn wasi_library_rejects_export_name_collisions_after_wit_projection() {
    let (outcome, root) = build_library("wasi-wit-collision", COLLISION_SOURCE, "wasip2");
    fs::remove_dir_all(root).unwrap();
    assert!(!outcome.ok);
    let error = outcome.error.expect("failed build must report its cause");
    assert!(error.contains("duplicate WASI library export after WIT name projection"), "{error}");
}
