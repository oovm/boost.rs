//! G → SVG: the single encoding of the abstract 2D primitives into markup.
//!
//! Every drawable shape, its paint slots, and its attribute order are defined
//! once here. Scene families lower their node models into [`Shape2d`] and
//! [`Paint2d`] (format-neutral, from `plotter-types`) and call
//! [`write_shape`]; no caller hand-assembles primitive markup anymore.

use plotter_types::{Paint2d, Shape2d, TextAnchor, Transform};

use super::{
    color::css,
    document::SvgDocument,
    element::SvgElement,
    format::{number, points_attr},
    path::path_d,
};

/// How a shape takes its paint when a theme palette is in play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaintMode {
    /// No palette: paint is emitted as presentation attributes.
    Inline,
    /// Paint comes only from the embedded palette; no paint attributes.
    Themed,
    /// Paint is authored per instance and emitted as an inline `style`,
    /// which outranks the palette rule.
    Authored,
}

/// The SVG `text-anchor` keyword for an abstract anchor.
fn anchor_keyword(anchor: TextAnchor) -> &'static str {
    match anchor {
        TextAnchor::Start => "start",
        TextAnchor::Middle => "middle",
        TextAnchor::End => "end",
    }
}

/// Serialize one primitive at the given indent depth.
///
/// Attribute order is fixed per shape kind: caller attributes (ids, semantic
/// metadata) come first, then geometry, then `transform`, then paint. A
/// `Line` never carries a fill slot. `paint` is `None` for shapes that carry
/// their own opacity, such as [`Shape2d::Image`].
pub fn write_shape(
    document: &mut SvgDocument,
    depth: usize,
    shape: &Shape2d,
    attributes: &[(&str, &str)],
    transform: Transform,
    paint: Option<&Paint2d>,
    mode: PaintMode,
) {
    match shape {
        Shape2d::Text { position, content, font } => {
            let mut element = SvgElement::new("text");
            push_caller_attributes(&mut element, attributes);
            element.number("x", position.x);
            element.number("y", position.y);
            element.transform(transform);
            if let Some(family) = &font.family {
                element.string("font-family", family);
            }
            element.number("font-size", font.size);
            if let Some(weight) = font.weight {
                element.string("font-weight", &weight.to_string());
            }
            element.string("text-anchor", anchor_keyword(font.anchor));
            if let Some(paint) = paint {
                push_text_paint(&mut element, font, paint, mode);
            }
            document.text_element(depth, &element, content);
        }
        Shape2d::Image { rect, href, mime, opacity } => {
            let mut element = SvgElement::new("image");
            push_caller_attributes(&mut element, attributes);
            push_rect(&mut element, *rect, None);
            element.string("href", href);
            if let Some(mime) = mime {
                element.string("data-mime", mime);
            }
            element.transform(transform);
            if *opacity != 1.0 {
                element.number("opacity", *opacity);
            }
            document.element(depth, &element);
        }
        other => {
            let mut element = SvgElement::new(match other {
                Shape2d::Line { .. } => "line",
                Shape2d::Polyline { closed: false, .. } => "polyline",
                Shape2d::Polyline { .. } => "polygon",
                Shape2d::Rect { .. } => "rect",
                Shape2d::Circle { .. } => "circle",
                Shape2d::Ellipse { .. } => "ellipse",
                Shape2d::Path(_) => "path",
                _ => unreachable!("text and image are matched above"),
            });
            push_caller_attributes(&mut element, attributes);
            match other {
                Shape2d::Line { from, to } => {
                    element.number("x1", from.x);
                    element.number("y1", from.y);
                    element.number("x2", to.x);
                    element.number("y2", to.y);
                }
                Shape2d::Polyline { points, .. } => {
                    element.string("points", &points_attr(points.iter().map(|point| (point.x, point.y))));
                }
                Shape2d::Rect { rect, radius } => push_rect(&mut element, *rect, *radius),
                Shape2d::Circle { center, radius } => {
                    element.number("cx", center.x);
                    element.number("cy", center.y);
                    element.number("r", *radius);
                }
                Shape2d::Ellipse { center, radii } => {
                    element.number("cx", center.x);
                    element.number("cy", center.y);
                    element.number("rx", radii.width);
                    element.number("ry", radii.height);
                }
                Shape2d::Path(path) => {
                    element.string("d", &path_d(path));
                }
                _ => unreachable!("text and image are matched above"),
            }
            element.transform(transform);
            if let Some(paint) = paint {
                let include_fill = !matches!(other, Shape2d::Line { .. });
                push_shape_paint(&mut element, paint, include_fill, mode);
            }
            document.element(depth, &element);
        }
    }
}

