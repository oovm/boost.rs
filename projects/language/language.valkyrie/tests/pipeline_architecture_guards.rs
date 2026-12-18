//! Valkyrie 语言侧 emitter 管道架构负门。
//!
//! 这些守卫属于 `language.valkyrie` 自身，不放在共享 `compiler-emitter` 测试里，
//! 否则移除语言仓后公共目标服务测试会因读取兄弟源码路径而失败。

use std::{fs, path::PathBuf};

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(relative: &str) -> String {
    let path = crate_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

fn collect_rs_files(dir: &PathBuf, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    for entry in fs::read_dir(dir).unwrap_or_else(|error| panic!("failed to read {}: {error}", dir.display())) {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        }
        else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn valkyrie_does_not_depend_on_other_source_languages() {
    let manifest = read("Cargo.toml");
    for foreign in ["language-typescript", "language-lua", "language-python"] {
        assert!(!manifest.contains(foreign), "Valkyrie 不得依赖源语言 crate `{foreign}`");
    }
}

#[test]
fn language_side_emitter_never_imports_public_ir_surface() {
    // 语言侧 emitter 目录不得再 import 已删除的公共 IR 模块或类型。
    let root = crate_root().join("src/compiler/emitter");
    let mut files = Vec::new();
    collect_rs_files(&root, &mut files);
    assert!(!files.is_empty(), "语言侧 emitter 目录必须存在被守卫的源文件");
    let banned = [
        "compiler_emitter::contracts",
        "backend_plan_views",
        "FragmentSubmission",
        "TargetExecutionPlan",
        "from_fragment_submission",
        "target_plan::from_compiled_program",
    ];
    for path in &files {
        let source = fs::read_to_string(path).unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
        for word in banned {
            assert!(!source.contains(word), "{} 不得再引用已删除的公共 IR 面 `{word}`", path.display());
        }
    }
}

#[test]
fn machine_backend_entries_gate_before_lowering() {
    // 三条机器码交付入口（进程镜像 / C ABI 库 / 宿主扩展）已迁到语言侧直接
    // 消费 MIR：每条入口都必须先闭合目标与交付合同门，再进入逐函数 lowering；
    // 入口文件不得再引用任何跨目标共享程序的形状。
    let machine = "src/compiler/emitter/pipeline/machine";
    let entries = [
        (format!("{machine}/exe.rs"), "match target.arch {"),
        (format!("{machine}/library.rs"), "X64ProductTarget::from_resolved"),
        (format!("{machine}/extension.rs"), "let (platform, host) = match &product"),
    ];
    for (path, gate_marker) in entries {
        let source = read(&path);
        let gate_at = source
            .find(gate_marker)
            .unwrap_or_else(|| panic!("{path} has no machine target gate `{gate_marker}`"));
        let lowering_at = source
            .find("lowerer::lower_function")
            .unwrap_or_else(|| panic!("{path} has no lowering marker `lowerer::lower_function`"));
        assert!(gate_at < lowering_at, "{path} must gate the target contract before machine lowering");
        for banned in ["FragmentSubmission", "ExecutableFunction", "InstructionKind"] {
            assert!(!source.contains(banned), "{path} 作为语言侧 MIR 直消费入口不得引用 `{banned}`");
        }
    }
}

#[test]
fn language_lanes_consume_mir_without_shared_program() {
    // 各目标纵链第一段已迁到语言侧直读 MIR：入口与 lowering 文件不得再引用
    // 跨目标共享程序的任何形状（MIR 自身的终结符类型不在禁用之列）。
    for lane in ["ovm", "wasm", "jvm", "clr"] {
        let pipeline = format!("src/compiler/emitter/pipeline/{lane}");
        for path in [format!("{pipeline}/mod.rs"), format!("{pipeline}/lowerer.rs")] {
            let source = read(&path);
            for banned in ["FragmentSubmission", "ExecutableFunction", "InstructionKind"] {
                assert!(!source.contains(banned), "{path} 作为语言侧 MIR 直消费入口不得引用 `{banned}`");
            }
        }
    }
}
