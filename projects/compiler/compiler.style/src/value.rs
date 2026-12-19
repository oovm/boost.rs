//! SCSS 值层：数值运算、颜色、列表/map 与内置函数。

/// 大写十六进制颜色。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    /// 红通道 0..=255。
    pub r: f64,
    /// 绿通道 0..=255。
    pub g: f64,
    /// 蓝通道 0..=255。
    pub b: f64,
    /// 透明度 0..=1。
    pub a: f64,
}

impl Color {
    /// 输出为 CSS 颜色文本；不透明用 `#rrggbb`，否则用 `rgba()`。
    pub fn to_css(self) -> String {
        let r = self.r.round().clamp(0.0, 255.0) as u8;
        let g = self.g.round().clamp(0.0, 255.0) as u8;
        let b = self.b.round().clamp(0.0, 255.0) as u8;
        if self.a >= 0.999_9 {
            format!("#{r:02x}{g:02x}{b:02x}")
        }
        else {
            let alpha = format_number((self.a.clamp(0.0, 1.0) * 1000.0).round() / 1000.0);
            format!("rgba({r}, {g}, {b}, {alpha})")
        }
    }
}

/// 按顶层分隔符切分（忽略引号、括号与插值中的分隔符）。
pub fn split_top_level(input: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'[' => bracket += 1,
            b']' => bracket -= 1,
            b'#' if index + 1 < bytes.len() && bytes[index + 1] == b'{' => {
                // 插值块按平衡花括号跳过。
                let mut depth = 0i32;
                index += 1;
                while index < bytes.len() {
                    match bytes[index] {
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
            }
            _ => {
                if paren == 0 && bracket == 0 && byte == sep as u8 {
                    out.push(&input[start..index]);
                    start = index + sep.len_utf8();
                }
            }
        }
        index += 1;
    }
    out.push(&input[start..]);
    out
}

/// 查找顶层字符位置。
pub fn find_top_level(input: &str, target: char) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut quote: Option<u8> = None;
    let mut paren = 0i32;
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'(' => paren += 1,
            b')' => paren -= 1,
            _ => {
                if paren == 0 && byte == target as u8 {
                    return Some(index);
                }
            }
        }
        index += 1;
    }
    None
}

/// 去掉包裹的成对引号。
pub fn strip_quotes(input: &str) -> &str {
    let trimmed = input.trim();
    if trimmed.len() >= 2 {
        let first = trimmed.as_bytes()[0];
        let last = trimmed.as_bytes()[trimmed.len() - 1];
        if (first == b'"' || first == b'\'') && first == last {
            return &trimmed[1..trimmed.len() - 1];
        }
    }
    trimmed
}

/// 数字格式化为无多余尾零的文本。
pub fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    if (value - value.round()).abs() < 1e-9 {
        return format!("{}", value.round() as i64);
    }
    let text = format!("{value:.6}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" { "0".to_string() } else { trimmed.to_string() }
}

/// SCSS 真值判断：只有 `false` 与 `null`（及空括号）为假。
pub fn is_truthy(value: &str) -> bool {
    let trimmed = value.trim();
    !(trimmed.is_empty() || trimmed == "false" || trimmed == "null" || trimmed == "()")
}

/// 比较两个值：数值按单位与大小比较，其余按去引号文本比较。
pub fn compare_values(left: &str, op: &str, right: &str) -> bool {
    let left = left.trim();
    let right = right.trim();
    if let (Some((ln, lu)), Some((rn, ru))) = (parse_number_unit(left), parse_number_unit(right)) {
        if lu == ru || lu.is_empty() || ru.is_empty() {
            return match op {
                "==" => (ln - rn).abs() < 1e-9,
                "!=" => (ln - rn).abs() >= 1e-9,
                "<" => ln < rn,
                "<=" => ln <= rn,
                ">" => ln > rn,
                ">=" => ln >= rn,
                _ => false,
            };
        }
    }
    match op {
        "==" => strip_quotes(left) == strip_quotes(right),
        "!=" => strip_quotes(left) != strip_quotes(right),
        _ => false,
    }
}

