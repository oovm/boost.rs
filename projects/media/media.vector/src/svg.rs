//! SVG encoding of the normalized vector representation.
//!
//! A hand-written writer keeps the artifact readable and diffable: one line
//! per shape, no external serializer, no digit noise beyond two decimals.
//! The writer was absorbed from the OpenPaint SVG module with the number and
//! escaping contracts preserved; two semantics are deliberately corrected,
//! both driven by the fact that this encoder reads the same [`NormDoc`] the
//! raster lowering paints:
//! - transparency survives: paints carry `fill-opacity` / `stroke-opacity`
//!   instead of the old `#rrggbb` that silently dropped the alpha channel;
//! - a rounded rect keeps its clamped radius in `rx`, so its stroked outline
//!   is the same rounded boundary the raster path tessellates.
//!
//! Layer opacity is already folded into every paint by `media.vector`, so
//! `<g>` carries identity only, never a second transparency.

use media_types::Error;

use crate::{NormDoc, NormGeometry, NormShape, Rgba};

/// Writes the normalized document as an SVG file, returning the byte count.
pub fn write_svg(doc: &NormDoc, path: &std::path::Path) -> Result<u64, Error> {
    let svg = to_svg_string(doc);
    std::fs::write(path, svg.as_bytes())?;
    Ok(svg.len() as u64)
}

/// Renders the normalized document as an SVG string.
#[must_use]
pub fn to_svg_string(doc: &NormDoc) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\">\n",
        doc.width, doc.height, doc.width, doc.height
    ));
    out.push_str("  <rect width=\"100%\" height=\"100%\"");
    paint(&mut out, Some(doc.background), "fill");
    out.push_str("/>\n");
    for layer in &doc.layers {
        out.push_str(&format!("  <g id=\"{}\">\n", escape(&layer.name)));
        for shape in &layer.shapes {
            out.push_str("    ");
            out.push_str(&element(shape));
            out.push('\n');
        }
        out.push_str("  </g>\n");
    }
    out.push_str("</svg>\n");
    out
}

fn element(shape: &NormShape) -> String {
    let mut out = match &shape.geometry {
        NormGeometry::Outline { points, closed } => {
            let commands: Vec<String> = points
                .iter()
                .enumerate()
                .map(|(index, point)| {
                    let command = if index == 0 { "M" } else { "L" };
                    format!("{command}{} {}", number(point[0]), number(point[1]))
                })
                .collect();
            let mut d = commands.join(" ");
            if *closed {
                d.push_str(" Z");
            }
            format!("<path d=\"{d}\"")
        }
        NormGeometry::RoundRect { origin, size, radius } => {
            let mut out = format!(
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"",
                number(origin[0]),
                number(origin[1]),
                number(size[0]),
                number(size[1])
            );
            if *radius > 0.0 {
                out.push_str(&format!(" rx=\"{}\"", number(*radius)));
            }
            out
        }
        NormGeometry::Disc { center, radius } => {
            format!("<circle cx=\"{}\" cy=\"{}\" r=\"{}\"", number(center[0]), number(center[1]), number(*radius))
        }
    };
    paint(&mut out, shape.fill, "fill");
    paint(&mut out, shape.stroke, "stroke");
    if shape.stroke.is_some() {
        out.push_str(&format!(" stroke-width=\"{}\"", number(shape.width)));
    }
    out.push_str("/>");
    out
}

/// Emits one paint attribute pair: `fill`/`stroke` plus its opacity when the
/// folded alpha is not fully opaque. A fully transparent paint encodes as
/// `none`, matching the raster blend no-op.
fn paint(out: &mut String, color: Option<Rgba>, name: &str) {
    match color {
        None | Some(Rgba([_, _, _, 0])) => out.push_str(&format!(" {name}=\"none\"")),
        Some(color) => {
            let [r, g, b, a] = color.0;
            out.push_str(&format!(" {name}=\"#{r:02x}{g:02x}{b:02x}\""));
            if a < 255 {
                out.push_str(&format!(" {name}-opacity=\"{}\"", alpha(a as f32 / 255.0)));
            }
        }
    }
}

/// Alpha with enough precision to round-trip a byte channel exactly.
fn alpha(value: f32) -> String {
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn number(value: f32) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparency_and_rounded_radius_survive_the_svg_write() {
        let mut doc = crate::VectorDoc::new(64, 48, Rgba([10, 20, 30, 255]));
        doc.add_layer("ink");
        doc.layers[0].opacity = 0.5;
        doc.add_shape(0, crate::Shape::rect([8.0, 8.0], [32.0, 20.0], 6.0).filled(Rgba([255, 0, 0, 128])));
        let svg = to_svg_string(&doc.normalize());
        assert!(svg.contains("<rect x=\"8\" y=\"8\" width=\"32\" height=\"20\" rx=\"6\""), "{svg}");
        assert!(svg.contains("fill=\"#ff0000\" fill-opacity=\"0.502\"") || svg.contains("fill-opacity=\"0.5\""), "{svg}");
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"48\""), "{svg}");
    }
}
