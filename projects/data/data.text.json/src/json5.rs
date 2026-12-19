//! JSON5 作者数据解析与打印。
//!
//! 覆盖 `//` 与 `/* */` 注释、无引号标识符键、单双引号字符串及转义、尾随逗号、
//! 前置 `+`、前导/后随小数点、十六进制整数与指数。非有限数（`Infinity` / `NaN`）
//! 因数据模型无法承载而显式拒绝。解析结果与严格 JSON 共用 [`JsonValueNode`] AST，
//! 保留整数精度与源位置；打印结果确定性：两空格缩进、合法键不加引号、标量保持
//! 严格 JSON 形式。

use std::fmt;

use crate::ast::{JsonArray, JsonBoolean, JsonField, JsonNull, JsonNumber, JsonObject, JsonString, JsonValueNode, quote_json_string};

/// JSON5 parse or print failure with source position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Json5Error {
    message: String,
    line: usize,
    column: usize,
}

impl Json5Error {
    fn at(message: impl Into<String>, line: usize, column: usize) -> Self {
        Self { message: message.into(), line, column }
    }

    /// One-based line number.
    pub fn line(&self) -> usize {
        self.line
    }

    /// One-based column number.
    pub fn column(&self) -> usize {
        self.column
    }
}

impl fmt::Display for Json5Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {} column {}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for Json5Error {}

/// Parse a JSON5 document into a [`JsonValueNode`].
pub fn parse(source: &str) -> Result<JsonValueNode, Json5Error> {
    let mut parser = Parser::new(source);
    parser.skip_ws()?;
    let value = parser.parse_value()?;
    parser.skip_ws()?;
    if !parser.eof() {
        return Err(parser.error("unexpected trailing input"));
    }
    Ok(value)
}

/// Print a JSON5 value: two-space indent, legal identifier keys unquoted.
pub fn to_string(value: &JsonValueNode) -> String {
    let mut out = String::new();
    write_value(value, 0, &mut out);
    out
}