/// 解析数字与单位后缀；不是单个数值时返回 None。
pub fn parse_number_unit(input: &str) -> Option<(f64, String)> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut index = 0usize;
    if bytes[index] == b'+' || bytes[index] == b'-' {
        index += 1;
    }
    let mut digits = false;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
        digits = true;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
            digits = true;
        }
    }
    if !digits {
        return None;
    }
    if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
        let save = index;
        index += 1;
        if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
            index += 1;
        }
        let mut exp_digits = false;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
            exp_digits = true;
        }
        if !exp_digits {
            index = save;
        }
    }
    let number: f64 = text[..index].parse().ok()?;
    let unit = text[index..].trim();
    if unit.chars().any(|ch| !(ch.is_ascii_alphabetic() || ch == '%')) {
        return None;
    }
    Some((number, unit.to_string()))
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f64, String),
    Op(char),
    Open,
    Close,
}

fn tokenize_math(input: &str) -> Option<Vec<Token>> {
    let bytes = input.as_bytes();
    let mut index = 0usize;
    let mut tokens = Vec::new();
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'(' {
            tokens.push(Token::Open);
            index += 1;
            continue;
        }
        if byte == b')' {
            tokens.push(Token::Close);
            index += 1;
            continue;
        }
        if matches!(byte, b'+' | b'-' | b'*' | b'/') {
            tokens.push(Token::Op(byte as char));
            index += 1;
            continue;
        }
        if byte.is_ascii_digit() || byte == b'.' {
            let start = index;
            while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'.') {
                index += 1;
            }
            if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
                let save = index;
                index += 1;
                if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
                    index += 1;
                }
                while index < bytes.len() && bytes[index].is_ascii_digit() {
                    index += 1;
                }
                if index == save + 1 {
                    index = save;
                }
            }
            let number: f64 = input[start..index].parse().ok()?;
            let unit_start = index;
            while index < bytes.len() && (bytes[index].is_ascii_alphabetic() || bytes[index] == b'%') {
                index += 1;
            }
            tokens.push(Token::Number(number, input[unit_start..index].to_string()));
            continue;
        }
        return None;
    }
    Some(tokens)
}

struct MathParser {
    tokens: Vec<Token>,
    position: usize,
}

impl MathParser {
    fn parse_add(&mut self) -> Option<Option<(f64, String)>> {
        let mut left = self.parse_mul()?;
        loop {
            match self.tokens.get(self.position) {
                Some(Token::Op(op @ ('+' | '-'))) => {
                    let op = *op;
                    self.position += 1;
                    let right = self.parse_mul()?;
                    left = match (left, right) {
                        (Some((ln, lu)), Some((rn, ru))) => {
                            let unit = if !lu.is_empty() && lu != ru && !ru.is_empty() { None } else if !lu.is_empty() { Some(lu) } else { Some(ru) };
                            unit.map(|unit| (if op == '+' { ln + rn } else { ln - rn }, unit))
                        }
                        _ => None,
                    };
                }
                _ => break,
            }
        }
        Some(left)
    }

    fn parse_mul(&mut self) -> Option<Option<(f64, String)>> {
        let mut left = self.parse_unary()?;
        loop {
            match self.tokens.get(self.position) {
                Some(Token::Op(op @ ('*' | '/'))) => {
                    let op = *op;
                    self.position += 1;
                    let right = self.parse_unary()?;
                    left = match (left, right) {
                        (Some((ln, lu)), Some((rn, ru))) => {
                            if op == '*' {
                                if !lu.is_empty() && !ru.is_empty() { None } else { Some((ln * rn, if !lu.is_empty() { lu } else { ru })) }
                            }
                            else if rn.abs() < f64::EPSILON {
                                None
                            }
                            else if !lu.is_empty() && !ru.is_empty() {
                                if lu == ru { Some((ln / rn, String::new())) } else { None }
                            }
                            else {
                                Some((ln / rn, if !lu.is_empty() { lu } else { ru }))
                            }
                        }
                        _ => None,
                    };
                }
                _ => break,
            }
        }
        Some(left)
    }

