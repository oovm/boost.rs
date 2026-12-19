//! YAML 确定性块级安全子集输出。
//!
//! 输入为中立数据树 [`DataNode`]，不依赖具体序列化库；映射保持节点顺序，
//! 字符串统一输出为双引号标量（JSON 转义与 YAML 双引号转义兼容），每层缩进
//! 两个空格。

/// 中立 YAML 数据节点。
#[derive(Clone, Debug, PartialEq)]
pub enum DataNode {
    /// `null`
    Null,
    /// 布尔值
    Bool(bool),
    /// 有符号整数
    Integer(i64),
    /// 无符号整数
    Unsigned(u64),
    /// 浮点数
    Float(f64),
    /// 字符串
    String(String),
    /// 序列
    Sequence(Vec<DataNode>),
    /// 映射（保持插入顺序）
    Mapping(Vec<(String, DataNode)>),
}

/// 把数据树输出为 YAML 块级文本。
pub fn to_yaml_string(node: &DataNode) -> String {
    let mut out = String::new();
    write_node(node, 0, &mut out);
    out
}

fn write_node(node: &DataNode, indent: usize, out: &mut String) {
    match node {
        DataNode::Mapping(entries) if !entries.is_empty() => {
            for (key, item) in entries {
                push_indent(out, indent);
                out.push_str(&yaml_key(key));
                out.push(':');
                match item {
                    DataNode::Mapping(inner) if !inner.is_empty() => {
                        out.push('\n');
                        write_node(item, indent + 2, out);
                    }
                    DataNode::Sequence(items) if !items.is_empty() => {
                        out.push('\n');
                        write_node(item, indent + 2, out);
                    }
                    _ => {
                        out.push(' ');
                        write_inline(item, out);
                        out.push('\n');
                    }
                }
            }
        }
        DataNode::Sequence(items) if !items.is_empty() => {
            for item in items {
                match item {
                    DataNode::Mapping(entries) if !entries.is_empty() => {
                        let mut first = true;
                        for (key, inner_value) in entries {
                            if first {
                                push_indent(out, indent);
                                out.push_str("- ");
                                first = false;
                            }
                            else {
                                push_indent(out, indent + 2);
                            }
                            out.push_str(&yaml_key(key));
                            out.push(':');
                            match inner_value {
                                DataNode::Mapping(inner) if !inner.is_empty() => {
                                    out.push('\n');
                                    write_node(inner_value, indent + 4, out);
                                }
                                DataNode::Sequence(inner) if !inner.is_empty() => {
                                    out.push('\n');
                                    write_node(inner_value, indent + 4, out);
                                }
                                _ => {
                                    out.push(' ');
                                    write_inline(inner_value, out);
                                    out.push('\n');
                                }
                            }
                        }
                    }
                    DataNode::Sequence(inner) if !inner.is_empty() => {
                        push_indent(out, indent);
                        out.push_str("-\n");
                        write_node(item, indent + 2, out);
                    }
                    _ => {
                        push_indent(out, indent);
                        out.push_str("- ");
                        write_inline(item, out);
                        out.push('\n');
                    }
                }
            }
        }
        _ => {
            write_inline(node, out);
            out.push('\n');
        }
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn yaml_key(key: &str) -> String {
    let simple = !key.is_empty()
        && key.chars().enumerate().all(|(index, ch)| match index {
            0 => ch.is_ascii_alphabetic() || ch == '_',
            _ => ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'),
        });
    let reserved = matches!(key.to_ascii_lowercase().as_str(), "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~");
    if simple && !reserved {
        key.to_string()
    }
    else {
        quoted(key)
    }
}

fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn write_inline(node: &DataNode, out: &mut String) {
    match node {
        DataNode::Null => out.push_str("null"),
        DataNode::Bool(true) => out.push_str("true"),
        DataNode::Bool(false) => out.push_str("false"),
        DataNode::Integer(value) => out.push_str(&value.to_string()),
        DataNode::Unsigned(value) => out.push_str(&value.to_string()),
        DataNode::Float(value) => out.push_str(&format_float(*value)),
        DataNode::String(text) => out.push_str(&quoted(text)),
        DataNode::Sequence(items) if items.is_empty() => out.push_str("[]"),
        DataNode::Mapping(entries) if entries.is_empty() => out.push_str("{}"),
        // 非空容器由块级路径处理；这里仅作兜底输出。
        DataNode::Sequence(_) | DataNode::Mapping(_) => out.push_str("null"),
    }
}

fn format_float(value: f64) -> String {
    if value.is_nan() {
        return ".nan".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { ".inf".to_string() } else { "-.inf".to_string() };
    }
    let text = value.to_string();
    if text.contains('.') || text.contains('e') || text.contains('E') {
        text
    }
    else {
        format!("{text}.0")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_deterministic_block_subset() {
        let node = DataNode::Mapping(vec![
            ("foo".to_string(), DataNode::Unsigned(42)),
            ("bar".to_string(), DataNode::String("baz".to_string())),
            ("nested".to_string(), DataNode::Mapping(vec![("ok".to_string(), DataNode::Bool(true))])),
        ]);
        assert_eq!(to_yaml_string(&node), "foo: 42\nbar: \"baz\"\nnested:\n  ok: true\n");

        let list = DataNode::Sequence(vec![
            DataNode::Mapping(vec![
                ("name".to_string(), DataNode::String("a".to_string())),
                ("tags".to_string(), DataNode::Sequence(vec![DataNode::String("x".to_string()), DataNode::String("y".to_string())])),
            ]),
            DataNode::Mapping(vec![
                ("name".to_string(), DataNode::String("b".to_string())),
                ("tags".to_string(), DataNode::Sequence(vec![])),
            ]),
            DataNode::String("plain".to_string()),
        ]);
        assert_eq!(
            to_yaml_string(&list),
            "- name: \"a\"\n  tags:\n    - \"x\"\n    - \"y\"\n- name: \"b\"\n  tags: []\n- \"plain\"\n"
        );

        let tricky = DataNode::Mapping(vec![
            ("a b".to_string(), DataNode::String("line\nbreak".to_string())),
            ("true".to_string(), DataNode::Integer(1)),
            ("quote\"d".to_string(), DataNode::Null),
        ]);
        let text = to_yaml_string(&tricky);
        assert!(text.contains("\"a b\": \"line\\nbreak\""), "{text}");
        assert!(text.contains("\"true\": 1"), "{text}");
        assert!(text.contains("\"quote\\\"d\": null"), "{text}");
    }
}
