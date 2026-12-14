//! Deterministic SVG serialization and scene validation.
//!
//! This module keeps only the document-scene policy: validation, semantic
//! attributes, clip wrappers, and the theme palette hooks. Nodes are lowered
//! into the abstract 2D vocabulary (`Shape2d` / `Paint2d` from
//! `plotter-types`); the shared SVG writer kernel in `plotter-renderer` owns
//! the per-primitive markup — tag, attribute order, numbers, escaping, and
//! colors — so no scene family hand-assembles SVG anymore.

use std::fmt::Write as _;

use plotter_renderer::svg::{PaintMode, SvgDocument, SvgDocumentOptions, SvgElement, write_shape};
use plotter_types::{DiagramTheme, FontSpec, Paint2d, PathData, Point, Rect, Shape2d, Size, ThemeTokens, Transform};

use crate::{
    error::SceneError,
    scene::{DisplayScene, MarkerShape, NodeKind, SceneNode, SemanticRole, ShapeStyle, TextStyle},
};

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

pub(crate) fn validate_scene(scene: &DisplayScene) -> Result<(), SceneError> {
    validate_extent(scene.size, "scene.size")?;
    for (index, node) in scene.nodes.iter().enumerate() {
        validate_node(node, &format!("scene.nodes[{index}]"))?;
    }
    Ok(())
}

fn validate_node(node: &SceneNode, context: &str) -> Result<(), SceneError> {
    validate_transform(node.transform, &format!("{context}.transform"))?;
    if let Some(clip) = node.clip {
        validate_rect(clip, &format!("{context}.clip"))?;
    }
    if let Some(hit_region) = node.hit_region {
        validate_rect(hit_region, &format!("{context}.hit_region"))?;
    }

    match &node.kind {
        NodeKind::Group { children, opacity } => {
            validate_opacity(*opacity, &format!("{context}.opacity"))?;
            for (index, child) in children.iter().enumerate() {
                validate_node(child, &format!("{context}.children[{index}]"))?;
            }
        }
        NodeKind::Path { path, style } => {
            validate_path(path, &format!("{context}.path"))?;
            validate_shape_style(style, &format!("{context}.style"))?;
        }
        NodeKind::Line { from, to, style } => {
            validate_point(*from, &format!("{context}.from"))?;
            validate_point(*to, &format!("{context}.to"))?;
            validate_shape_style(style, &format!("{context}.style"))?;
        }
        NodeKind::Rect { rect, style } => {
            validate_rect(*rect, &format!("{context}.rect"))?;
            validate_shape_style(style, &format!("{context}.style"))?;
        }
        NodeKind::RoundedRect { rect, radius, style } => {
            validate_rect(*rect, &format!("{context}.rect"))?;
            validate_non_negative(*radius, &format!("{context}.radius"))?;
            validate_shape_style(style, &format!("{context}.style"))?;
        }
        NodeKind::Ellipse { center, radii, style } => {
            validate_point(*center, &format!("{context}.center"))?;
            validate_extent(*radii, &format!("{context}.radii"))?;
            validate_shape_style(style, &format!("{context}.style"))?;
        }
        NodeKind::Text { position, style, .. } => {
            validate_point(*position, &format!("{context}.position"))?;
            validate_text_style(style, &format!("{context}.style"))?;
        }
        NodeKind::Image { rect, opacity, .. } => {
            validate_rect(*rect, &format!("{context}.rect"))?;
            validate_opacity(*opacity, &format!("{context}.opacity"))?;
        }
        NodeKind::Marker { at, size, style, .. } => {
            validate_point(*at, &format!("{context}.at"))?;
            validate_non_negative(*size, &format!("{context}.size"))?;
            validate_shape_style(style, &format!("{context}.style"))?;
        }
    }
    Ok(())
}

fn validate_shape_style(style: &ShapeStyle, context: &str) -> Result<(), SceneError> {
    validate_opacity(style.opacity, &format!("{context}.opacity"))?;
    validate_non_negative(style.stroke_width, &format!("{context}.stroke_width"))?;
    if let Some([on, off]) = style.dash {
        for (name, value) in [("on", on), ("off", off)] {
            validate_finite(value, &format!("{context}.dash.{name}"))?;
            if value <= 0.0 {
                return Err(SceneError::invalid_style(format!("{context}.dash.{name} must be positive, found {value}")));
            }
        }
    }
    Ok(())
}

