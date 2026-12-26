//! FBX ASCII 7.x parser.
//!
//! The ASCII grammar is a small nested record form:
//! `Name: prop, prop, ... { children }`. Arrays appear as `* { a: v, v, ... }`.
//! The parser produces the same [`FbxNode`] tree as the binary reader, so the
//! extraction pipeline is shared. Coverage is limited to the static records
//! this card evaluates; unknown record shapes are preserved as generic nodes
//! rather than silently dropped.

use crate::error::{FbxError, FbxErrorCode};
use crate::binary::{FbxNode, FbxValue};

/// Probe an ASCII snapshot: detect the FBX ASCII header and parse the version.
pub fn probe_ascii(text: &str) -> Result<u32, FbxError> {
    let first = text.lines().find_map(|line| {
        let trimmed = line.trim_start();
        trimmed.strip_prefix(';').map(|rest| rest.trim_start())
    });
    let header_ext = text.contains("FBXHeaderExtension");
    match first {
        Some(rest) if rest.starts_with("FBX") => parse_ascii_version(rest),
        _ if header_ext => Ok(0),
        _ => Err(FbxError::fatal(FbxErrorCode::MagicMismatch, "leading bytes are not an FBX ASCII header").at_offset(0)),
    }
}

/// Parse `FBX 7.3.0`-style version text into a binary-compatible version word.
fn parse_ascii_version(text: &str) -> Result<u32, FbxError> {
    let digits: String = text
        .chars()
        .map(|c| if c.is_ascii_digit() || c == '.' { c } else { ' ' })
        .collect();
    let parts: Vec<&str> = digits.split_whitespace().collect();
    let first = parts.first().copied().unwrap_or("");
    let dots: Vec<&str> = first.split('.').collect();
    let major = dots.first().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let minor = dots.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    if major == 0 {
        return Err(FbxError::fatal(FbxErrorCode::UnsupportedVersion, format!("cannot parse FBX ASCII version from `{text}`")).at_offset(0));
    }
    Ok(major * 1000 + minor * 100)
}

/// Lexical token kind for the FBX ASCII record grammar.
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// Bare identifier (node name, array key or bare string value).
    Ident,
    /// Colon separating a record name from its body.
    Colon,
    /// Opening brace of a record or array body.
    BraceOpen,
    /// Closing brace of a record or array body.
    BraceClose,
    /// Comma separating properties or array entries.
    Comma,
    /// Array marker introducing the `* { ... }` property body.
    Star,
    /// Quoted string literal.
    String,
    /// Numeric literal (integer or floating point).
    Number,
}

/// A single token together with its original source line.
#[derive(Debug, Clone)]
pub struct Token {
    /// Token kind.
    pub kind: Tok,
    /// Raw token text as it appears in the source.
    pub text: String,
    /// 1-based source line for diagnostics.
    pub line: u32,
}

