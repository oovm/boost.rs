//! 同组跨命名空间 type 别名短名可见性（合同 §4.2）：兄弟文件的别名不再默认短名可见，
//! 消费者文件必须显式 `using`（或由同命名空间主空间共享 `using`，见
//! `same_group_nominal_visibility`）。模板展开别名同样按声明文件作用域门控；
//! 依赖组内部消费者也走同一装配路径。数值 primitive 拼写（`usize` 等）属于语言层
//! 声明族通道，不受本门控影响。所有用例都以导出函数引用类型，保证声明进入 body
//! lowering，不被需求闭包剪成假绿。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

/// 单组两文件：primitive 命名空间声明 `type Word = u64`，collection 命名空间未导入裸用。
#[test]
fn same_group_cross_namespace_type_alias_without_import_is_rejected() {
    let group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![
            CompilerSourceFile {
                path: "primitive.v".into(),
                source: "namespace std.primitive;\n\nstructure u64 { }\n\ntype Word = u64;\n".into(),
            },
            CompilerSourceFile {
                path: "array.v".into(),
                source:
                    "namespace std.collection;\n\nstructure Array {\n    length: Word\n}\n\n[export(name: \"run\")]\nmicro run(a: Array) { }\n"
                        .into(),
            },
        ],
        Vec::new(),
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[group]).map(|_| ()).map_err(|error| error.to_string());
    assert!(result.is_err(), "同组兄弟别名未导入的短名必须拒绝, 实得: {result:?}");
    assert!(result.unwrap_err().to_lowercase().contains("word"), "错误应指向未解析的 Word");
}

/// 显式 `using std.primitive.{Word}` 后，同组跨命名空间别名短名可用。
#[test]
fn same_group_cross_namespace_type_alias_with_import_is_visible() {
    let group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![
            CompilerSourceFile {
                path: "primitive.v".into(),
                source: "namespace std.primitive;\n\nstructure u64 { }\n\ntype Word = u64;\n".into(),
            },
            CompilerSourceFile {
                path: "array.v".into(),
                source: "namespace std.collection;\nusing std.primitive.{Word};\n\nstructure Array {\n    length: Word\n}\n\n[export(name: \"run\")]\nmicro run(a: Array) { }\n"
                    .into(),
            },
        ],
        Vec::new(),
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[group]);
    assert!(result.is_ok(), "导入后的同组跨命名空间别名短名必须可构建: {:?}", result.err().map(|e| e.to_string()));
}

/// 复刻 std `pointer_width.v`：`type Word` 经 `<% match arch %>` 模板展开（native 落 else 分支
/// = u64），门控按展开后的声明文件作用域装配；导入后仍可用。
#[test]
fn same_group_template_expanded_type_alias_with_import_is_visible() {
    let group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![
            CompilerSourceFile {
                path: "pointer_width.v".into(),
                source: "namespace std.primitive;\n\nstructure u64 { }\n\nstructure i64 { }\n\n<% match arch %>\n    <% case \"wasm32\" %>\ntype Word = u64;\n    <% else %>\ntype Word = u64;\n<% end match %>\n".into(),
            },
            CompilerSourceFile {
                path: "array.v".into(),
                source: "namespace std.collection;\nusing std.primitive.{Word};\n\nstructure Array {\n    length: Word\n}\n\n[export(name: \"run\")]\nmicro run(a: Array) { }\n".into(),
            },
        ],
        Vec::new(),
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[group]);
    assert!(result.is_ok(), "导入后的同组模板展开别名短名必须可构建: {:?}", result.err().map(|e| e.to_string()));
}

/// 复刻 seed 真实形态：std 作为**依赖组**（非入口）编译，其内部模板别名 `usize` 被同组
/// 另一命名空间显式导入后裸用；入口组依赖 std。别名目标按声明文件作用域预解析，
/// 消费者不需要一并导入 `u32`。
#[test]
fn dependency_group_template_alias_resolves_internally() {
    let std_group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![
            CompilerSourceFile {
                path: "pointer_width.v".into(),
                source: "namespace std.primitive;\n\nstructure u32 { }\n\nstructure i32 { }\n\n<% match arch %>\n    <% case \"wasm32\" %>\ntype usize = u32;\n    <% else %>\ntype usize = u32;\n<% end match %>\n".into(),
            },
            CompilerSourceFile {
                path: "array.v".into(),
                source: "namespace std.collection;\nusing std.primitive.{usize};\n\nstructure Array {\n    length: usize\n}\n\n[export(name: \"head\")]\nmicro head(a: Array) { }\n".into(),
            },
        ],
        Vec::new(),
    );
    let app_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile { path: "main.v".into(), source: "namespace app;\n\n[export(name: \"run\")]\nmicro run() { }\n".into() }],
        vec!["std".into()],
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[std_group, app_group]);
    assert!(result.is_ok(), "依赖组 std 内部导入的模板别名必须解析: {:?}", result.err().map(|e| e.to_string()));
}

/// 三命名空间同组：`std.primitive` 模板别名 `usize`，`std.collection` 与 `std.types` 各自
/// 显式导入后裸用；多命名空间大组的逐文件 scope 装配仍成立。
#[test]
fn dependency_group_multi_namespace_template_alias_resolves() {
    let std_group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![
            CompilerSourceFile {
                path: "pointer_width.v".into(),
                source: "namespace std.primitive;\n\nstructure u32 { }\n\n<% match arch %>\n    <% else %>\ntype usize = u32;\n<% end match %>\n".into(),
            },
            CompilerSourceFile {
                path: "array.v".into(),
                source: "namespace std.collection;\nusing std.primitive.{usize};\n\nstructure Array {\n    length: usize\n}\n\n[export(name: \"head\")]\nmicro head(a: Array) { }\n".into(),
            },
            CompilerSourceFile {
                path: "option.v".into(),
                source: "namespace std.types;\nusing std.primitive.{usize};\n\nstructure Option {\n    size: usize\n}\n\n[export(name: \"len\")]\nmicro len(o: Option) { }\n".into(),
            },
        ],
        Vec::new(),
    );
    let app_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile { path: "main.v".into(), source: "namespace app;\n\n[export(name: \"run\")]\nmicro run() { }\n".into() }],
        vec!["std".into()],
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[std_group, app_group]);
    assert!(result.is_ok(), "多命名空间同组模板别名（显式导入）必须解析: {:?}", result.err().map(|e| e.to_string()));
}
