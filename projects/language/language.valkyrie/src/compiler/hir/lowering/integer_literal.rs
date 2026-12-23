//! 整数字面量的分析值结算规则。
//!
//! 字面量在 HIR 中保留精确分析值（[`crate::compiler::types::hir::IntegerValue`]，任意精度）
//! 与可选的显式后缀原文，但本身不定型。宽度与有符号性只在目标类型确定处结算一次：
//! - 显式后缀先给字面量一个目标类型约束，按该类型检查范围；
//! - 上下文给出具体整数类型（含 §4.10 B 的形参/返回/字段/容器约束）时，
//!   按该类型检查范围并产出其 64 位位模式；
//! - 都没有时，按「能容纳该值的最小有符号宽度，仅当有符号 64 位装不下才落到 `u64`」
//!   给默认宽度（§4.14 的默认规则），装不下则是结构化越界错误。
//!
//! 该规则由 HIR 拥有；MIR 只能调用本模块取得已冻结的「常量位模式 + 类型」，
//! 不得在 lowering 侧另写默认宽度或范围判断。

use crate::compiler::types::hir::{HirIntegerLiteral, IntegerValue, ValkyrieType};

/// 未定型整数字面量的默认宽度：`i32` → `i64` → `u64`（有符号优先）。
/// 超出 `u64` 正半域时没有默认宽度，返回 `None`（结算时才报越界）。
pub fn default_integer_type(value: &IntegerValue) -> Option<ValkyrieType> {
    if value.fits(&ValkyrieType::Integer32 { signed: true }) == Some(true) {
        return Some(ValkyrieType::Integer32 { signed: true });
    }

    if value.fits(&ValkyrieType::Integer64 { signed: true }) == Some(true) {
        return Some(ValkyrieType::Integer64 { signed: true });
    }

    if value.fits(&ValkyrieType::Integer64 { signed: false }) == Some(true) {
        return Some(ValkyrieType::Integer64 { signed: false });
    }

    None
}

/// 整数字面量后缀对应的目标类型。
///
/// 固定宽度后缀直接对应基元整数；指针宽度后缀 `usize`/`isize` 在本层没有目标数据布局，
/// 返回 `None` 交由上下文（声明别名的实际宽度）结算，不在这里硬编码 64 位。
/// 浮点后缀与未知后缀返回 `None`（不参与整数范围校验）。
pub(crate) fn integer_suffix_type(suffix: &str) -> Option<ValkyrieType> {
    let suffix = suffix.to_ascii_lowercase();
    let (width, signed) = match suffix.as_str() {
        "i8" => (8, true),
        "u8" => (8, false),
        "i16" => (16, true),
        "u16" => (16, false),
        "i32" => (32, true),
        "u32" => (32, false),
        "i64" => (64, true),
        "u64" => (64, false),
        "i128" => (128, true),
        "u128" => (128, false),
        _ => return None,
    };
    Some(match width {
        8 => ValkyrieType::Integer8 { signed },
        16 => ValkyrieType::Integer16 { signed },
        32 => ValkyrieType::Integer32 { signed },
        64 => ValkyrieType::Integer64 { signed },
        _ => ValkyrieType::Integer128 { signed },
    })
}

/// 值是否落在具体整数类型的可表示范围内；非整数类型返回 `None`。
pub(crate) fn integer_type_fits(value: &IntegerValue, ty: &ValkyrieType) -> Option<bool> {
    value.fits(ty)
}

/// 结算结果：`bits` 是该整数类型下的 64 位位模式（无符号值按补码存位），
/// `ty` 是冻结后的类型；二者必须一起消费，不得只取其一。
pub fn settle_integer(literal: &HirIntegerLiteral, expected: Option<&ValkyrieType>) -> Result<(i64, ValkyrieType), String> {
    let value = literal.value();
    // 1. 显式后缀直接约束字面量（`128_i8` 在此按 i8 拒绝）。
    if let Some(suffix) = literal.suffix()
        && let Some(suffix_ty) = integer_suffix_type(suffix)
    {
        return finish(value, &suffix_ty);
    }
    // 2. 上下文已给出整数目标类型：按目标检查范围。
    if let Some(expected) = expected
        && integer_type_fits(value, expected).is_some()
    {
        return finish(value, expected);
    }
    // 3. 无上下文：按默认宽度规则；超过 u64 正半域则报越界。
    let Some(ty) = default_integer_type(value)
    else {
        return Err(format!("integer literal `{value}` does not fit any default integer type"));
    };
    finish(value, &ty)
}

fn finish(value: &IntegerValue, ty: &ValkyrieType) -> Result<(i64, ValkyrieType), String> {
    if integer_type_fits(value, ty) == Some(false) {
        return Err(format!("integer literal `{value}` is out of range `{}`", type_name(ty)));
    }
    let Some(bits) = value.to_i64_bits()
    else {
        return Err(format!("integer literal `{value}` exceeds the 64-bit constant carrier of `{}`", type_name(ty)));
    };
    Ok((bits, ty.clone()))
}

/// 字节字面量的唯一定型：整数目标按该类型检查范围并采纳目标类型；无整数目标时
/// 保持字节固有载体 `u8`。与 [`settle_integer`] 同属 HIR 结算，MIR 只消费结果。
pub fn settle_byte(value: u8, expected: Option<&ValkyrieType>) -> Result<(i64, ValkyrieType), String> {
    let value = IntegerValue::from_u64(u64::from(value));
    if let Some(expected) = expected
        && integer_type_fits(&value, expected) == Some(false)
    {
        return Err(format!("byte literal `{value}` is out of range `{}`", type_name(expected)));
    }
    let ty = match expected {
        Some(expected) if integer_type_fits(&value, expected) == Some(true) => expected.clone(),
        _ => ValkyrieType::Integer8 { signed: false },
    };
    Ok((value.to_u64_exact().unwrap_or_default() as i64, ty))
}

fn type_name(ty: &ValkyrieType) -> String {
    match ty {
        ValkyrieType::Integer8 { signed: true } => "i8".to_string(),
        ValkyrieType::Integer8 { signed: false } => "u8".to_string(),
        ValkyrieType::Integer16 { signed: true } => "i16".to_string(),
        ValkyrieType::Integer16 { signed: false } => "u16".to_string(),
        ValkyrieType::Integer32 { signed: true } => "i32".to_string(),
        ValkyrieType::Integer32 { signed: false } => "u32".to_string(),
        ValkyrieType::Integer64 { signed: true } => "i64".to_string(),
        ValkyrieType::Integer64 { signed: false } => "u64".to_string(),
        ValkyrieType::Integer128 { signed: true } => "i128".to_string(),
        ValkyrieType::Integer128 { signed: false } => "u128".to_string(),
        other => format!("{other:?}"),
    }
}