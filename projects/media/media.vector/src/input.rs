//! The host input contract: serde shapes, defaults and validation.
//!
//! These types absorb the OpenPaint N-API's `DocDto`/`LayerDto`/`ShapeDto`
//! defaults and rules — the wire shape is unchanged, but the authoritative
//! behavior moved out of the binding: white background, `"layer"` names,
//! opacity clamped to `0..=1`, stroke width `2.0`, and — the deliberate
//! correction — a malformed hex colour is an explicit `invalid_input` error
//! instead of the binding's silent drop of the paint.
//!
//! Bindings extract host values, deserialize one of these specs and call
//! [`VectorSpec::build`]; they must not re-implement defaults or validation.

use geometry::{Rgba, parse};
use media_types::Error;

use crate::doc::{Shape, VectorDoc};

/// Background used when a document omits one. Absorbed from the binding layer.
pub const DEFAULT_BACKGROUND: Rgba = Rgba([255, 255, 255, 255]);
/// Layer name used when a layer omits one.
pub const DEFAULT_LAYER_NAME: &str = "layer";
/// Stroke width used when a shape omits one.
pub const DEFAULT_STROKE_WIDTH: f32 = 2.0;

fn default_background() -> Option<String> {
    None
}

fn default_name() -> String {
    DEFAULT_LAYER_NAME.to_string()
}

fn default_width() -> f32 {
    DEFAULT_STROKE_WIDTH
}

/// A whole document as the host sends it.
#[derive(Debug, data_model::FromData)]
pub struct VectorSpec {
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_background")]
    pub background: Option<String>,
    #[serde(default)]
    pub layers: Vec<LayerSpec>,
}

impl VectorSpec {
    /// Applies the input contract and builds the domain document.
    ///
    /// A present-but-malformed colour, a non-finite number or an unknown
    /// shape kind is an `invalid_input` error; absent fields take the
    /// documented defaults.
    pub fn build(&self) -> Result<VectorDoc, Error> {
        let background = match self.background.as_deref() {
            Some(text) => parse_color("background", Some(text))?.expect("Some input parses to Some"),
            None => DEFAULT_BACKGROUND,
        };
        let mut doc = VectorDoc::new(self.width, self.height, background);
        for layer in &self.layers {
            layer.validate()?;
            let index = doc.add_layer(layer.name.clone());
            // Safe: add_layer just pushed this index.
            let target = doc.layer_mut(index).expect("layer just added");
            target.opacity = layer.opacity.clamp(0.0, 1.0);
            target.visible = layer.visible;
            for shape in &layer.shapes {
                target.shapes.push(shape.build()?);
            }
        }
        Ok(doc)
    }
}

/// One layer as the host sends it.
#[derive(Debug, data_model::FromData)]
pub struct LayerSpec {
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "one")]
    pub opacity: f32,
    #[serde(default = "one_bool")]
    pub visible: bool,
    #[serde(default)]
    pub shapes: Vec<ShapeSpec>,
}

impl LayerSpec {
    fn validate(&self) -> Result<(), Error> {
        if !self.opacity.is_finite() {
            return Err(Error::invalid_input(format!("layer opacity {} must be finite", self.opacity)));
        }
        Ok(())
    }
}

fn one() -> f32 {
    1.0
}

fn one_bool() -> bool {
    true
}

/// One shape as the host sends it. The wire discriminant (`kind`, kebab-case)
/// matches the historical binding DTO exactly.
#[derive(Debug, data_model::FromData)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ShapeSpec {
    Path {
        points: Vec<[f32; 2]>,
        #[serde(default)]
        smooth: bool,
        #[serde(default)]
        closed: bool,
        #[serde(default)]
        fill: Option<String>,
        #[serde(default)]
        stroke: Option<String>,
        #[serde(default = "default_width")]
        width: f32,
    },
    Rect {
        origin: [f32; 2],
        size: [f32; 2],
        #[serde(default)]
        radius: f32,
        #[serde(default)]
        fill: Option<String>,
        #[serde(default)]
        stroke: Option<String>,
        #[serde(default = "default_width")]
        width: f32,
    },
    Circle {
        center: [f32; 2],
        radius: f32,
        #[serde(default)]
        fill: Option<String>,
        #[serde(default)]
        stroke: Option<String>,
        #[serde(default = "default_width")]
        width: f32,
    },
}

impl ShapeSpec {
    fn build(&self) -> Result<Shape, Error> {
        match self {
            Self::Path { points, smooth, closed, fill, stroke, width } => {
                check_points("points", points)?;
                check_finite("width", *width)?;
                let mut shape = Shape::path(points.clone());
                if *smooth {
                    shape = shape.smooth();
                }
                if *closed {
                    shape = shape.closed();
                }
                if let Some(color) = parse_color("fill", fill.as_deref())? {
                    shape = shape.filled(color);
                }
                if let Some(color) = parse_color("stroke", stroke.as_deref())? {
                    shape = shape.stroked(color, *width);
                }
                Ok(shape)
            }
            Self::Rect { origin, size, radius, fill, stroke, width } => {
                check_point("origin", origin)?;
                check_point("size", size)?;
                check_finite("radius", *radius)?;
                check_finite("width", *width)?;
                let mut shape = Shape::rect(*origin, *size, *radius);
                if let Some(color) = parse_color("fill", fill.as_deref())? {
                    shape = shape.filled(color);
                }
                if let Some(color) = parse_color("stroke", stroke.as_deref())? {
                    shape = shape.stroked(color, *width);
                }
                Ok(shape)
            }
            Self::Circle { center, radius, fill, stroke, width } => {
                check_point("center", center)?;
                check_finite("radius", *radius)?;
                check_finite("width", *width)?;
                let mut shape = Shape::circle(*center, *radius);
                if let Some(color) = parse_color("fill", fill.as_deref())? {
                    shape = shape.filled(color);
                }
                if let Some(color) = parse_color("stroke", stroke.as_deref())? {
                    shape = shape.stroked(color, *width);
                }
                Ok(shape)
            }
        }
    }
}

/// Parses a paint colour, rejecting malformed input explicitly. `None` means
/// "no paint"; a present string that does not parse is an error, replacing
/// the binding layer's silent drop.
fn parse_color(field: &str, input: Option<&str>) -> Result<Option<Rgba>, Error> {
    match input {
        None => Ok(None),
        Some(text) => parse(text).map(Some).ok_or_else(|| Error::invalid_input(format!("{field}: invalid color '{text}'"))),
    }
}

fn check_finite(field: &str, value: f32) -> Result<(), Error> {
    if value.is_finite() { Ok(()) } else { Err(Error::invalid_input(format!("{field}: {value} must be finite"))) }
}

fn check_point(field: &str, point: &[f32; 2]) -> Result<(), Error> {
    check_finite(field, point[0])?;
    check_finite(field, point[1])
}

fn check_points(field: &str, points: &[[f32; 2]]) -> Result<(), Error> {
    for point in points {
        check_point(field, point)?;
    }
    Ok(())
}

