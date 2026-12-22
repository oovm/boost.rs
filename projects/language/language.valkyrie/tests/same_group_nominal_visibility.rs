//! 同组兄弟文件的名义类型/别名短名可见性（合同 §4.2）：源码显式书写的类型短名，
//! 只有当声明在本文件自身、被本文件显式 `using` 导入、或被同命名空间主空间
//! `namespace!` 文件的共享 `using` 覆盖时才短名可见。限定路径无需 `using`；
//! 函数返回类型携带的名义身份（推断）不受门控影响。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

/// producer 文件：`sample.types` 下声明 `class QuartzPair`、别名 `Handle` 与返回该类型的 `make`。
/// 字段用编码型内建 `utf8`，避免最小夹具里数值 primitive 名缺少声明身份。
const TYPES_SOURCE: &str = "namespace sample.types;\n\nclass QuartzPair {\n    a: utf8,\n    b: utf8\n}\n\ntype Handle = QuartzPair;\n\n[export(name: \"make\")]\nmicro make() -> QuartzPair {\n    return QuartzPair { a: \"x\", b: \"y\" }\n}\n";

/// 组装单入口组（同组多文件）并编译，返回结构化诊断文本。
fn compile_group(files: Vec<(&str, &str)>) -> Result<(), String> {
    let group = CompilerSourceGroup::from_source_files(
        "sample",
        "sample",
        files.into_iter().map(|(path, source)| CompilerSourceFile { path: path.into(), source: source.into() }).collect(),
        Vec::new(),
    )
    .as_entry();
    ValkyrieCompiler::default().compile_source_groups_to_program(&[group]).map(|_| ()).map_err(|error| error.to_string())
}

/// 跨命名空间：兄弟文件的类型短名未导入必须拒绝（G0 种子 `QuartzPair` 泄漏形态）。
#[test]
fn cross_namespace_sibling_type_without_import_is_rejected() {
    let app = "namespace sample.app;\n\n[export(name: \"use_it\")]\nmicro use_it(p: QuartzPair) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_err(), "同组兄弟文件的类型短名未导入必须拒绝, 实得: {result:?}");
    assert!(result.unwrap_err().to_lowercase().contains("quartzpair"), "错误应指向未解析的 QuartzPair");
}

/// 同命名空间：兄弟文件的类型短名未导入同样拒绝（主空间共享之外无文件间泄漏）。
#[test]
fn same_namespace_sibling_type_without_import_is_rejected() {
    let app = "namespace sample.types;\n\n[export(name: \"use_it\")]\nmicro use_it(p: QuartzPair) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_err(), "同命名空间兄弟文件的类型短名未导入必须拒绝, 实得: {result:?}");
    assert!(result.unwrap_err().to_lowercase().contains("quartzpair"), "错误应指向未解析的 QuartzPair");
}

/// 选择性导入只给函数（`using sample.types.{make}`）时，显式书写的类型短名仍拒绝。
#[test]
fn selective_function_import_does_not_grant_type_short_name() {
    let app = "namespace sample.app;\nusing sample.types.{make};\n\n[export(name: \"use_it\")]\nmicro use_it(p: QuartzPair) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_err(), "只导入函数不得顺带授予类型短名, 实得: {result:?}");
    assert!(result.unwrap_err().to_lowercase().contains("quartzpair"), "错误应指向未解析的 QuartzPair");
}

/// 补 `using sample.types.{QuartzPair}` 后显式标注与调用行为正确。
#[test]
fn explicit_type_import_grants_short_name() {
    let app = "namespace sample.app;\nusing sample.types.{make, QuartzPair};\n\n[export(name: \"use_it\")]\nmicro use_it() -> QuartzPair {\n    let x: QuartzPair = make()\n    return x\n}\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_ok(), "显式导入的类型短名必须可构建: {:?}", result.err());
}

/// 推断合法：`make()` 返回类型携带的名义身份不因门控被破坏（未导入类型短名也可推断）。
#[test]
fn inferred_return_type_survives_without_type_import() {
    let app = "namespace sample.app;\nusing sample.types.{make};\n\n[export(name: \"use_it\")]\nmicro use_it() {\n    let x = make()\n}\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_ok(), "返回类型推断不得被短名门控破坏: {:?}", result.err());
}

/// 完整限定名 `sample::types::QuartzPair` 无需 `using` 即可解析。
#[test]
fn qualified_sibling_type_resolves_without_using() {
    let app = "namespace sample.app;\n\n[export(name: \"use_it\")]\nmicro use_it(p: sample::types::QuartzPair) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_ok(), "限定名无需 using 必须可构建: {:?}", result.err());
}

/// 兄弟文件的别名短名未导入必须拒绝。
#[test]
fn sibling_alias_without_import_is_rejected() {
    let app = "namespace sample.app;\n\n[export(name: \"use_it\")]\nmicro use_it(p: Handle) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_err(), "同组兄弟别名短名未导入必须拒绝, 实得: {result:?}");
    assert!(result.unwrap_err().to_lowercase().contains("handle"), "错误应指向未解析的 Handle");
}

