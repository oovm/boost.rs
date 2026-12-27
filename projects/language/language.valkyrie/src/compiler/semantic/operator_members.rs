//! 运算符成员选择条件的唯一所有者。
//!
//! Valkyrie 2020 不把运算符当作语义类别：`a + b` 就是 `a.infix +(b)` 的普通成员调用，
//! `!a` 就是 `a.prefix !()`，`a[i]` 就是 `a.suffix [ ](i)`。HIR/MIR/LIR 只保留普通成员与
//! 普通 `Invoke`，不存在 operator/unary/binary 类别、`OperatorId` 或运算符身份表。
//!
//! 声明侧（`[infix] micro \`+\``）与调用侧（AST 运算符语法糖）必须得到同一个选择条件，
//! 否则调用点会解析不到声明。因此「结构化的 [`MemberSelector`]（fixity + 词素）」与它到
//! 成员名文本的唯一物化点都只在本模块：声明、闭包提升与 HIR 调用共用结构事实，
//! 文本只经 [`MemberSelector::canonical_member_name`] 在 HIR 成员名/发射边界出现。
//!
//! 注意：本模块只给出**选择条件**，不给出语义。运算符没有独立身份，成员解析、重载匹配与
//! 歧义判定都在普通名字解析路径上完成。

pub use compiler_types::compiler_input::{MemberSelector, OperatorFixity};
use data_text_valkyrie::lexer::token_type::ValkyrieTokenType;

use crate::compiler::syntax::surface::ast::Attribute;

/// 序数下标 `receiver[i]` 的选择条件。
pub fn subscript_selector() -> MemberSelector {
    MemberSelector::operator(OperatorFixity::Suffix, "[ ]")
}

/// 序数下标赋值 `receiver[i] = value` 的选择条件。
pub fn subscript_assign_selector() -> MemberSelector {
    MemberSelector::operator(OperatorFixity::Suffix, "[ ]=")
}

/// 基数下标 `receiver::[i]` 的选择条件。
pub fn cardinal_subscript_selector() -> MemberSelector {
    MemberSelector::operator(OperatorFixity::Suffix, "⁅ ⁆")
}

/// 基数下标赋值 `receiver::[i] = value` 的选择条件。
pub fn cardinal_subscript_assign_selector() -> MemberSelector {
    MemberSelector::operator(OperatorFixity::Suffix, "⁅ ⁆=")
}

/// 解引用读取 `*receiver` 的选择条件。
pub fn deref_read_selector() -> MemberSelector {
    MemberSelector::operator(OperatorFixity::DerefRead, "deref_read")
}

/// for-in 脱糖 `coll.into_iterator()` 的成员选择条件（`IntoIterator` 协议）。
pub fn for_in_into_iterator_selector() -> MemberSelector {
    MemberSelector::named(FOR_IN_INTO_ITERATOR_MEMBER)
}
/// for-in 脱糖 `it.has_next()` 的成员选择条件（`Iterator` 协议）。
pub fn for_in_has_next_selector() -> MemberSelector {
    MemberSelector::named(FOR_IN_HAS_NEXT_MEMBER)
}
/// for-in 脱糖 `it.next()` 的成员选择条件（`Iterator` 协议）。
pub fn for_in_next_selector() -> MemberSelector {
    MemberSelector::named(FOR_IN_NEXT_MEMBER)
}
/// for-in 脱糖取迭代项的 `Option::unwrap()` 成员选择条件。
pub fn for_in_unwrap_selector() -> MemberSelector {
    MemberSelector::named(FOR_IN_UNWRAP_MEMBER)
}

/// for-in 脱糖 `coll.into_iterator()` 的成员名（`IntoIterator` 协议）。
pub const FOR_IN_INTO_ITERATOR_MEMBER: &str = "into_iterator";
/// for-in 脱糖 `it.has_next()` 的成员名（`Iterator` 协议）。
pub const FOR_IN_HAS_NEXT_MEMBER: &str = "has_next";
/// for-in 脱糖 `it.next()` 的成员名（`Iterator` 协议）。
pub const FOR_IN_NEXT_MEMBER: &str = "next";
/// for-in 脱糖取迭代项的 `Option::unwrap()` 成员名。
pub const FOR_IN_UNWRAP_MEMBER: &str = "unwrap";

