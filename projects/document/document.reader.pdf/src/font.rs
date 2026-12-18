//! PDF 字体模型：编码解码、宽度来源与 ToUnicode 还原。
//!
//! 渲染器不解析内嵌字形轮廓，文字以系统字体近似绘制；但字符推进宽度一律
//! 取文档自带的 `/Widths` / `/W` 数组，选区几何因此与原始版面一致。无法还原
//! Unicode 的字体（缺 `/ToUnicode` 的 Identity-H 等）跳过文字并记 loss，
//! 绝不伪造内容。

use std::collections::HashMap;

use data_binary_pdf::filters;
use data_binary_pdf::object::{Dict, PdfObject, PdfStream};
use data_binary_pdf::parse::{PdfDocument, Parser, resolve_object};

/// 一个字体的可读信息。
#[derive(Debug, Clone)]
pub(crate) struct LoadedFont {
    /// `/BaseFont` 名称，供宿主做字体族提示。
    pub base_name: Option<String>,
    /// 字形顶线，em 单位。
    pub ascent_em: f64,
    /// 字形底线，em 单位（通常为负）。
    pub descent_em: f64,
    /// 无法支持该字体时的稳定原因码；文字被跳过并记 loss。
    pub unsupported: Option<(&'static str, String)>,
    pub kind: FontKind,
}

/// 字体的解码与宽度来源。
#[derive(Debug, Clone)]
pub(crate) enum FontKind {
    /// 单字节简单字体（Type1 / TrueType）。
    Simple { encoding: SimpleEncoding, widths: HashMap<u32, f64>, missing_em: f64 },
    /// Type0 / Identity-H：双字节 CID。
    Identity { widths: CidWidths, to_unicode: Option<HashMap<u32, String>> },
    /// 已判定不可读，`unsupported` 携带原因。
    Unusable,
}

/// 简单字体的字节到 Unicode 解码表。
#[derive(Debug, Clone)]
pub(crate) enum SimpleEncoding {
    WinAnsi,
    PdfDoc,
    Standard,
    /// `/Differences` 覆盖在基础编码之上；未收录的字形名回落到基础编码。
    Differences { base: Box<SimpleEncoding>, overrides: HashMap<u8, char> },
}

impl SimpleEncoding {
    /// 解码一个字节；`None` 表示该码位无法还原。
    pub fn decode(&self, byte: u8) -> Option<char> {
        match self {
            Self::WinAnsi | Self::PdfDoc => Some(win_ansi(byte)),
            Self::Standard => {
                if byte.is_ascii_graphic() || byte == b' ' {
                    Some(byte as char)
                }
                else {
                    standard_high(byte)
                }
            }
            Self::Differences { base, overrides, .. } => {
                overrides.get(&byte).copied().or_else(|| base.decode(byte))
            }
        }
    }
}

/// WinAnsiEncoding：0x20..=0x7E 与 ASCII 相同，0xA0..=0xFF 与 Latin-1 相同，
/// 0x80..=0x9F 使用 cp1252 区间。PDFDocEncoding 在该区间与 WinAnsi 只有
/// 个别标点差异，v1 以 WinAnsi 近似。
fn win_ansi(byte: u8) -> char {
    match byte {
        0x20..=0x7E => byte as char,
        0xA0..=0xFF => char::from(byte),
        0x80 => '€',
        0x82 => '‚',
        0x83 => 'ƒ',
        0x84 => '„',
        0x85 => '…',
        0x86 => '†',
        0x87 => '‡',
        0x88 => 'ˆ',
        0x89 => '‰',
        0x8A => 'Š',
        0x8B => '‹',
        0x8C => 'Œ',
        0x8E => 'Ž',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '•',
        0x96 => '–',
        0x97 => '—',
        0x98 => '˜',
        0x99 => '™',
        0x9A => 'š',
        0x9B => '›',
        0x9C => 'œ',
        0x9E => 'ž',
        0x9F => 'Ÿ',
        // 控制码与未定义位回退为原值，交由调用方按空白处理。
        other => other as char,
    }
}

/// StandardEncoding 高位区间的常用差异；其余高字节无法还原。
fn standard_high(byte: u8) -> Option<char> {
    match byte {
        0xA1 => Some('¡'),
        0xA2 => Some('¬'),
        0xB1 => Some('¡'),
        0xB5 => Some('µ'),
        0xBC => Some('¼'),
        0xBD => Some('½'),
        0xBE => Some('¾'),
        _ => None,
    }
}

/// CID 宽度表：`/DW` 默认值 + `/W` 精确项与区间。
#[derive(Debug, Clone, Default)]
pub(crate) struct CidWidths {
    pub default_em: f64,
    exact: HashMap<u32, f64>,
    ranges: Vec<(u32, u32, f64)>,
}

impl CidWidths {
    pub fn width_em(&self, cid: u32) -> f64 {
        if let Some(width) = self.exact.get(&cid) {
            return *width;
        }
        for (first, last, width) in &self.ranges {
            if *first <= cid && cid <= *last {
                return *width;
            }
        }
        self.default_em
    }
}

/// 从 `/Resources /Font` 解析一个字体字典。
pub(crate) fn load_font(document: &PdfDocument, value: &PdfObject) -> LoadedFont {
    let Ok(PdfObject::Dictionary(dict)) = resolve_object(&document.objects, value) else {
        return unusable("font/unreadable", "字体对象不是字典".to_string());
    };
    let subtype = dict.get("Subtype").and_then(PdfObject::as_name).unwrap_or("").to_string();
    let base_name = dict.get("BaseFont").and_then(PdfObject::as_name).map(|name| name.to_string());
    match subtype.as_str() {
        "Type0" => load_type0(document, dict, base_name),
        "Type1" | "TrueType" | "MMType1" => load_simple(document, dict, base_name),
        "Type3" => unusable("font/type3-unsupported", "Type3 字体的字形过程暂不支持".to_string()),
        other => unusable("font/subtype-unsupported", format!("字体子类型 /{other} 暂不支持")),
    }
}

fn unusable(code: &'static str, message: String) -> LoadedFont {
    LoadedFont {
        base_name: None,
        ascent_em: 0.75,
        descent_em: -0.25,
        unsupported: Some((code, message)),
        kind: FontKind::Unusable,
    }
}

fn descriptor_metrics(document: &PdfDocument, dict: &Dict) -> (f64, f64) {
    let descriptor = dict.get("FontDescriptor").and_then(|value| resolve_object(&document.objects, value).ok()).and_then(PdfObject::as_dict);
    let Some(descriptor) = descriptor else { return (0.75, -0.25) };
    let ascent = descriptor.get("Ascent").and_then(number).unwrap_or(750.0) / 1000.0;
    let descent = descriptor.get("Descent").and_then(number).unwrap_or(-250.0) / 1000.0;
    (ascent, descent)
}

fn load_simple(document: &PdfDocument, dict: &Dict, base_name: Option<String>) -> LoadedFont {
    let (ascent, descent) = descriptor_metrics(document, dict);
    let encoding = simple_encoding(document, dict.get("Encoding"));
    let mut widths = HashMap::new();
    if let Some(PdfObject::Array(items)) = dict.get("Widths") {
        let first = dict.get("FirstChar").and_then(|value| number(value)).unwrap_or(1.0) as u32;
        for (offset, item) in items.iter().enumerate() {
            if let Some(width) = resolve_object(&document.objects, item).ok().and_then(|value| number(value)) {
                widths.insert(first + offset as u32, width / 1000.0);
            }
        }
    }
    let missing_em = dict
        .get("FontDescriptor")
        .and_then(|value| resolve_object(&document.objects, value).ok())
        .and_then(PdfObject::as_dict)
        .and_then(|descriptor| descriptor.get("MissingWidth").and_then(number))
        .map(|width| width / 1000.0)
        .unwrap_or(0.5);
    let unsupported = if widths.is_empty() {
        Some(("font/widths-missing", format!("字体 {} 没有 /Widths，推进宽度使用近似值", base_name.as_deref().unwrap_or("?"))))
    }
    else {
        None
    };
    LoadedFont { base_name, ascent_em: ascent, descent_em: descent, unsupported, kind: FontKind::Simple { encoding, widths, missing_em } }
}

fn simple_encoding(document: &PdfDocument, value: Option<&PdfObject>) -> SimpleEncoding {
    let Some(value) = value else { return SimpleEncoding::Standard };
    let resolved = match resolve_object(&document.objects, value) {
        Ok(resolved) => resolved,
        Err(_) => return SimpleEncoding::Standard,
    };
    match resolved {
        PdfObject::Name(name) => match name.as_str() {
            "WinAnsiEncoding" => SimpleEncoding::WinAnsi,
            "PDFDocEncoding" => SimpleEncoding::PdfDoc,
            "MacRomanEncoding" | "StandardEncoding" => SimpleEncoding::Standard,
            _ => SimpleEncoding::Standard,
        },
        PdfObject::Dictionary(dict) => {
            let base = match dict.get("BaseEncoding").and_then(PdfObject::as_name) {
                Some("WinAnsiEncoding") => SimpleEncoding::WinAnsi,
                Some("MacRomanEncoding") | Some("PDFDocEncoding") => SimpleEncoding::PdfDoc,
                _ => SimpleEncoding::Standard,
            };
            let mut overrides = HashMap::new();
            if let Some(PdfObject::Array(items)) = dict.get("Differences") {
                let mut code = 0u8;
                for item in items {
                    match resolve_object(&document.objects, item).ok() {
                        Some(PdfObject::Integer(value)) => code = *value as u8,
                        Some(PdfObject::Name(name)) => {
                            if let Some(character) = glyph_name_to_char(name) {
                                overrides.insert(code, character);
                            }
                        }
                        _ => {}
                    }
                }
            }
            SimpleEncoding::Differences { base: Box::new(base), overrides }
        }
        _ => SimpleEncoding::Standard,
    }
}

/// 常见字形名到 Unicode 的最小映射；未收录的名字由调用方记 loss。
fn glyph_name_to_char(name: &str) -> Option<char> {
    let single = |name: &str| -> Option<char> {
        let mut characters = name.chars();
        match (characters.next(), characters.next()) {
            (Some(character), None) if !matches!(character, '0'..='9') => Some(character),
            _ => None,
        }
    };
    if let Some(character) = single(name) {
        return Some(character);
    }
    let mapped = match name {
        "space" => ' ',
        "exclam" => '!',
        "quotedbl" => '"',
        "numbersign" => '#',
        "dollar" => '$',
        "percent" => '%',
        "ampersand" => '&',
        "quotesingle" => '\'',
        "parenleft" => '(',
        "parenright" => ')',
        "asterisk" => '*',
        "plus" => '+',
        "comma" => ',',
        "hyphen" => '-',
        "period" => '.',
        "slash" => '/',
        "colon" => ':',
        "semicolon" => ';',
        "less" => '<',
        "equal" => '=',
        "greater" => '>',
        "question" => '?',
        "at" => '@',
        "bracketleft" => '[',
        "backslash" => '\\',
        "bracketright" => ']',
        "asciicircum" => '^',
        "underscore" => '_',
        "graveaccent" | "grave" => '`',
        "braceleft" => '{',
        "bar" => '|',
        "braceright" => '}',
        "asciitilde" => '~',
        "bullet" => '•',
        "endash" => '–',
        "emdash" => '—',
        "quotedblleft" => '\u{201C}',
        "quotedblright" => '\u{201D}',
        "quoteleft" => '\u{2018}',
        "quoteright" => '\u{2019}',
        "zero" => '0',
        "one" => '1',
        "two" => '2',
        "three" => '3',
        "four" => '4',
        "five" => '5',
        "six" => '6',
        "seven" => '7',
        "eight" => '8',
        "nine" => '9',
        _ => return None,
    };
    Some(mapped)
}

fn load_type0(document: &PdfDocument, dict: &Dict, base_name: Option<String>) -> LoadedFont {
    let encoding = dict.get("Encoding").and_then(|value| resolve_object(&document.objects, value).ok());
    match encoding.and_then(PdfObject::as_name) {
        Some("Identity-H") => {}
        Some(other) => {
            return LoadedFont {
                base_name,
                ascent_em: 0.88,
                descent_em: -0.12,
                unsupported: Some(("font/encoding-unsupported", format!("Type0 编码 /{other} 暂不支持"))),
                kind: FontKind::Unusable,
            };
        }
        None => {
            return LoadedFont {
                base_name,
                ascent_em: 0.88,
                descent_em: -0.12,
                unsupported: Some(("font/encoding-unsupported", "Type0 编码不是 Identity-H".to_string())),
                kind: FontKind::Unusable,
            };
        }
    }
    let descendant = dict
        .get("DescendantFonts")
        .and_then(|value| resolve_object(&document.objects, value).ok())
        .and_then(PdfObject::as_array)
        .and_then(|items| items.first())
        .and_then(|value| resolve_object(&document.objects, value).ok())
        .and_then(PdfObject::as_dict);
    let Some(descendant) = descendant else {
        return LoadedFont {
            base_name,
            ascent_em: 0.88,
            descent_em: -0.12,
            unsupported: Some(("font/descendant-missing", "Type0 字体缺少 DescendantFonts".to_string())),
            kind: FontKind::Unusable,
        };
    };
    let (ascent, descent) = descriptor_metrics(document, descendant);
    let widths = parse_cid_widths(document, descendant);
    let to_unicode = dict.get("ToUnicode").and_then(|value| resolve_object(&document.objects, value).ok()).and_then(|value| match value {
        PdfObject::Stream(stream) => Some(parse_tounicode(document, stream)),
        _ => None,
    });
    let unsupported = match &to_unicode {
        Some(map) if map.is_empty() => {
            Some(("font/tounicode-empty", format!("字体 {} 的 /ToUnicode 没有可用映射", base_name.as_deref().unwrap_or("?"))))
        }
        None => Some(("font/tounicode-missing", format!("字体 {} 没有 /ToUnicode，无法还原文字", base_name.as_deref().unwrap_or("?")))),
        Some(_) => None,
    };
    LoadedFont { base_name, ascent_em: ascent, descent_em: descent, unsupported, kind: FontKind::Identity { widths, to_unicode } }
}

fn parse_cid_widths(document: &PdfDocument, descendant: &Dict) -> CidWidths {
    let default_em = descendant.get("DW").and_then(number).unwrap_or(1000.0) / 1000.0;
    let mut widths = CidWidths { default_em, exact: HashMap::new(), ranges: Vec::new() };
    let Some(PdfObject::Array(items)) = descendant.get("W") else { return widths };
    let mut index = 0usize;
    while index < items.len() {
        let Ok(PdfObject::Integer(first)) = resolve_object(&document.objects, &items[index]) else {
            index += 1;
            continue;
        };
        let first = *first as u32;
        let Some(next) = items.get(index + 1) else { break };
        match resolve_object(&document.objects, next).ok() {
            Some(PdfObject::Array(list)) => {
                for (offset, item) in list.iter().enumerate() {
                    if let Some(width) = resolve_object(&document.objects, item).ok().and_then(|value| number(value)) {
                        widths.exact.insert(first + offset as u32, width / 1000.0);
                    }
                }
                index += 2;
            }
            Some(other) => {
                if let Some(width) = number(other) {
                    if let Some(third) = items.get(index + 2).and_then(|value| resolve_object(&document.objects, value).ok()).and_then(|value| number(value)) {
                        // [first last width] 区间形式。
                        widths.ranges.push((first, third as u32, width / 1000.0));
                        index += 3;
                    }
                    else {
                        widths.exact.insert(first, width / 1000.0);
                        index += 2;
                    }
                }
                else {
                    index += 2;
                }
            }
            None => break,
        }
    }
    widths
}

/// 解析 `/ToUnicode` CMap 的 bfchar/bfrange 映射。
fn parse_tounicode(document: &PdfDocument, stream: &PdfStream) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    let Ok(bytes) = filters::decode(stream, &document.objects) else { return map };
    let mut parser = Parser::new(&bytes);
    let mut pending: Vec<(u32, Vec<u8>)> = Vec::new();
    while let Some(token) = next_token(&mut parser) {
        let Ok(token) = token else { break };
        match token {
            // bfchar/bfrange 的配对只由十六进制串构成，其余记号（计数、
            // 数组目标）跳过，避免打乱配对。
            Token::Object(PdfObject::String(bytes)) => pending.push((0, bytes)),
            Token::Object(_) => {}
            Token::Operator(operator) => {
                match operator.as_str() {
                    "beginbfchar" | "beginbfrange" => pending.clear(),
                    "endbfchar" => {
                        let mut chunks = pending.drain(..);
                        while let Some((_, source)) = chunks.next() {
                            let Some((_, target)) = chunks.next() else { break };
                            if let Some(code) = hex_code(&source) {
                                if let Some(text) = utf16_text(&target) {
                                    map.insert(code, text);
                                }
                            }
                        }
                    }
                    "endbfrange" => {
                        let mut chunks = pending.drain(..);
                        while let Some((_, low)) = chunks.next() {
                            let Some((_, high)) = chunks.next() else { break };
                            let Some((_, target)) = chunks.next() else { break };
                            let (Some(low), Some(high)) = (hex_code(&low), hex_code(&high)) else { continue };
                            if let Some(start) = hex_code(&target) {
                                for offset in 0..=(high - low).min(65_535) {
                                    let character = char::from_u32(start + offset);
                                    if let Some(character) = character {
                                        map.insert(low + offset, character.to_string());
                                    }
                                }
                            }
                        }
                    }
                    _ => pending.clear(),
                }
            }
        }
    }
    map
}

