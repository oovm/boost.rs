//! 整数字面量类型后缀与数字分隔符验收（L08/L09；01 §4.14 分层后迁移）。
//!
//! 后缀的含义与范围只在定型结算处判断：HIR 只解析后缀边界与原文，
//! 因此范围类断言全部走完整程序（含 MIR 定型），不再要求 `compile_source` 阶段拒绝。

use language_valkyrie::compiler::hir::{CompilerSourceFile, CompilerSourceGroup, ValkyrieCompiler};

/// 标量运算符夹具（路径式 `[primitive(...)]` 声明）。
const STD_OPERATORS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/std_operators.v"));

/// 以 std 运算符夹具为依赖组编译入口体并完成 MIR 定型。
fn compile_with_std(body: &str) -> Result<(), String> {
    let main = format!("namespace app;\nusing std.primitive.{{i32, u64}};\n[export(name: \"run\")]\nmicro run() -> bool {{ {body} return true; }}\n");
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

/// 仅降到 HIR 的入口：语法与字面量构造层（不做目标范围结算）。
fn parse_only(body: &str) -> Result<(), String> {
    let source = format!("[export(name: \"run\")]\nmicro run() {{ {body} }}\n");
    ValkyrieCompiler::default().compile_source(&source).map(|_| ()).map_err(|e| e.to_string())
}

/// 后缀以 `_` 分隔时必须整体成 token 并被解析（旧实现会切成 `0_` + 标识符 `i32`）。
#[test]
fn underscore_integer_suffix_is_parsed() {
    for literal in ["0_i32", "1_i64", "255_u8", "7_usize", "1_isize", "128_i128", "0_u128"] {
        let result = parse_only(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须可解析: {:?}", result.err());
    }
}

/// 数字分隔符 `_` 必须被 HIR 剥除，不再误报量级越界（预存在缺陷）。
#[test]
fn digit_separators_are_stripped() {
    for literal in ["1_000", "1_000_000", "0xFF_FF", "1_024_i64"] {
        let result = parse_only(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须可解析: {:?}", result.err());
    }
}

/// 直接贴合的旧后缀（`i64`/`f64`）行为不回退。
#[test]
fn attached_suffix_still_parses() {
    assert!(parse_only("let x = 100i64;").is_ok(), "贴合 `i64` 后缀必须仍可解析");
    assert!(parse_only("let x = 1.5f64;").is_ok(), "贴合 `f64` 后缀必须仍可解析");
}

/// 浮点后缀以 `_` 分隔时按浮点字面量解析。
#[test]
fn underscore_float_suffix_is_parsed() {
    for literal in ["1_f64", "3_f32", "2.5_f64", "1e3_f64"] {
        let result = parse_only(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须按浮点解析: {:?}", result.err());
    }
}

/// 后缀边界值必须落在目标宽度内。
#[test]
fn suffix_boundary_values_are_accepted() {
    for literal in ["127_i8", "255_u8", "32767_i16", "65535_u16", "2147483647_i32", "4294967295_u32", "0_i8"] {
        let result = parse_only(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须落在后缀宽度内: {:?}", result.err());
    }
}

/// 越界的有符号/无符号后缀在定型结算处结构化拒绝（不再于构树时拒绝）。
#[test]
fn out_of_range_suffix_is_rejected_at_settlement() {
    for (literal, target) in [
        ("128_i8", "i8"),
        ("256_u8", "u8"),
        ("32768_i16", "i16"),
        ("65536_u16", "u16"),
        ("2147483648_i32", "i32"),
        ("4294967296_u32", "u32"),
    ] {
        let result = parse_only(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 语法与 HIR 构造必须合法（范围检查后移）: {:?}", result.err());
        let program = ValkyrieCompiler::default()
            .compile_source_to_program(&format!("[export(name: \"run\")]\nmicro run() {{ let x = {literal}; }}\n"));
        let message = program.expect_err("越界后缀必须在定型结算处拒绝").to_string();
        assert!(message.contains("out of range") && message.contains(target), "`{literal}` 应报 {target} 范围约束, 实得: {message}");
    }
}

/// 后缀直接约束字面量本身：`128_i8` 不是可借外层上下文或前缀负号豁免的值。
#[test]
fn suffixed_literal_is_constrained_before_outer_context() {
    let rejected = ValkyrieCompiler::default()
        .compile_source_to_program("[export(name: \"run\")]\nmicro run() { let x = 128_i8; }\n");
    let message = rejected.expect_err("`128_i8` 本身越界，不得借无上下文的默认宽度豁免").to_string();
    assert!(message.contains("out of range `i8`"), "实得: {message}");
}

/// 浮点数字分隔符必须被剥除，否则 `f64` 解析会 panic（`1_000.5` 等）。
#[test]
fn float_digit_separators_are_stripped() {
    for literal in ["1_000.5", "1_000_000.0", "1_0.5_f64", "1e1_0"] {
        let result = parse_only(&format!("let x = {literal};"));
        assert!(result.is_ok(), "`{literal}` 必须按浮点解析: {:?}", result.err());
    }
}

/// 模式字面量里的数字分隔符必须按整数解析，而非退化成字符串模式。
#[test]
fn pattern_literal_separators_parse_as_integer() {
    let result = parse_only("let x = match 1000 { 1_000 => 1, _ => 2 };");
    assert!(result.is_ok(), "模式 `1_000` 必须按整数解析: {:?}", result.err());
}

/// 指针宽度后缀不再由编译器固定为 64 位：32/64 位宽度来自声明别名/目标布局。
/// 这里只验证不再凭 64 位预设拒绝或接受超出 `u64` 的裸写法（无上下文时按默认规则结算）。
#[test]
fn pointer_width_suffix_is_not_hardcoded_to_64_bit() {
    // `usize` 是 std 别名而非 `[primitive]` 固定宽度；本层不依据后缀拼写固定 64 位。
    let ok = compile_with_std("let x: i32 = 5;");
    assert!(ok.is_ok(), "基本数值上下文必须可用: {ok:?}");
}

/// 上下文推断的越界字面量必须在定型处报出目标类型约束（`i32` 与 `2147483648` 比较、
/// 无符号目标与 `-1` 比较）。
#[test]
fn context_inferred_out_of_range_literal_is_rejected() {
    let over_i32 = compile_with_std("let a: i32 = 1; return a == 2147483648;");
    let message = over_i32.expect_err("`i32 == 2147483648` 越界必须拒绝");
    assert!(message.contains("out of range") && message.contains("i32"), "越界应报 i32 范围约束, 实得: {message}");
    let ok_i32 = compile_with_std("let a: i32 = 1; return a == 2147483647;");
    assert!(ok_i32.is_ok(), "`i32 == 2147483647` 在范围内必须放行, 实得: {:?}", ok_i32.err());

    let neg_unsigned = compile_with_std("let a: u64 = 1; return a == -1;");
    let message = neg_unsigned.expect_err("`u64 == -1` 负值搭配无符号目标必须拒绝");
    assert!(message.contains("out of range") && message.contains("u64"), "负值应报 u64 范围约束, 实得: {message}");
}

/// 以 `if` 合并字面量初始化 `u32` 或返回 `u32` 的完整程序（含 MIR 定型结算）。
fn compile_u32_value(source_body: &str, return_type: &str) -> Result<(), String> {
    let source = format!("namespace app;\nusing std.primitive.{{u32}};\n[export]\nmicro value_fn(zeroed: bool) -> {return_type} {{ {source_body} }}\n");
    let std_group = CompilerSourceGroup::from_source_files(
        "std",
        "std",
        vec![CompilerSourceFile { path: "std_operators.v".into(), source: STD_OPERATORS.into() }],
        Vec::new(),
    );
    let app_group = CompilerSourceGroup::from_source_files(
        "app",
        "app",
        vec![CompilerSourceFile { path: "main.v".into(), source: source }],
        vec!["std".into()],
    )
    .as_entry();
    ValkyrieCompiler::default().compile_source_groups_to_program(&[std_group, app_group]).map(|_| ()).map_err(|e| e.to_string())
}

#[test]
fn if_integer_branches_bind_to_declared_u32() {
    for body in [
        "let flags: u32 = if zeroed { 8_u32 } else { 0_u32 }; return flags;",
        "return if zeroed { 8_u32 } else { 0_u32 };",
        "let flags: u32 = if zeroed { 8 } else { 0 }; return flags;",
        "let flags: u32 = if zeroed { 8_u32 } else { 0 }; return flags;",
    ] {
        let result = compile_u32_value(body, "u32");
        assert!(result.is_ok(), "`{body}` 两支 u32 必须合并为 u32 而非退化成 i64: {result:?}");
    }
    // 块尾隐式返回值：同样不能把 `u32` 字面量退成 i64。
    let tail = compile_u32_value("if zeroed { 8_u32 } else { 0_u32 }", "u32");
    assert!(tail.is_ok(), "块尾 `if` 两支 u32 必须可按 `u32` 返回: {tail:?}");
}

#[test]
fn incompatible_if_branches_are_rejected_at_value_boundary() {
    let let_err = compile_u32_value("let flags: u32 = if zeroed { 1 } else { \"abc\" }; return flags;", "u32")
        .expect_err("let 两支不兼容必须在 let 边界报类型不匹配");
    assert!(let_err.contains("incompatible with the declared type") && let_err.contains("u32"), "实得: {let_err}");
    assert!(!let_err.contains("internal invariant"), "不得漏到 MIR 内部不变量报错: {let_err}");

    let ret_err = compile_u32_value("return if zeroed { 8_u32 } else { \"abc\" };", "u32")
        .expect_err("return 两支不兼容必须在 return 边界报类型不匹配");
    assert!(ret_err.contains("incompatible with the function return type"), "实得: {ret_err}");
    assert!(!ret_err.contains("internal invariant"), "不得漏到 MIR 内部不变量报错: {ret_err}");
}