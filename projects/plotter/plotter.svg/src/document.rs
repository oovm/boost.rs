//! The SVG document shell: prologue, root element, background, and body.

use crate::{element::SvgElement, format::number};

/// Document-shell choices each writing domain makes for its output.
#[derive(Clone, Debug, Default)]
pub struct SvgDocumentOptions {
    /// Emit the `<?xml ...?>` prologue before the root element.
    pub xml_declaration: bool,
    /// Class carried by the root `<svg>` element, emitted before the size.
    pub class: Option<String>,
    /// Paint of a full-canvas background rect emitted right after the root
    /// opens, or `None` for a transparent canvas.
    pub background: Option<String>,
}

/// A streaming SVG document writer.
///
/// [`Self::begin`] opens `<svg xmlns width height viewBox>` with the fixed
/// attribute order every Plotter consumer relies on; [`Self::finish`] closes
/// the root and hands back the document.
pub struct SvgDocument {
    out: String,
}

impl SvgDocument {
    /// Open a `width` x `height` document.
    pub fn begin(width: f64, height: f64, options: &SvgDocumentOptions) -> Self {
        let mut out = String::new();
        if options.xml_declaration {
            out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        }
        let mut root = SvgElement::new("svg");
        root.string("xmlns", "http://www.w3.org/2000/svg");
        if let Some(class) = &options.class {
            root.string("class", class);
        }
        root.number("width", width);
        root.number("height", height);
        root.string("viewBox", &format!("0 0 {} {}", number(width), number(height)));
        out.push_str(&root.open_tag(0));
        if let Some(paint) = &options.background {
            let mut background = SvgElement::new("rect");
            background.string("width", "100%");
            background.string("height", "100%");
            background.string("fill", paint);
            out.push_str(&background.self_closing(0));
        }
        Self { out }
    }

    /// Append a raw fragment, such as a theme `<style>` block or another
    /// domain-owned markup string. The fragment must already be escaped.
    pub fn raw(&mut self, fragment: &str) -> &mut Self {
        self.out.push_str(fragment);
        self
    }

    /// Append a self-closing element at the given indent depth.
    pub fn element(&mut self, depth: usize, element: &SvgElement) -> &mut Self {
        self.out.push_str(&element.self_closing(depth));
        self
    }

    /// Append an element with escaped text content at the given depth.
    pub fn text_element(&mut self, depth: usize, element: &SvgElement, content: &str) -> &mut Self {
        self.out.push_str(&element.text(depth, content));
        self
    }

    /// Append an opening tag at the given indent depth.
    pub fn open(&mut self, depth: usize, element: &SvgElement) -> &mut Self {
        self.out.push_str(&element.open_tag(depth));
        self
    }

    /// Append a closing tag at the given indent depth.
    pub fn close(&mut self, depth: usize, name: &str) -> &mut Self {
        self.out.push_str(&crate::element::close_tag(name, depth));
        self
    }

    /// Close the root element and return the finished document.
    pub fn finish(&mut self) -> String {
        self.out.push_str("</svg>\n");
        std::mem::take(&mut self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_root_carries_xmlns_size_and_viewbox() {
        let mut document = SvgDocument::begin(240.0, 160.0, &SvgDocumentOptions::default());
        assert_eq!(
            document.finish(),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"240\" height=\"160\" viewBox=\"0 0 240 160\">\n</svg>\n"
        );
    }

    #[test]
    fn class_sits_before_the_size_and_background_follows_the_root() {
        let options = SvgDocumentOptions { xml_declaration: true, class: Some("diagram".to_string()), background: Some("white".to_string()) };
        let mut document = SvgDocument::begin(100.0, 50.0, &options);
        let out = document.finish();
        assert!(out.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" class=\"diagram\" width=\"100\" height=\"50\" viewBox=\"0 0 100 50\">\n"), "{out}");
        assert!(out.contains("<rect width=\"100%\" height=\"100%\" fill=\"white\"/>\n"), "{out}");
    }
}