/// 把十六进制码位串（1 或 2 字节，大端）读成数值。
fn hex_code(bytes: &[u8]) -> Option<u32> {
    match bytes.len() {
        1 => Some(u32::from(bytes[0])),
        2 => Some(u32::from(bytes[0]) << 8 | u32::from(bytes[1])),
        4 => Some(u32::from_be_bytes(bytes.try_into().ok()?)),
        _ => None,
    }
}

/// 把 UTF-16BE 串读成文本。
fn utf16_text(bytes: &[u8]) -> Option<String> {
    if bytes.len() % 2 != 0 || bytes.is_empty() {
        return None;
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        units.push(u16::from_be_bytes([pair[0], pair[1]]));
    }
    String::from_utf16(&units).ok()
}

pub(crate) enum Token {
    Object(PdfObject),
    Operator(String),
}

/// 内容流 / CMap 共用的记号读取：对象或裸操作符。
pub(crate) fn next_token(parser: &mut Parser<'_>) -> Option<Result<Token, ()>> {
    parser.skip_ws();
    let byte = parser.peek()?;
    let object_start = byte == b'/'
        || byte == b'('
        || byte == b'<'
        || byte == b'['
        || byte == b'+'
        || byte == b'-'
        || byte == b'.'
        || byte.is_ascii_digit();
    if object_start {
        return Some(parser.parse_object(0).map(Token::Object).map_err(|_| ()));
    }
    let start = parser.pos;
    while let Some(current) = parser.peek() {
        if data_binary_pdf::parse::is_whitespace(current) || data_binary_pdf::parse::is_delimiter(current) {
            break;
        }
        parser.bump();
    }
    if parser.pos == start {
        parser.bump();
        return next_token(parser);
    }
    let token = parser.data.get(start..parser.pos)?;
    Some(Ok(Token::Operator(String::from_utf8_lossy(token).into_owned())))
}

pub(crate) fn number(value: &PdfObject) -> Option<f64> {
    match value {
        PdfObject::Integer(value) => Some(*value as f64),
        PdfObject::Real(value) => Some(*value),
        _ => None,
    }
}

/// 解析对象引用后的数值。
pub(crate) fn resolved_number(document: &PdfDocument, value: Option<&PdfObject>) -> Option<f64> {
    let value = value?;
    resolve_object(&document.objects, value).ok().and_then(number)
}