/// 字符串插值脱糖 `<expr>.display()` 的成员选择条件（§4.10 E）。
pub fn interpolation_display_selector() -> MemberSelector {
    MemberSelector::named(INTERPOLATION_DISPLAY_MEMBER)
}

/// 插值段拼接的 `infix ++` 成员选择条件（§4.10 E / L10）。
pub fn interpolation_concat_selector() -> MemberSelector {
    MemberSelector::operator(OperatorFixity::Infix, "++")
}

/// 字符串插值脱糖 `<expr>.display()` 的成员名（§4.10 E）。
///
/// 插值段在 HIR 下降期改写为普通成员调用，调用名不出现在源码里；语义闭包必须按同一
/// 成员选择条件把 formatter witness 纳入需求。闭包规划与 HIR 脱糖共用本选择条件。
pub const INTERPOLATION_DISPLAY_MEMBER: &str = "display";

/// for-in 迭代协议 trait 的规范命名空间（语言规范 `std.iterator`）。
///
/// 协议义务的身份是 trait 声明本身，不是接收者上的同名成员：for-in 必须以
/// `IntoIterator` 的声明身份结算，禁止用方法名探测替代 obligation。
pub const FOR_IN_PROTOCOL_NAMESPACE: [&str; 2] = ["std", "iterator"];
/// for-in 迭代协议的选择条件集合。
///
/// for-in 在 HIR 下降期脱糖为迭代协议成员调用（`lower_for_in_desugar`），这些调用
/// 不出现在源码里；语义闭包必须按同一份选择条件把协议 witness 纳入需求，否则脱糖
/// 后的调用点没有声明可解析。两个消费方（闭包规划、HIR 脱糖）只准引用本函数。
pub fn for_in_protocol_selectors() -> [MemberSelector; 4] {
    [
        for_in_into_iterator_selector(),
        for_in_has_next_selector(),
        for_in_next_selector(),
        for_in_unwrap_selector(),
    ]
}

/// `IntoIterator` 协议 trait 名。
pub const FOR_IN_INTO_ITERATOR_TRAIT: &str = "IntoIterator";

/// 运算符声明的选择条件：`[infix] micro \`+\`` → `Operator { Infix, "+" }`；非运算符声明 → `Named`。
///
/// fixity 判定只在这里：声明侧（本函数）与调用侧（[`infix_selector`] / [`prefix_selector`] /
/// 下标选择条件）必须给出同一个选择条件，闭包、HIR 与后端都消费它。
pub fn declared_selector(declared: &str, annotations: &[Attribute]) -> MemberSelector {
    let fixity = if has_modifier(annotations, "prefix") {
        OperatorFixity::Prefix
    }
    else if has_modifier(annotations, "infix") {
        OperatorFixity::Infix
    }
    else if has_modifier(annotations, "postfix") || has_modifier(annotations, "suffix") {
        OperatorFixity::Suffix
    }
    else {
        return MemberSelector::named(declared);
    };
    MemberSelector::operator(fixity, declared)
}

