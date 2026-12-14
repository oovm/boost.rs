//! Ordered attribute assembly for a single SVG element.

use plotter_types::Transform;

use crate::format::{escape, number};

/// Two-space-per-level document indentation.
fn indent(depth: usize) -> String {
    "  ".repeat(depth)
}

/// An SVG element under construction.
///
/// Attributes keep their insertion order, which is what makes serialized
/// documents byte-stable. Values passed through [`Self::string`] and
/// [`Self::number`] are XML-escaped on output; geometry encodings (`d`,
/// `points`, `transform`, `style`) contain no escapable characters, so one
/// uniform escape rule is safe.
#[derive(Clone, Debug, Default)]
pub struct SvgElement {
    name: String,
    attributes: Vec<(String, String)>,
}

impl SvgElement {
    /// Begin an element with the given tag name.
    pub fn new(name: &str) -> Self {
        Self { name: name.to_string(), attributes: Vec::new() }
    }

    /// The tag name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Add an attribute with an XML-escaped value.
    pub fn string(&mut self, name: &str, value: &str) -> &mut Self {
        self.attributes.push((name.to_string(), escape(value)));
        self
    }

    /// Add a numeric attribute formatted through [`number`].
    pub fn number(&mut self, name: &str, value: f64) -> &mut Self {
        self.attributes.push((name.to_string(), number(value)));
        self
    }

    /// Add a `transform` attribute; an identity transform emits nothing.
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

    /// Render `<name a="v" .../>` at the given indent depth.
    pub fn self_closing(&self, depth: usize) -> String {
        let mut out = indent(depth);
        out.push('<');
        out.push_str(&self.name);
        self.push_attributes(&mut out);
        out.push_str("/>\n");
        out
    }

    /// Render `<name a="v" ...>content</name>` with escaped text content.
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

    /// Render the opening tag `<name a="v" ...>` at the given indent depth.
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

/// Render a closing tag `</name>` at the given indent depth.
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
