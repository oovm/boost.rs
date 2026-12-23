//! 整数字面量分层验收（01 §4.14 / 06 R-4）：
//! - 语法组：脱离 std、绑定器与目标布局，只验证 AST 成树、节点形态、原文与位置；
//! - 分析组：使用真实标准声明，验证分析值、前缀绑定后求值、目标类型范围与诊断。

use data_text_core::{Builder, SourceText, TextDiagnostics, parser::ParseSession};
use data_text_valkyrie::{
    ValkyrieBuilder, ValkyrieLanguage, ValkyrieRoot, ValkyrieTokenType,
    ast::{Statement, StatementNode, TermExpression},
};
use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

// ---------- 语法组 ----------

fn parse_root(source: &str) -> TextDiagnostics<ValkyrieRoot> {
    let language = ValkyrieLanguage::default();
    let builder = ValkyrieBuilder::new(&language);
    let text = SourceText::new(source);
    let mut session = ParseSession::<ValkyrieLanguage>::default();
    builder.build(&text, &[], &mut session)
}

fn let_initializer_ast(source: &str) -> TermExpression {
    let output = parse_root(source);
    assert!(output.diagnostics.is_empty(), "语法必须合法，实得诊断: {:?}", output.diagnostics);
    let root = output.result.unwrap_or_else(|error| panic!("必须成树: {error:?}"));
    let micro = root
        .items
        .iter()
        .find_map(|item| match item {
            StatementNode::Micro(micro) => Some(micro),
            _ => None,
        })
        .expect("需要 micro 声明");
    let statement = micro.body.statements.first().expect("需要一个 let 语句");
    match statement {
        Statement::Let(let_statement) => let_statement.expr.clone().expect("let 需要初始化表达式"),
        other => panic!("期望 let 语句，实得 {other:?}"),
    }
}

fn assert_negative_literal(initializer: &TermExpression, digits: &str, source: &str) {
    let TermExpression::Unary(unary) = initializer
    else {
        panic!("`-{digits}` 必须是独立前缀节点，实得 {initializer:?}");
    };
    assert_eq!(unary.operator, ValkyrieTokenType::Minus);
    let TermExpression::IntegerLiteral { value, span } = &unary.base
    else {
        panic!("前缀操作数必须是独立整数字面量节点，实得 {:?}", unary.base);
    };
    assert_eq!(value, digits, "AST 必须保留字面量原文");
    assert_eq!(&source[span.start..span.end], digits, "字面量 span 必须指向原文");
}

#[test]
fn syntax_keeps_prefix_minus_as_separate_node() {
    for digits in ["128", "129", "0x80"] {
        let source = format!("micro run() {{ let overflow: i8 = -{digits}; }}");
        let initializer = let_initializer_ast(&source);
        assert_negative_literal(&initializer, digits, &source);
        let TermExpression::Unary(unary) = &initializer
        else {
            unreachable!()
        };
        // 负号与操作数是两个独立位置。
        assert_ne!(unary.span, unary.base.span());
    }
}

#[test]
fn syntax_accepts_literals_beyond_host_width() {
    let digits = "999999999999999999999999999999999999999999999999";
    let source = format!("micro run() {{ let x: i8 = {digits}; }}");
    let initializer = let_initializer_ast(&source);
    let TermExpression::IntegerLiteral { value, span } = &initializer
    else {
        panic!("超大整数拼写必须首先是合法整数字面量节点，实得 {initializer:?}");
    };
    assert_eq!(value, digits);
    assert_eq!(&source[span.start..span.end], digits);
}

#[test]
fn syntax_rejects_malformed_literals() {
    for source in [
        "micro run() { let x: i8 = -; }",
        "micro run() { let x: i8 = 128 +; }",
        "micro run() { let x: i8 = 0x; }",
    ] {
        let output = parse_root(source);
        assert!(!output.diagnostics.is_empty(), "`{source}` 必须报语法诊断");
    }
}

// ---------- 分析组 ----------

const PRIMITIVES: &str = r#"
namespace std.primitive;

