//! 依赖导出名义类型的短名可见性：消费者必须显式 `using` 才能以短名引用依赖组的
//! 类型；未导入的短名必须结构化失败，完整限定名仍可按声明身份解析。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

/// 依赖组：在 `dep.space` 声明一个公开结构 `Widget` 与别名 `Handle`，由 consumer 依赖导出注入。
const DEP_SOURCE: &str = "namespace dep.space;\n\nstructure Widget { }\n\ntype Handle = Widget;\n";

/// 组装「依赖组 + 入口消费组」两段源码，consumer 直接依赖 dep。
fn compile_with_consumer(consumer_source: &str) -> Result<(), String> {
    let dep = CompilerSourceGroup::from_source_files(
        "dep",
        "dep",
        vec![CompilerSourceFile { path: "widget.v".into(), source: DEP_SOURCE.into() }],
        Vec::new(),
    );
    let consumer = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile { path: "main.v".into(), source: consumer_source.into() }],
        vec!["dep".into()],
    )
    .as_entry();
    ValkyrieCompiler::default().compile_source_groups_to_program(&[dep, consumer]).map(|_| ()).map_err(|error| error.to_string())
}

/// 未显式导入时，依赖导出类型的短名必须被拒绝。
#[test]
fn unimported_dependency_short_name_is_rejected() {
    let source = "namespace app;\n\n[export(name: \"use_it\")]\nmicro use_it(w: Widget) { }\n";
    let result = compile_with_consumer(source);
    assert!(result.is_err(), "未 `using` 的依赖导出短名必须拒绝, 实得: {result:?}");
    assert!(result.unwrap_err().to_lowercase().contains("widget"), "错误应指向未解析的 Widget");
}

/// 显式 `using dep.space.{Widget}` 后短名可用。
#[test]
fn imported_dependency_short_name_is_accepted() {
    let source = "namespace app;\nusing dep.space.{Widget};\n\n[export(name: \"use_it\")]\nmicro use_it(w: Widget) { }\n";
    let result = compile_with_consumer(source);
    assert!(result.is_ok(), "显式导入的依赖导出短名必须可构建: {:?}", result.err());
}

/// 完整限定名 `dep::space::Widget` 无需 `using` 即可解析。
#[test]
fn qualified_dependency_name_is_accepted_without_using() {
    let source = "namespace app;\n\n[export(name: \"use_it\")]\nmicro use_it(w: dep::space::Widget) { }\n";
    let result = compile_with_consumer(source);
    assert!(result.is_ok(), "限定名无需 using 必须可构建: {:?}", result.err());
}

/// 未显式导入时，依赖导出别名 `Handle` 的短名必须被拒绝。
#[test]
fn unimported_dependency_alias_short_name_is_rejected() {
    let source = "namespace app;\n\n[export(name: \"use_it\")]\nmicro use_it(w: Handle) { }\n";
    let result = compile_with_consumer(source);
    assert!(result.is_err(), "未 `using` 的依赖导出别名短名必须拒绝, 实得: {result:?}");
    assert!(result.unwrap_err().to_lowercase().contains("handle"), "错误应指向未解析的 Handle");
}

/// 显式 `using dep.space.{Handle}` 后依赖导出别名短名可用。
#[test]
fn imported_dependency_alias_short_name_is_accepted() {
    let source = "namespace app;\nusing dep.space.{Handle};\n\n[export(name: \"use_it\")]\nmicro use_it(w: Handle) { }\n";
    let result = compile_with_consumer(source);
    assert!(result.is_ok(), "显式导入的依赖导出别名短名必须可构建: {:?}", result.err());
}
