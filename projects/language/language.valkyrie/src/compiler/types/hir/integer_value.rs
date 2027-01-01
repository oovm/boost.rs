//! 整数字面量的精确分析值。
//!
//! 语言分析系统从字面量语法构造分析值：符号与量级分开，量级是不设宿主宽度上限的
//! 任意精度非负整数（小端 32 位 limb）。分析值本身不代表任何目标类型；能否转换到
//! 某个整数类型（含目标指针宽度）只在类型约束结算时由 [`IntegerValue::fits`] 判断。
//!
//! 语法与值的边界（01 §4.14）：
//! - 构造失败（空 digit、非法 digit）表示这段文本不能解释为整数，不得作为「越界」报告；
//! - 构造成功只说明「分析值可构造」，与能否落到目标类型无关。

use std::fmt;

/// 从字面量文本构造分析值失败：文本不是合法的整数写法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegerSyntaxError {
    /// 没有任何数字。
    MissingDigits,
    /// 出现不属于该进制的字符。
    InvalidDigit,
}

/// HIR 中的整数字面量节点：精确分析值 + 可选的显式类型后缀拼写。
///
/// 后缀在 HIR 只保留原文，不在此解释其类型含义；后缀对应的目标类型与范围检查
/// 属于分析系统的约束结算，不在构树阶段进行。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct HirIntegerLiteral {
    value: IntegerValue,
    suffix: Option<Box<str>>,
}

impl HirIntegerLiteral {
    /// 无显式后缀的整数字面量。
    pub fn plain(value: IntegerValue) -> Self {
        Self { value, suffix: None }
    }

    /// 带显式后缀拼写的整数字面量（后缀尚未解释）。
    pub fn with_suffix(value: IntegerValue, suffix: &str) -> Self {
        Self { value, suffix: Some(Box::from(suffix)) }
    }

    /// 精确分析值。
    pub fn value(&self) -> &IntegerValue {
        &self.value
    }

    /// 显式后缀原文（若有）。
    pub fn suffix(&self) -> Option<&str> {
        self.suffix.as_deref()
    }
}

impl From<IntegerValue> for HirIntegerLiteral {
    fn from(value: IntegerValue) -> Self {
        Self::plain(value)
    }
}

/// 精确有符号整数分析值。
///
/// 零只以 `negative: false, magnitude: []` 表示；`magnitude` 归一化（无高位零 limb）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct IntegerValue {
    negative: bool,
    magnitude: Vec<u32>,
}

impl IntegerValue {
    /// 分析值 `0`。
    pub fn zero() -> Self {
        Self { negative: false, magnitude: Vec::new() }
    }

    /// 从 `u64` 构造分析值。
    pub fn from_u64(value: u64) -> Self {
        let mut magnitude = Vec::new();
        let low = value as u32;
        let high = (value >> 32) as u32;
        if high != 0 {
            magnitude.push(low);
            magnitude.push(high);
        }
        else if low != 0 {
            magnitude.push(low);
        }
        Self { negative: false, magnitude }
    }

    /// 从 `i64` 构造分析值（保留负号）。
    pub fn from_i64(value: i64) -> Self {
        let magnitude = Self::from_u64(value.unsigned_abs());
        Self { negative: value < 0 && !magnitude.magnitude.is_empty(), magnitude: magnitude.magnitude }
    }

    /// 从 `i128` 构造分析值。
    pub fn from_i128(value: i128) -> Self {
        let negative = value < 0;
        let mut magnitude = Vec::new();
        let mut rest = value.unsigned_abs();
        while rest != 0 {
            magnitude.push(rest as u32);
            rest >>= 32;
        }
        Self { negative: negative && !magnitude.is_empty(), magnitude }
    }

    /// 从 `usize` 构造分析值。
    pub fn from_usize(value: usize) -> Self {
        Self::from_u64(value as u64)
    }