fn validate_text_style(style: &TextStyle, context: &str) -> Result<(), SceneError> {
    validate_opacity(style.opacity, &format!("{context}.opacity"))?;
    validate_non_negative(style.font_size, &format!("{context}.font_size"))?;
    if style.font_size == 0.0 {
        return Err(SceneError::invalid_style(format!("{context}.font_size must be positive")));
    }
    Ok(())
}

fn validate_path(path: &PathData, context: &str) -> Result<(), SceneError> {
    use plotter_types::PathCommand;
    for (index, command) in path.commands.iter().enumerate() {
        let command_context = format!("{context}.commands[{index}]");
        match *command {
            PathCommand::MoveTo(point) | PathCommand::LineTo(point) => validate_point(point, &command_context)?,
            PathCommand::QuadraticTo { control, to } => {
                validate_point(control, &format!("{command_context}.control"))?;
                validate_point(to, &format!("{command_context}.to"))?;
            }
            PathCommand::CubicTo { control1, control2, to } => {
                validate_point(control1, &format!("{command_context}.control1"))?;
                validate_point(control2, &format!("{command_context}.control2"))?;
                validate_point(to, &format!("{command_context}.to"))?;
            }
            PathCommand::Close => {}
        }
    }
    Ok(())
}

fn validate_point(point: Point, context: &str) -> Result<(), SceneError> {
    validate_finite(point.x, &format!("{context}.x"))?;
    validate_finite(point.y, &format!("{context}.y"))
}

fn validate_extent(size: Size, context: &str) -> Result<(), SceneError> {
    validate_non_negative(size.width, &format!("{context}.width"))?;
    validate_non_negative(size.height, &format!("{context}.height"))
}

fn validate_rect(rect: Rect, context: &str) -> Result<(), SceneError> {
    validate_finite(rect.x, &format!("{context}.x"))?;
    validate_finite(rect.y, &format!("{context}.y"))?;
    validate_non_negative(rect.width, &format!("{context}.width"))?;
    validate_non_negative(rect.height, &format!("{context}.height"))
}

fn validate_transform(transform: Transform, context: &str) -> Result<(), SceneError> {
    for (name, value) in
        [("a", transform.a()), ("b", transform.b()), ("c", transform.c()), ("d", transform.d()), ("e", transform.e()), ("f", transform.f())]
    {
        if !value.is_finite() {
            return Err(SceneError::invalid_transform(format!("{context}.{name} must be finite, found {value}")));
        }
    }
    Ok(())
}

fn validate_opacity(value: f64, context: &str) -> Result<(), SceneError> {
    validate_finite(value, context)?;
    if !(0.0..=1.0).contains(&value) {
        return Err(SceneError::invalid_style(format!("{context} must be within 0..=1, found {value}")));
    }
    Ok(())
}

fn validate_non_negative(value: f64, context: &str) -> Result<(), SceneError> {
    validate_finite(value, context)?;
    if value < 0.0 {
        return Err(SceneError::invalid_geometry(format!("{context} must not be negative, found {value}")));
    }
    Ok(())
}

fn validate_finite(value: f64, context: &str) -> Result<(), SceneError> {
    if value.is_finite() { Ok(()) } else { Err(SceneError::invalid_geometry(format!("{context} must be finite, found {value}"))) }
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

/// Which semantic roles a palette owns.
///
/// Diagrams tint every role from theme tokens. Charts only own their chrome,
/// because a mark's color is data semantics coming from the encoding or the
/// mark declaration and must survive theming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RolePalette {
    /// Every role is theme-owned.
    Diagram,
    /// Only `axis` and `tick` are theme-owned, marks keep authored paint.
    Chart,
    /// Every role keeps the paint its scene declared.
    ///
    /// Music engraving and chemical depiction paint black ink that is part of
    /// the authored figure, not a theme choice, so the palette must not
    /// replace a filled notehead with a stroked theme outline.
    Authored,
}

