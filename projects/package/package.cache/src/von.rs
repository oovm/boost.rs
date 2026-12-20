//! 缓存索引的 VON 书写器。
//!
//! 上游通用序列化器输出的是 `key=value` 方言，与读取端接受的 `key: value` 形状不同，因此这里手写。

use std::collections::BTreeMap;

fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// 渲染 `{ packages: { "<name>@<version>": "<path>", … } }`。
pub(crate) fn render_package_index(packages: &BTreeMap<String, String>) -> String {
    let mut out = String::from("{\n");
    if !packages.is_empty() {
        out.push_str("    packages: {\n");
        for (key, path) in packages {
            out.push_str("        \"");
            out.push_str(&escape(key));
            out.push_str("\": \"");
            out.push_str(&escape(path));
            out.push_str("\",\n");
        }
        out.push_str("    },\n");
    }
    out.push_str("}\n");
    out
}