/// Split an FBX ASCII source into tokens; comments and whitespace are dropped.
pub fn tokenize(text: &str) -> Result<Vec<Token>, FbxError> {
    let mut tokens = Vec::new();
    let mut line = 1u32;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.peek().copied() {
        match c {
            '\n' => {
                line += 1;
                chars.next();
            }
            c if c.is_whitespace() => {
                chars.next();
            }
            ';' => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        line += 1;
                        break;
                    }
                }
            }
            '"' => {
                chars.next();
                let mut value = String::new();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => {
                            if let Some(esc) = chars.next() {
                                value.push(match esc {
                                    'n' => '\n',
                                    't' => '\t',
                                    '\\' => '\\',
                                    '"' => '"',
                                    other => other,
                                });
                            }
                        }
                        Some(other) => value.push(other),
                        None => {
                            return Err(FbxError::fatal(FbxErrorCode::EncodingInvalid, "unterminated string literal").at_offset(line as u64));
                        }
                    }
                }
                tokens.push(Token { kind: Tok::String, text: value, line });
            }
            ':' => {
                tokens.push(Token { kind: Tok::Colon, text: c.to_string(), line });
                chars.next();
            }
            '{' => {
                tokens.push(Token { kind: Tok::BraceOpen, text: c.to_string(), line });
                chars.next();
            }
            '}' => {
                tokens.push(Token { kind: Tok::BraceClose, text: c.to_string(), line });
                chars.next();
            }
            ',' => {
                tokens.push(Token { kind: Tok::Comma, text: c.to_string(), line });
                chars.next();
            }
            '*' => {
                tokens.push(Token { kind: Tok::Star, text: c.to_string(), line });
                chars.next();
            }
            c if c.is_ascii_digit() || c == '-' || c == '+' || c == '.' => {
                let mut value = String::new();
                while let Some(&d) = chars.peek() {
                    if d.is_ascii_digit() || d == '.' || d == '-' || d == '+' || d == 'e' || d == 'E' {
                        value.push(d);
                        chars.next();
                    } else {
                        break;
                    }
                }
                tokens.push(Token { kind: Tok::Number, text: value, line });
            }
            _ => {
                let mut value = String::new();
                while let Some(&d) = chars.peek() {
                    if d.is_alphanumeric() || d == '_' || d == '-' || d == '/' || d == '.' {
                        value.push(d);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if value.is_empty() {
                    return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, format!("unexpected character `{c}`")).at_offset(line as u64));
                }
                tokens.push(Token { kind: Tok::Ident, text: value, line });
            }
        }
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn expect(&mut self, kind: Tok, what: &str) -> Result<Token, FbxError> {
        match self.next() {
            Some(token) if token.kind == kind => Ok(token),
            Some(token) => Err(FbxError::fatal(FbxErrorCode::MalformedSegment, format!("expected {what}, found `{}`", token.text))
                .at_offset(token.line as u64)),
            None => Err(FbxError::fatal(FbxErrorCode::Truncated, format!("unexpected end of input, expected {what}")).at_offset(self.tokens.len() as u64)),
        }
    }

    fn parse_nodes(&mut self) -> Result<Vec<FbxNode>, FbxError> {
        let mut nodes = Vec::new();
        while matches!(self.peek(), Some(t) if t.kind == Tok::Ident) {
            nodes.push(self.parse_node()?);
        }
        Ok(nodes)
    }

    fn parse_node(&mut self) -> Result<FbxNode, FbxError> {
        let name = self.expect(Tok::Ident, "node name")?;
        self.expect(Tok::Colon, "`:` after node name")?;
        let properties = self.parse_properties()?;
        let children = if matches!(self.peek(), Some(t) if t.kind == Tok::BraceOpen) {
            self.expect(Tok::BraceOpen, "`{` opening node body")?;
            let children = self.parse_nodes()?;
            self.expect(Tok::BraceClose, "`}` closing node body")?;
            children
        } else {
            Vec::new()
        };
        Ok(FbxNode { name: name.text, properties, children, offset: name.line as u64 })
    }

    fn parse_properties(&mut self) -> Result<Vec<FbxValue>, FbxError> {
        let mut properties = Vec::new();
        loop {
            let is_child_name = match (self.peek(), self.tokens.get(self.pos + 1)) {
                (Some(t), Some(next)) => t.kind == Tok::Ident && next.kind == Tok::Colon,
                _ => false,
            };
            match self.peek() {
                Some(t) if t.kind == Tok::BraceOpen => break,
                Some(t) if t.kind == Tok::BraceClose => break,
                Some(t) if t.kind == Tok::Ident && is_child_name => break,
                Some(t) if t.kind == Tok::Star => {
                    properties.push(self.parse_array_ref()?);
                }
                Some(_) => {
                    properties.push(self.parse_value()?);
                    if matches!(self.peek(), Some(t) if t.kind == Tok::Comma) {
                        self.next();
                    }
                }
                None => break,
            }
        }
        Ok(properties)
    }

    fn parse_array_ref(&mut self) -> Result<FbxValue, FbxError> {
        self.expect(Tok::Star, "`*` before array body")?;
        let expected = if self.peek().is_some_and(|token| token.kind == Tok::Number) {
            let token = self.expect(Tok::Number, "array length")?;
            Some(token.text.parse::<usize>().map_err(|_| {
                FbxError::fatal(FbxErrorCode::MalformedSegment, "invalid array length").at_offset(token.line as u64)
            })?)
        } else { None };
        self.expect(Tok::BraceOpen, "`{` opening array body")?;
        let mut numbers: Vec<FbxValue> = Vec::new();
        loop {
            match self.peek() {
                Some(t) if t.kind == Tok::BraceClose => break,
                Some(t) if t.kind == Tok::Ident && t.text == "a" => {
                    self.next();
                    self.expect(Tok::Colon, "`:` after array key")?;
                }
                Some(_) => {
                    let value = self.parse_value()?;
                    match value {
                        FbxValue::F64(_) | FbxValue::I32(_) | FbxValue::I64(_) => numbers.push(value),
                        other => {
                            return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, format!("non-numeric value inside array: {other:?}")));
                        }
                    }
                    if matches!(self.peek(), Some(t) if t.kind == Tok::Comma) {
                        self.next();
                    }
                }
                None => break,
            }
        }
        self.expect(Tok::BraceClose, "`}` closing array body")?;
        if expected.is_some_and(|len| len != numbers.len()) {
            return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, "declared ASCII FBX array length differs from its values"));
        }
        let ints = numbers.iter().map(FbxValue::as_i64).collect::<Option<Vec<_>>>();
        if let Some(ints) = ints {
            if let Some(small) = ints.iter().map(|&v| i32::try_from(v).ok()).collect::<Option<Vec<_>>>() {
                Ok(FbxValue::ArrayI(small))
            } else { Ok(FbxValue::ArrayL(ints)) }
        } else {
            Ok(FbxValue::ArrayD(numbers.into_iter().map(|v| match v { FbxValue::F64(n) => n, _ => v.as_i64().expect("numeric value") as f64 }).collect()))
        }
    }

    fn parse_value(&mut self) -> Result<FbxValue, FbxError> {
        match self.next() {
            Some(token) => match token.kind {
                Tok::String => Ok(FbxValue::Str(token.text)),
                Tok::Number => {
                    if token.text.contains('.') || token.text.contains('e') || token.text.contains('E') {
                        let value: f64 = token.text.parse().map_err(|_| {
                            FbxError::fatal(FbxErrorCode::MalformedSegment, format!("invalid number `{}`", token.text)).at_offset(token.line as u64)
                        })?;
                        Ok(FbxValue::F64(value))
                    } else {
                        let value: i64 = token.text.parse().map_err(|_| {
                            FbxError::fatal(FbxErrorCode::MalformedSegment, format!("invalid integer `{}`", token.text)).at_offset(token.line as u64)
                        })?;
                        Ok(FbxValue::I64(value))
                    }
                }
                Tok::Ident if token.text == "true" => Ok(FbxValue::Bool(true)),
                Tok::Ident if token.text == "false" => Ok(FbxValue::Bool(false)),
                Tok::Ident => Ok(FbxValue::Str(token.text)),
                other => Err(FbxError::fatal(FbxErrorCode::MalformedSegment, format!("unexpected token in property: {other:?}")).at_offset(token.line as u64).context("token_index", self.pos.to_string())),
            },
            None => Err(FbxError::fatal(FbxErrorCode::Truncated, "unexpected end of input inside property")),
        }
    }
}

/// Parse an FBX ASCII snapshot into the generic node tree.
pub fn parse_ascii_tree(text: &str) -> Result<Vec<FbxNode>, FbxError> {
    let tokens = tokenize(text)?;
    let mut parser = Parser { tokens, pos: 0 };
    parser.parse_nodes()
}