impl RolePalette {
    fn mode(self, role: Option<SemanticRole>, inherited: PaintMode) -> PaintMode {
        let Some(role) = role
        else {
            return inherited;
        };
        match self {
            Self::Diagram => PaintMode::Themed,
            Self::Chart => match role {
                SemanticRole::Mark | SemanticRole::Label => PaintMode::Authored,
                _ => PaintMode::Themed,
            },
            Self::Authored => PaintMode::Authored,
        }
    }
}

/// Page-level naming hooks for SVG serialization: a per-scene id namespace,
/// a shared class prefix for semantic roles, and the active palette.
pub(crate) struct SvgHooks<'a> {
    /// Prefix applied to every emitted `id` as `{id_namespace}-{id}`.
    pub id_namespace: &'a str,
    /// Prefix for role classes: `class="{class_prefix}-{role}"` plus
    /// `class="{class_prefix}"` on the root `<svg>`.
    pub class_prefix: &'a str,
    /// Theme tokens inlined as an embedded `<style>` block.
    pub theme: &'a DiagramTheme,
    /// Which roles the palette owns.
    pub palette: RolePalette,
}

pub(crate) fn write_svg(scene: &DisplayScene, hooks: Option<SvgHooks>) -> Result<String, SceneError> {
    validate_scene(scene)?;

    let options =
        SvgDocumentOptions { xml_declaration: false, class: hooks.as_ref().map(|hooks| hooks.class_prefix.to_string()), background: None };
    let mut document = SvgDocument::begin(scene.size.width, scene.size.height, &options);
    let initial = match &hooks {
        Some(hooks) if hooks.palette == RolePalette::Authored => PaintMode::Authored,
        Some(_) => PaintMode::Themed,
        None => PaintMode::Inline,
    };
    if let Some(hooks) = &hooks {
        // The authored palette paints every element from its scene-declared
        // styles, so the theme CSS would only inject inherited strokes
        // (purple outlines around black ink). Skip the block entirely.
        if hooks.palette != RolePalette::Authored {
            document.raw(&theme_style(hooks));
        }
    }

    let mut clip_index = 0usize;
    for node in &scene.nodes {
        write_node(&mut document, node, 1, &mut clip_index, hooks.as_ref(), initial);
    }

    Ok(document.finish())
}

fn write_node(document: &mut SvgDocument, node: &SceneNode, depth: usize, clip_index: &mut usize, hooks: Option<&SvgHooks>, kind: PaintMode) {
    match node.clip {
        Some(clip) => {
            let id = match hooks {
                Some(hooks) => format!("{}-clip-{clip_index}", hooks.id_namespace),
                None => format!("clip-{clip_index}"),
            };
            *clip_index += 1;

            let mut clip_path = SvgElement::new("clipPath");
            clip_path.string("id", &id);
            document.open(depth, &clip_path);
            write_shape(document, depth + 1, &Shape2d::Rect { rect: clip, radius: None }, &[], node.transform, None, PaintMode::Inline);
            document.close(depth, "clipPath");

            let mut wrapper = SvgElement::new("g");
            wrapper.string("clip-path", &format!("url(#{id})"));
            document.open(depth, &wrapper);
            write_element(document, node, depth + 1, clip_index, hooks, kind);
            document.close(depth, "g");
        }
        None => write_element(document, node, depth, clip_index, hooks, kind),
    }
}