[primitive(std::primitive::i8)]
structure i8 {
    [prefix]
    [jvm_operator("byte.negate")]
    micro `-`(self: i8) -> i8;
}
[primitive(std::primitive::i16)]
structure i16 {
    [prefix]
    [jvm_operator("short.negate")]
    micro `-`(self: i16) -> i16;
}
[primitive(std::primitive::i32)]
structure i32 {
    [prefix]
    [jvm_operator("integer.negate")]
    micro `-`(self: i32) -> i32;
    [infix]
    [jvm_operator("integer.add")]
    micro `+`(self: i32, other: i32) -> i32;
    [infix]
    [jvm_operator("integer.compare_equal")]
    micro `==`(self: i32, other: i32) -> bool;
}
[primitive(std::primitive::u64)]
structure u64 {
    [infix]
    [jvm_operator("long.compare_equal")]
    micro `==`(self: u64, other: u64) -> bool;
    [prefix]
    [jvm_operator("long.negate")]
    micro `-`(self: u64) -> u64;
}
[primitive(std::primitive::bool)]
structure bool { }
"#;

fn compile_analysis(body: &str) -> Result<(), String> {
    let main = format!(
        "namespace app;\nusing std.primitive.{{i8, i16, i32, u64, bool}};\n[export(name: \"run\")]\nmicro run() -> bool {{ {body} return true; }}\n"
    );
    let std_group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![CompilerSourceFile { path: "primitives.v".into(), source: PRIMITIVES.into() }],
        Vec::new(),
    );
    let main_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile { path: "main.v".into(), source: main.into() }],
        vec!["std".into()],
    )
    .as_entry();
    language_valkyrie::compiler::diagnostics::pending::clear_pending_diagnostics();
    ValkyrieCompiler::default().compile_source_groups_to_program(&[std_group, main_group]).map(|_| ()).map_err(|e| e.to_string())
}

fn analysis_message(body: &str) -> String {
    let compiler_result = compile_analysis(body);
    let pending = language_valkyrie::compiler::diagnostics::pending::take_pending_diagnostics();
    match compiler_result {
        Ok(()) => "accepted".to_string(),
        Err(error) => {
            let details = pending.diagnostics.iter().map(|diagnostic| diagnostic.message.clone()).collect::<Vec<_>>().join(" | ");
            format!("{error} {details}")
        }
    }
}

#[test]
fn analysis_accepts_i8_minimum_via_bound_prefix_negate() {
    assert_eq!(analysis_message("let overflow: i8 = -128;"), "accepted");
    assert_eq!(analysis_message("let overflow: i8 = -0x80;"), "accepted");
    // i16 下三例都合法（`128` 在 i16 范围内，`-129` 也在 i16 范围内）。
    assert_eq!(analysis_message("let overflow: i16 = -128;"), "accepted");
    assert_eq!(analysis_message("let overflow: i16 = 128;"), "accepted");
    assert_eq!(analysis_message("let overflow: i16 = -129;"), "accepted");
}

#[test]
fn analysis_rejects_out_of_range_at_settlement() {
    let positive = analysis_message("let overflow: i8 = 128;");
    assert!(positive.contains("out of range `i8`"), "`128` 必须按 i8 目标范围拒绝: {positive}");
    let negative = analysis_message("let overflow: i8 = -129;");
    assert!(negative.contains("out of range `i8`"), "`-129` 前缀求值结果必须按 i8 拒绝: {negative}");
}

#[test]
fn analysis_handles_literals_beyond_host_width() {
    let message = analysis_message("let overflow: i8 = 999999999999999999999999999999999999999999999999;");
    assert!(message.contains("out of range `i8`"), "超大分析值必须按目标范围拒绝而非宿主解析失败: {message}");
    let no_context = analysis_message("let overflow = 999999999999999999999999999999999999999999999999;");
    assert!(no_context.contains("out of range") || no_context.contains("does not fit"), "无上下文时超大分析值必须拒绝: {no_context}");
}

#[test]
fn analysis_context_inferred_ranges() {
    let ok = analysis_message("let a: i32 = 1; return a == 2147483647;");
    assert_eq!(ok, "accepted", "范围内比较必须通过");
    let over = analysis_message("let a: i32 = 1; return a == 2147483648;");
    assert!(over.contains("out of range `i32`"), "i32 比较越界必须按 i32 拒绝: {over}");
    let neg_unsigned = analysis_message("let a: u64 = 1; return a == -1;");
    assert!(neg_unsigned.contains("out of range `u64`"), "u64 与 -1 比较必须按无符号目标拒绝: {neg_unsigned}");
    let sum = analysis_message("let x: i32 = 5 + 5;");
    assert_eq!(sum, "accepted", "范围内二元运算必须通过");
}