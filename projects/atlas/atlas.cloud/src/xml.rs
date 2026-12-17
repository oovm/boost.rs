//! 对象存储列举响应的极简 XML 读取：只处理扁平标签与文本转义，不引入 XML 依赖。

/// 把响应体转成字符串（非法 UTF-8 用替换字符，不因局部坏字节丢弃整页）。
pub(crate) fn text_of(body: &[u8]) -> String {
    String::from_utf8_lossy(body).into_owned()
}

/// 提取所有 `<tag>...</tag>` 内部文本；忽略自闭合标签与缺失闭合的片段。
pub(crate) fn tag_values(xml: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut values = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after_open = &rest[start + open.len()..];
        let Some(end) = after_open.find(&close) else {
            break;
        };
        values.push(unescape(&after_open[..end]));
        rest = &after_open[end + close.len()..];
    }
    values
}

/// 提取第一个 `<tag>...</tag>` 的内部文本。
pub(crate) fn first_tag(xml: &str, tag: &str) -> Option<String> {
    tag_values(xml, tag).into_iter().next()
}

/// 解码常见 XML 实体。
pub(crate) fn unescape(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(index) = rest.find('&') {
        output.push_str(&rest[..index]);
        let after = &rest[index..];
        let Some(end) = after.find(';') else {
            output.push_str(after);
            return output;
        };
        let entity = &after[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => None,
        };
        match decoded {
            Some(ch) => output.push(ch),
            None => output.push_str(&after[..=end]),
        }
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    output
}