fn write_element(
    document: &mut SvgDocument,
    node: &SceneNode,
    depth: usize,
    clip_index: &mut usize,
    hooks: Option<&SvgHooks>,
    inherited: PaintMode,
) {
    // A role-bearing element takes the paint mode its palette assigns. A
    // role-less node inherits its parent's mode, so a decoration inside a
    // themed group stays themed.
    let paint = match hooks {
        Some(hooks) => hooks.palette.mode(node.role, inherited),
        None => PaintMode::Inline,
    };
    if let NodeKind::Group { children, opacity } = &node.kind {
        let mut group = SvgElement::new("g");
        push_id_attribute(&mut group, node.id.as_deref(), hooks);
        push_semantic_attributes(&mut group, node, hooks);
        group.transform(node.transform);
        if *opacity != 1.0 {
            group.number("opacity", *opacity);
        }
        document.open(depth, &group);
        for child in children {
            write_node(document, child, depth + 1, clip_index, hooks, paint);
        }
        document.close(depth, "g");
        return;
    }

    let mut attributes: Vec<(&str, String)> = Vec::new();
    if let Some(id) = node.id.as_deref() {
        match hooks {
            Some(hooks) => attributes.push(("id", format!("{}-{id}", hooks.id_namespace))),
            None => attributes.push(("id", id.to_string())),
        }
    }
    let class_value;
    if let Some(role) = node.role {
        attributes.push(("data-role", role.as_str().to_string()));
        if let Some(hooks) = hooks
            && hooks.palette != RolePalette::Authored
        {
            class_value = format!("{}-{}", hooks.class_prefix, role.as_str());
            attributes.push(("class", class_value));
        }
    }
    if let Some(source) = node.source.as_ref() {
        if let Some(element) = source.element.as_deref() {
            attributes.push(("data-source", element.to_string()));
        }
        if let Some((start, end)) = source.span {
            attributes.push(("data-source-range", format!("{start}-{end}")));
        }
    }
    let borrowed: Vec<(&str, &str)> = attributes.iter().map(|(name, value)| (*name, value.as_str())).collect();

    let (shape, shape_paint) = lower(node);
    write_shape(document, depth, &shape, &borrowed, node.transform, shape_paint.as_ref(), paint);
}

/// Lower one scene node into the abstract primitive vocabulary.
fn lower(node: &SceneNode) -> (Shape2d, Option<Paint2d>) {
    match &node.kind {
        NodeKind::Group { .. } => unreachable!("groups are written by the caller"),
        NodeKind::Path { path, style } => (Shape2d::Path(path.clone()), Some(to_paint(style))),
        NodeKind::Line { from, to, style } => (Shape2d::Line { from: *from, to: *to }, Some(to_paint(style))),
        NodeKind::Rect { rect, style } => (Shape2d::Rect { rect: *rect, radius: None }, Some(to_paint(style))),
        NodeKind::RoundedRect { rect, radius, style } => (Shape2d::Rect { rect: *rect, radius: Some(*radius) }, Some(to_paint(style))),
        NodeKind::Ellipse { center, radii, style } => (Shape2d::Ellipse { center: *center, radii: *radii }, Some(to_paint(style))),
        NodeKind::Text { position, text, style } => {
            let shape = Shape2d::Text {
                position: *position,
                content: text.clone(),
                font: FontSpec {
                    family: style.font_family.clone(),
                    size: style.font_size,
                    weight: style.font_weight,
                    anchor: style.text_anchor,
                },
            };
            let paint = Paint2d { fill: style.fill, stroke: None, stroke_width: 1.0, dash: None, opacity: style.opacity };
            (shape, Some(paint))
        }
        NodeKind::Image { rect, resource, opacity } => {
            (Shape2d::Image { rect: *rect, href: resource.href.clone(), mime: resource.mime.clone(), opacity: *opacity }, None)
        }
        NodeKind::Marker { at, shape, size, style } => {
            let half = size * 0.5;
            let lowered = match shape {
                MarkerShape::Circle => Shape2d::Circle { center: *at, radius: half },
                MarkerShape::Triangle => Shape2d::Polyline {
                    points: vec![Point::new(at.x, at.y - half), Point::new(at.x - half, at.y + half), Point::new(at.x + half, at.y + half)],
                    closed: true,
                },
                MarkerShape::Diamond => Shape2d::Polyline {
                    points: vec![
                        Point::new(at.x, at.y - half),
                        Point::new(at.x + half, at.y),
                        Point::new(at.x, at.y + half),
                        Point::new(at.x - half, at.y),
                    ],
                    closed: true,
                },
            };
            (lowered, Some(to_paint(style)))
        }
    }
}

fn to_paint(style: &ShapeStyle) -> Paint2d {
    Paint2d {
        fill: style.fill,
        stroke: style.stroke,
        stroke_width: style.stroke_width,
        dash: style.dash.map(|[on, off]| (on, off)),
        opacity: style.opacity,
    }
}