fn write_value(value: &JsonValueNode, indent: usize, out: &mut String) {
    match value {
        JsonValueNode::Null(_) => out.push_str("null"),
        JsonValueNode::Boolean(boolean) => out.push_str(if boolean.value { "true" } else { "false" }),
        JsonValueNode::Number(number) => out.push_str(&number.number_text()),
        JsonValueNode::String(text) => out.push_str(&quote_json_string(&text.value)),
        JsonValueNode::Array(array) if array.elements.is_empty() => out.push_str("[]"),
        JsonValueNode::Array(array) => {
            out.push_str("[\n");
            let total = array.elements.len();
            for (index, item) in array.elements.iter().enumerate() {
                push_indent(out, indent + 2);
                write_value(item, indent + 2, out);
                if index + 1 < total {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push(']');
        }
        JsonValueNode::Object(object) if object.fields.is_empty() => out.push_str("{}"),
        JsonValueNode::Object(object) => {
            out.push_str("{\n");
            let total = object.fields.len();
            for (index, field) in object.fields.iter().enumerate() {
                push_indent(out, indent + 2);
                let key = &field.name.value;
                if is_identifier_key(key) {
                    out.push_str(key);
                }
                else {
                    out.push_str(&quote_json_string(key));
                }
                out.push_str(": ");
                write_value(&field.value, indent + 2, out);
                if index + 1 < total {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push('}');
        }
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn is_identifier_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let start_ok = first.is_ascii_alphabetic() || first == '_' || first == '$' || first.is_alphabetic();
    if !start_ok {
        return false;
    }
    chars.all(|ch| {
        ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' || ch.is_alphanumeric()
    })
}

struct Parser<'a> {
    source: &'a str,
    position: usize,
    line: usize,
    column: usize,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Self { source, position: 0, line: 1, column: 1 }
    }

    fn eof(&self) -> bool {
        self.position >= self.source.len()
    }

    fn peek(&self) -> Option<char> {
        self.source[self.position..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.position += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        }
        else {
            self.column += 1;
        }
        Some(ch)
    }

    fn error(&self, message: impl Into<String>) -> Json5Error {
        Json5Error::at(message, self.line, self.column)
    }

    fn span(&self, start: usize, end: usize) -> data_text_core::Range<usize> {
        (start..end).into()
    }

    fn skip_ws(&mut self) -> Result<(), Json5Error> {
        loop {
            let Some(ch) = self.peek() else {
                return Ok(());
            };
            if ch.is_whitespace() || ch == '\u{feff}' {
                self.bump();
                continue;
            }
            if ch == '/' {
                let mut clone = self.source[self.position..].chars();
                clone.next();
                match clone.next() {
                    Some('/') => {
                        while let Some(c) = self.peek() {
                            if c == '\n' || c == '\r' || c == '\u{2028}' || c == '\u{2029}' {
                                break;
                            }
                            self.bump();
                        }
                        continue;
                    }
                    Some('*') => {
                        let (line, column) = (self.line, self.column);
                        self.bump();
                        self.bump();
                        let mut closed = false;
                        while let Some(c) = self.bump() {
                            if c == '*' && self.peek() == Some('/') {
                                self.bump();
                                closed = true;
                                break;
                            }
                        }
                        if !closed {
                            return Err(Json5Error::at("unterminated block comment", line, column));
                        }
                        continue;
                    }
                    _ => return Ok(()),
                }
            }
            return Ok(());
        }
    }

    fn parse_value(&mut self) -> Result<JsonValueNode, Json5Error> {
        self.skip_ws()?;
        match self.peek() {
            None => Err(self.error("unexpected end of input")),
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('"') | Some('\'') => self.parse_string_value(),
            Some('t') => self.expect_keyword("true", true),
            Some('f') => self.expect_keyword("false", false),
            Some('n') => self.expect_keyword("null", false),
            Some(ch) if ch == '+' || ch == '-' || ch == '.' || ch.is_ascii_digit() => {
                self.parse_number()
            }
            Some('I') | Some('N') => {
                Err(self.error("non-finite numbers (Infinity/NaN) are not supported"))
            }
            Some(ch) => Err(self.error(format!("unexpected character '{ch}'"))),
        }
    }

    fn parse_string_value(&mut self) -> Result<JsonValueNode, Json5Error> {
        let start = self.position;
        let value = self.parse_string()?;
        let span = self.span(start, self.position);
        Ok(JsonValueNode::String(JsonString { value, span }))
    }

    fn expect_keyword(&mut self, keyword: &str, boolean: bool) -> Result<JsonValueNode, Json5Error> {
        let start = self.position;
        let rest = &self.source[self.position..];
        if rest.starts_with(keyword) {
            let next = rest[keyword.len()..].chars().next();
            if next.is_none_or(|ch| !(ch.is_alphanumeric() || ch == '_' || ch == '$')) {
                for _ in keyword.chars() {
                    self.bump();
                }
                let span = self.span(start, self.position);
                return Ok(if keyword == "null" {
                    JsonValueNode::Null(JsonNull { span })
                }
                else {
                    JsonValueNode::Boolean(JsonBoolean { value: boolean, span })
                });
            }
        }
        Err(self.error(format!("expected '{keyword}'")))
    }

    fn parse_object(&mut self) -> Result<JsonValueNode, Json5Error> {
        let start = self.position;
        self.bump(); // {
        let mut fields: Vec<JsonField> = Vec::new();
        loop {
            self.skip_ws()?;
            match self.peek() {
                Some('}') => {
                    self.bump();
                    let span = self.span(start, self.position);
                    return Ok(JsonValueNode::Object(JsonObject { fields, span }));
                }
                None => return Err(self.error("unterminated object")),
                Some('"') | Some('\'') => {
                    let key_start = self.position;
                    let key = self.parse_string()?;
                    let key_span = self.span(key_start, self.position);
                    self.parse_field_into(&key, key_span, key_start, &mut fields)?;
                }
                Some(ch) if is_identifier_start(ch) => {
                    let key_start = self.position;
                    let key = self.parse_identifier();
                    let key_span = self.span(key_start, self.position);
                    self.parse_field_into(&key, key_span, key_start, &mut fields)?;
                }
                Some(ch) => return Err(self.error(format!("unexpected character '{ch}' in object"))),
            }
            self.skip_ws()?;
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {
                    self.bump();
                    let span = self.span(start, self.position);
                    return Ok(JsonValueNode::Object(JsonObject { fields, span }));
                }
                None => return Err(self.error("unterminated object")),
                Some(ch) => return Err(self.error(format!("expected ',' or '}}' got '{ch}'"))),
            }
        }
    }

    fn parse_field_into(
        &mut self,
        key: &str,
        key_span: data_text_core::Range<usize>,
        field_start: usize,
        fields: &mut Vec<JsonField>,
    ) -> Result<(), Json5Error> {
        self.skip_ws()?;
        if self.bump() != Some(':') {
            return Err(self.error("expected ':' after object key"));
        }
        let value = self.parse_value()?;
        let field = JsonField {
            name: JsonString { value: key.to_string(), span: key_span },
            value,
            span: self.span(field_start, self.position),
        };
        if let Some(existing) = fields.iter_mut().find(|field| field.name.value == key) {
            *existing = field;
        }
        else {
            fields.push(field);
        }
        Ok(())
    }

    fn parse_identifier(&mut self) -> String {
        let mut out = String::new();
        if let Some(ch) = self.peek() {
            if is_identifier_start(ch) {
                out.push(ch);
                self.bump();
            }
        }
        while let Some(ch) = self.peek() {
            if is_identifier_continue(ch) {
                out.push(ch);
                self.bump();
            }
            else {
                break;
            }
        }
        out
    }

    fn parse_array(&mut self) -> Result<JsonValueNode, Json5Error> {
        let start = self.position;
        self.bump(); // [
        let mut elements = Vec::new();
        loop {
            self.skip_ws()?;
            match self.peek() {
                Some(']') => {
                    self.bump();
                    let span = self.span(start, self.position);
                    return Ok(JsonValueNode::Array(JsonArray { elements, span }));
                }
                None => return Err(self.error("unterminated array")),
                _ => {
                    elements.push(self.parse_value()?);
                }
            }
            self.skip_ws()?;
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(']') => {
                    self.bump();
                    let span = self.span(start, self.position);
                    return Ok(JsonValueNode::Array(JsonArray { elements, span }));
                }
                None => return Err(self.error("unterminated array")),
                Some(ch) => return Err(self.error(format!("expected ',' or ']' got '{ch}'"))),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, Json5Error> {
        let quote = self.bump().ok_or_else(|| self.error("unterminated string"))?;
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            if ch == quote {
                return Ok(out);
            }
            if ch == '\n' || ch == '\r' {
                return Err(self.error("unescaped line break in string"));
            }
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            let Some(escape) = self.bump() else {
                return Err(self.error("unterminated string escape"));
            };
            match escape {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{0008}'),
                'f' => out.push('\u{000c}'),
                'v' => out.push('\u{000b}'),
                '0' => out.push('\0'),
                'x' => out.push(self.parse_hex_escape(2)?),
                'u' => {
                    if self.peek() == Some('{') {
                        self.bump();
                        let mut digits = String::new();
                        let mut closed = false;
                        while let Some(ch) = self.peek() {
                            if ch == '}' {
                                self.bump();
                                closed = true;
                                break;
                            }
                            if !ch.is_ascii_hexdigit() {
                                return Err(self.error("invalid unicode escape"));
                            }
                            digits.push(ch);
                            self.bump();
                        }
                        if !closed || digits.is_empty() || digits.len() > 6 {
                            return Err(self.error("invalid unicode escape"));
                        }
                        let code = u32::from_str_radix(&digits, 16)
                            .map_err(|_| self.error("invalid unicode escape"))?;
                        out.push(
                            char::from_u32(code).ok_or_else(|| self.error("invalid unicode scalar"))?,
                        );
                    }
                    else {
                        out.push(self.parse_hex_escape(4)?);
                    }
                }
                '\n' => {}
                '\r' => {
                    if self.peek() == Some('\n') {
                        self.bump();
                    }
                }
                other if other.is_ascii_digit() => {
                    return Err(self.error("numeric escape must be \\0 without following digit"));
                }
                other => out.push(other),
            }
        }
        Err(self.error("unterminated string"))
    }

    fn parse_hex_escape(&mut self, digits: usize) -> Result<char, Json5Error> {
        let mut value = 0u32;
        for _ in 0..digits {
            let Some(ch) = self.bump() else {
                return Err(self.error("truncated hex escape"));
            };
            let Some(digit) = ch.to_digit(16) else {
                return Err(self.error("invalid hex escape"));
            };
            value = value * 16 + digit;
        }
        char::from_u32(value).ok_or_else(|| self.error("invalid unicode scalar"))
    }

    fn parse_number(&mut self) -> Result<JsonValueNode, Json5Error> {
        let start = self.position;
        let mut negative = false;
        if matches!(self.peek(), Some('+') | Some('-')) {
            if self.peek() == Some('-') {
                negative = true;
            }
            self.bump();
        }

        let rest = &self.source[self.position..];
        if rest.starts_with("0x") || rest.starts_with("0X") {
            self.bump();
            self.bump();
            let digits_start = self.position;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_hexdigit() {
                    self.bump();
                }
                else {
                    break;
                }
            }
            if self.position == digits_start {
                return Err(self.error("expected hex digits"));
            }
            let digits = &self.source[digits_start..self.position];
            let unsigned = u64::from_str_radix(digits, 16)
                .map_err(|_| self.error("hex integer out of range"))?;
            let value = if negative { -(unsigned as i128) } else { unsigned as i128 };
            let span = self.span(start, self.position);
            return Ok(JsonValueNode::Number(JsonNumber::from_i128_at(value, span)));
        }

        let mut saw_digit = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                saw_digit = true;
                self.bump();
            }
            else {
                break;
            }
        }
        let mut is_float = false;
        if self.peek() == Some('.') {
            is_float = true;
            self.bump();
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    saw_digit = true;
                    self.bump();
                }
                else {
                    break;
                }
            }
        }
        if !saw_digit {
            return Err(self.error("invalid number"));
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            let exp_start = self.position;
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    self.bump();
                }
                else {
                    break;
                }
            }
            if self.position == exp_start {
                return Err(self.error("expected exponent digits"));
            }
        }
        if let Some(ch) = self.peek() {
            if ch.is_alphanumeric() || ch == '_' || ch == '$' {
                return Err(self.error("invalid character after number"));
            }
        }
        let raw = &self.source[start..self.position];
        let span = self.span(start, self.position);
        if !is_float && raw != "-0" {
            let normalized = raw.strip_prefix('+').unwrap_or(raw);
            if let Ok(value) = normalized.parse::<i128>() {
                return Ok(JsonValueNode::Number(JsonNumber::from_i128_at(value, span)));
            }
        }
        let value = raw
            .strip_prefix('+')
            .unwrap_or(raw)
            .parse::<f64>()
            .map_err(|_| self.error("invalid number literal"))?;
        if !value.is_finite() {
            return Err(self.error("number is out of representable range"));
        }
        Ok(JsonValueNode::Number(JsonNumber::from_f64_at(value, span)))
    }
}

