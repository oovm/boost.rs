//! 整数字面量类型后缀（L08/L09）：词法须把 `_<后缀>` 并入同一 token，HIR 须识别全后缀集、
//! 剥除数字分隔符 `_`，并在构造处按后缀目标宽度做范围校验（见 06 §4.2 P0-4）。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, HirError, ValkyrieCompiler};

/// 标量运算符夹具：声明 `i32`/`u64` 等 primitive 及其 `==` 成员，供上下文定型测试使用。
const STD_OPERATORS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/std_operators.v"));

fn is_out_of_range(error: &HirError) -> bool {
    matches!(error, HirError::IntegerLiteralOutOfRange { .. })
}

/// 编译一段以 `body` 为函数体的入口微程序。
fn compile(body: &str) -> Result<(), HirError> {
    let source = format!("[export(name: \"run\")]\nmicro run() {{ {body} }}\n");
    ValkyrieCompiler::default().compile_source(&source).map(|_| ())
}

/// 以 std 运算符夹具为依赖组编译入口体，使 `i32`/`u64` 等 primitive 类型可见。
fn compile_with_std(body: &str) -> Result<(), String> {
    let main = format!("namespace app;\nusing std.primitive.{{i32, u64}};\n[export(name: \"run\")]\nmicro run() -> bool {{ {body} }}\n");
    let std_group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![CompilerSourceFile { path: "std_operators.v".into(), source: STD_OPERATORS.into() }],
        Vec::new(),
    );
    let main_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile { path: "main.v".into(), source: main.into() }],
        vec!["std".into()],
    )
    .as_entry();
    ValkyrieCompiler::default().compile_source_groups_to_program(&[std_group, main_group]).map(|_| ()).map_err(|e| e.to_string())
}

