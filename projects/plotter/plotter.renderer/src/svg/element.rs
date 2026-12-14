//! 单个 SVG 元素的有序属性装配。

use plotter_types::Transform;

use super::format::{escape, number};

/// 两级空格一层的文档缩进。
fn indent(depth: usize) -> String {
    "  ".repeat(depth)
}

/// 构造中的 SVG 元素。
///
/// 属性保持插入顺序，这是序列化文档逐字节稳定的前提。经 [`Self::string`] 与
/// [`Self::number`] 写入的值在输出时统一做 XML 转义；几何编码（`d`、`points`、
/// `transform`、`style`）不含可转义字符，因此一条转义规则对全部属性都安全。
#[derive(Clone, Debug, Default)]
pub struct SvgElement {
    name: String,
    attributes: Vec<(String, String)>,
}

impl SvgElement {
    /// 以给定标签名开始一个元素。
    pub fn new(name: &str) -> Self {
        Self { name: name.to_string(), attributes: Vec::new() }
    }

    /// 标签名。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 追加一个值经 XML 转义的字符串属性。
    pub fn string(&mut self, name: &str, value: &str) -> &mut Self {
        self.attributes.push((name.to_string(), escape(value)));
        self
    }

    /// 追加一个经 [`number`] 格式化的数值属性。
    pub fn number(&mut self, name: &str, value: f64) -> &mut Self {
        self.attributes.push((name.to_string(), number(value)));
        self
    }

    /// 追加 `transform` 属性；恒等变换不产生任何输出。
    pub fn transform(&mut self, transform: Transform) -> &mut Self {
        if transform.is_identity() {
            return self;
        }
        let mut matrix = String::from("matrix(");
        for (index, value) in [transform.a(), transform.b(), transform.c(), transform.d(), transform.e(), transform.f()].iter().enumerate() {
            if index > 0 {
                matrix.push_str(", ");
            }
            matrix.push_str(&number(*value));
        }
        matrix.push(')');
        self.attributes.push(("transform".to_string(), matrix));
        self
    }

    /// 渲染指定缩进层的 `<name a="v" .../>`。
    pub fn self_closing(&self, depth: usize) -> String {
        let mut out = indent(depth);
        out.push('<');
        out.push_str(&self.name);
        self.push_attributes(&mut out);
        out.push_str("/>\n");
        out
    }

    /// 渲染 `<name a="v" ...>content</name>`，文本内容自动转义。
    pub fn text(&self, depth: usize, content: &str) -> String {
        let mut out = indent(depth);
        out.push('<');
        out.push_str(&self.name);
        self.push_attributes(&mut out);
        out.push('>');
        out.push_str(&escape(content));
        out.push_str("</");
        out.push_str(&self.name);
        out.push_str(">\n");
        out
    }

    /// 渲染指定缩进层的开始标签 `<name a="v" ...>`。
    pub fn open_tag(&self, depth: usize) -> String {
        let mut out = indent(depth);
        out.push('<');
        out.push_str(&self.name);
        self.push_attributes(&mut out);
        out.push_str(">\n");
        out
    }

    fn push_attributes(&self, out: &mut String) {
        for (name, value) in &self.attributes {
            out.push(' ');
            out.push_str(name);
            out.push_str("=\"");
            out.push_str(value);
            out.push('"');
        }
    }
}

/// 渲染指定缩进层的结束标签 `</name>`。
pub fn close_tag(name: &str, depth: usize) -> String {
    let mut out = indent(depth);
    out.push_str("</");
    out.push_str(name);
    out.push_str(">\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_keep_insertion_order() {
        let mut rect = SvgElement::new("rect");
        rect.number("x", 1.0).number("y", 2.0).string("fill", "#ffffff");
        assert_eq!(rect.self_closing(0), "<rect x=\"1\" y=\"2\" fill=\"#ffffff\"/>\n");
    }

    #[test]
    fn text_content_is_escaped() {
        let mut label = SvgElement::new("text");
        label.number("x", 0.0);
        assert_eq!(label.text(1, "<A> & \"B\""), "  <text x=\"0\">&lt;A&gt; &amp; &quot;B&quot;</text>\n");
    }

    #[test]
    fn identity_transform_emits_nothing() {
        let mut group = SvgElement::new("g");
        group.transform(Transform::IDENTITY);
        assert_eq!(group.open_tag(0), "<g>\n");

        let mut moved = SvgElement::new("g");
        moved.transform(Transform::translate(20.0, 10.0));
        assert_eq!(moved.open_tag(1), "  <g transform=\"matrix(1, 0, 0, 1, 20, 10)\">\n");
    }

    #[test]
    fn close_tag_indents() {
        assert_eq!(close_tag("g", 2), "    </g>\n");
    }
}