fn push_semantic_attributes(element: &mut SvgElement, node: &SceneNode, hooks: Option<&SvgHooks>) {
    if let Some(role) = node.role {
        element.string("data-role", role.as_str());
        if let Some(hooks) = hooks
            && hooks.palette != RolePalette::Authored
        {
            element.string("class", &format!("{}-{}", hooks.class_prefix, role.as_str()));
        }
    }
    if let Some(source) = node.source.as_ref() {
        if let Some(element_name) = source.element.as_deref() {
            element.string("data-source", element_name);
        }
        if let Some((start, end)) = source.span {
            element.string("data-source-range", &format!("{start}-{end}"));
        }
    }
}

fn push_id_attribute(element: &mut SvgElement, id: Option<&str>, hooks: Option<&SvgHooks>) {
    if let Some(id) = id {
        match hooks {
            Some(hooks) => element.string("id", &format!("{}-{id}", hooks.id_namespace)),
            None => element.string("id", id),
        };
    }
}

/// Embed the theme as an inline `<style>` block: the light palette applies
/// by default and the dark palette behind `prefers-color-scheme: dark`.
/// Every selector hangs under the container class, so nothing leaks to the
/// host page. Geometry (stroke width, opacity) stays inline; only colors and
/// the font family come from the theme.
fn theme_style(hooks: &SvgHooks) -> String {
    let mut out = String::from("<style>");
    write_palette(&mut out, hooks.class_prefix, &hooks.theme.light, hooks.palette);
    out.push_str("@media (prefers-color-scheme: dark) {");
    write_palette(&mut out, hooks.class_prefix, &hooks.theme.dark, hooks.palette);
    out.push('}');
    out.push_str("</style>\n");
    out
}

fn write_palette(out: &mut String, prefix: &str, tokens: &ThemeTokens, palette: RolePalette) {
    let node_fill = tokens.node_fill.to_css();
    let node_stroke = tokens.node_stroke.to_css();
    let node_text = tokens.node_text.to_css();
    let edge_stroke = tokens.edge_stroke.to_css();
    let edge_label_text = tokens.edge_label_text.to_css();
    let edge_label_bg = tokens.edge_label_bg.to_css();
    let cluster_fill = tokens.cluster_fill.to_css();
    let diagram = format!(".{prefix} .{prefix}");
    let _ = write!(out, ".{prefix} .{prefix}-node {{ fill: {node_fill}; stroke: {node_stroke} }}");
    let _ = write!(out, ".{prefix} .{prefix}-cluster {{ fill: {cluster_fill}; stroke: {node_stroke} }}");
    let _ = write!(out, ".{prefix} .{prefix}-edge {{ fill: none; stroke: {edge_stroke} }}");
    let _ = write!(out, ".{prefix} .{prefix}-edge polygon, .{prefix} .{prefix}-edge circle {{ fill: {edge_stroke}; stroke: none }}");
    let _ =
        write!(out, ".{prefix} .{prefix}-edge-label-bg {{ fill: {edge_label_bg}; fill-opacity: {} }}", plotter_types::EDGE_LABEL_BG_OPACITY);
    let _ = write!(out, ".{prefix} .{prefix}-edge-label {{ fill: {edge_label_text} }}");
    let _ = write!(out, ".{prefix} .{prefix}-label {{ fill: {node_text} }}");
    let _ = write!(out, ".{prefix} .{prefix}-decoration {{ fill: none; stroke: {edge_stroke} }}");
    let _ = write!(out, ".{prefix} text {{ font-family: Trebuchet MS, Verdana, sans-serif }}");

    // Chart chrome. Marks carry authored colors as an inline `style`, so the
    // mark rule only supplies a neutral default and never repaints a datum.
    if palette == RolePalette::Chart {
        // Role classes sit on the painted element itself, so the selector must
        // qualify by tag: `line` for stroke-only chrome, `text` for labels.
        let _ = write!(out, ".{prefix} line.{prefix}-axis {{ stroke: {edge_stroke} }}");
        let _ = write!(out, ".{prefix} line.{prefix}-tick {{ stroke: {edge_stroke} }}");
        let _ = write!(out, ".{prefix} text.{prefix}-tick {{ fill: {node_text} }}");
        let _ = write!(out, ".{prefix} text.{prefix}-title {{ fill: {node_text} }}");
        let _ = write!(out, "{diagram}-mark {{ fill: none; stroke: none }}");
        let _ = write!(out, "{diagram}-legend {{ stroke: {edge_stroke} }}");
    }
}
