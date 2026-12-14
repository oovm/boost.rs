//! Abstract 2D vector drawing primitives, independent of any output format.
//!
//! [`Shape2d`] and [`Paint2d`] are the shared drawing vocabulary every Plotter
//! scene lowers into before serialization: the SVG writer encodes them into
//! markup, other backends consume the same model. No serialization method
//! lives on these types — formats consume them.

use crate::{Color, PathData, Point, Rect, Size};

/// Horizontal alignment of a text position relative to the glyphs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAnchor {
    /// The position is the left edge of the text.
    #[default]
    Start,
    /// The position is the horizontal center of the text.
    Middle,
    /// The position is the right edge of the text.
    End,
}

/// Font attributes for a [`Shape2d::Text`].
#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    /// Optional font family name.
    pub family: Option<String>,
    /// Font size in scene units. Must be positive.
    pub size: f64,
    /// Optional numeric font weight.
    pub weight: Option<u16>,
    /// Horizontal alignment relative to the position.
    pub anchor: TextAnchor,
}

/// One drawable 2D primitive in display coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape2d {
    /// A straight segment. Fill never applies.
    Line {
        /// Segment start.
        from: Point,
        /// Segment end.
        to: Point,
    },
    /// A connected sequence of segments, optionally closed.
    Polyline {
        /// Vertices in order.
        points: Vec<Point>,
        /// Whether the last vertex connects back to the first.
        closed: bool,
    },
    /// An axis-aligned rectangle, optionally with rounded corners.
    Rect {
        /// Rectangle in local coordinates.
        rect: Rect,
        /// Corner radius, or `None` for sharp corners.
        radius: Option<f64>,
    },
    /// A circle defined by its center and radius.
    Circle {
        /// Circle center.
        center: Point,
        /// Radius.
        radius: f64,
    },
    /// An ellipse defined by its center and horizontal and vertical radii.
    Ellipse {
        /// Ellipse center.
        center: Point,
        /// Horizontal (`width`) and vertical (`height`) radii.
        radii: Size,
    },
    /// An arbitrary path of line and curve commands.
    Path(PathData),
    /// A single line of text.
    Text {
        /// Position on the text baseline.
        position: Point,
        /// Text content.
        content: String,
        /// Font attributes.
        font: FontSpec,
    },
    /// An embedded image placed into a rectangle. Carries its own opacity.
    Image {
        /// Placement rectangle.
        rect: Rect,
        /// Resource location.
        href: String,
        /// Optional MIME type.
        mime: Option<String>,
        /// Opacity in the inclusive range `0.0..=1.0`.
        opacity: f64,
    },
}

/// Fill and stroke attributes for a shape.
#[derive(Clone, Debug, PartialEq)]
pub struct Paint2d {
    /// Interior paint, or `None` for an unfilled shape.
    pub fill: Option<Color>,
    /// Outline paint, or `None` for no outline.
    pub stroke: Option<Color>,
    /// Outline width in scene units. Only meaningful when `stroke` is set.
    pub stroke_width: f64,
    /// Dash pattern `[on, off]` in scene units, or `None` for a solid stroke.
    pub dash: Option<(f64, f64)>,
    /// Opacity in the inclusive range `0.0..=1.0`.
    pub opacity: f64,
}

impl Paint2d {
    /// A filled shape with no outline.
    pub fn filled(fill: Color) -> Self {
        Self { fill: Some(fill), stroke: None, stroke_width: 1.0, dash: None, opacity: 1.0 }
    }

    /// A stroked shape with no fill.
    pub fn stroked(stroke: Color, stroke_width: f64) -> Self {
        Self { fill: None, stroke: Some(stroke), stroke_width, dash: None, opacity: 1.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paint_constructors_default_the_unused_slots() {
        let fill = Paint2d::filled(Color::BLACK);
        assert_eq!(fill.stroke, None);
        assert_eq!(fill.opacity, 1.0);
        let stroke = Paint2d::stroked(Color::WHITE, 2.0);
        assert_eq!(stroke.fill, None);
        assert_eq!(stroke.stroke_width, 2.0);
    }
}