/// 后缀以 `_` 分隔时必须整体成 token 并被解析（旧实现会切成 `0_` + 标识符 `i32`）。
#[test]
fn underscore_integer_suffix_is_parsed() {
    for literal in ["0_i32", "1_i64", "255_u8", "7_usize", "1_isize", "128_i128", "0_u128"] {
        let result = compile(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须可解析: {:?}", result.err().map(|e| e.to_string()));
    }
}

/// 数字分隔符 `_` 必须被 HIR 剥除，不再误报量级越界（预存在缺陷）。
#[test]
fn digit_separators_are_stripped() {
    for literal in ["1_000", "1_000_000", "0xFF_FF", "1_024_i64"] {
        let result = compile(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须可解析: {:?}", result.err().map(|e| e.to_string()));
    }
}

/// 直接贴合的旧后缀（`i64`/`f64`）行为不回退。
#[test]
fn attached_suffix_still_parses() {
    assert!(compile("let x = 100i64;").is_ok(), "贴合 `i64` 后缀必须仍可解析");
    assert!(compile("let x = 1.5f64;").is_ok(), "贴合 `f64` 后缀必须仍可解析");
}

/// 浮点后缀以 `_` 分隔时按浮点字面量解析。
#[test]
fn underscore_float_suffix_is_parsed() {
    for literal in ["1_f64", "3_f32", "2.5_f64", "1e3_f64"] {
        let result = compile(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须按浮点解析: {:?}", result.err().map(|e| e.to_string()));
    }
}

/// 后缀边界值必须落在目标宽度内。
#[test]
fn suffix_boundary_values_are_accepted() {
    for literal in ["127_i8", "-128_i8", "255_u8", "32767_i16", "65535_u16", "2147483647_i32", "4294967295_u32"] {
        let result = compile(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须落在后缀宽度内: {:?}", result.err().map(|e| e.to_string()));
    }
}

/// 越界的有符号后缀必须在构造处结构化拒绝。
#[test]
fn out_of_range_signed_suffix_is_rejected() {
    for literal in ["128_i8", "-129_i8", "32768_i16", "2147483648_i32"] {
        let result = compile(&format!("let x = {literal};"));
        assert!(
            result.as_ref().err().is_some_and(is_out_of_range),
            "`{literal}` 越界必须拒绝, 实得: {:?}",
            result.map(|_| ()).map_err(|e| e.to_string())
        );
    }
}

/// 越界的无符号后缀（含负值）必须在构造处结构化拒绝。
#[test]
fn out_of_range_unsigned_suffix_is_rejected() {
    for literal in ["256_u8", "65536_u16", "4294967296_u32"] {
        let result = compile(&format!("let x = {literal};"));
        assert!(
            result.as_ref().err().is_some_and(is_out_of_range),
            "`{literal}` 越界必须拒绝, 实得: {:?}",
            result.map(|_| ()).map_err(|e| e.to_string())
        );
    }
}

/// 浮点数字分隔符必须被剥除，否则 `f64` 解析会 panic（`1_000.5` 等）。
#[test]
fn float_digit_separators_are_stripped() {
    for literal in ["1_000.5", "1_000_000.0", "1_0.5_f64", "1e1_0"] {
        let result = compile(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须按浮点解析: {:?}", result.err().map(|e| e.to_string()));
    }
}

/// 模式字面量里的数字分隔符必须按整数解析，而非退化成字符串模式。
#[test]
fn pattern_literal_separators_parse_as_integer() {
    let result = compile("let x = match 1000 { 1_000 => 1, _ => 2 };");
    assert!(result.is_ok(), "模式 `1_000` 必须按整数解析: {:?}", result.err().map(|e| e.to_string()));
}

/// `usize`/`isize` 暂按 x64 指针宽度定型：`u64` 上界可容纳，越界仍拒绝。
#[test]
fn pointer_width_suffix_maps_to_64_bit() {
    assert!(compile("let x = 18446744073709551615_usize;").is_ok(), "`u64::MAX_usize` 必须可解析");
    let over = compile("let x = 18446744073709551616_usize;");
    assert!(over.as_ref().err().is_some_and(is_out_of_range), "超 `u64` 量级必须拒绝, 实得: {:?}", over.map(|_| ()).map_err(|e| e.to_string()));
}

/// 负值搭配无符号后缀必须在构造处拒绝（`-1_usize`、`-1_u8` 等）。
#[test]
fn negative_value_with_unsigned_suffix_is_rejected() {
    for literal in ["-1_usize", "-1_u8", "-1_u32", "-1_u64", "-100_u16"] {
        let result = compile(&format!("let x = {literal};"));
        assert!(
            result.as_ref().err().is_some_and(is_out_of_range),
            "`{literal}` 负值搭配无符号后缀必须拒绝, 实得: {:?}",
            result.map(|_| ()).map_err(|e| e.to_string())
        );
    }
}

/// 上下文推断的越界字面量必须在字面量位置报错（06 §五：`i32` 与 `2147483648` 比较、
/// 无符号目标与 `-1` 比较此前被错误放行）。无显式后缀，靠另一侧操作数的类型定型。
#[test]
fn context_inferred_out_of_range_literal_is_rejected() {
    // i32 形参上的越界字面量：必须按 i32 范围拒绝（断言真正触发的约束，而非任意失败）。
    let over_i32 = compile_with_std("let a: i32 = 1; return a == 2147483648;");
    let message = over_i32.expect_err("`i32 == 2147483648` 越界必须拒绝");
    assert!(message.contains("out of range") && message.contains("i32"), "越界应报 i32 范围约束, 实得: {message}");
    // 同位置贴合范围内的字面量必须放行（双向上下文推断不回退）。
    let ok_i32 = compile_with_std("let a: i32 = 1; return a == 2147483647;");
    assert!(ok_i32.is_ok(), "`i32 == 2147483647` 在范围内必须放行, 实得: {:?}", ok_i32.err());

    // 无符号 64 位目标上的负字面量：必须按有符号性拒绝（usize 的 x64 宽度即 u64）。
    let neg_unsigned = compile_with_std("let a: u64 = 1; return a == -1;");
    let message = neg_unsigned.expect_err("`u64 == -1` 负值搭配无符号目标必须拒绝");
    assert!(message.contains("out of range") && message.contains("u64"), "负值应报 u64 范围约束, 实得: {message}");
}
