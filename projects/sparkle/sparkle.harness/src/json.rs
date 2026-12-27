//! 最小 JSON 文本输出工具（只写不读，零第三方依赖）。

pub fn escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn opt_string(value: Option<&str>) -> String {
    match value {
        Some(v) => escape(v),
        None => "null".to_string(),
    }
}

pub fn opt_u64(value: Option<u64>) -> String {
    match value {
        Some(v) => v.to_string(),
        None => "null".to_string(),
    }
}

pub fn string_array(items: &[String]) -> String {
    let inner = items.iter().map(|s| escape(s)).collect::<Vec<_>>().join(",");
    format!("[{inner}]")
}

pub fn bool_str(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}
