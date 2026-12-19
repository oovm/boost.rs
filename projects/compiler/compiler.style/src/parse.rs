//! SCSS 语法解析为可求值的语句树。

use crate::{Error, Result, value::{find_top_level, split_top_level}};

/// SCSS 语句。
#[derive(Clone, Debug)]
pub enum Item {
    Rule { prelude: String, body: Vec<Item>, line: usize },
    AtRule { name: String, prelude: String, body: Option<Vec<Item>>, line: usize },
    Decl { name: String, value: String, line: usize },
    Var { name: String, value: String, default: bool, global: bool, line: usize },
    Mixin(MixinDef),
    Include { name: String, args: String, content: Option<Vec<Item>>, line: usize },
    Import { targets: Vec<String>, use_once: bool, line: usize },
    If { branches: Vec<(String, Vec<Item>)>, else_body: Option<Vec<Item>>, line: usize },
    Each { vars: Vec<String>, list: String, body: Vec<Item>, line: usize },
    For { var: String, from: String, to: String, inclusive: bool, body: Vec<Item>, line: usize },
    While { cond: String, body: Vec<Item>, line: usize },
    Content { line: usize },
    Extend { selector: String, line: usize },
    Noop,
}

/// 一个 `@mixin` 定义。
#[derive(Clone, Debug)]
pub struct MixinDef {
    /// mixin 名称（不含 `@mixin`）。
    pub name: String,
    /// 参数名与可选默认值。
    pub params: Vec<(String, Option<String>)>,
    /// mixin 体。
    pub body: Vec<Item>,
    /// 定义位置行号。
    pub line: usize,
}