    fn parse_unary(&mut self) -> Option<Option<(f64, String)>> {
        match self.tokens.get(self.position) {
            Some(Token::Op('-')) => {
                self.position += 1;
                let inner = self.parse_unary()?;
                Some(inner.map(|(value, unit)| (-value, unit)))
            }
            Some(Token::Op('+')) => {
                self.position += 1;
                self.parse_unary()
            }
            Some(Token::Open) => {
                self.position += 1;
                let inner = self.parse_add()?;
                if matches!(self.tokens.get(self.position), Some(Token::Close)) {
                    self.position += 1;
                    Some(inner)
                }
                else {
                    Some(None)
                }
            }
            Some(Token::Number(value, unit)) => {
                let result = (value.clone(), unit.clone());
                self.position += 1;
                Some(Some(result))
            }
            _ => Some(None),
        }
    }
}

/// 尝试把整段文本作为算术表达式求值；失败时返回 None（调用方保留原文）。
pub fn eval_arithmetic(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() || text.contains('$') || text.contains('#') {
        return None;
    }
    // 无空格的斜杠（如 font 简写）按 CSS 字面斜杠保留。
    let stripped: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    if stripped.contains('/') && !text.contains(' ') && !text.contains('(') {
        return None;
    }
    let tokens = tokenize_math(text)?;
    if tokens.is_empty() {
        return None;
    }
    let has_op = tokens.iter().any(|token| matches!(token, Token::Op('+' | '-' | '*' | '/')));
    if !has_op {
        return None;
    }
    let mut parser = MathParser { tokens, position: 0 };
    let result = parser.parse_add()?;
    if parser.position != parser.tokens.len() {
        return None;
    }
    let (value, unit) = result?;
    Some(format!("{}{unit}", format_number(value)))
}

/// 解析 CSS 颜色文本。
pub fn parse_color(input: &str) -> Option<Color> {
    let text = input.trim().to_ascii_lowercase();
    if let Some(hex) = text.strip_prefix('#') {
        let digits: Vec<u32> = hex.chars().map(|ch| ch.to_digit(16)).collect::<Option<Vec<_>>>()?;
        let (r, g, b, a) = match digits.len() {
            3 => ((digits[0] * 17) as f64, (digits[1] * 17) as f64, (digits[2] * 17) as f64, 1.0),
            4 => ((digits[0] * 17) as f64, (digits[1] * 17) as f64, (digits[2] * 17) as f64, (digits[3] * 17) as f64 / 255.0),
            6 => ((digits[0] * 16 + digits[1]) as f64, (digits[2] * 16 + digits[3]) as f64, (digits[4] * 16 + digits[5]) as f64, 1.0),
            8 => ((digits[0] * 16 + digits[1]) as f64, (digits[2] * 16 + digits[3]) as f64, (digits[4] * 16 + digits[5]) as f64, (digits[6] * 16 + digits[7]) as f64 / 255.0),
            _ => return None,
        };
        return Some(Color { r, g, b, a });
    }
    if let Some(rest) = text.strip_prefix("rgba(").or_else(|| text.strip_prefix("rgb(")) {
        let inner = rest.strip_suffix(')')?;
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() != 3 && parts.len() != 4 {
            return None;
        }
        let channel = |part: &str| -> Option<f64> {
            if let Some(pct) = part.strip_suffix('%') {
                Some(pct.trim().parse::<f64>().ok()? * 2.55)
            }
            else {
                Some(part.parse::<f64>().ok()?)
            }
        };
        let a = if parts.len() == 4 {
            let part = parts[3];
            if let Some(pct) = part.strip_suffix('%') { pct.parse::<f64>().ok()? / 100.0 } else { part.parse::<f64>().ok()? }
        }
        else {
            1.0
        };
        return Some(Color { r: channel(parts[0])?, g: channel(parts[1])?, b: channel(parts[2])?, a });
    }
    let named = match text.as_str() {
        "black" => (0.0, 0.0, 0.0, 1.0),
        "white" => (255.0, 255.0, 255.0, 1.0),
        "red" => (255.0, 0.0, 0.0, 1.0),
        "green" => (0.0, 128.0, 0.0, 1.0),
        "blue" => (0.0, 0.0, 255.0, 1.0),
        "lime" => (0.0, 255.0, 0.0, 1.0),
        "yellow" => (255.0, 255.0, 0.0, 1.0),
        "orange" => (255.0, 165.0, 0.0, 1.0),
        "purple" => (128.0, 0.0, 128.0, 1.0),
        "pink" => (255.0, 192.0, 203.0, 1.0),
        "gray" | "grey" => (128.0, 128.0, 128.0, 1.0),
        "silver" => (192.0, 192.0, 192.0, 1.0),
        "maroon" => (128.0, 0.0, 0.0, 1.0),
        "olive" => (128.0, 128.0, 0.0, 1.0),
        "teal" => (0.0, 128.0, 128.0, 1.0),
        "navy" => (0.0, 0.0, 128.0, 1.0),
        "aqua" | "cyan" => (0.0, 255.0, 255.0, 1.0),
        "fuchsia" | "magenta" => (255.0, 0.0, 255.0, 1.0),
        "transparent" => (0.0, 0.0, 0.0, 0.0),
        _ => return None,
    };
    Some(Color { r: named.0, g: named.1, b: named.2, a: named.3 })
}

