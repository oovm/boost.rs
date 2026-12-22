//! 同组跨命名空间 type 别名短名可见性：std 是单源码组，`usize` 这类在
//! `std.primitive` 声明的别名，必须对同组其它命名空间（`std.collection`）短名可见，
//! 无需显式 `using`（验证依赖导出门控未误伤同组别名）。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

/// 单组两文件：primitive 命名空间声明 `type usize = u64`，collection 命名空间裸用 `usize`。
#[test]
fn same_group_cross_namespace_type_alias_is_short_name_visible() {
    let group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![
            CompilerSourceFile {
                path: "primitive.v".into(),
                source: "namespace std.primitive;\n\nstructure u64 { }\n\ntype usize = u64;\n".into(),
            },
            CompilerSourceFile {
                path: "array.v".into(),
                source: "namespace std.collection;\n\nstructure Array {\n    length: usize\n}\n\n[export(name: \"run\")]\nmicro run() { }\n"
                    .into(),
            },
        ],
        Vec::new(),
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[group]);
    assert!(result.is_ok(), "同组跨命名空间别名短名必须可见: {:?}", result.err().map(|e| e.to_string()));
}
