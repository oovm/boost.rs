//! 轻量正则匹配引擎，覆盖 Boost 内部（MongoDB `$regex`）实际使用的语法子集。
//!
//! 支持字面量、转义、`.`、字符类（含区间与取反）、`\d`/`\w`/`\s`、锚点 `^`/`$`、
//! 词边界、分组、交替、`*`/`+`/`?`/`{m,n}` 量词，以及 `i`/`m`/`s`/`x` 选项。
//! 匹配采用有限状态回溯，空匹配量词会检测停滞，避免无限循环。

use core::fmt::{self, Display, Formatter};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Default)]
struct Flags {
    case_insensitive: bool,
    multi_line: bool,
    dot_matches_new_line: bool,
    ignore_whitespace: bool,
}

#[derive(Clone, Debug)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
}

#[derive(Clone, Debug)]
enum Expr {
    Empty,
    Char(char),
    Dot,
    Class { negated: bool, items: Vec<ClassItem> },
    Start,
    End,
    WordBoundary(bool),
    Concat(Vec<Expr>),
    Alt(Vec<Expr>),
    Repeat { expr: Box<Expr>, min: usize, max: Option<usize> },
}

/// 正则编译错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexError {
    /// 面向调用方的错误说明。
    pub message: String,
}

impl RegexError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl Display for RegexError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RegexError {}

/// 已编译的正则表达式。
#[derive(Clone, Debug)]
pub struct Regex {
    expr: Expr,
    flags: Flags,
}

impl Regex {
    /// 便捷入口：按默认选项编译。
    pub fn new(pattern: &str) -> Result<Self, RegexError> {
        RegexBuilder::new(pattern).build()
    }

    /// 判断文本中是否存在任意位置的正则匹配。
    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        for start in 0..=chars.len() {
            if !self.ends(&self.expr, &chars, start).is_empty() {
                return true;
            }
        }
        false
    }

    fn ends(&self, expr: &Expr, chars: &[char], pos: usize) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        match expr {
            Expr::Empty => {
                out.insert(pos);
            }
            Expr::Char(expected) => {
                if let Some(&actual) = chars.get(pos)
                    && chars_equal(*expected, actual, self.flags.case_insensitive)
                {
                    out.insert(pos + 1);
                }
            }
            Expr::Dot => {
                if let Some(&actual) = chars.get(pos)
                    && (self.flags.dot_matches_new_line || actual != '\n')
                {
                    out.insert(pos + 1);
                }
            }
            Expr::Class { negated, items } => {
                if let Some(&actual) = chars.get(pos) {
                    let matched = items.iter().any(|item| self.class_matches(item, actual));
                    if matched != *negated {
                        out.insert(pos + 1);
                    }
                }
            }
            Expr::Start => {
                let at_start = pos == 0 || (self.flags.multi_line && chars.get(pos.wrapping_sub(1)) == Some(&'\n'));
                if at_start {
                    out.insert(pos);
                }
            }
            Expr::End => {
                let at_end = pos == chars.len() || (self.flags.multi_line && chars.get(pos) == Some(&'\n'));
                if at_end {
                    out.insert(pos);
                }
            }
            Expr::WordBoundary(expected) => {
                let previous = pos > 0 && chars.get(pos - 1).is_some_and(|ch| is_word(*ch));
                let next = pos < chars.len() && chars.get(pos).is_some_and(|ch| is_word(*ch));
                if (previous != next) == *expected {
                    out.insert(pos);
                }
            }
            Expr::Concat(parts) => {
                let mut current = BTreeSet::from([pos]);
                for part in parts {
                    let mut next = BTreeSet::new();
                    for start in current {
                        for end in self.ends(part, chars, start) {
                            next.insert(end);
                        }
                    }
                    current = next;
                    if current.is_empty() {
                        break;
                    }
                }
                out = current;
            }
            Expr::Alt(branches) => {
                for branch in branches {
                    out.extend(self.ends(branch, chars, pos));
                }
            }
            Expr::Repeat { expr, min, max } => {
                let mut frontier = BTreeSet::from([pos]);
                let mut steps = 0usize;
                let max_steps = max.unwrap_or_else(|| chars.len().saturating_sub(pos).saturating_add((*min).min(10_000)).saturating_add(1));
                loop {
                    if steps >= *min {
                        out.extend(frontier.iter().copied());
                    }
                    if max.is_some_and(|limit| steps >= limit) || steps >= max_steps {
                        break;
                    }
                    let mut next = BTreeSet::new();
                    for &start in &frontier {
                        next.extend(self.ends(expr, chars, start));
                    }
                    if next.is_empty() {
                        break;
                    }
                    steps += 1;
                    if next == frontier {
                        out.extend(next.iter().copied());
                        break;
                    }
                    frontier = next;
                }
            }
        }
        out
    }

    fn class_matches(&self, item: &ClassItem, ch: char) -> bool {
        match item {
            ClassItem::Char(expected) => chars_equal(*expected, ch, self.flags.case_insensitive),
            ClassItem::Range(start, end) => {
                if self.flags.case_insensitive {
                    let folded = fold_char(ch);
                    fold_char(*start) <= folded && folded <= fold_char(*end)
                }
                else {
                    *start <= ch && ch <= *end
                }
            }
            ClassItem::Digit => ch.is_numeric(),
            ClassItem::NotDigit => !ch.is_numeric(),
            ClassItem::Word => is_word(ch),
            ClassItem::NotWord => !is_word(ch),
            ClassItem::Space => ch.is_whitespace(),
            ClassItem::NotSpace => !ch.is_whitespace(),
        }
    }
}

