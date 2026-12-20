//! 原生 Node-API 制品依赖审计：`.node` 只能依赖 Node-API 与必要系统接口。
//!
//! 静态导入表、延迟导入表与产物字符串一起检查，禁止出现解释器运行时、
//! 独立 CRT 或文件桥符号；这些边界不随源码是否调用外部函数而放宽。

use std::{fs, path::PathBuf};

use package_manager_legion::product::{BuildOptions, BuildOutcome, build_project};

const PRIMITIVES: &str = concat!(
    "namespace std.primitive;\n",
    "[primitive(\"std::primitive::i32\")] structure i32 { }\n",
    "[primitive(\"std::primitive::i64\")] structure i64 { }\n",
);

/// 纯算术导出：不声明任何外部 C 导入，产物依赖应只有 Node-API 宿主。
const ARITHMETIC_SOURCE: &str = r#"namespace app;

[export]
micro pick_left(a: i64, b: i64) -> i64 {
    return a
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
    let root = std::env::temp_dir().join(format!("legion-native-audit-{prefix}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let source_dir = root.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(root.join("legions.von"), "{\n    name: \"native-audit\",\n    members: []\n}\n").unwrap();
    fs::write(root.join("legion.von"), MANIFEST_TEMPLATE.replace("%TARGET%", &host_triple())).unwrap();
    fs::write(source_dir.join("main.v"), source).unwrap();
    fs::write(source_dir.join("core_primitive.v"), PRIMITIVES).unwrap();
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

/// 禁止出现的依赖：解释器运行时、独立文件桥与额外 C 运行时。
fn is_forbidden_library(library: &str) -> bool {
    let lower = library.to_ascii_lowercase();
    lower.contains("interpreter_runtime_native")
        || lower.contains("vcruntime")
        || lower.contains("ucrtbase")
        || lower.starts_with("api-ms-win-crt")
        || lower.contains("msvcp")
        || lower.contains("libstdc++")
        || lower.contains("libgcc")
}

fn is_forbidden_symbol(name: &str) -> bool {
    name.starts_with("nyar_fs_v0_") || name.contains("interpreter_runtime_native")
}

#[cfg(windows)]
#[test]
fn arithmetic_node_extension_only_imports_node_api() {
    let (outcome, root) = build_node_library("arithmetic", ARITHMETIC_SOURCE);
    assert!(outcome.ok, "Node 扩展构建失败: {:?}", outcome.error);
    let artifact = node_artifact(&outcome);
    let bytes = fs::read(&artifact).expect("读取 `.node` 产物");

    let image = data_binary_pe::pe::parse_pe(&bytes).expect("解析 PE 头");
    let imports = data_binary_pe::pe::read_imports(&image, &bytes).expect("读取静态导入表");
    let delay = data_binary_pe::pe::read_delay_imports(&image, &bytes).expect("读取延迟导入表");

    let mut libraries: Vec<String> = imports.iter().map(|import| import.library.to_ascii_lowercase()).collect();
    libraries.sort();
    libraries.dedup();
    assert_eq!(
        libraries,
        vec!["node.exe".to_string()],
        "纯算术 `.node` 的静态导入库必须只有 Node 宿主，实际: {libraries:?}"
    );
    assert!(
        imports.iter().all(|import| import.name.as_deref().is_none_or(|name| name.starts_with("napi_"))),
        "纯算术 `.node` 只能导入 Node-API 符号，实际: {:?}",
        imports.iter().map(|import| import.name.clone()).collect::<Vec<_>>()
    );
    assert!(imports.iter().all(|import| !is_forbidden_symbol(import.name.as_deref().unwrap_or_default())));
    assert!(
        delay.modules.iter().all(|module| !is_forbidden_library(&module.name)),
        "延迟导入不得引入被禁止的运行时模块: {:?}",
        delay.modules.iter().map(|module| &module.name).collect::<Vec<_>>()
    );
    for module in &delay.modules {
        assert!(
            module.thunks.iter().all(|thunk| thunk.name.as_deref().is_none_or(|name| !is_forbidden_symbol(name))),
            "延迟导入不得引用文件桥符号: {:?}",
            module.thunks.iter().map(|thunk| &thunk.name).collect::<Vec<_>>()
        );
    }

    let lossy = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    assert!(!lossy.contains("interpreter_runtime_native"), "产物不得内嵌解释器运行时标识");
    assert!(!lossy.contains("nyar_fs_v0_"), "产物不得内嵌文件桥标识");

    let _ = fs::remove_dir_all(root);
}

/// 托管对象导出：堆对象分配允许使用进程堆，但仍不得引入解释器、文件桥或 CRT。
const MANAGED_SOURCE: &str = r#"namespace app;

structure Pair {
    left: i64
    right: i64
}

[export]
micro pair_left(a: i64, b: i64) -> i64 {
    let pair: Pair = Pair { left: a, right: b }
    return pair.left
}
"#;

#[cfg(windows)]
#[test]
fn managed_object_node_extension_keeps_native_dependency_boundary() {
    let (outcome, root) = build_node_library("managed-object", MANAGED_SOURCE);
    assert!(outcome.ok, "Node 扩展构建失败: {:?}", outcome.error);
    let artifact = node_artifact(&outcome);
    let bytes = fs::read(&artifact).expect("读取 `.node` 产物");
    let image = data_binary_pe::pe::parse_pe(&bytes).expect("解析 PE 头");
    let imports = data_binary_pe::pe::read_imports(&image, &bytes).expect("读取静态导入表");
    let delay = data_binary_pe::pe::read_delay_imports(&image, &bytes).expect("读取延迟导入表");
    let mut libraries: Vec<String> = imports.iter().map(|import| import.library.to_ascii_lowercase()).collect();
    libraries.sort();
    libraries.dedup();
    assert!(
        libraries.iter().all(|library| library == "node.exe" || library == "kernel32.dll"),
        "托管对象 `.node` 只能导入 Node 宿主与必要系统接口，实际: {libraries:?}"
    );
    assert!(libraries.iter().any(|library| library == "node.exe"), "必须导入 Node-API 宿主: {libraries:?}");
    assert!(delay.modules.is_empty(), "不得存在延迟加载运行时模块: {:?}", delay.modules);
    let lossy = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    assert!(!lossy.contains("interpreter_runtime_native"));
    assert!(!lossy.contains("nyar_fs_v0_"));

    let script = r#"
const addon = require(process.argv[1]);
const { strictEqual } = require('node:assert/strict');
strictEqual(addon.pairLeft(42n, 7n), 42n);
"#;
    let output = std::process::Command::new("node").args(["-e", script]).arg(&artifact).output().expect("run addon in Node");
    assert!(output.status.success(), "Node execution failed: {}", String::from_utf8_lossy(&output.stderr));
    let _ = fs::remove_dir_all(root);
}
