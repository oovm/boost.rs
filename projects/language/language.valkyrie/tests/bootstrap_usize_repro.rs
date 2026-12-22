//! 忠实 bootstrap 环 usize 失败复现：用真实 .legion-native-integration std 源码作依赖组，
//! 入口直接 `using std.primitive.{usize}` 并用 usize，按 node 目标真实 arch=x86_64 编译。
//! 区分「arch 差异」与「host bindings / 多组图差异」。

use std::path::{Path, PathBuf};

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

fn std_source_root() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("E:\\victory 胜利女神\\.legion-native-integration\\projects\\std\\source"),
        PathBuf::from("E:/victory 胜利女神/.legion-native-integration/projects/std/source"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

fn collect_v_files(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).expect("read std source dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_v_files(root, &path, out);
        }
        else if path.extension().and_then(|e| e.to_str()) == Some("v") {
            let rel = path.strip_prefix(root).expect("relative").to_string_lossy().replace('\\', "/");
            let src = std::fs::read_to_string(&path).expect("read source");
            out.push((rel, src));
        }
    }
}

fn compile_with_arch(arch: &str) -> Result<(), String> {
    let root = std_source_root().expect("std source root exists");
    let mut files = Vec::new();
    collect_v_files(&root, &root, &mut files);
    assert!(!files.is_empty(), "std files collected");
    let std_group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        files.into_iter().map(|(path, source)| CompilerSourceFile { path, source }).collect(),
        Vec::new(),
    );
    let entry_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile {
            path: "main.v".into(),
            source: "namespace app;\n\nusing std.primitive.{usize};\n\nstructure Holder {\n    n: usize\n}\n\n[export(name: \"run\")]\nmicro run() { }\n".into(),
        }],
        vec!["std".into()],
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program_with_host_bindings(
        &[std_group, entry_group],
        &[],
        &[],
        arch,
    );
    result.map(|_| ()).map_err(|e| e.to_string())
}

#[test]
fn real_std_wasm32_usize_compiles() {
    if std_source_root().is_none() {
        eprintln!("skip: std source root not present");
        return;
    }
    let r = compile_with_arch("wasm32");
    assert!(r.is_ok(), "wasm32 真实 std + usize 应通过: {:?}", r.err());
}

#[test]
fn real_std_x86_64_usize_compiles() {
    if std_source_root().is_none() {
        eprintln!("skip: std source root not present");
        return;
    }
    let r = compile_with_arch("x86_64");
    assert!(r.is_ok(), "x86_64 真实 std + usize 应通过: {:?}", r.err());
}
