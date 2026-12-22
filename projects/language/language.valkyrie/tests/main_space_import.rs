//! 主空间 `namespace!` 共享 using 的 R 侧边验证：一个命名空间的主空间文件里的普通
//! `using std.primitive.{usize}` 必须对该命名空间其它文件的裸用 `usize` 生效（§4.2 项1
//! 由 R 修复 source-group 汇总到文件 Binder 的边）。这是 bootstrap V 侧闭合导入的前提。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

#[test]
fn main_space_using_propagates_to_sibling_files() {
    let std_group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![CompilerSourceFile {
            path: "primitive.v".into(),
            source: "namespace! std.primitive;\n\nstructure u64 { }\n\ntype usize = u64;\n".into(),
        }],
        Vec::new(),
    );
    let app_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![
            CompilerSourceFile {
                path: "_.v".into(),
                source: "namespace! app;\n\nusing std.primitive.{usize};\n".into(),
            },
            CompilerSourceFile {
                path: "other.v".into(),
                source: "namespace app;\n\nstructure Holder {\n    n: usize\n}\n\n[export(name: \"run\")]\nmicro run() { }\n".into(),
            },
        ],
        vec!["std".into()],
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[std_group, app_group]);
    assert!(result.is_ok(), "主空间 using 必须共享给同命名空间兄弟文件: {:?}", result.err().map(|e| e.to_string()));
}

#[test]
fn non_main_space_using_does_not_leak_to_sibling() {
    // 非主空间文件的 using 不应泄漏给同命名空间其它文件（严格作用域）。
    let std_group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![CompilerSourceFile {
            path: "primitive.v".into(),
            source: "namespace! std.primitive;\n\nstructure u64 { }\n\ntype usize = u64;\n".into(),
        }],
        Vec::new(),
    );
    let app_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![
            CompilerSourceFile {
                path: "a.v".into(),
                source: "namespace app;\n\nusing std.primitive.{usize};\n\nstructure A {\n    n: usize\n}\n".into(),
            },
            CompilerSourceFile {
                path: "b.v".into(),
                source: "namespace app;\n\nstructure B {\n    n: usize\n}\n".into(),
            },
        ],
        vec!["std".into()],
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[std_group, app_group]);
    assert!(result.is_err(), "非主空间 using 不得泄漏给兄弟文件: {:?}", result.ok().map(|_| "compiled"));
}