fn is_identifier_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || ch == '$' || ch.is_alphabetic()
}

fn is_identifier_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' || ch.is_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::{parse, to_string};
    use crate::ast::JsonValueNode;

    #[test]
    fn parses_comments_unquoted_keys_trailing_commas_and_single_quotes() {
        let value = parse(
            "{\n  // comment\n  foo: 42,\n  'bar': 'baz',\n  list: [1, 2,],\n  /* block */\n}\n",
        )
        .unwrap();
        assert_eq!(value.get("foo").and_then(JsonValueNode::as_i128), Some(42));
        assert_eq!(value.get("bar").and_then(JsonValueNode::as_str), Some("baz"));
        let list = value.get("list").and_then(JsonValueNode::as_array).expect("list array");
        assert_eq!(list.elements.len(), 2);
        assert_eq!(list.elements[0].as_i128(), Some(1));
        assert_eq!(list.elements[1].as_i128(), Some(2));
    }

    #[test]
    fn parses_number_forms_and_escapes() {
        let value = parse("{ hex: 0x10, plus: +3, lead: .5, trail: 5., exp: 1e2, neg: -7, s: 'a\\nb\\x41\\u0042' }").unwrap();
        assert_eq!(value.get("hex").and_then(JsonValueNode::as_i128), Some(16));
        assert_eq!(value.get("plus").and_then(JsonValueNode::as_i128), Some(3));
        assert_eq!(value.get("lead").and_then(JsonValueNode::as_f64), Some(0.5));
        assert_eq!(value.get("trail").and_then(JsonValueNode::as_f64), Some(5.0));
        assert_eq!(value.get("exp").and_then(JsonValueNode::as_f64), Some(100.0));
        assert_eq!(value.get("neg").and_then(JsonValueNode::as_i128), Some(-7));
        assert_eq!(value.get("s").and_then(JsonValueNode::as_str), Some("a\nbAB"));
    }

    #[test]
    fn preserves_integer_precision_and_negative_zero() {
        let value = parse("{ max: 9223372036854775807, umax: 18446744073709551615, negzero: -0 }").unwrap();
        assert_eq!(value.get("max").and_then(JsonValueNode::as_i128), Some(i64::MAX as i128));
        assert_eq!(value.get("umax").and_then(JsonValueNode::as_i128), Some(u64::MAX as i128));
        assert_eq!(value.get("negzero").and_then(JsonValueNode::as_f64).map(f64::is_sign_negative), Some(true));
        let text = to_string(&value);
        assert!(text.contains("max: 9223372036854775807"), "{text}");
        assert!(text.contains("umax: 18446744073709551615"), "{text}");
        assert!(text.contains("negzero: -0"), "{text}");
    }

    #[test]
    fn keeps_field_order_and_last_duplicate_key() {
        let value = parse("{ b: 1, a: 2, b: 3 }").unwrap();
        let object = value.as_object().expect("object");
        assert_eq!(object.fields.len(), 2);
        assert_eq!(object.fields[0].name.value, "b");
        assert_eq!(object.fields[0].value.as_i128(), Some(3));
        assert_eq!(object.fields[1].name.value, "a");
    }

    #[test]
    fn keeps_source_spans() {
        let source = "  {foo: 42}";
        let value = parse(source).unwrap();
        let object = value.as_object().expect("object");
        let field = &object.fields[0];
        assert_eq!(&source[field.name.span.start..field.name.span.end], "foo");
        match &field.value {
            JsonValueNode::Number(number) => {
                assert_eq!(&source[number.span.start..number.span.end], "42");
            }
            other => panic!("expected number, got {other:?}"),
        }
    }

    #[test]
    fn rejects_non_finite_numbers_with_position() {
        let error = parse("{ a: Infinity }").unwrap_err();
        assert!(error.line() >= 1);
        assert!(error.to_string().contains("non-finite"));
        let error = parse("{ a: 1, b: }").unwrap_err();
        assert!(error.to_string().contains("line 1"));
    }

    #[test]
    fn prints_deterministic_identifiers_and_roundtrips() {
        let value = parse("{ foo: 42, 'with space': 'x', nested: { ok: true }, list: [1, 'a'] }").unwrap();
        let text = to_string(&value);
        assert!(text.contains("  foo: 42,"), "{text}");
        assert!(text.contains("\"with space\": \"x\""), "{text}");
        let reparsed = parse(&text).unwrap();
        assert_eq!(to_string(&reparsed), text);
    }
}