fn push_caller_attributes(element: &mut SvgElement, attributes: &[(&str, &str)]) {
    for (name, value) in attributes {
        element.string(name, value);
    }
}

fn push_rect(element: &mut SvgElement, rect: plotter_types::Rect, radius: Option<f64>) {
    element.number("x", rect.x);
    element.number("y", rect.y);
    element.number("width", rect.width);
    element.number("height", rect.height);
    if let Some(radius) = radius {
        element.number("rx", radius);
    }
}

fn push_shape_paint(element: &mut SvgElement, paint: &Paint2d, include_fill: bool, mode: PaintMode) {
    if paint.fill.is_none() && paint.stroke.is_none() {
        // Inline declarations beat the role palette, which otherwise paints
        // every shape element with the theme fill.
        element.string("style", "fill:none;stroke:none");
        if paint.opacity != 1.0 {
            element.number("opacity", paint.opacity);
        }
        return;
    }
    match mode {
        PaintMode::Inline => {
            if include_fill {
                match paint.fill {
                    Some(color) => element.string("fill", &css(color)),
                    None => element.string("fill", "none"),
                };
            }
            if let Some(stroke) = paint.stroke {
                element.string("stroke", &css(stroke));
            }
            if paint.opacity != 1.0 {
                element.number("opacity", paint.opacity);
            }
        }
        PaintMode::Themed => {}
        PaintMode::Authored => {
            let mut inline = String::new();
            // Authored marks declare both paint slots so the palette rule
            // cannot fill a stroked series or outline a filled bar.
            let _ = std::fmt::write(
                &mut inline,
                format_args!("fill: {};", if include_fill { paint.fill.map_or("none".to_string(), css) } else { "none".to_string() }),
            );
            let _ = std::fmt::write(&mut inline, format_args!("stroke: {};", paint.stroke.map_or("none".to_string(), css)));
            if paint.opacity != 1.0 {
                let _ = std::fmt::write(&mut inline, format_args!("opacity: {};", number(paint.opacity)));
            }
            element.string("style", inline.trim_end_matches(';'));
        }
    }
    if paint.stroke.is_some() {
        element.number("stroke-width", paint.stroke_width);
    }
    if let Some((on, off)) = paint.dash {
        element.string("stroke-dasharray", &format!("{} {}", number(on), number(off)));
    }
}