    /// 按字面量写法解析精确分析值。
    ///
    /// 支持 `0x`/`0b`/`0o` 前缀与十进制，忽略数字分隔符 `_`。调用方负责剥除类型后缀；
    /// 这里只关心数字本身。任何不属于该进制的字符或数字缺失都返回 [`IntegerSyntaxError`]。
    pub fn parse_literal(text: &str) -> Result<Self, IntegerSyntaxError> {
        let (radix, digits) = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            (16u32, hex)
        }
        else if let Some(bin) = text.strip_prefix("0b").or_else(|| text.strip_prefix("0B")) {
            (2u32, bin)
        }
        else if let Some(oct) = text.strip_prefix("0o").or_else(|| text.strip_prefix("0O")) {
            (8u32, oct)
        }
        else {
            (10u32, text)
        };
        // 小端 limb 累积：每读一位 `magnitude = magnitude * radix + digit`。
        let mut magnitude: Vec<u32> = Vec::new();
        let mut saw_digit = false;
        for byte in digits.bytes() {
            if byte == b'_' {
                // 分隔符位置合法性由词法负责；分析器只跳过。
                continue;
            }
            let Some(digit) = (byte as char).to_digit(radix)
            else {
                return Err(IntegerSyntaxError::InvalidDigit);
            };
            saw_digit = true;
            let mut carry = u64::from(digit);
            for limb in magnitude.iter_mut() {
                let next = u64::from(*limb) * u64::from(radix) + carry;
                *limb = next as u32;
                carry = next >> 32;
            }
            while carry != 0 {
                magnitude.push(carry as u32);
                carry >>= 32;
            }
        }
        if !saw_digit {
            return Err(IntegerSyntaxError::MissingDigits);
        }
        while magnitude.last() == Some(&0) {
            magnitude.pop();
        }
        Ok(Self { negative: false, magnitude })
    }

    /// 分析值是否为负。
    pub fn is_negative(&self) -> bool {
        self.negative
    }

    /// 分析值是否为零。
    pub fn is_zero(&self) -> bool {
        self.magnitude.is_empty()
    }

    /// 取负后的分析值：`-0` 仍是 `0`。
    pub fn negate(&self) -> Self {
        if self.magnitude.is_empty() {
            return Self::zero();
        }
        Self { negative: !self.negative, magnitude: self.magnitude.clone() }
    }

    /// 分析值是否落在某个具体整数类型的可表示范围内；非整数类型返回 `None`。
    ///
    /// 范围只来自类型本身的结构（宽度与有符号性）；指针宽度整数在类型结算前已按
    /// 目标数据布局落成具体宽度，因此这里不另行查目标。
    pub fn fits(&self, ty: &crate::compiler::types::hir::ValkyrieType) -> Option<bool> {
        use crate::compiler::types::hir::ValkyrieType;
        let (bits, signed) = match *ty {
            ValkyrieType::Integer8 { signed } => (8u32, signed),
            ValkyrieType::Integer16 { signed } => (16, signed),
            ValkyrieType::Integer32 { signed } => (32, signed),
            ValkyrieType::Integer64 { signed } => (64, signed),
            ValkyrieType::Integer128 { signed } => (128, signed),
            _ => return None,
        };
        Some(self.fits_bits(bits, signed))
    }

    /// 是否落在 `bits` 位、`signed` 指定的整数范围内。
    pub fn fits_bits(&self, bits: u32, signed: bool) -> bool {
        self.fits_width(bits as usize, signed)
    }

    /// Check an analysis model's declared width without allocating in proportion to it.
    pub(crate) fn fits_width(&self, width: usize, signed: bool) -> bool {
        if width == 0 || (self.negative && !signed) {
            return false;
        }
        let Some((&high, low)) = self.magnitude.split_last()
        else {
            return !self.negative;
        };
        if high == 0 {
            return false;
        }
        let Some(magnitude_bits) =
            low.len().checked_mul(u32::BITS as usize).and_then(|bits| bits.checked_add((u32::BITS - high.leading_zeros()) as usize))
        else {
            // The magnitude needs more bits than a width expressible by this analysis tool.
            return false;
        };
        if magnitude_bits <= width - usize::from(signed) {
            return true;
        }
        // The signed minimum alone may have one more magnitude bit.
        self.negative && magnitude_bits == width && high.is_power_of_two() && low.iter().all(|&limb| limb == 0)
    }

    /// 量级是否不超过 `limit`（`limit` 不超过 `u128::MAX`）。
    pub fn magnitude_le_u128(&self, limit: u128) -> bool {
        let limit_limbs = u128_to_limbs(limit);
        compare_magnitude(&self.magnitude, &limit_limbs) != std::cmp::Ordering::Greater
    }

    /// 在确认已通过范围检查后，取出该整数类型下的 64 位位模式（补码）。
    ///
    /// 返回 `None` 表示分析值不在 64 位（含符号）承载范围内，调用方不得截断。
    pub fn to_i64_bits(&self) -> Option<i64> {
        if self.magnitude.is_empty() {
            return Some(0);
        }
        if compare_magnitude(&self.magnitude, &u128_to_limbs(u64::MAX as u128)) == std::cmp::Ordering::Greater {
            return None;
        }
        let mut raw: u64 = 0;
        for (index, limb) in self.magnitude.iter().enumerate().take(2) {
            raw |= u64::from(*limb) << (32 * index);
        }
        if self.negative {
            // 仅量级 <= 2^63 时可表达有符号负数。
            if raw > 1u64 << 63 {
                return None;
            }
            Some((raw as i64).wrapping_neg())
        }
        else {
            Some(raw as i64)
        }
    }

    /// 精确取出 `u64`：负值或超过 `u64::MAX` 返回 `None`。
    pub fn to_u64_exact(&self) -> Option<u64> {
        if self.negative || self.magnitude.len() > 2 {
            return None;
        }
        let mut raw: u64 = 0;
        for (index, limb) in self.magnitude.iter().enumerate() {
            raw |= u64::from(*limb) << (32 * index);
        }
        Some(raw)
    }

    /// 精确取出 `i128`：超出 `i128` 可表示范围（含符号）返回 `None`。
    pub fn to_i128_exact(&self) -> Option<i128> {
        if !self.fits_bits(128, true) {
            return None;
        }
        let mut raw: u128 = 0;
        for (index, limb) in self.magnitude.iter().enumerate().take(4) {
            raw |= u128::from(*limb) << (32 * index);
        }
        if self.negative {
            // 量级 <= 2^127，按 R <= i128::MIN 处理。
            Some((raw as i128).wrapping_neg())
        }
        else {
            Some(raw as i128)
        }
    }

    /// 十进制文本（含负号），用于诊断与字面量渲染。
    pub fn to_decimal_string(&self) -> String {
        if self.magnitude.is_empty() {
            return "0".to_string();
        }
        // 反复除以 10 取余。
        let mut limbs = self.magnitude.clone();
        let mut digits = Vec::new();
        while !limbs.is_empty() {
            let mut remainder = 0u64;
            for limb in limbs.iter_mut().rev() {
                let current = (remainder << 32) | u64::from(*limb);
                *limb = (current / 10) as u32;
                remainder = current % 10;
            }
            digits.push(b'0' + remainder as u8);
            while limbs.last() == Some(&0) {
                limbs.pop();
            }
        }
        if self.negative {
            digits.push(b'-');
        }
        digits.reverse();
        String::from_utf8(digits).expect("decimal digits are ASCII")
    }
}

