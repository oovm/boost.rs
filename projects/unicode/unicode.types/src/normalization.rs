//! Unicode 规范化（NFC / NFD / NFKC / NFKD）。
//!
//! 分解、组合、组合类排序与 Hangul 音节算法均基于本 crate 入库的 UCD 18.0.0 表，
//! 运行期不读文件、不调用宿主 Unicode 接口。

use crate::tables::normalization::{CANONICAL_COMBINING_CLASS, CANONICAL_DECOMPOSITION, COMPATIBILITY_DECOMPOSITION, COMPOSITION};

const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;

fn combining_class(ch: char) -> u8 {
    let code_point = ch as u32;
    match CANONICAL_COMBINING_CLASS.binary_search_by_key(&code_point, |&(cp, _)| cp) {
        Ok(index) => CANONICAL_COMBINING_CLASS[index].1,
        Err(_) => 0,
    }
}

fn lookup_decomposition<'a>(table: &'a [(u32, &'a [u32])], code_point: u32) -> Option<&'a [u32]> {
    let index = table.binary_search_by_key(&code_point, |&(cp, _)| cp).ok()?;
    Some(table[index].1)
}

fn decompose_char(ch: char, compatibility: bool, out: &mut Vec<char>, depth: usize) {
    if depth > 32 {
        out.push(ch);
        return;
    }
    let code_point = ch as u32;
    if (S_BASE..S_BASE + S_COUNT).contains(&code_point) {
        let index = code_point - S_BASE;
        let lead = L_BASE + index / N_COUNT;
        let vowel = V_BASE + (index % N_COUNT) / T_COUNT;
        let trailing = T_BASE + index % T_COUNT;
        if let Some(lead) = char::from_u32(lead) {
            out.push(lead);
        }
        if let Some(vowel) = char::from_u32(vowel) {
            out.push(vowel);
        }
        if trailing != T_BASE
            && let Some(trailing) = char::from_u32(trailing)
        {
            out.push(trailing);
        }
        return;
    }
    let mapping = if compatibility {
        lookup_decomposition(COMPATIBILITY_DECOMPOSITION, code_point).or_else(|| lookup_decomposition(CANONICAL_DECOMPOSITION, code_point))
    }
    else {
        lookup_decomposition(CANONICAL_DECOMPOSITION, code_point)
    };
    if let Some(sequence) = mapping {
        for &mapped in sequence {
            if let Some(mapped) = char::from_u32(mapped) {
                decompose_char(mapped, compatibility, out, depth + 1);
            }
        }
        return;
    }
    out.push(ch);
}

fn decompose(input: &str, compatibility: bool) -> Vec<char> {
    let mut out = Vec::with_capacity(input.len());
    for ch in input.chars() {
        decompose_char(ch, compatibility, &mut out, 0);
    }
    // 规范排序：任意组合序列内按组合类稳定升序重排，遇到起始字符重置。
    let mut index = 1;
    while index < out.len() {
        let class = combining_class(out[index]);
        if class != 0 {
            let mut cursor = index;
            while cursor > 0 {
                let previous = combining_class(out[cursor - 1]);
                if previous == 0 || previous <= class {
                    break;
                }
                out.swap(cursor - 1, cursor);
                cursor -= 1;
            }
        }
        index += 1;
    }
    out
}

fn hangul_compose(first: char, second: char) -> Option<char> {
    let first_code = first as u32;
    let second_code = second as u32;
    if (L_BASE..L_BASE + L_COUNT).contains(&first_code) && (V_BASE..V_BASE + V_COUNT).contains(&second_code) {
        let lead = first_code - L_BASE;
        let vowel = second_code - V_BASE;
        return char::from_u32(S_BASE + (lead * V_COUNT + vowel) * T_COUNT);
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&first_code)
        && (first_code - S_BASE).is_multiple_of(T_COUNT)
        && (T_BASE + 1..T_BASE + T_COUNT).contains(&second_code)
    {
        return char::from_u32(first_code + (second_code - T_BASE));
    }
    None
}

fn compose_pair(first: char, second: char) -> Option<char> {
    if let Some(composed) = hangul_compose(first, second) {
        return Some(composed);
    }
    let key = (first as u32, second as u32);
    let index = COMPOSITION.binary_search_by_key(&key, |&(a, b, _)| (a, b)).ok()?;
    char::from_u32(COMPOSITION[index].2)
}

fn compose(decomposed: Vec<char>) -> String {
    let mut out: Vec<char> = Vec::with_capacity(decomposed.len());
    let mut starter: Option<usize> = None;
    let mut last_class = 0u8;
    for ch in decomposed {
        let class = combining_class(ch);
        if let Some(index) = starter
            && (last_class == 0 || last_class < class)
            && let Some(composed) = compose_pair(out[index], ch)
        {
            out[index] = composed;
            continue;
        }
        if class == 0 {
            starter = Some(out.len());
            last_class = 0;
        }
        else {
            last_class = class;
        }
        out.push(ch);
    }
    out.into_iter().collect()
}

/// 规范化形式 C（NFC）：规范分解后按规范组合类重排并合成。
pub fn normalize_nfc(input: &str) -> String {
    compose(decompose(input, false))
}

/// 规范化形式 D（NFD）：规范分解后按规范组合类重排。
pub fn normalize_nfd(input: &str) -> String {
    decompose(input, false).into_iter().collect()
}

/// 规范化形式 KC（NFKC）：兼容分解后按规范组合类重排并合成。
pub fn normalize_nfkc(input: &str) -> String {
    compose(decompose(input, true))
}

/// 规范化形式 KD（NFKD）：兼容分解后按规范组合类重排。
pub fn normalize_nfkd(input: &str) -> String {
    decompose(input, true).into_iter().collect()
}