/// 显式导入兄弟别名后可展开，且其目标（`QuartzPair`）无需一并导入。
#[test]
fn imported_sibling_alias_expands_with_frozen_target() {
    let app = "namespace sample.app;\nusing sample.types.{Handle};\n\n[export(name: \"use_it\")]\nmicro use_it(p: Handle) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_ok(), "导入的兄弟别名必须可按声明侧目标展开: {:?}", result.err());
}

/// 泛型实参位置的兄弟类型短名未导入同样拒绝。
#[test]
fn sibling_type_in_generic_argument_position_requires_import() {
    let app = "namespace sample.app;\n\nstructure Wrapper<T> {\n    v: T\n}\n\n[export(name: \"use_it\")]\nmicro use_it(p: Wrapper<QuartzPair>) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_err(), "泛型实参位置的未导入兄弟类型短名必须拒绝, 实得: {result:?}");
    assert!(result.unwrap_err().to_lowercase().contains("quartzpair"), "错误应指向未解析的 QuartzPair");
}

/// 泛型实参位置导入后通过。
#[test]
fn imported_type_in_generic_argument_position_is_accepted() {
    let app = "namespace sample.app;\nusing sample.types.{QuartzPair};\n\nstructure Wrapper<T> {\n    v: T\n}\n\n[export(name: \"use_it\")]\nmicro use_it(p: Wrapper<QuartzPair>) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("app.v", app)]);
    assert!(result.is_ok(), "导入后的泛型实参短名必须可构建: {:?}", result.err());
}

/// 同短名冲突：两个兄弟命名空间各声明 `Dup`，同时导入后按现有冲突诊断拒绝。
#[test]
fn conflicting_same_short_name_keeps_existing_diagnostic() {
    let a = "namespace sample.a;\n\nstructure Dup {\n    x: utf8\n}\n";
    let b = "namespace sample.b;\n\nstructure Dup {\n    y: utf8\n}\n";
    let app = "namespace sample.app;\nusing sample.a.{Dup};\nusing sample.b.{Dup};\n\n[export(name: \"use_it\")]\nmicro use_it(p: Dup) { }\n";
    let result = compile_group(vec![("a.v", a), ("b.v", b), ("app.v", app)]);
    assert!(result.is_err(), "同短名冲突必须走既有冲突诊断, 实得: {result:?}");
}

/// 主空间共享：同命名空间 `namespace!` 文件的 `using` 使兄弟文件短名可见。
#[test]
fn main_space_using_shares_within_namespace() {
    let main = "namespace! sample;\n\nusing sample.types.{QuartzPair};\n";
    let app = "namespace sample;\n\n[export(name: \"use_it\")]\nmicro use_it(p: QuartzPair) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("_.v", main), ("app.v", app)]);
    assert!(result.is_ok(), "主空间 using 必须共享给同命名空间兄弟文件: {:?}", result.err());
}

/// 主空间共享只覆盖同一命名空间：子命名空间文件不继承父命名空间主空间的 `using`。
#[test]
fn main_space_using_does_not_leak_to_other_namespace() {
    let main = "namespace! sample;\n\nusing sample.types.{QuartzPair};\n";
    let app = "namespace sample.app;\n\n[export(name: \"use_it\")]\nmicro use_it(p: QuartzPair) { }\n";
    let result = compile_group(vec![("types.v", TYPES_SOURCE), ("_.v", main), ("app.v", app)]);
    assert!(result.is_err(), "主空间 using 不得泄漏给其它命名空间, 实得: {result:?}");
}

/// 主空间共享同样作用于依赖导出：入口组主空间文件的 `using` 让同命名空间兄弟文件
/// 以短名引用依赖组类型。
#[test]
fn main_space_dependency_import_shares_within_namespace() {
    let dep = CompilerSourceGroup::from_source_files(
        "dep",
        "dep",
        vec![CompilerSourceFile { path: "widget.v".into(), source: "namespace dep.space;\n\nstructure Widget { }\n".into() }],
        Vec::new(),
    );
    let main = "namespace! app;\n\nusing dep.space.{Widget};\n";
    let other = "namespace app;\n\n[export(name: \"use_it\")]\nmicro use_it(w: Widget) { }\n";
    let app = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![
            CompilerSourceFile { path: "_.v".into(), source: main.into() },
            CompilerSourceFile { path: "other.v".into(), source: other.into() },
        ],
        vec!["dep".into()],
    )
    .as_entry();
    let result = ValkyrieCompiler::default().compile_source_groups_to_program(&[dep, app]).map(|_| ()).map_err(|error| error.to_string());
    assert!(result.is_ok(), "主空间导入的依赖导出短名必须共享给同命名空间文件: {:?}", result.err());
}