struct Parser<'a> {
    source: &'a str,
    index: usize,
    line: usize,
    column: usize,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Self { source, index: 0, line: 1, column: 1 }
    }

    fn peek(&self) -> Option<char> {
        self.source[self.index..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.index += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        }
        else {
            self.column += 1;
        }
        Some(ch)
    }

    fn error(&self, message: impl Into<String>) -> Error {
        Error::new(message, self.line, self.column)
    }

    fn skip_spaces(&mut self) -> Result<()> {
        loop {
            while let Some(ch) = self.peek() {
                if ch.is_whitespace() {
                    self.bump();
                }
                else {
                    break;
                }
            }
            if self.source[self.index..].starts_with("//") {
                while let Some(ch) = self.peek() {
                    self.bump();
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }
            if self.source[self.index..].starts_with("/*") {
                let start_line = self.line;
                let start_column = self.column;
                self.bump();
                self.bump();
                let mut closed = false;
                while let Some(ch) = self.bump() {
                    if ch == '*' && self.peek() == Some('/') {
                        self.bump();
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return Err(Error::new("unterminated block comment", start_line, start_column));
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    /// 读取到顶层的 `{`、`;` 或 `}` 前，不消费终止符。
    fn read_header(&mut self) -> Result<String> {
        let start = self.index;
        let bytes = self.source.as_bytes();
        let mut quote: Option<u8> = None;
        let mut paren = 0i32;
        let mut bracket = 0i32;
        while self.index < bytes.len() {
            let byte = bytes[self.index];
            if let Some(active) = quote {
                if byte == b'\\' {
                    self.bump();
                    if self.index < bytes.len() {
                        let ch = self.source[self.index..].chars().next().unwrap();
                        self.index += ch.len_utf8();
                        if ch == '\n' {
                            self.line += 1;
                            self.column = 1;
                        }
                        else {
                            self.column += 1;
                        }
                    }
                    continue;
                }
                if byte == active {
                    quote = None;
                }
                self.bump();
                continue;
            }
            match byte {
                b'"' | b'\'' => {
                    quote = Some(byte);
                    self.bump();
                    continue;
                }
                b'/' if self.index + 1 < bytes.len() && bytes[self.index + 1] == b'/' && paren == 0 => {
                    let end = self.source[self.index..].find('\n').map(|offset| self.index + offset).unwrap_or(self.source.len());
                    while self.index < end {
                        self.bump();
                    }
                    continue;
                }
                b'/' if self.index + 1 < bytes.len() && bytes[self.index + 1] == b'*' && paren == 0 => {
                    let end = self.source[self.index + 2..].find("*/").map(|offset| self.index + 2 + offset + 2).unwrap_or(self.source.len());
                    while self.index < end {
                        self.bump();
                    }
                    continue;
                }
                b'(' => paren += 1,
                b')' => paren -= 1,
                b'[' => bracket += 1,
                b']' => bracket -= 1,
                b'#' if self.index + 1 < bytes.len() && bytes[self.index + 1] == b'{' => {
                    self.bump();
                    let mut depth = 0i32;
                    while let Some(ch) = self.bump() {
                        match ch {
                            '{' => depth += 1,
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                b'{' | b';' | b'}' if paren == 0 && bracket == 0 => break,
                _ => {}
            }
            self.bump();
        }
        Ok(self.source[start..self.index].to_string())
    }

    fn parse_items(&mut self, nested: bool) -> Result<Vec<Item>> {
        let mut items: Vec<Item> = Vec::new();
        loop {
            self.skip_spaces()?;
            let Some(ch) = self.peek() else {
                if nested {
                    return Err(self.error("unterminated block: expected '}'"));
                }
                break;
            };
            if ch == '}' {
                if nested {
                    self.bump();
                    break;
                }
                return Err(self.error("unexpected '}'"));
            }
            let line = self.line;
            let header = self.read_header()?;
            let term = self.peek();
            let trimmed = header.trim().to_string();
            match term {
                Some('{') => {
                    self.bump();
                    let body = self.parse_items(true)?;
                    if trimmed.is_empty() {
                        return Err(Error::new("block without selector or at-rule", line, 1));
                    }
                    if trimmed.starts_with("@else") {
                        let Some(Item::If { branches, else_body, .. }) = items.last_mut() else {
                            return Err(Error::new("@else without matching @if", line, 1));
                        };
                        let rest = trimmed["@else".len()..].trim();
                        if let Some(cond) = rest.strip_prefix("if") {
                            branches.push((cond.trim().to_string(), body));
                        }
                        else if rest.is_empty() {
                            *else_body = Some(body);
                        }
                        else {
                            return Err(Error::new(format!("invalid @else clause: {trimmed}"), line, 1));
                        }
                        continue;
                    }
                    let item = parse_block_item(&trimmed, body, line)?;
                    items.push(item);
                }
                Some(';') => {
                    self.bump();
                    if !trimmed.is_empty() {
                        items.push(parse_statement(&trimmed, line)?);
                    }
                }
                Some('}') => {
                    if !trimmed.is_empty() {
                        items.push(parse_statement(&trimmed, line)?);
                    }
                }
                None => {
                    if !trimmed.is_empty() {
                        items.push(parse_statement(&trimmed, line)?);
                    }
                    if nested {
                        return Err(Error::new("unterminated block: expected '}'", line, 1));
                    }
                    break;
                }
                Some(other) => {
                    return Err(Error::new(format!("unexpected character '{other}' after statement"), self.line, self.column));
                }
            }
        }
        Ok(items)
    }
}

fn parse_signature(raw: &str) -> (String, Vec<(String, Option<String>)>) {
    let raw = raw.trim();
    if let Some(open) = raw.find('(') {
        let name = raw[..open].trim().to_string();
        let inner = raw[open + 1..].trim_end().trim_end_matches(')');
        let mut params = Vec::new();
        for part in split_top_level(inner, ',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let (name, default) = match find_top_level(part, ':') {
                Some(colon) => (part[..colon].trim().trim_start_matches('$').to_string(), Some(part[colon + 1..].trim().to_string())),
                None => (part.trim_start_matches('$').to_string(), None),
            };
            if !name.is_empty() {
                params.push((name, default));
            }
        }
        return (name, params);
    }
    (raw.to_string(), Vec::new())
}

fn strip_at_keyword<'a>(header: &'a str, keyword: &str) -> Option<&'a str> {
    header.strip_prefix(keyword).map(str::trim)
}

fn parse_block_item(header: &str, body: Vec<Item>, line: usize) -> Result<Item> {
    if let Some(rest) = strip_at_keyword(header, "@mixin") {
        let (name, params) = parse_signature(rest);
        if name.is_empty() {
            return Err(Error::new("@mixin requires a name", line, 1));
        }
        return Ok(Item::Mixin(MixinDef { name, params, body, line }));
    }
    if let Some(rest) = strip_at_keyword(header, "@if") {
        if rest.is_empty() {
            return Err(Error::new("@if requires a condition", line, 1));
        }
        return Ok(Item::If { branches: vec![(rest.to_string(), body)], else_body: None, line });
    }
    if let Some(rest) = strip_at_keyword(header, "@include") {
        let (name, args) = split_call(rest);
        return Ok(Item::Include { name, args, content: Some(body), line });
    }
    if let Some(rest) = strip_at_keyword(header, "@each") {
        let Some(in_index) = rest.find(" in ") else {
            return Err(Error::new("@each expects '$var in list'", line, 1));
        };
        let vars = split_top_level(&rest[..in_index], ',')
            .into_iter()
            .map(|part| part.trim().trim_start_matches('$').to_string())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        if vars.is_empty() {
            return Err(Error::new("@each requires at least one variable", line, 1));
        }
        return Ok(Item::Each { vars, list: rest[in_index + 4..].trim().to_string(), body, line });
    }
    if let Some(rest) = strip_at_keyword(header, "@for") {
        let rest = rest.trim();
        let Some(from_index) = rest.find(" from ") else {
            return Err(Error::new("@for expects '$var from a through/to b'", line, 1));
        };
        let var = rest[..from_index].trim().trim_start_matches('$').to_string();
        let after = &rest[from_index + 6..];
        let (from, to, inclusive) = if let Some(index) = after.find(" through ") {
            (after[..index].trim().to_string(), after[index + 9..].trim().to_string(), true)
        }
        else if let Some(index) = after.find(" to ") {
            (after[..index].trim().to_string(), after[index + 4..].trim().to_string(), false)
        }
        else {
            return Err(Error::new("@for expects 'through' or 'to'", line, 1));
        };
        return Ok(Item::For { var, from, to, inclusive, body, line });
    }
    if let Some(rest) = strip_at_keyword(header, "@while") {
        return Ok(Item::While { cond: rest.to_string(), body, line });
    }
    if let Some(rest) = strip_at_keyword(header, "@function") {
        let (name, _) = parse_signature(rest);
        return Err(Error::new(format!("custom @function '{name}' is not supported yet"), line, 1));
    }
    if let Some(rest) = strip_at_keyword(header, "@at-root") {
        return Ok(Item::AtRule { name: "at-root".to_string(), prelude: rest.to_string(), body: Some(body), line });
    }
    if header.starts_with('@') {
        let without = &header[1..];
        let (name, prelude) = match without.find(|ch: char| ch.is_whitespace() || ch == '(') {
            Some(index) => (without[..index].to_string(), without[index..].trim().to_string()),
            None => (without.to_string(), String::new()),
        };
        return Ok(Item::AtRule { name, prelude, body: Some(body), line });
    }
    Ok(Item::Rule { prelude: header.to_string(), body, line })
}

fn parse_statement(header: &str, line: usize) -> Result<Item> {
    if header.starts_with('$') {
        let Some(colon) = find_top_level(header, ':') else {
            return Err(Error::new(format!("variable declaration without ':': {header}"), line, 1));
        };
        let name = header[1..colon].trim().to_string();
        if name.is_empty() {
            return Err(Error::new("empty variable name", line, 1));
        }
        let mut value = header[colon + 1..].trim().to_string();
        let mut default = false;
        let mut global = false;
        loop {
            let trimmed = value.trim_end();
            if let Some(rest) = trimmed.strip_suffix("!default") {
                default = true;
                value = rest.trim_end().to_string();
                continue;
            }
            if let Some(rest) = trimmed.strip_suffix("!global") {
                global = true;
                value = rest.trim_end().to_string();
                continue;
            }
            break;
        }
        return Ok(Item::Var { name, value, default, global, line });
    }
    if let Some(rest) = strip_at_keyword(header, "@include") {
        let (name, args) = split_call(rest);
        if name.is_empty() {
            return Err(Error::new("@include requires a mixin name", line, 1));
        }
        return Ok(Item::Include { name, args, content: None, line });
    }
    if header == "@content" || header.starts_with("@content(") {
        return Ok(Item::Content { line });
    }
    if let Some(rest) = strip_at_keyword(header, "@import") {
        let targets = split_top_level(rest, ',')
            .into_iter()
            .map(|part| part.trim().to_string())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        return Ok(Item::Import { targets, use_once: false, line });
    }
    if let Some(rest) = strip_at_keyword(header, "@use").or_else(|| strip_at_keyword(header, "@forward")) {
        let specifier = first_quoted(rest).ok_or_else(|| Error::new(format!("@use/@forward requires a quoted path: {header}"), line, 1))?;
        return Ok(Item::Import { targets: vec![specifier], use_once: true, line });
    }
    if let Some(rest) = strip_at_keyword(header, "@extend") {
        let selector = rest.trim().trim_end_matches(';').trim();
        if selector.is_empty() {
            return Err(Error::new("@extend requires a selector", line, 1));
        }
        return Ok(Item::Extend { selector: selector.to_string(), line });
    }
    if header.starts_with("@tailwind") {
        return Ok(Item::Noop);
    }
    if header.starts_with('@') {
        let without = &header[1..];
        let (name, prelude) = match without.find(|ch: char| ch.is_whitespace()) {
            Some(index) => (without[..index].to_string(), without[index..].trim().to_string()),
            None => (without.to_string(), String::new()),
        };
        return Ok(Item::AtRule { name, prelude, body: None, line });
    }
    let Some(colon) = find_top_level(header, ':') else {
        return Err(Error::new(format!("unexpected statement: {header}"), line, 1));
    };
    let name = header[..colon].trim().to_string();
    if name.is_empty() {
        return Err(Error::new(format!("declaration without property name: {header}"), line, 1));
    }
    let value = header[colon + 1..].trim().to_string();
    Ok(Item::Decl { name, value, line })
}

fn first_quoted(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let first = trimmed.chars().next()?;
    if first == '"' || first == '\'' {
        let mut out = String::new();
        for ch in trimmed[1..].chars() {
            if ch == first {
                break;
            }
            out.push(ch);
        }
        return Some(out);
    }
    None
}

/// 解析 `@include name(args)` 一类调用。
pub fn split_call(raw: &str) -> (String, String) {
    let raw = raw.trim();
    if let Some(open) = raw.find('(') {
        let name = raw[..open].trim().to_string();
        let args = raw[open + 1..].trim_end().trim_end_matches(')').trim().to_string();
        return (name, args);
    }
    (raw.to_string(), String::new())
}

/// 解析 SCSS 源文本为语句树。
pub fn parse(source: &str) -> Result<Vec<Item>> {
    let mut parser = Parser::new(source);
    let items = parser.parse_items(false)?;
    parser.skip_spaces()?;
    if parser.peek().is_some() {
        return Err(parser.error("trailing input after stylesheet"));
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_rules_and_declarations_without_trailing_semicolon() {
        let items = parse(".a { color: red; &:hover { color: blue } }").unwrap();
        let Item::Rule { prelude, body, .. } = &items[0] else {
            panic!("expected rule");
        };
        assert_eq!(prelude, ".a");
        assert!(matches!(&body[0], Item::Decl { name, value, .. } if name == "color" && value == "red"));
        assert!(matches!(&body[1], Item::Rule { prelude, .. } if prelude == "&:hover"));
    }

    #[test]
    fn parses_if_else_chains() {
        let items = parse("@if $a == 1 { color: red; } @else if $a == 2 { color: blue; } @else { color: green; }").unwrap();
        let Item::If { branches, else_body, .. } = &items[0] else {
            panic!("expected if");
        };
        assert_eq!(branches.len(), 2);
        assert!(else_body.is_some());
    }
}