/// 中缀运算符调用的选择条件（`a + b` → `a.infix +(b)`）；未知 token 返回 `None`。
///
/// 调用方必须对 `None` 结构化失败（而不是静默落到某个默认运算符）。
pub fn infix_selector(operator: &ValkyrieTokenType) -> Option<MemberSelector> {
    let lexeme = match operator {
        ValkyrieTokenType::Plus => "+",
        ValkyrieTokenType::PlusPlus => "++",
        ValkyrieTokenType::Minus => "-",
        ValkyrieTokenType::Star => "*",
        ValkyrieTokenType::Slash => "/",
        ValkyrieTokenType::Percent => "%",
        ValkyrieTokenType::EqEq => "==",
        ValkyrieTokenType::NotEq => "!=",
        ValkyrieTokenType::LessThan => "<",
        ValkyrieTokenType::LessEq => "<=",
        ValkyrieTokenType::GreaterThan => ">",
        ValkyrieTokenType::GreaterEq => ">=",
        ValkyrieTokenType::LeftShift => "<<",
        ValkyrieTokenType::RightShift => ">>",
        ValkyrieTokenType::Ampersand => "&",
        ValkyrieTokenType::Pipe => "|",
        ValkyrieTokenType::Caret => "^",
        ValkyrieTokenType::DotDot => "..",
        ValkyrieTokenType::DotDotEq => "..=",
        // `AndAnd` / `OrOr` / `Eq` 降低为控制流或赋值，不产生成员调用，调用方不会走到这里。
        _ => return None,
    };
    Some(MemberSelector::operator(OperatorFixity::Infix, lexeme))
}

/// 前缀运算符调用的选择条件（`!a` → `a.prefix !()`）；未知 token 返回 `None`。
pub fn prefix_selector(operator: &ValkyrieTokenType) -> Option<MemberSelector> {
    let lexeme = match operator {
        ValkyrieTokenType::Bang => "!",
        ValkyrieTokenType::Minus => "-",
        _ => return None,
    };
    Some(MemberSelector::operator(OperatorFixity::Prefix, lexeme))
}

/// 显式词素调用 ``a.`-(b)`` 的选择条件：按源码词素的语法形式恢复 fixity，
/// 与对应运算符语法糖生成同一个结构化选择条件，不再用普通名按词素回退。
///
/// 只有已知语法的运算符词素（中缀标点、前后缀与下标括号）才返回选择条件；
/// 普通方法名（含反引号普通标识符）保持 `None`，走普通成员选择。
pub fn explicit_operator_selector(lexeme: &str, arg_count: usize) -> Option<MemberSelector> {
    match lexeme {
        "[ ]" => Some(subscript_selector()),
        "[ ]=" => Some(subscript_assign_selector()),
        "⁅ ⁆" => Some(cardinal_subscript_selector()),
        "⁅ ⁆=" => Some(cardinal_subscript_assign_selector()),
        "!" => Some(MemberSelector::operator(OperatorFixity::Prefix, "!")),
        "-" if arg_count == 0 => Some(MemberSelector::operator(OperatorFixity::Prefix, "-")),
        "+" | "++" | "-" | "*" | "/" | "%" | "==" | "!=" | "<" | "<=" | ">" | ">=" | "<<" | ">>" | "&" | "|" | "^"
        | ".." | "..=" | "<=>" | "===" | "=!=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>=" => {
            Some(MemberSelector::operator(OperatorFixity::Infix, lexeme))
        }
        _ => None,
    }
}

/// 选择条件是否为有序/相等比较运算符（`infix ==`、`infix <` 等）。
///
/// 诊断路径按此判定是否给出混合标量提示；语义路径使用 [`MemberSelector::selects`]。
pub fn is_comparison_selector(selector: &MemberSelector) -> bool {
    matches!(
        selector,
        MemberSelector::Operator { fixity: OperatorFixity::Infix, lexeme }
            if matches!(lexeme.as_str(), "==" | "!=" | "<" | ">" | "<=" | ">=")
    )
}

/// 声明是否带有指定修饰注解。
fn has_modifier(annotations: &[Attribute], name: &str) -> bool {
    annotations.iter().any(|attribute| attribute.name.name == name)
}

