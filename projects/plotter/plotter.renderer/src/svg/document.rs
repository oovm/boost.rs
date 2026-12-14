//! SVG 文档外壳：声明、根元素、背景与正文。

use super::{element::SvgElement, format::number};

/// 各写出领域对文档外壳的选择。
#[derive(Clone, Debug, Default)]
pub struct SvgDocumentOptions {
    /// 在根元素之前输出 `<?xml ...?>` 声明。
    pub xml_declaration: bool,
    /// 根 `<svg>` 携带的 class，排在尺寸属性之前。
    pub class: Option<String>,
    /// 紧跟根元素输出的整幅背景 rect 的笔刷；`None` 表示透明画布。
    pub background: Option<String>,
}

/// 流式 SVG 文档写出器。
///
/// [`Self::begin`] 按所有消费者依赖的固定属性顺序打开
/// `<svg xmlns width height viewBox>`；[`Self::finish`] 收拢根元素并交还文档。
pub struct SvgDocument {
    out: String,
}

impl SvgDocument {
    /// 打开一个 `width` x `height` 的文档。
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

    /// 追加一段原始片段，例如主题 `<style>` 块等领域自有的标记。
    /// 片段必须已完成转义。
    pub fn raw(&mut self, fragment: &str) -> &mut Self {
        self.out.push_str(fragment);
        self
    }

    /// 在指定缩进层追加一个自闭合元素。
    pub fn element(&mut self, depth: usize, element: &SvgElement) -> &mut Self {
        self.out.push_str(&element.self_closing(depth));
        self
    }

    /// 在指定缩进层追加一个带转义文本内容的元素。
    pub fn text_element(&mut self, depth: usize, element: &SvgElement, content: &str) -> &mut Self {
        self.out.push_str(&element.text(depth, content));
        self
    }

    /// 在指定缩进层追加一个开始标签。
    pub fn open(&mut self, depth: usize, element: &SvgElement) -> &mut Self {
        self.out.push_str(&element.open_tag(depth));
        self
    }

    /// 在指定缩进层追加一个结束标签。
    pub fn close(&mut self, depth: usize, name: &str) -> &mut Self {
        self.out.push_str(&super::element::close_tag(name, depth));
        self
    }

    /// 收拢根元素并返回完成的文档。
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