fn rgb_to_hsl(color: Color) -> (f64, f64, f64) {
    let r = color.r / 255.0;
    let g = color.g / 255.0;
    let b = color.b / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if (max - min).abs() < 1e-9 {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if (max - r).abs() < 1e-9 {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) / 6.0
    }
    else if (max - g).abs() < 1e-9 {
        ((b - r) / d + 2.0) / 6.0
    }
    else {
        ((r - g) / d + 4.0) / 6.0
    };
    (h, s, l)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let hue_to_rgb = |p: f64, q: f64, mut t: f64| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        }
        else if t < 0.5 {
            q
        }
        else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        }
        else {
            p
        }
    };
    if s.abs() < 1e-9 {
        let v = (l * 255.0).clamp(0.0, 255.0);
        return (v, v, v);
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    (
        hue_to_rgb(p, q, h + 1.0 / 3.0) * 255.0,
        hue_to_rgb(p, q, h) * 255.0,
        hue_to_rgb(p, q, h - 1.0 / 3.0) * 255.0,
    )
}

fn parse_number_arg(text: &str) -> Option<f64> {
    parse_number_unit(text).map(|(value, _)| value)
}

fn parse_alpha_arg(text: &str) -> Option<f64> {
    let (value, unit) = parse_number_unit(text)?;
    if unit == "%" { Some(value / 100.0) } else { Some(value) }
}

pub(crate) fn parse_list_items(input: &str) -> Vec<String> {
    let trimmed = input.trim();
    let inner = trimmed.strip_prefix('(').and_then(|rest| rest.strip_suffix(')')).unwrap_or(trimmed);
    if inner.trim().is_empty() {
        return Vec::new();
    }
    let comma_parts = split_top_level(inner, ',');
    if comma_parts.len() > 1 {
        return comma_parts.iter().map(|part| part.trim().to_string()).filter(|part| !part.is_empty()).collect();
    }
    split_top_level(inner, ' ').iter().flat_map(|chunk| split_top_level(chunk, '\t').to_vec()).map(|part| part.trim().to_string()).filter(|part| !part.is_empty()).collect()
}

fn parse_map(input: &str) -> Option<Vec<(String, String)>> {
    let trimmed = input.trim();
    let inner = trimmed.strip_prefix('(')?.strip_suffix(')')?;
    if inner.trim().is_empty() {
        return Some(Vec::new());
    }
    let mut entries = Vec::new();
    for part in split_top_level(inner, ',') {
        if part.trim().is_empty() {
            continue;
        }
        let colon = find_top_level(part, ':')?;
        entries.push((part[..colon].trim().to_string(), part[colon + 1..].trim().to_string()));
    }
    Some(entries)
}

/// 把逗号或空格分隔的列表规范为逗号分隔文本，供 `join` 等函数使用。
fn join_list(left: &str, right: &str, separator: char) -> String {
    let mut items = parse_list_items(left);
    items.extend(parse_list_items(right));
    items.join(&format!("{separator} "))
}

