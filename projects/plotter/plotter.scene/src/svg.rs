//! Deterministic SVG serialization and scene validation.
//!
//! Markup assembly (numbers, escaping, colors, elements, document shell) is
//! delegated to the shared SVG writer kernel in `plotter-renderer` (the `svg`
//! feature). This module keeps only the document-scene policy: validation,
//! semantic attributes, clip wrappers, and the theme palette hooks.

use std::fmt::Write as _;

use plotter_renderer::svg::{SvgDocument, SvgDocumentOptions, SvgElement, css, number, points_attr};
use plotter_types::{DiagramTheme, Point, Rect, Size, ThemeTokens, Transform};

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

fn validate_path(path: &plotter_renderer::svg::PathData, context: &str) -> Result<(), SceneError> {
    use plotter_renderer::svg::PathCommand;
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

/// How a node takes its paint when page hooks are active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaintMode {
    /// No hooks: paint is emitted as presentation attributes.
    Inline,
    /// Paint comes only from the embedded palette.
    Themed,
    /// Paint is authored per instance and emitted as an inline `style`,
    /// which outranks the palette rule.
    Authored,
}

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
            let mut clip_rect = SvgElement::new("rect");
            push_rect_attributes(&mut clip_rect, clip);
            clip_rect.transform(node.transform);
            document.element(depth + 1, &clip_rect);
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
    let child_paint = paint;
    match &node.kind {
        NodeKind::Group { children, opacity } => {
            let mut group = SvgElement::new("g");
            push_id_attribute(&mut group, node.id.as_deref(), hooks);
            push_semantic_attributes(&mut group, node, hooks);
            group.transform(node.transform);
            if *opacity != 1.0 {
                group.number("opacity", *opacity);
            }
            document.open(depth, &group);
            for child in children {
                write_node(document, child, depth + 1, clip_index, hooks, child_paint);
            }
            document.close(depth, "g");
        }
        NodeKind::Path { path, style } => {
            let mut element = SvgElement::new("path");
            push_id_attribute(&mut element, node.id.as_deref(), hooks);
            push_semantic_attributes(&mut element, node, hooks);
            element.string("d", &path.to_svg());
            element.transform(node.transform);
            write_shape_paint(&mut element, style, true, paint);
            document.element(depth, &element);
        }
        NodeKind::Line { from, to, style } => {
            let mut element = SvgElement::new("line");
            push_id_attribute(&mut element, node.id.as_deref(), hooks);
            push_semantic_attributes(&mut element, node, hooks);
            element.number("x1", from.x);
            element.number("y1", from.y);
            element.number("x2", to.x);
            element.number("y2", to.y);
            element.transform(node.transform);
            write_shape_paint(&mut element, style, false, paint);
            document.element(depth, &element);
        }
        NodeKind::Rect { rect, style } => {
            let mut element = SvgElement::new("rect");
            push_id_attribute(&mut element, node.id.as_deref(), hooks);
            push_semantic_attributes(&mut element, node, hooks);
            push_rect_attributes(&mut element, *rect);
            element.transform(node.transform);
            write_shape_paint(&mut element, style, true, paint);
            document.element(depth, &element);
        }
        NodeKind::RoundedRect { rect, radius, style } => {
            let mut element = SvgElement::new("rect");
            push_id_attribute(&mut element, node.id.as_deref(), hooks);
            push_semantic_attributes(&mut element, node, hooks);
            push_rect_attributes(&mut element, *rect);
            element.number("rx", *radius);
            element.transform(node.transform);
            write_shape_paint(&mut element, style, true, paint);
            document.element(depth, &element);
        }
        NodeKind::Ellipse { center, radii, style } => {
            let mut element = SvgElement::new("ellipse");
            push_id_attribute(&mut element, node.id.as_deref(), hooks);
            push_semantic_attributes(&mut element, node, hooks);
            element.number("cx", center.x);
            element.number("cy", center.y);
            element.number("rx", radii.width);
            element.number("ry", radii.height);
            element.transform(node.transform);
            write_shape_paint(&mut element, style, true, paint);
            document.element(depth, &element);
        }
        NodeKind::Text { position, text, style } => {
            let mut element = SvgElement::new("text");
            push_id_attribute(&mut element, node.id.as_deref(), hooks);
            push_semantic_attributes(&mut element, node, hooks);
            element.number("x", position.x);
            element.number("y", position.y);
            element.transform(node.transform);
            write_text_paint(&mut element, style, paint);
            document.text_element(depth, &element, text);
        }
        NodeKind::Image { rect, resource, opacity } => {
            let mut element = SvgElement::new("image");
            push_id_attribute(&mut element, node.id.as_deref(), hooks);
            push_semantic_attributes(&mut element, node, hooks);
            push_rect_attributes(&mut element, *rect);
            element.string("href", &resource.href);
            if let Some(mime) = resource.mime.as_deref() {
                element.string("data-mime", mime);
            }
            element.transform(node.transform);
            if *opacity != 1.0 {
                element.number("opacity", *opacity);
            }
            document.element(depth, &element);
        }
        NodeKind::Marker { at, shape, size, style } => {
            let half = size * 0.5;
            let mut element = match shape {
                MarkerShape::Circle => {
                    let mut element = SvgElement::new("circle");
                    push_id_attribute(&mut element, node.id.as_deref(), hooks);
                    push_semantic_attributes(&mut element, node, hooks);
                    element.number("cx", at.x);
                    element.number("cy", at.y);
                    element.number("r", half);
                    element
                }
                MarkerShape::Triangle | MarkerShape::Diamond => {
                    let mut element = SvgElement::new("polygon");
                    push_id_attribute(&mut element, node.id.as_deref(), hooks);
                    push_semantic_attributes(&mut element, node, hooks);
                    let points = if matches!(*shape, MarkerShape::Triangle) {
                        vec![(at.x, at.y - half), (at.x - half, at.y + half), (at.x + half, at.y + half)]
                    }
                    else {
                        vec![(at.x, at.y - half), (at.x + half, at.y), (at.x, at.y + half), (at.x - half, at.y)]
                    };
                    element.string("points", &points_attr(points));
                    element
                }
            };
            element.transform(node.transform);
            write_shape_paint(&mut element, style, true, paint);
            document.element(depth, &element);
        }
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

fn write_shape_paint(element: &mut SvgElement, style: &ShapeStyle, include_fill: bool, mode: PaintMode) {
    if style.fill.is_none() && style.stroke.is_none() {
        // Inline declarations beat the role palette, which otherwise paints
        // every node element with the theme fill.
        element.string("style", "fill:none;stroke:none");
        if style.opacity != 1.0 {
            element.number("opacity", style.opacity);
        }
        return;
    }
    match mode {
        PaintMode::Inline => {
            if include_fill {
                match style.fill {
                    Some(color) => element.string("fill", &css(color)),
                    None => element.string("fill", "none"),
                };
            }
            if let Some(stroke) = style.stroke {
                element.string("stroke", &css(stroke));
            }
            if style.opacity != 1.0 {
                element.number("opacity", style.opacity);
            }
        }
        PaintMode::Themed => {}
        PaintMode::Authored => {
            let mut inline = String::new();
            // Authored marks declare both paint slots so the palette rule
            // cannot fill a stroked series or outline a filled bar.
            let _ = write!(inline, "fill: {};", if include_fill { style.fill.map_or("none".to_string(), css) } else { "none".to_string() });
            let _ = write!(inline, "stroke: {};", style.stroke.map_or("none".to_string(), css));
            if style.opacity != 1.0 {
                let _ = write!(inline, "opacity: {};", number(style.opacity));
            }
            element.string("style", inline.trim_end_matches(';'));
        }
    }
    if style.stroke.is_some() {
        element.number("stroke-width", style.stroke_width);
    }
    if let Some([on, off]) = style.dash {
        element.string("stroke-dasharray", &format!("{} {}", number(on), number(off)));
    }
}

fn write_text_paint(element: &mut SvgElement, style: &TextStyle, mode: PaintMode) {
    // A text style may name a face it must paint with, such as the SMuFL music
    // face an engraving scene tags its glyphs with. That name is authored
    // content rather than theme paint, so it is emitted in every mode; the
    // palette's default family rule still applies to text that names none.
    if let Some(family) = &style.font_family {
        element.string("font-family", family);
    }
    element.number("font-size", style.font_size);
    if let Some(weight) = style.font_weight {
        element.string("font-weight", &weight.to_string());
    }
    element.string("text-anchor", style.text_anchor.as_svg());
    match mode {
        PaintMode::Inline => {
            if let Some(fill) = style.fill {
                element.string("fill", &css(fill));
            }
            if style.opacity != 1.0 {
                element.number("opacity", style.opacity);
            }
        }
        PaintMode::Themed => {}
        PaintMode::Authored => {
            let mut inline = String::new();
            // An authored figure may name the face it paints with (the SMuFL
            // music face, for one). The presentation attribute loses to the
            // palette's `text { font-family: … }` rule, so the name repeats in
            // the inline style, which outranks it.
            if let Some(family) = &style.font_family {
                let _ = write!(inline, "font-family: {family};");
            }
            let _ = write!(inline, "fill: {};", style.fill.map_or("none".to_string(), css));
            if style.opacity != 1.0 {
                let _ = write!(inline, "opacity: {};", number(style.opacity));
            }
            element.string("style", inline.trim_end_matches(';'));
        }
    }
}

fn push_rect_attributes(element: &mut SvgElement, rect: Rect) {
    element.number("x", rect.x);
    element.number("y", rect.y);
    element.number("width", rect.width);
    element.number("height", rect.height);
}

fn push_id_attribute(element: &mut SvgElement, id: Option<&str>, hooks: Option<&SvgHooks>) {
    if let Some(id) = id {
        match hooks {
            Some(hooks) => element.string("id", &format!("{}-{id}", hooks.id_namespace)),
            None => element.string("id", id),
        };
    }
}
