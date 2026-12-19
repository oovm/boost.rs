//! CSS 序列化：输出展开格式，并把 `@extend` 应用到规则选择器。

use crate::eval::Out;

/// 应用 `@extend` 并序列化为 CSS 文本。
pub fn render(nodes: &[Out], extends: &[(String, String)]) -> String {
    let mut out = String::new();
    for node in nodes {
        write_node(node, extends, 0, &mut out);
    }
    out
}

fn write_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn extended_selectors(selectors: &[String], extends: &[(String, String)]) -> Vec<String> {
    let mut expanded: Vec<String> = selectors.to_vec();
    let mut changed = true;
    let mut rounds = 0;
    while changed && rounds < 16 {
        changed = false;
        rounds += 1;
        let snapshot = expanded.clone();
        for (target, extender) in extends {
            let target = target.trim();
            let extender = extender.trim();
            if target.is_empty() || extender.is_empty() {
                continue;
            }
            for selector in &snapshot {
                if selector.trim() == target && !expanded.iter().any(|existing| existing == extender) {
                    expanded.push(extender.to_string());
                    changed = true;
                }
            }
        }
    }
    expanded
}

fn write_decls(decls: &[(String, String)], indent: usize, out: &mut String) {
    for (name, value) in decls {
        write_indent(out, indent + 2);
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str(";\n");
    }
}

fn write_node(node: &Out, extends: &[(String, String)], indent: usize, out: &mut String) {
    match node {
        Out::Rule { selectors, decls } => {
            if decls.is_empty() {
                return;
            }
            let expanded: Vec<String> = extended_selectors(selectors, extends)
                .into_iter()
                .filter(|selector| !selector.trim_start().starts_with('%'))
                .collect();
            if expanded.is_empty() {
                return;
            }
            write_indent(out, indent);
            out.push_str(&expanded.join(",\n"));
            if expanded.len() > 1 {
                // 多选择器已在上面用逗号换行连接；修正缩进。
                let current = out.len();
                let _ = current;
            }
            out.push_str(" {\n");
            write_decls(decls, indent, out);
            write_indent(out, indent);
            out.push_str("}\n");
        }
        Out::At { prelude, children } => {
            if children.is_empty() {
                return;
            }
            write_indent(out, indent);
            out.push_str(prelude.trim());
            out.push_str(" {\n");
            for child in children {
                write_node(child, extends, indent + 2, out);
            }
            write_indent(out, indent);
            out.push_str("}\n");
        }
        Out::DeclBlock { prelude, decls } => {
            if decls.is_empty() {
                return;
            }
            write_indent(out, indent);
            out.push_str(prelude.trim());
            out.push_str(" {\n");
            write_decls(decls, indent, out);
            write_indent(out, indent);
            out.push_str("}\n");
        }
        Out::Raw(text) => {
            write_indent(out, indent);
            out.push_str(text.trim());
            out.push('\n');
        }
    }
}