/// 内置 SCSS 函数求值；参数已经完成变量替换。未知函数返回 None（调用方保留原调用）。
pub fn evaluate_builtin(name: &str, args: &[String]) -> Option<String> {
    let arg = |index: usize| args.get(index).map(String::as_str).unwrap_or("");
    match name {
        "rgb" => {
            if args.len() != 3 {
                return None;
            }
            let channel = |text: &str| {
                if let Some(pct) = text.trim().strip_suffix('%') { pct.trim().parse::<f64>().ok().map(|v| v * 2.55) }
                else { text.trim().parse::<f64>().ok() }
            };
            Some(Color { r: channel(arg(0))?, g: channel(arg(1))?, b: channel(arg(2))?, a: 1.0 }.to_css())
        }
        "rgba" => {
            if args.len() == 2 {
                let color = parse_color(arg(0))?;
                let alpha = parse_alpha_arg(arg(1))?;
                return Some(Color { a: alpha, ..color }.to_css());
            }
            if args.len() == 4 {
                let channel = |text: &str| {
                    if let Some(pct) = text.trim().strip_suffix('%') { pct.trim().parse::<f64>().ok().map(|v| v * 2.55) }
                    else { text.trim().parse::<f64>().ok() }
                };
                return Some(Color { r: channel(arg(0))?, g: channel(arg(1))?, b: channel(arg(2))?, a: parse_alpha_arg(arg(3))? }.to_css());
            }
            None
        }
        "hsl" | "hsla" => {
            let h = parse_number_arg(arg(0))? / 360.0;
            let s = parse_number_arg(arg(1))? / 100.0;
            let l = parse_number_arg(arg(2))? / 100.0;
            let a = if args.len() == 4 { parse_alpha_arg(arg(3))? } else { 1.0 };
            let (r, g, b) = hsl_to_rgb(h, s, l);
            Some(Color { r, g, b, a }.to_css())
        }
        "lighten" | "darken" | "saturate" | "desaturate" | "adjust-hue" => {
            let color = parse_color(arg(0))?;
            let (mut h, mut s, mut l) = rgb_to_hsl(color);
            let amount = parse_number_arg(arg(1))?;
            match name {
                "lighten" => l = (l + amount / 100.0).clamp(0.0, 1.0),
                "darken" => l = (l - amount / 100.0).clamp(0.0, 1.0),
                "saturate" => s = (s + amount / 100.0).clamp(0.0, 1.0),
                "desaturate" => s = (s - amount / 100.0).clamp(0.0, 1.0),
                "adjust-hue" => h = (h + amount / 360.0).rem_euclid(1.0),
                _ => {}
            }
            let (r, g, b) = hsl_to_rgb(h, s, l);
            Some(Color { r, g, b, a: color.a }.to_css())
        }
        "fade-in" | "opacify" => {
            let color = parse_color(arg(0))?;
            let amount = parse_number_arg(arg(1))?;
            Some(Color { a: (color.a + amount).clamp(0.0, 1.0), ..color }.to_css())
        }
        "fade-out" | "transparentize" => {
            let color = parse_color(arg(0))?;
            let amount = parse_number_arg(arg(1))?;
            Some(Color { a: (color.a - amount).clamp(0.0, 1.0), ..color }.to_css())
        }
        "mix" => {
            let first = parse_color(arg(0))?;
            let second = parse_color(arg(1))?;
            let weight = if args.len() >= 3 { parse_number_arg(arg(2))? / 100.0 } else { 0.5 };
            let mix = |a: f64, b: f64| a * weight + b * (1.0 - weight);
            Some(Color { r: mix(first.r, second.r), g: mix(first.g, second.g), b: mix(first.b, second.b), a: mix(first.a, second.a) }.to_css())
        }
        "invert" | "complement" => {
            let color = parse_color(arg(0))?;
            if name == "invert" {
                Some(Color { r: 255.0 - color.r, g: 255.0 - color.g, b: 255.0 - color.b, a: color.a }.to_css())
            }
            else {
                let (h, s, l) = rgb_to_hsl(color);
                let (r, g, b) = hsl_to_rgb((h + 0.5).rem_euclid(1.0), s, l);
                Some(Color { r, g, b, a: color.a }.to_css())
            }
        }
        "quote" => Some(format!("\"{}\"", strip_quotes(arg(0)))),
        "unquote" => Some(strip_quotes(arg(0)).to_string()),
        "to-upper-case" => Some(arg(0).to_uppercase()),
        "to-lower-case" => Some(arg(0).to_lowercase()),
        "str-length" => Some(format_number(strip_quotes(arg(0)).chars().count() as f64)),
        "str-slice" => {
            let text: Vec<char> = strip_quotes(arg(0)).chars().collect();
            let start = parse_number_arg(arg(1))? as isize;
            let total = text.len() as isize;
            let start_index = if start < 0 { total + start } else { start - 1 }.clamp(0, total) as usize;
            let end_raw = if args.len() >= 3 { parse_number_arg(arg(2))? as isize } else { -1 };
            let end_index = if end_raw < 0 { (total + end_raw + 1).clamp(0, total) as usize } else { end_raw.clamp(0, total) as usize };
            Some(text[start_index..end_index.max(start_index)].iter().collect())
        }
        "str-index" => {
            let text = strip_quotes(arg(0));
            let needle = strip_quotes(arg(1));
            Some(text.find(needle).map(|index| format_number((text[..index].chars().count() + 1) as f64)).unwrap_or_else(|| "null".to_string()))
        }
        "length" => Some(format_number(parse_list_items(arg(0)).len() as f64)),
        "nth" => {
            let items = parse_list_items(arg(0));
            let index = parse_number_arg(arg(1))? as isize;
            let resolved = if index < 0 { items.len() as isize + index } else { index - 1 };
            items.get(resolved.max(0) as usize).cloned()
        }
        "join" => Some(join_list(arg(0), arg(1), ' ')),
        "append" => {
            let mut items = parse_list_items(arg(0));
            items.push(arg(1).trim().to_string());
            Some(items.join(" "))
        }
        "index" => {
            let items = parse_list_items(arg(0));
            let needle = arg(1).trim();
            Some(items.iter().position(|item| item == needle).map(|index| format_number((index + 1) as f64)).unwrap_or_else(|| "null".to_string()))
        }
        "map-get" => {
            let entries = parse_map(arg(0))?;
            entries.into_iter().find(|(key, _)| key == arg(1).trim()).map(|(_, value)| value)
        }
        "map-has-key" => {
            let entries = parse_map(arg(0))?;
            Some(entries.iter().any(|(key, _)| key == arg(1).trim()).to_string())
        }
        "map-keys" => {
            let entries = parse_map(arg(0))?;
            Some(entries.into_iter().map(|(key, _)| key).collect::<Vec<_>>().join(", "))
        }
        "map-values" => {
            let entries = parse_map(arg(0))?;
            Some(entries.into_iter().map(|(_, value)| value).collect::<Vec<_>>().join(", "))
        }
        "map-merge" => {
            let mut entries = parse_map(arg(0))?;
            for (key, value) in parse_map(arg(1))? {
                if let Some(existing) = entries.iter_mut().find(|(existing, _)| *existing == key) {
                    existing.1 = value;
                }
                else {
                    entries.push((key, value));
                }
            }
            Some(format!("({})", entries.iter().map(|(key, value)| format!("{key}: {value}")).collect::<Vec<_>>().join(", ")))
        }
        "abs" => Some(format!("{}{}", format_number(parse_number_arg(arg(0))?.abs()), parse_number_unit(arg(0))?.1)),
        "ceil" => Some(format!("{}{}", format_number(parse_number_arg(arg(0))?.ceil()), parse_number_unit(arg(0))?.1)),
        "floor" => Some(format!("{}{}", format_number(parse_number_arg(arg(0))?.floor()), parse_number_unit(arg(0))?.1)),
        "round" => Some(format!("{}{}", format_number(parse_number_arg(arg(0))?.round()), parse_number_unit(arg(0))?.1)),
        "percentage" => Some(format!("{}%", format_number(parse_number_arg(arg(0))? * 100.0))),
        "unit" => Some(format!("\"{}\"", parse_number_unit(arg(0))?.1)),
        "unitless" => Some(parse_number_unit(arg(0))?.1.is_empty().to_string()),
        "min" | "max" => {
            let mut best: Option<(f64, String)> = None;
            for value in args {
                let (number, unit) = parse_number_unit(value)?;
                best = match best {
                    None => Some((number, unit)),
                    Some((current, current_unit)) => {
                        if current_unit != unit && !current_unit.is_empty() && !unit.is_empty() {
                            return None;
                        }
                        let pick = if name == "min" { number < current } else { number > current };
                        if pick { Some((number, unit)) } else { Some((current, current_unit)) }
                    }
                };
            }
            best.map(|(number, unit)| format!("{}{unit}", format_number(number)))
        }
        _ => None,
    }
}