fn push_text_paint(element: &mut SvgElement, font: &plotter_types::FontSpec, paint: &Paint2d, mode: PaintMode) {
    match mode {
        PaintMode::Inline => {
            if let Some(fill) = paint.fill {
                element.string("fill", &css(fill));
            }
            if paint.opacity != 1.0 {
                element.number("opacity", paint.opacity);
            }
        }
        PaintMode::Themed => {}
        PaintMode::Authored => {
            let mut inline = String::new();
            // An authored figure may name the face it paints with (the SMuFL
            // music face, for one). The presentation attribute loses to the
            // palette's `text { font-family: … }` rule, so the name repeats in
            // the inline style, which outranks it.
            if let Some(family) = &font.family {
                let _ = std::fmt::write(&mut inline, format_args!("font-family: {family};"));
            }
            let _ = std::fmt::write(&mut inline, format_args!("fill: {};", paint.fill.map_or("none".to_string(), css)));
            if paint.opacity != 1.0 {
                let _ = std::fmt::write(&mut inline, format_args!("opacity: {};", number(paint.opacity)));
            }
            element.string("style", inline.trim_end_matches(';'));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plotter_types::{Color, FontSpec, PathData, Point, Rect, Size};

    fn document() -> SvgDocument {
        SvgDocument::begin(100.0, 100.0, &super::super::document::SvgDocumentOptions::default())
    }

    #[test]
    fn shape_order_is_attributes_geometry_transform_paint() {
        let mut document = document();
        let paint = Paint2d { fill: Some(Color::WHITE), stroke: Some(Color::BLACK), stroke_width: 1.5, dash: None, opacity: 1.0 };
        write_shape(
            &mut document,
            0,
            &Shape2d::Rect { rect: Rect::new(1.0, 2.0, 30.0, 40.0), radius: Some(6.0) },
            &[("id", "box")],
            Transform::IDENTITY,
            Some(&paint),
            PaintMode::Inline,
        );
        assert_eq!(
            document.finish(),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\" viewBox=\"0 0 100 100\">\n<rect id=\"box\" x=\"1\" y=\"2\" width=\"30\" height=\"40\" rx=\"6\" fill=\"#ffffff\" stroke=\"#000000\" stroke-width=\"1.5\"/>\n</svg>\n"
        );
    }

    #[test]
    fn line_never_carries_fill() {
        let mut document = document();
        write_shape(
            &mut document,
            0,
            &Shape2d::Line { from: Point::new(0.0, 0.0), to: Point::new(10.0, 10.0) },
            &[],
            Transform::IDENTITY,
            Some(&Paint2d::stroked(Color::BLACK, 2.0)),
            PaintMode::Inline,
        );
        assert!(document.finish().contains("<line x1=\"0\" y1=\"0\" x2=\"10\" y2=\"10\" stroke=\"#000000\" stroke-width=\"2\"/>"));
    }

    #[test]
    fn closed_polyline_is_a_polygon() {
        let mut document = document();
        write_shape(
            &mut document,
            0,
            &Shape2d::Polyline { points: vec![Point::new(1.0, 1.0), Point::new(2.0, 1.0), Point::new(1.5, 2.0)], closed: true },
            &[],
            Transform::IDENTITY,
            Some(&Paint2d::filled(Color::BLACK)),
            PaintMode::Inline,
        );
        assert!(document.finish().contains("<polygon points=\"1,1 2,1 1.5,2\" fill=\"#000000\"/>"));
    }

    #[test]
    fn themed_shapes_carry_no_paint_attributes() {
        let mut document = document();
        write_shape(
            &mut document,
            0,
            &Shape2d::Circle { center: Point::new(10.0, 10.0), radius: 4.0 },
            &[("class", "diagram-node")],
            Transform::IDENTITY,
            Some(&Paint2d::filled(Color::WHITE)),
            PaintMode::Themed,
        );
        assert!(document.finish().contains("<circle class=\"diagram-node\" cx=\"10\" cy=\"10\" r=\"4\"/>"));
    }

    #[test]
    fn authored_shapes_declare_both_paint_slots() {
        let mut document = document();
        write_shape(
            &mut document,
            0,
            &Shape2d::Path(PathData::new().move_to(Point::new(0.0, 0.0)).line_to(Point::new(4.0, 4.0))),
            &[],
            Transform::IDENTITY,
            Some(&Paint2d { fill: None, stroke: Some(Color::BLACK), stroke_width: 1.0, dash: Some((3.0, 2.0)), opacity: 0.5 }),
            PaintMode::Authored,
        );
        assert!(
            document.finish().contains(
                "<path d=\"M0 0 L4 4\" style=\"fill: none;stroke: #000000;opacity: 0.5\" stroke-width=\"1\" stroke-dasharray=\"3 2\"/>"
            )
        );
    }

    #[test]
    fn text_and_image_encode_font_and_resource_slots() {
        let mut document = document();
        let font = FontSpec { family: Some("monospace".to_string()), size: 12.0, weight: Some(600), anchor: TextAnchor::Middle };
        write_shape(
            &mut document,
            0,
            &Shape2d::Text { position: Point::new(1.0, 2.0), content: "A & B".to_string(), font },
            &[],
            Transform::IDENTITY,
            Some(&Paint2d { fill: Some(Color::BLACK), stroke: None, stroke_width: 1.0, dash: None, opacity: 1.0 }),
            PaintMode::Inline,
        );
        let mut images = document;
        write_shape(
            &mut images,
            0,
            &Shape2d::Image {
                rect: Rect::new(5.0, 5.0, 10.0, 10.0),
                href: "a&b.png".to_string(),
                mime: Some("image/png".to_string()),
                opacity: 0.75,
            },
            &[],
            Transform::IDENTITY,
            None,
            PaintMode::Inline,
        );
        let out = images.finish();
        assert!(out.contains("<text x=\"1\" y=\"2\" font-family=\"monospace\" font-size=\"12\" font-weight=\"600\" text-anchor=\"middle\" fill=\"#000000\">A &amp; B</text>"), "{out}");
        assert!(
            out.contains("<image x=\"5\" y=\"5\" width=\"10\" height=\"10\" href=\"a&amp;b.png\" data-mime=\"image/png\" opacity=\"0.75\"/>"),
            "{out}"
        );
    }

    #[test]
    fn empty_paint_degrades_to_a_beating_style() {
        let mut document = document();
        write_shape(
            &mut document,
            0,
            &Shape2d::Ellipse { center: Point::new(1.0, 1.0), radii: Size::new(2.0, 3.0) },
            &[],
            Transform::IDENTITY,
            Some(&Paint2d { fill: None, stroke: None, stroke_width: 1.0, dash: None, opacity: 0.5 }),
            PaintMode::Themed,
        );
        assert!(document.finish().contains("<ellipse cx=\"1\" cy=\"1\" rx=\"2\" ry=\"3\" style=\"fill:none;stroke:none\" opacity=\"0.5\"/>"));
    }
}
