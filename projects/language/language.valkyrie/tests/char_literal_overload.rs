//! B4 核定回归：字符字面量默认推断与重载并列裁决。
//!
//! 单双引号捕获都保持未定型进入调用解析（§4.10 B 唯一绑定规则不变）；本组测试钉住
//! 并列裁决口径——同具体度候选之间，形参恰好携带字面量引号默认自然型（单→`char`、
//! 双→`utf8`）的候选胜出；等转换距离的双候选仍如实报 `unresolved_call`。

use language_valkyrie::compiler::hir::ValkyrieCompiler;
use language_valkyrie::compiler::types::hir::{HirExprKind, HirModule, HirStatementKind, ValkyrieType};

/// 数值 primitive 声明：`i64` 不是语言内建，必须按 std 形态声明身份。
const PRIMITIVES: &str = r#"
namespace std.primitive;
[primitive("std::primitive::i64")]
structure i64 { }
"#;

/// 与 std.text `Utf8Builder` 同形：`append(char)` 与 `append(utf8)` 两个显式 impl 候选。
const BUILDER: &str = r#"
namespace probe;
structure Builder { }
imply Builder {
    micro append(self, value: char) -> i64 { return 1 }
    micro append(self, value: utf8) -> i64 { return 2 }
}
"#;

/// 在函数体里找到第一个已解析调用，返回其形参合同（含接收者槽）。
fn resolved_call_parameter_types(module: &HirModule, function_name: &str) -> Option<Vec<ValkyrieType>> {
    let function = module.functions.iter().find(|item| item.name.as_str() == function_name)?;
    fn find_call(expr: &HirExprKind) -> Option<&language_valkyrie::compiler::types::hir::HirResolvedCall> {
        match expr {
            HirExprKind::Call { resolved, .. } => resolved.as_ref(),
            HirExprKind::Return(Some(value)) | HirExprKind::Yield(Some(value)) => find_call(&value.kind),
            HirExprKind::Block(block) => {
                for statement in &block.statements {
                    if let HirStatementKind::Expr(expr) = &statement.kind
                        && let Some(call) = find_call(&expr.kind)
                    {
                        return Some(call);
                    }
                }
                block.expr.as_ref().and_then(|expr| find_call(&expr.kind))
            }
            _ => None,
        }
    }
    for statement in &function.body.statements {
        if let HirStatementKind::Expr(expr) = &statement.kind
            && let Some(call) = find_call(&expr.kind)
        {
            return Some(call.parameter_types.clone());
        }
    }
    function.body.expr.as_ref().and_then(|expr| find_call(&expr.kind)).map(|call| call.parameter_types.clone())
}

fn compile(source: &str) -> Result<HirModule, String> {
    ValkyrieCompiler::default().compile_source(source).map_err(|error| error.to_string())
}

/// 场景 1（默认推断）：`builder.append('\n')` 不带 `as char`，char 形参候选必须胜出。
#[test]
fn char_literal_default_infers_char_candidate() {
    let source = format!("{PRIMITIVES}\n{BUILDER}\nmicro s1(builder: Builder) -> i64 {{ return builder.append('\\n') }}\n");
    let module = compile(&source).expect("单引号捕获在 char/utf8 并列时必须按自然型 char 选中 char 候选");
    let params = resolved_call_parameter_types(&module, "s1").expect("s1 必须留下已解析调用");
    assert_eq!(params.len(), 2);
    assert_eq!(params[1], ValkyrieType::Character, "并列裁决必须选中携带字面量自然型的 char 形参: {params:?}");
}

/// 场景 2（显式字符）：`builder.append('\n' as char)` 仍选 char 候选。
#[test]
fn explicit_char_cast_still_selects_char_candidate() {
    let source = format!("{PRIMITIVES}\n{BUILDER}\nmicro s2(builder: Builder) -> i64 {{ return builder.append('\\n' as char) }}\n");
    let module = compile(&source).expect("显式 `as char` 必须稳定选中 char 候选");
    let params = resolved_call_parameter_types(&module, "s2").expect("s2 必须留下已解析调用");
    assert_eq!(params[1], ValkyrieType::Character, "显式 char 必须选中 char 形参: {params:?}");
}

/// 场景 3（文本引用）：`builder.append("\n")` 必须选 utf8 候选（双引号默认自然型）。
#[test]
fn double_quote_literal_selects_utf8_candidate() {
    let source = format!("{PRIMITIVES}\n{BUILDER}\nmicro s3(builder: Builder) -> i64 {{ return builder.append(\"\\n\") }}\n");
    let module = compile(&source).expect("双引号捕获在 char/utf8 并列时必须按自然型 utf8 选中 utf8 候选");
    let params = resolved_call_parameter_types(&module, "s3").expect("s3 必须留下已解析调用");
    assert_eq!(params[1], ValkyrieType::Utf8, "utf8 字面量必须选中 utf8 形参: {params:?}");
}

/// 场景 4（真实歧义）：`char` 捕获对 `utf8` 与 `utf16` 两个文本形参改绑距离相等，
/// 必须保留 `unresolved_call`，不得由默认推断规则静默挑一个。
#[test]
fn equal_distance_text_candidates_stay_unresolved() {
    let source = format!(
        "{PRIMITIVES}\n{BUILDER}\nstructure Ambiguous {{ }}\nimply Ambiguous {{\n    micro put(self, value: utf8) -> i64 {{ return 1 }}\n    micro put(self, value: utf16) -> i64 {{ return 2 }}\n}}\nmicro s4(target: Ambiguous) -> i64 {{ return target.put('\\n') }}\n"
    );
    let error = compile(&source).expect_err("等转换距离的双候选必须保持歧义失败");
    assert!(error.contains("unresolved call"), "等距歧义必须报 unresolved_call: {error}");
    assert!(error.contains("same specificity"), "等距歧义必须给出同具体度原因: {error}");
}

/// 守卫（§4.10 B 不变式）：只有文本形参时，char 捕获仍按唯一绑定规则正常绑定。
#[test]
fn char_capture_still_binds_lone_text_formal() {
    let source = format!(
        "{PRIMITIVES}\nnamespace probe;\nstructure TextOnly {{ }}\nimply TextOnly {{\n    micro write(self, value: utf8) -> i64 {{ return 1 }}\n}}\nmicro s5(target: TextOnly) -> i64 {{ return target.write('\\n') }}\n"
    );
    let module = compile(&source).expect("单候选文本形参必须照常接受 char 捕获（唯一绑定规则不受并列裁决影响）");
    let params = resolved_call_parameter_types(&module, "s5").expect("s5 必须留下已解析调用");
    assert_eq!(params[1], ValkyrieType::Utf8, "char 捕获绑定唯一 utf8 形参: {params:?}");
}
