//! 主空间唯一性：`namespace!` 按命名空间身份判定，同一命名空间最多一个，
//! 不同命名空间可各自声明主空间（见 01 §4.4 用户裁定）。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, HirError, ValkyrieCompiler};

fn is_duplicate_primary(error: &HirError) -> bool {
    matches!(error, HirError::DuplicatePrimaryNamespace { .. })
}

/// 单文件夹具：一个 `namespace!` 主空间必须通过。
#[test]
fn single_primary_namespace_is_accepted() {
    let source = "namespace! app;\n\n[export(name: \"run\")]\nmicro run() { }\n";
    let result = ValkyrieCompiler::default().compile_source(source);
    assert!(result.is_ok(), "单个 `namespace!` 主空间必须可构建: {:?}", result.err().map(|e| e.to_string()));
}

/// 单文件夹具：同一命名空间重复声明主空间必须结构化失败。
#[test]
fn duplicate_same_primary_namespace_in_one_file_is_rejected() {
    let source = "namespace! app;\n\n[export(name: \"run\")]\nmicro run() { }\n\nnamespace! app;\n";
    let result = ValkyrieCompiler::default().compile_source(source);
    assert!(
        result.as_ref().err().is_some_and(is_duplicate_primary),
        "同命名空间重复主空间必须拒绝, 实得: {:?}",
        result.map(|_| ()).map_err(|e| e.to_string())
    );
}

/// 单文件夹具：同一文件内两个不同命名空间各自声明主空间必须通过。
#[test]
fn distinct_primary_namespaces_in_one_file_are_accepted() {
    let source = "namespace! alpha;\nstructure A { }\n\nnamespace! beta;\nstructure B { }\n\n[export(name: \"run\")]\nmicro run() { }\n";
    let result = ValkyrieCompiler::default().compile_source(source);
    assert!(result.is_ok(), "不同命名空间各自主空间必须可构建: {:?}", result.err().map(|e| e.to_string()));
}

/// 组级：同组不同文件各自声明不同命名空间的主空间必须通过。
#[test]
fn distinct_primary_namespaces_across_files_in_one_group_are_accepted() {
    let group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![
            CompilerSourceFile {
                path: "alpha.v".into(),
                source: "namespace! alpha;\n[export(name: \"make_alpha\")]\nmicro make_alpha() { }\n".into(),
            },
            CompilerSourceFile {
                path: "beta.v".into(),
                source: "namespace! beta;\n[export(name: \"make_beta\")]\nmicro make_beta() { }\n".into(),
            },
        ],
        Vec::new(),
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[group]);
    assert!(result.is_ok(), "不同命名空间各自主空间跨文件必须可构建: {:?}", result.err().map(|e| e.to_string()));
}

/// 组级：同组两个文件声明同一命名空间的主空间必须结构化失败。
#[test]
fn duplicate_same_primary_namespace_across_files_in_one_group_is_rejected() {
    let group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![
            CompilerSourceFile {
                path: "one.v".into(),
                source: "namespace! shared;\n[export(name: \"make_one\")]\nmicro make_one() { }\n".into(),
            },
            CompilerSourceFile {
                path: "two.v".into(),
                source: "namespace! shared;\n[export(name: \"make_two\")]\nmicro make_two() { }\n".into(),
            },
        ],
        Vec::new(),
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[group]);
    assert!(
        result.as_ref().err().is_some_and(is_duplicate_primary),
        "同命名空间跨文件重复主空间必须拒绝, 实得: {:?}",
        result.map(|_| ()).map_err(|e| e.to_string())
    );
}
