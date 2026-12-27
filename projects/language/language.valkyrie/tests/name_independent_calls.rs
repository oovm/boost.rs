//! 调用身份不受函数显示名影响：普通函数可以叫 `tuple`、`push`、`raise`，
//! 它们参与正常的名称与调用解析，不获得也不被剥夺任何语言内建能力。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

const STD_OPERATORS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/std_operators.v"));

fn compile_main(source: &str) -> Result<(), String> {
    let std_group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![CompilerSourceFile { path: "std_operators.v".into(), source: STD_OPERATORS.into() }],
        Vec::new(),
    );
    let main_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile { path: "main.v".into(), source: source.into() }],
        vec!["std".into()],
    )
    .as_entry();
    ValkyrieCompiler::default().compile_source_groups_to_program(&[std_group, main_group]).map(|_| ()).map_err(|e| e.to_string())
}

#[test]
fn ordinary_functions_named_like_former_builtins_compile() {
    let source = "namespace app;\nusing std.primitive.{i32};\n\
micro tuple(x: i32) -> i32 { return x; }\n\
micro push(x: i32) -> i32 { return x; }\n\
micro raise(x: i32) -> i32 { return x; }\n\
[export(name: \"run\")]\n\
micro run() -> bool { let a: i32 = tuple(1); let b: i32 = push(a); let c: i32 = raise(b); return c == 1; }\n";
    let result = compile_main(source);
    assert!(result.is_ok(), "普通函数名 tuple/push/raise 必须按普通声明解析并编译: {:?}", result.err());
}