impl fmt::Display for IntegerValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_decimal_string())
    }
}

impl Default for IntegerValue {
    fn default() -> Self {
        Self::zero()
    }
}

fn u128_to_limbs(value: u128) -> Vec<u32> {
    let mut limbs = Vec::new();
    let mut rest = value;
    while rest != 0 {
        limbs.push(rest as u32);
        rest >>= 32;
    }
    limbs
}

fn compare_magnitude(left: &[u32], right: &[u32]) -> std::cmp::Ordering {
    let left_len = left.iter().rposition(|limb| *limb != 0).map_or(0, |index| index + 1);
    let right_len = right.iter().rposition(|limb| *limb != 0).map_or(0, |index| index + 1);
    match left_len.cmp(&right_len) {
        std::cmp::Ordering::Equal => {
            for index in (0..left_len).rev() {
                match left[index].cmp(&right[index]) {
                    std::cmp::Ordering::Equal => continue,
                    ordering => return ordering,
                }
            }
            std::cmp::Ordering::Equal
        }
        ordering => ordering,
    }
}

#[cfg(test)]
mod tests {
    use super::IntegerValue;

    #[test]
    fn parses_beyond_host_limits_exactly() {
        let value = IntegerValue::parse_literal("999999999999999999999999999999999999999999999999").expect("合法十进制写法");
        assert_eq!(value.to_decimal_string(), "999999999999999999999999999999999999999999999999");
        assert!(!value.is_negative());
    }

    #[test]
    fn supports_radix_prefixes_and_separators() {
        assert_eq!(IntegerValue::parse_literal("0x80").expect("hex").to_decimal_string(), "128");
        assert_eq!(IntegerValue::parse_literal("0b1010_1010").expect("bin").to_decimal_string(), "170");
        assert_eq!(IntegerValue::parse_literal("0o17").expect("oct").to_decimal_string(), "15");
    }

    #[test]
    fn rejects_non_integer_text() {
        assert!(IntegerValue::parse_literal("0x").is_err());
        assert!(IntegerValue::parse_literal("12z").is_err());
    }

    #[test]
    fn negate_and_bits() {
        let value = IntegerValue::parse_literal("128").expect("digits");
        assert_eq!(value.negate().to_decimal_string(), "-128");
        assert_eq!(value.negate().to_i64_bits(), Some(-128));
        assert_eq!(value.to_i64_bits(), Some(128));
    }

    #[test]
    fn range_checks_use_the_existing_magnitude() {
        assert!(!IntegerValue::zero().fits_bits(0, false));
        assert!(!IntegerValue::from_i64(-1).fits_bits(0, true));
        assert!(IntegerValue::zero().fits_bits(1, true));
        assert!(IntegerValue::from_i64(-1).fits_bits(1, true));
        assert!(!IntegerValue::from_i64(1).fits_bits(1, true));

        assert!(IntegerValue::from_i128(i128::MIN).fits_bits(128, true));
        assert!(!IntegerValue::from_i128(i128::MIN).fits_bits(128, false));
        assert!(IntegerValue::from_i128(i128::MAX).fits_bits(128, true));
        let sign_bit = IntegerValue::parse_literal("0x80000000000000000000000000000000").unwrap();
        assert!(!sign_bit.fits_bits(128, true));
        assert!(sign_bit.fits_bits(128, false));
        assert!(sign_bit.fits_width(usize::MAX, true));
        let below_minimum = IntegerValue::parse_literal("0x80000000000000000000000000000001").unwrap().negate();
        assert!(!below_minimum.fits_bits(128, true));
        assert!(below_minimum.fits_bits(129, true));

        assert!(!IntegerValue { negative: false, magnitude: vec![1, 0] }.fits_bits(64, false));
        assert!(!IntegerValue { negative: true, magnitude: vec![] }.fits_bits(64, true));
    }
}