#[cfg(test)]mod tests {
    use crate::compiler::valkyrie_mir::types::SemanticType;

    use crate::compiler::hir::lowering::{CompilerSourceFile, CompilerSourceGroup};
    use crate::compiler::hir::ValkyrieCompiler;

    /// 语言测试夹具的标准库源：运算符作为结构体内的普通成员声明。
    const STD_OPERATORS: &str =
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/std_operators.v"));

    fn compile_scalar_operator_probe() -> crate::compiler::valkyrie_mir::CompiledValkyrieProgram {
        let source = r#"
namespace app;

[export(name: "add")]
micro add(a: i32, b: i32) -> i32 { return a + b }
[export(name: "less")]
micro less(a: i32, b: i32) -> bool { return a < b }
[export(name: "less_or_equal")]
micro less_or_equal(a: i32, b: i32) -> bool { return a <= b }
[export(name: "wide_ge")]
micro wide_ge(a: u32, b: u32) -> bool { return a >= b }
[export(name: "narrow_lt")]
micro narrow_lt(a: f32, b: f32) -> bool { return a < b }
[export(name: "negate")]
micro negate(a: i32) -> i32 { return -a }
"#;
        let group = CompilerSourceGroup::from_source_files(
            "app",
            "app",
            vec![
                CompilerSourceFile { path: "std_operators.v".into(), source: STD_OPERATORS.into() },
                CompilerSourceFile { path: "main.v".into(), source: source.into() },
            ],
            Vec::new(),
        )
        .as_entry();
        ValkyrieCompiler::default()
            .compile_source_groups_to_program(&[group])
            .unwrap_or_else(|error| panic!("`a + b` / `a < b` / `-a` 必须解析到运算符成员声明: {error}"))
    }

    /// 前端闭环：`[infix] micro \`+\`` 是普通成员声明；调用点解析到该声明，
    /// 目标绑定注解在 lane 共享上下文里成为 operator 导入链接（不是 Unfrozen，也不是宿主导入）。
    /// 显式词素调用 ``a.`-(a)`` 与中缀糖 `a - a` 必须解析到同一声明：
    /// 声明侧与调用侧选择条件都为 `Operator { Infix, "-" }`，显式调用不再用普通名按词素回落。
    #[test]
    fn explicit_lexeme_operator_call_resolves_to_same_declaration_as_infix_sugar() {
        let source = r#"
namespace app;

structure Vec {
    x: i64
}

imply Vec {
    [infix]
    micro `-`(self: Vec, rhs: Vec) -> i64 {
        return 41
    }
}

[export(name: "explicitCall")]
micro explicitCall() -> i64 {
    let a: Vec = Vec { x: 7 }
    return a.`-`(a)
}

[export(name: "overloaded")]
micro overloaded() -> i64 {
    let a: Vec = Vec { x: 7 }
    return a - a
}
"#;
        const PRIMITIVES: &str = "namespace std.primitive;\n[primitive(std::primitive::i64)] structure i64 { }\n";
        let group = CompilerSourceGroup::from_source_files(
            "app",
            "app",
            vec![
                CompilerSourceFile { path: "core_primitive.v".into(), source: PRIMITIVES.into() },
                CompilerSourceFile { path: "main.v".into(), source: source.into() },
            ],
            Vec::new(),
        )
        .as_entry();
        let program = ValkyrieCompiler::default()
            .compile_source_groups_to_program(&[group])
            .unwrap_or_else(|error| panic!("显式词素调用与中缀糖必须都能解析到运算符声明: {error}"));
        let canonical = program.mir_program();
        let fragment = canonical.linked.fragments.keys().next().cloned().expect("程序必须至少声明一个片段");
        let roots: Vec<_> = canonical.mir.functions.keys().copied().collect();
        let ctx = crate::compiler::emitter::pipeline::lane::build_lane_context(&program, &fragment, &roots)
            .unwrap_or_else(|error| panic!("运算符实例必须能冻结进 lane 共享上下文: {error}"));
        assert!(!ctx.reachable().is_empty(), "两个导出与自定义减法实例必须可达");
    }

    #[test]
    fn scalar_operator_member_declarations_resolve_and_link_target_bindings() {
        let program = compile_scalar_operator_probe();
        let canonical = program.mir_program();
        let fragment = canonical.linked.fragments.keys().next().cloned().expect("程序必须至少声明一个片段");
        let roots: Vec<_> = canonical.mir.functions.keys().copied().collect();
        // lane 共享上下文与旧公共计划同源结算链接事实：operator 导入链接直接从
        // `LaneContext::imports()` 核对。
        let ctx = crate::compiler::emitter::pipeline::lane::build_lane_context(&program, &fragment, &roots)
            .unwrap_or_else(|error| panic!("运算符实例必须能冻结进 lane 共享上下文: {error}"));
        {
            let by_segment = |segment: &str| {
                ctx.imports()
                    .values()
                    .find(|import| import.links.iter().any(|link| link.locator_segments().iter().any(|part| part == segment)))
                    .unwrap_or_else(|| panic!("lane 共享上下文缺少 `{segment}` operator 导入"))
            };

            let add = by_segment("integer.add");
            // 四个 target 的绑定必须按声明顺序全部保留：语言侧只记录「声明了哪些目标绑定」，
            // 选哪条由各 target 自己的裁决函数决定，前端不得 first-wins 丢弃其余三条。
            let add_bindings = add
                .links
                .iter()
                .map(|link| {
                    assert_eq!(link.boundary.as_str(), "host");
                    (link.platform_tag.as_ref().map(|tag| tag.as_str().to_string()), link.locator_segments().join("."))
                })
                .collect::<Vec<_>>();
            assert_eq!(
                add_bindings,
                vec![
                    (Some("jvm-operator".to_string()), "integer.add".to_string()),
                    (Some("clr-operator".to_string()), "i32.add".to_string()),
                    (Some("wasm-operator".to_string()), "i32.add".to_string()),
                    (Some("ovm-operator".to_string()), "i32.add".to_string()),
                ]
            );
            assert_eq!(
                add.parameter_types,
                vec![SemanticType::Integer32 { signed: true }, SemanticType::Integer32 { signed: true }]
            );
            assert_eq!(add.return_type, SemanticType::Integer32 { signed: true });

            let less = by_segment("integer.compare_less_than");
            assert_eq!(less.parameter_types, vec![SemanticType::Integer32 { signed: true }, SemanticType::Integer32 { signed: true }]);
            assert_eq!(less.return_type, SemanticType::Boolean);

            // 有序比较的另一半（`<=`）也必须从同一份声明解析成普通成员调用，
            // 而不是靠后端名字猜测；这里只核对语言侧落进计划的签名。
            let less_or_equal = by_segment("integer.compare_less_or_equal");
            assert_eq!(
                less_or_equal.parameter_types,
                vec![SemanticType::Integer32 { signed: true }, SemanticType::Integer32 { signed: true }]
            );
            assert_eq!(less_or_equal.return_type, SemanticType::Boolean);

            // 无符号载体不是新语义类别：`u32` 的有序比较仍解析成普通成员调用，
            // 只是目标绑定助记符换成无符号裁决。
            let unsigned = by_segment("integer.compare_greater_or_equal_unsigned");
            assert_eq!(
                unsigned.parameter_types,
                vec![SemanticType::Integer32 { signed: false }, SemanticType::Integer32 { signed: false }]
            );
            assert_eq!(unsigned.return_type, SemanticType::Boolean);

            // f32 是独立载体：声明解析必须落成 `Float32`，不得被提升成 f64 或
            // 折叠进 i32；后端各自用 `F32` 槽裁决。
            let narrow = by_segment("float.compare_less_than");
            assert_eq!(narrow.parameter_types, vec![SemanticType::Float32, SemanticType::Float32]);
            assert_eq!(narrow.return_type, SemanticType::Boolean);

            let negate = by_segment("integer.negate");
            assert_eq!(negate.parameter_types, vec![SemanticType::Integer32 { signed: true }]);
            assert_eq!(negate.return_type, SemanticType::Integer32 { signed: true });
        }

        // lane 共享上下文不再按 backend family 分化（sum tag 宽度已归各 lane 冻结）：
        // 一份 `std_operators.v` 产出的上下文必须保留全部四条候选链接，
        // target 裁决在各后端自己的边界发生，不在语言侧事实里 first-wins。
    }
}
