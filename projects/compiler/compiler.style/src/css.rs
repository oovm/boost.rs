//! CSS 文本校验、稳定排版与压缩。
//!
//! 保持结构选择器、字符串、注释和未引号 `url(...)` 的语义不变；所有格式化与
//! 压缩规则只属于样式引擎，不依赖任何具体宿主语言。

use crate::{Error, Result};

/// 校验 CSS 的引号、注释与括号配对。
pub fn validate_css(css: &str) -> Result<()> {
    scan_css(css).map(|_| ())
}

/// 以稳定缩进打印 CSS；字符串、注释和 data URL 原样保留。
pub fn format_css(css: &str) -> String {
    let trimmed = css.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut body = format_css_body(trimmed);
    if !body.ends_with('\n') {
        body.push('\n');
    }
    body
}

/// 生产压缩：校验后移除注释并压缩结构空白，保留语义必需空格。
pub fn minify_css(css: &str) -> String {
    let trimmed = css.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let _ = validate_css(trimmed);
    compact_css(trimmed)
}

fn scan_css(source: &str) -> Result<String> {
    let mut braces = 0usize;
    let mut parens = 0usize;
    let mut brackets = 0usize;
    let mut quote = None;
    let mut escaped = false;
    let mut block_comment = false;
    let mut index = 0usize;
    let chars: Vec<char> = source.replace("\r\n", "\n").replace('\r', "\n").chars().collect();
    while index < chars.len() {
        let ch = chars[index];
        let next = chars.get(index + 1).copied();
        if block_comment {
            if ch == '*' && next == Some('/') {
                block_comment = false;
                index += 2;
                continue;
            }
            index += 1;
            continue;
        }
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            }
            else if ch == '\\' {
                escaped = true;
            }
            else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if ch == '/' && next == Some('*') {
            block_comment = true;
            index += 2;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            index += 1;
            continue;
        }
        match ch {
            '{' if parens == 0 && brackets == 0 => braces += 1,
            '}' if braces > 0 && parens == 0 && brackets == 0 => braces -= 1,
            '}' if parens == 0 && brackets == 0 => {
                return Err(Error::new("css parse: unmatched closing brace", 1, 1));
            }
            '(' => parens += 1,
            ')' if parens > 0 => parens -= 1,
            ')' => return Err(Error::new("css parse: unmatched closing parenthesis", 1, 1)),
            '[' => brackets += 1,
            ']' if brackets > 0 => brackets -= 1,
            ']' => return Err(Error::new("css parse: unmatched closing bracket", 1, 1)),
            _ => {}
        }
        index += 1;
    }
    if quote.is_some() {
        return Err(Error::new("css parse: unterminated string", 1, 1));
    }
    if block_comment {
        return Err(Error::new("css parse: unterminated comment", 1, 1));
    }
    if braces != 0 || parens != 0 || brackets != 0 {
        return Err(Error::new("css parse: unclosed delimiter", 1, 1));
    }
    Ok(source.to_string())
}

fn format_css_body(source: &str) -> String {
    let nl = "\n";
    let unit = "  ";
    let mut output = String::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut parens = 0usize;
    let mut brackets = 0usize;
    let mut quote = None;
    let mut escaped = false;
    let mut block_comment = false;
    let chars: Vec<char> = source.replace("\r\n", "\n").replace('\r', "\n").chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        let next = chars.get(index + 1).copied();
        if block_comment {
            current.push(ch);
            if ch == '*' && next == Some('/') {
                current.push('/');
                index += 2;
                block_comment = false;
                continue;
            }
            index += 1;
            continue;
        }
        if let Some(active) = quote {
            current.push(ch);
            if escaped {
                escaped = false;
            }
            else if ch == '\\' {
                escaped = true;
            }
            else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if ch == '/' && next == Some('*') {
            current.push(ch);
            current.push('*');
            block_comment = true;
            index += 2;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            current.push(ch);
            index += 1;
            continue;
        }
        match ch {
            '(' => {
                parens += 1;
                current.push(ch);
            }
            ')' => {
                parens = parens.saturating_sub(1);
                current.push(ch);
            }
            '[' => {
                brackets += 1;
                current.push(ch);
            }
            ']' => {
                brackets = brackets.saturating_sub(1);
                current.push(ch);
            }
            '{' if parens == 0 && brackets == 0 => {
                let header = normalize_css_fragment(&current, false);
                if header.is_empty() {
                    return source.trim().to_string();
                }
                write_css_line(&mut output, depth, unit, &format!("{header} {{"), nl);
                current.clear();
                depth += 1;
            }
            '}' if parens == 0 && brackets == 0 => {
                flush_css_line(&mut output, &mut current, depth, unit, nl);
                depth = depth.saturating_sub(1);
                write_css_line(&mut output, depth, unit, "}", nl);
            }
            ';' if parens == 0 && brackets == 0 => {
                current.push(';');
                flush_css_line(&mut output, &mut current, depth, unit, nl);
            }
            '\n' if parens == 0 && brackets == 0 => {
                if depth == 0 && !current.trim().is_empty() {
                    flush_css_line(&mut output, &mut current, depth, unit, nl);
                }
                else {
                    current.push(' ');
                }
            }
            _ => current.push(ch),
        }
        index += 1;
    }
    flush_css_line(&mut output, &mut current, depth, unit, nl);
    output
}