fn fold_char(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

fn chars_equal(left: char, right: char, case_insensitive: bool) -> bool {
    if left == right {
        return true;
    }
    case_insensitive && fold_char(left) == fold_char(right)
}

fn is_word(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// 正则编译构建器。
#[derive(Debug, Clone)]
pub struct RegexBuilder {
    pattern: String,
    flags: Flags,
}

impl RegexBuilder {
    /// 以给定模式创建构建器。
    pub fn new(pattern: &str) -> Self {
        Self { pattern: pattern.to_string(), flags: Flags::default() }
    }

    /// 忽略大小写（`i`）。
    pub fn case_insensitive(&mut self, enabled: bool) -> &mut Self {
        self.flags.case_insensitive = enabled;
        self
    }

    /// 多行锚点（`m`）。
    pub fn multi_line(&mut self, enabled: bool) -> &mut Self {
        self.flags.multi_line = enabled;
        self
    }

    /// 让 `.` 匹配换行（`s`）。
    pub fn dot_matches_new_line(&mut self, enabled: bool) -> &mut Self {
        self.flags.dot_matches_new_line = enabled;
        self
    }

    /// 忽略空白与注释（`x`）。
    pub fn ignore_whitespace(&mut self, enabled: bool) -> &mut Self {
        self.flags.ignore_whitespace = enabled;
        self
    }

    /// 编译正则表达式。
    pub fn build(self) -> Result<Regex, RegexError> {
        let chars: Vec<char> = self.pattern.chars().collect();
        let mut parser = Parser { chars: &chars, pos: 0, flags: self.flags };
        let expr = parser.parse_alt()?;
        parser.skip_ignored();
        if parser.pos < parser.chars.len() {
            return Err(RegexError::new(format!("unexpected `{}` at position {}", parser.chars[parser.pos], parser.pos)));
        }
        Ok(Regex { expr, flags: self.flags })
    }
}

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
    flags: Flags,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn skip_ignored(&mut self) {
        if !self.flags.ignore_whitespace {
            return;
        }
        loop {
            while self.peek().is_some_and(char::is_whitespace) {
                self.pos += 1;
            }
            if self.peek() == Some('#') {
                while let Some(ch) = self.peek() {
                    self.pos += 1;
                    if ch == '\n' {
                        break;
                    }
                }
            }
            else {
                break;
            }
        }
    }

    fn parse_alt(&mut self) -> Result<Expr, RegexError> {
        let mut branches = vec![self.parse_concat()?];
        loop {
            self.skip_ignored();
            if self.peek() == Some('|') {
                self.pos += 1;
                branches.push(self.parse_concat()?);
            }
            else {
                break;
            }
        }
        if branches.len() == 1 {
            Ok(branches.pop().expect("one branch"))
        }
        else {
            Ok(Expr::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<Expr, RegexError> {
        let mut items = Vec::new();
        loop {
            self.skip_ignored();
            match self.peek() {
                None | Some(')') | Some('|') => break,
                _ => items.push(self.parse_repeat()?),
            }
        }
        match items.len() {
            0 => Ok(Expr::Empty),
            1 => Ok(items.pop().expect("one item")),
            _ => Ok(Expr::Concat(items)),
        }
    }

    fn parse_repeat(&mut self) -> Result<Expr, RegexError> {
        let mut atom = self.parse_atom()?;
        loop {
            self.skip_ignored();
            let Some(ch) = self.peek()
            else {
                break;
            };
            let (min, max) = match ch {
                '*' => {
                    self.pos += 1;
                    (0, None)
                }
                '+' => {
                    self.pos += 1;
                    (1, None)
                }
                '?' => {
                    self.pos += 1;
                    (0, Some(1))
                }
                '{' => {
                    let (min, max) = self.parse_brace_quantifier()?;
                    (min, max)
                }
                _ => break,
            };
            if self.peek() == Some('?') {
                self.pos += 1;
            }
            atom = Expr::Repeat { expr: Box::new(atom), min, max };
        }
        Ok(atom)
    }

    fn parse_brace_quantifier(&mut self) -> Result<(usize, Option<usize>), RegexError> {
        self.pos += 1;
        let min = self.parse_number()?;
        let max = match self.peek() {
            Some('}') => {
                self.pos += 1;
                Some(min)
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    None
                }
                else {
                    let max = self.parse_number()?;
                    if self.peek() != Some('}') {
                        return Err(RegexError::new("unterminated repetition quantifier"));
                    }
                    self.pos += 1;
                    Some(max)
                }
            }
            _ => return Err(RegexError::new("malformed repetition quantifier")),
        };
        if max.is_some_and(|max| max < min) {
            return Err(RegexError::new("repetition quantifier upper bound is smaller than lower bound"));
        }
        if min > 100_000 || max.is_some_and(|max| max > 100_000) {
            return Err(RegexError::new("repetition quantifier exceeds supported bound"));
        }
        Ok((min, max))
    }

    fn parse_number(&mut self) -> Result<usize, RegexError> {
        let start = self.pos;
        let mut value = 0usize;
        while let Some(ch) = self.peek() {
            let Some(digit) = ch.to_digit(10) else {
                break;
            };
            value = value.checked_mul(10).and_then(|current| current.checked_add(digit as usize)).ok_or_else(|| RegexError::new("repetition quantifier overflow"))?;
            self.pos += 1;
        }
        if self.pos == start {
            return Err(RegexError::new("expected decimal repetition count"));
        }
        Ok(value)
    }

    fn parse_atom(&mut self) -> Result<Expr, RegexError> {
        self.skip_ignored();
        let Some(ch) = self.next()
        else {
            return Err(RegexError::new("unexpected end of pattern"));
        };
        match ch {
            '(' => {
                if self.peek() == Some('?') {
                    self.pos += 1;
                    if self.peek() == Some(':') {
                        self.pos += 1;
                    }
                    else {
                        return Err(RegexError::new("unsupported group extension"));
                    }
                }
                let inner = self.parse_alt()?;
                if self.next() != Some(')') {
                    return Err(RegexError::new("unclosed group"));
                }
                Ok(inner)
            }
            '[' => self.parse_class(),
            '.' => Ok(Expr::Dot),
            '^' => Ok(Expr::Start),
            '$' => Ok(Expr::End),
            '\\' => self.parse_escape_atom(),
            '*' | '+' | '?' => Err(RegexError::new("repetition operator has no expression")),
            other => Ok(Expr::Char(other)),
        }
    }

    fn parse_escape_atom(&mut self) -> Result<Expr, RegexError> {
        let Some(ch) = self.next()
        else {
            return Err(RegexError::new("trailing backslash in pattern"));
        };
        match ch {
            'd' => Ok(Expr::Class { negated: false, items: vec![ClassItem::Digit] }),
            'D' => Ok(Expr::Class { negated: false, items: vec![ClassItem::NotDigit] }),
            'w' => Ok(Expr::Class { negated: false, items: vec![ClassItem::Word] }),
            'W' => Ok(Expr::Class { negated: false, items: vec![ClassItem::NotWord] }),
            's' => Ok(Expr::Class { negated: false, items: vec![ClassItem::Space] }),
            'S' => Ok(Expr::Class { negated: false, items: vec![ClassItem::NotSpace] }),
            'b' => Ok(Expr::WordBoundary(true)),
            'B' => Ok(Expr::WordBoundary(false)),
            other => Ok(Expr::Char(self.parse_escaped_char(other)?)),
        }
    }

    fn parse_escaped_char(&mut self, first: char) -> Result<char, RegexError> {
        match first {
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'f' => Ok('\u{000C}'),
            'v' => Ok('\u{000B}'),
            '0' => Ok('\0'),
            'x' => {
                let code = self.parse_hex_digits(2)?;
                char::from_u32(code).ok_or_else(|| RegexError::new("invalid hex escape"))
            }
            'u' => {
                if self.peek() == Some('{') {
                    self.pos += 1;
                    let mut code = 0u32;
                    let mut count = 0;
                    while let Some(ch) = self.peek() {
                        if ch == '}' {
                            break;
                        }
                        let digit = ch.to_digit(16).ok_or_else(|| RegexError::new("invalid unicode escape"))?;
                        code = code.checked_mul(16).and_then(|value| value.checked_add(digit)).ok_or_else(|| RegexError::new("unicode escape overflow"))?;
                        count += 1;
                        self.pos += 1;
                    }
                    if count == 0 || self.next() != Some('}') {
                        return Err(RegexError::new("unterminated unicode escape"));
                    }
                    char::from_u32(code).ok_or_else(|| RegexError::new("invalid unicode scalar"))
                }
                else {
                    let code = self.parse_hex_digits(4)?;
                    char::from_u32(code).ok_or_else(|| RegexError::new("invalid unicode escape"))
                }
            }
            other => Ok(other),
        }
    }

    fn parse_hex_digits(&mut self, count: usize) -> Result<u32, RegexError> {
        let mut value = 0u32;
        for _ in 0..count {
            let ch = self.next().ok_or_else(|| RegexError::new("incomplete hex escape"))?;
            let digit = ch.to_digit(16).ok_or_else(|| RegexError::new("invalid hex escape"))?;
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn parse_class(&mut self) -> Result<Expr, RegexError> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        }
        else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        loop {
            self.skip_ignored();
            let Some(ch) = self.peek()
            else {
                return Err(RegexError::new("unclosed character class"));
            };
            if ch == ']' && !first {
                self.pos += 1;
                break;
            }
            if ch == ']' && first {
                // 首个 `]` 作为字面量处理。
                self.pos += 1;
                items.push(ClassItem::Char(']'));
                first = false;
                continue;
            }
            let item = self.parse_class_atom()?;
            if let ClassItem::Char(start) = item {
                self.skip_ignored();
                if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|next| *next != ']') {
                    self.pos += 1;
                    let end = self.parse_class_atom()?;
                    let ClassItem::Char(end) = end
                    else {
                        return Err(RegexError::new("character class range endpoint must be a literal"));
                    };
                    if end < start {
                        return Err(RegexError::new("character class range is inverted"));
                    }
                    items.push(ClassItem::Range(start, end));
                }
                else {
                    items.push(ClassItem::Char(start));
                }
            }
            else {
                items.push(item);
            }
            first = false;
        }
        Ok(Expr::Class { negated, items })
    }

    fn parse_class_atom(&mut self) -> Result<ClassItem, RegexError> {
        self.skip_ignored();
        let Some(ch) = self.next()
        else {
            return Err(RegexError::new("unclosed character class"));
        };
        if ch != '\\' {
            return Ok(ClassItem::Char(ch));
        }
        let Some(escaped) = self.next()
        else {
            return Err(RegexError::new("trailing backslash in character class"));
        };
        let item = match escaped {
            'd' => ClassItem::Digit,
            'D' => ClassItem::NotDigit,
            'w' => ClassItem::Word,
            'W' => ClassItem::NotWord,
            's' => ClassItem::Space,
            'S' => ClassItem::NotSpace,
            other => ClassItem::Char(self.parse_escaped_char(other)?),
        };
        Ok(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_match(pattern: &str, text: &str) -> bool {
        Regex::new(pattern).expect("compile").is_match(text)
    }

    #[test]
    fn literals_classes_and_anchors() {
        assert!(is_match("abc", "xxabcxx"));
        assert!(!is_match("abc", "xxabxx"));
        assert!(is_match("^abc$", "abc"));
        assert!(!is_match("^abc$", "xabc"));
        assert!(is_match("a[0-9]+b", "a123b"));
        assert!(!is_match("a[^0-9]b", "a1b"));
        assert!(is_match("a[^0-9]b", "axb"));
        assert!(is_match("foo|bar", "zzbarzz"));
    }

    #[test]
    fn quantifiers_groups_and_boundaries() {
        assert!(is_match("a{2,3}b", "aaab"));
        assert!(!is_match("a{2,3}b", "ab"));
        assert!(is_match("(ab)+c", "ababc"));
        assert!(is_match("\\bcat\\b", "a cat sat"));
        assert!(!is_match("\\bcat\\b", "concatenate"));
        assert!(is_match("\\d+", "x42y"));
    }

    #[test]
    fn flags_change_matching_semantics() {
        assert!(!is_match("abc", "ABC"));
        let mut builder = RegexBuilder::new("abc");
        builder.case_insensitive(true);
        assert!(builder.build().unwrap().is_match("ABC"));

        let mut builder = RegexBuilder::new("^b$");
        builder.multi_line(true);
        assert!(builder.build().unwrap().is_match("a\nb\nc"));

        let mut builder = RegexBuilder::new("a.b");
        builder.multi_line(false);
        assert!(!builder.build().unwrap().is_match("a\nb"));
        let mut builder = RegexBuilder::new("a.b");
        builder.dot_matches_new_line(true);
        assert!(builder.build().unwrap().is_match("a\nb"));
    }

    #[test]
    fn empty_repeat_terminates() {
        assert!(is_match("(a?)*b", "b"));
        assert!(is_match("()*", "anything"));
        assert!(!is_match("a{3}", "aa"));
    }

    #[test]
    fn rejects_invalid_patterns() {
        assert!(Regex::new("(").is_err());
        assert!(Regex::new("[").is_err());
        assert!(Regex::new("a{3,2}").is_err());
        assert!(Regex::new("*a").is_err());
        assert!(Regex::new("\\").is_err());
    }
}