fn collapse_fragment_ws(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    let mut chars = fragment.chars().peekable();
    let mut pending_space = false;
    while let Some(ch) = chars.next() {
        if ch == '/' && chars.peek() == Some(&'*') {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push('/');
            out.push('*');
            chars.next();
            while let Some(c) = chars.next() {
                out.push(c);
                if c == '*' && chars.peek() == Some(&'/') {
                    out.push('/');
                    chars.next();
                    break;
                }
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            let active = ch;
            out.push(ch);
            let mut escaped = false;
            while let Some(c) = chars.next() {
                out.push(c);
                if escaped {
                    escaped = false;
                }
                else if c == '\\' {
                    escaped = true;
                }
                else if c == active {
                    break;
                }
            }
            continue;
        }
        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
        }
        pending_space = false;
        out.push(ch);
    }
    out
}

fn normalize_css_fragment(fragment: &str, declaration: bool) -> String {
    let value = collapse_fragment_ws(fragment);
    let trimmed = value.trim();
    let is_declaration = declaration
        && !trimmed.ends_with(',')
        && !trimmed.starts_with('@')
        && !trimmed.starts_with("/*")
        && !trimmed.ends_with("*/");
    if is_declaration
        && let Some(colon) = declaration_colon(trimmed)
    {
        let (left, right) = trimmed.split_at(colon);
        return format!("{}: {}", left.trim(), right[1..].trim());
    }
    trimmed.to_string()
}

fn declaration_colon(fragment: &str) -> Option<usize> {
    let bytes = fragment.as_bytes();
    let mut quote = None;
    let mut escaped = false;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            }
            else if byte == b'\\' {
                escaped = true;
            }
            else if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b':' => return Some(index),
            _ => {}
        }
        index += 1;
    }
    None
}

fn flush_css_line(output: &mut String, current: &mut String, depth: usize, unit: &str, nl: &str) {
    let value = normalize_css_fragment(current, true);
    current.clear();
    if !value.is_empty() {
        write_css_line(output, depth, unit, &value, nl);
    }
}

fn write_css_line(output: &mut String, depth: usize, unit: &str, value: &str, nl: &str) {
    for _ in 0..depth {
        output.push_str(unit);
    }
    output.push_str(value);
    output.push_str(nl);
}

fn should_emit_space(out: &str, next: char) -> bool {
    let Some(prev) = out.chars().last() else {
        return false;
    };
    if matches!(next, '{' | '}' | ';' | ',' | ')' | ']') {
        return false;
    }
    if matches!(prev, '{' | '}' | ';' | ',' | ':' | '(' | '[') {
        return false;
    }
    if next == ':' {
        return true;
    }
    true
}

fn compact_css(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    let mut pending_space = false;
    while let Some(ch) = chars.next() {
        if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(c) = chars.next() {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            if pending_space && should_emit_space(&out, ch) {
                out.push(' ');
            }
            pending_space = false;
            let active = ch;
            out.push(ch);
            let mut escaped = false;
            while let Some(c) = chars.next() {
                out.push(c);
                if escaped {
                    escaped = false;
                }
                else if c == '\\' {
                    escaped = true;
                }
                else if c == active {
                    break;
                }
            }
            continue;
        }
        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && should_emit_space(&out, ch) {
            out.push(' ');
        }
        pending_space = false;
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_unclosed_literals_and_delimiters() {
        assert!(validate_css(".a { color: \"red; }").is_err());
        assert!(validate_css(".a { color: red;").is_err());
        assert!(validate_css(".a { color: rgb(1, 2, 3; }").is_err());
        assert!(validate_css(".a { color: red; }").is_ok());
    }

    #[test]
    fn formats_idempotently_and_preserves_data_urls_and_strings() {
        let source = ".a{background:url(data:image/svg+xml,%3Csvg%3E);content:\"a;  b\";}";
        let once = format_css(source);
        assert!(once.contains("data:image/svg+xml"), "{once}");
        assert!(once.contains("\"a;  b\""), "{once}");
        assert_eq!(format_css(&once), once);
    }

    #[test]
    fn minifies_without_breaking_semantic_spaces() {
        let src = "/* layer */\n.table:has(td.actions) th:first-child { width: calc(100% - 2.4rem); content: \"a  b\"; }\n";
        let min = minify_css(src);
        assert!(!min.contains("/*"), "{min}");
        assert!(min.contains(".table:has(td.actions) th:first-child"), "{min}");
        assert!(min.contains("calc(100% - 2.4rem)"), "{min}");
        assert!(min.contains("\"a  b\""), "{min}");
    }
}