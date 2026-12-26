//! XML-to-model parser for COLLADA 1.4/1.5 `.dae` documents.

use std::collections::{BTreeMap, BTreeSet};

use data_text_xml::XmlValue;
use data_text_xml::ast::{XmlElement, XmlValue as AstXmlValue};
use media_types::Error;

use crate::model::{
    BindVertexInput, ColladaDocument, Controller, ControllerKind, Corner, Geometry, ImageResource, Material, MaterialBinding, Mat4Row, MorphController,
    MorphTarget, NodeInstance, Polygon, SceneNode, SkinController, UpAxis,
};

const MAX_INPUT_BYTES: usize = 256 * 1024 * 1024;
const MAX_NODE_DEPTH: usize = 256;

pub(crate) fn identity_mat4() -> Mat4Row {
    [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn strip_hash(value: &str) -> &str {
    value.trim().strip_prefix('#').unwrap_or(value.trim())
}

fn elements<'a>(el: &'a XmlElement) -> impl Iterator<Item = &'a XmlElement> + 'a {
    el.children.iter().filter_map(|child| match child {
        AstXmlValue::Element(child_el) => Some(child_el),
        _ => None,
    })
}

fn child<'a>(el: &'a XmlElement, tag: &str) -> Option<&'a XmlElement> {
    elements(el).find(|c| local_name(&c.name) == tag)
}

fn children<'a>(el: &'a XmlElement, tag: &str) -> Vec<&'a XmlElement> {
    elements(el).filter(|c| local_name(&c.name) == tag).collect()
}

fn attr<'a>(el: &'a XmlElement, key: &str) -> Option<&'a str> {
    el.attributes.iter().find(|a| local_name(&a.name) == key).map(|a| a.value.as_str())
}

fn text_of(el: &XmlElement) -> String {
    let mut parts = Vec::new();
    for child in &el.children {
        match child {
            AstXmlValue::Text(t) | AstXmlValue::CData(t) => parts.push(t.as_str()),
            _ => {}
        }
    }
    parts.join(" ")
}

fn err(msg: impl Into<String>) -> Error {
    Error::invalid_input(format!("collada: {}", msg.into()))
}

fn parse_float_list(text: &str, context: &str) -> Result<Vec<f64>, Error> {
    let mut out = Vec::new();
    for token in text.split_whitespace() {
        let value: f64 = token.parse().map_err(|_| err(format!("invalid float `{token}` in {context}")))?;
        if !value.is_finite() {
            return Err(err(format!("non-finite float `{token}` in {context}")));
        }
        out.push(value);
    }
    Ok(out)
}

fn parse_usize_list(text: &str, context: &str) -> Result<Vec<usize>, Error> {
    let mut out = Vec::new();
    for token in text.split_whitespace() {
        let value: i64 = token.parse().map_err(|_| err(format!("invalid integer `{token}` in {context}")))?;
        if value < 0 {
            return Err(err(format!("negative index `{value}` in {context}")));
        }
        out.push(usize::try_from(value).map_err(|_| err(format!("index overflow in {context}")))?);
    }
    Ok(out)
}

fn floats_exact<const N: usize>(el: &XmlElement, context: &str) -> Result<[f64; N], Error> {
    let values = parse_float_list(&text_of(el), context)?;
    if values.len() < N {
        return Err(err(format!("{context} has {} numbers, expected {N}", values.len())));
    }
    let mut out = [0.0; N];
    out.copy_from_slice(&values[..N]);
    Ok(out)
}

use crate::mat4_mul;

fn rotation_mat4(x: f64, y: f64, z: f64, degrees: f64) -> Mat4Row {
    let len = (x * x + y * y + z * z).sqrt();
    if len < 1e-12 {
        return identity_mat4();
    }
    let (nx, ny, nz) = (x / len, y / len, z / len);
    let theta = degrees.to_radians();
    let (sin, cos) = theta.sin_cos();
    let t = 1.0 - cos;
    [
        t * nx * nx + cos,
        t * nx * ny - sin * nz,
        t * nx * nz + sin * ny,
        0.0,
        t * nx * ny + sin * nz,
        t * ny * ny + cos,
        t * ny * nz - sin * nx,
        0.0,
        t * nx * nz - sin * ny,
        t * ny * nz + sin * nx,
        t * nz * nz + cos,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ]
}

enum Stream {
    Floats { values: Vec<f64>, stride: usize, count: usize, slots: Vec<Option<String>> },
    Text { values: Vec<String>, stride: usize, count: usize },
}

impl Stream {
    fn count(&self) -> usize {
        match self {
            Self::Floats { count, .. } | Self::Text { count, .. } => *count,
        }
    }

    fn stride(&self) -> usize {
        match self {
            Self::Floats { stride, .. } | Self::Text { stride, .. } => *stride,
        }
    }

    fn scalar(&self, i: usize) -> Option<f64> {
        if i >= self.count() {
            return None;
        }
        match self {
            Self::Floats { values, stride, .. } => values.get(i.checked_mul(*stride)?).copied(),
            Self::Text { .. } => None,
        }
    }

    fn text(&self, i: usize) -> Option<&str> {
        if i >= self.count() {
            return None;
        }
        match self {
            Self::Text { values, stride, .. } => values.get(i.checked_mul(*stride)?).map(String::as_str),
            Self::Floats { .. } => None,
        }
    }

    fn slot_for(&self, names: &[&str], fallback: usize) -> usize {
        let max_slot = self.stride().saturating_sub(1);
        if let Self::Floats { slots, .. } = self {
            for name in names {
                if let Some(pos) = slots.iter().position(|s| s.as_deref() == Some(*name)) {
                    if pos <= max_slot {
                        return pos;
                    }
                }
            }
        }
        fallback.min(max_slot)
    }

    fn vec3(&self, i: usize) -> Option<[f64; 3]> {
        if i >= self.count() {
            return None;
        }
        let base = i.checked_mul(self.stride())?;
        let sx = self.slot_for(&["X"], 0);
        let sy = self.slot_for(&["Y"], 1);
        let sz = self.slot_for(&["Z"], 2);
        match self {
            Self::Floats { values, .. } => Some([
                *values.get(base + sx)?,
                *values.get(base + sy)?,
                *values.get(base + sz)?,
            ]),
            Self::Text { .. } => None,
        }
    }

    fn vec2(&self, i: usize) -> Option<[f64; 2]> {
        if i >= self.count() {
            return None;
        }
        let base = i.checked_mul(self.stride())?;
        let ss = self.slot_for(&["S", "U"], 0);
        let st = self.slot_for(&["T", "V"], 1);
        match self {
            Self::Floats { values, .. } => Some([*values.get(base + ss)?, *values.get(base + st)?]),
            Self::Text { .. } => None,
        }
    }

    fn mat4(&self, i: usize) -> Option<Mat4Row> {
        if i >= self.count() || self.stride() < 16 {
            return None;
        }
        let base = i.checked_mul(self.stride())?;
        match self {
            Self::Floats { values, .. } => {
                let slice = values.get(base..base + 16)?;
                let mut out = [0.0; 16];
                out.copy_from_slice(slice);
                Some(out)
            }
            Self::Text { .. } => None,
        }
    }
}

fn parse_sources(parent: &XmlElement, warnings: &mut Vec<String>) -> Result<BTreeMap<String, Stream>, Error> {
    let mut map = BTreeMap::new();
    for src in children(parent, "source") {
        let Some(id) = attr(src, "id") else {
            warnings.push("collada: <source> without id skipped".into());
            continue;
        };
        let stream = parse_source(src)?;
        if map.insert(id.to_string(), stream).is_some() {
            warnings.push(format!("collada: duplicate <source id=\"{id}\"> within scope, last entry kept"));
        }
    }
    Ok(map)
}

fn parse_source(src: &XmlElement) -> Result<Stream, Error> {
    let sid = attr(src, "id").unwrap_or("<unnamed>");
    let accessor = child(src, "technique_common").and_then(|tc| child(tc, "accessor"));
    let stride = accessor.and_then(|a| attr(a, "stride")).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1).max(1);
    let acc_count = accessor.and_then(|a| attr(a, "count")).and_then(|c| c.parse::<usize>().ok());
    let mut slots = Vec::new();
    if let Some(acc) = accessor {
        for param in children(acc, "param") {
            slots.push(attr(param, "name").map(str::to_owned));
        }
    }

    if let Some(fa) = child(src, "float_array") {
        let values = parse_float_list(&text_of(fa), sid)?;
        let declared = attr(fa, "count").and_then(|c| c.parse::<usize>().ok());
        let count = acc_count.or(declared).unwrap_or(values.len() / stride).min(values.len() / stride);
        return Ok(Stream::Floats { values, stride, count, slots });
    }
    for tag in ["Name_array", "IDREF_array"] {
        if let Some(arr) = child(src, tag) {
            let values: Vec<String> = text_of(arr).split_whitespace().map(str::to_owned).collect();
            let declared = attr(arr, "count").and_then(|c| c.parse::<usize>().ok());
            let count = acc_count.or(declared).unwrap_or(values.len() / stride);
            return Ok(Stream::Text { values, stride, count });
        }
    }
    if let Some(ia) = child(src, "int_array") {
        let ints = parse_usize_list(&text_of(ia), sid)?;
        let values: Vec<String> = ints.into_iter().map(|v| v.to_string()).collect();
        let declared = attr(ia, "count").and_then(|c| c.parse::<usize>().ok());
        let count = acc_count.or(declared).unwrap_or(values.len() / stride);
        return Ok(Stream::Text { values, stride, count });
    }
    Err(err(format!("<source id=\"{sid}\"> has no supported array (float_array/Name_array/IDREF_array/int_array)")))
}

struct InputSpec {
    semantic: String,
    source: String,
    offset: usize,
    set: usize,
}

fn parse_inputs(parent: &XmlElement) -> Vec<InputSpec> {
    children(parent, "input")
        .into_iter()
        .map(|input| InputSpec {
            semantic: attr(input, "semantic").unwrap_or("").to_string(),
            source: strip_hash(attr(input, "source").unwrap_or("")).to_string(),
            offset: attr(input, "offset").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0),
            set: attr(input, "set").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0),
        })
        .collect()
}

struct MeshGeomCtx<'a> {
    geom_id: String,
    sources: BTreeMap<String, Stream>,
    vertices_list: Vec<&'a XmlElement>,
    positions: Vec<[f64; 3]>,
    warnings: Vec<String>,
    other_semantics: BTreeSet<String>,
    fallback_vertices_used: bool,
    skipped_degenerate: usize,
    unsupported_prims: BTreeSet<String>,
    hole_polygons: bool,
}

fn find_input<'a>(inputs: &'a [InputSpec], semantic: &str) -> Option<&'a InputSpec> {
    inputs.iter().find(|i| i.semantic == semantic)
}

fn last_ref_segment(raw: &str) -> &str {
    raw.rsplit('/').next().unwrap_or(raw)
}

fn lookup_source<'a>(sources: &'a BTreeMap<String, Stream>, key: &str) -> Option<&'a Stream> {
    sources.get(key).or_else(|| sources.get(last_ref_segment(key)))
}

impl<'a> MeshGeomCtx<'a> {
    fn lookup_vertices(&mut self, id: &str) -> Option<usize> {
        if let Some(pos) = self.vertices_list.iter().position(|v| attr(v, "id").is_some_and(|vid| strip_hash(vid) == id)) {
            return Some(pos);
        }
        if let Some(pos) = self.vertices_list.iter().position(|v| attr(v, "id").is_some_and(|vid| strip_hash(vid) == last_ref_segment(id))) {
            return Some(pos);
        }
        if !self.vertices_list.is_empty() {
            self.fallback_vertices_used = true;
            return Some(0);
        }
        None
    }
}

fn resolve_primitive_corner(
    row: &[usize],
    inputs: &[InputSpec],
    ctx: &mut MeshGeomCtx<'_>,
) -> Result<Corner, Error> {
    let mut position = None;
    let mut normal = None;
    let mut uv_sets = BTreeMap::new();
    for input in inputs {
        let val = row.get(input.offset).copied().ok_or_else(|| err(format!("geometry '{}': input offset out of range", ctx.geom_id)))?;
        match input.semantic.as_str() {
            "VERTEX" => {
                let v_idx = ctx.lookup_vertices(&input.source);
                if let Some(vi) = v_idx {
                    let verts = ctx.vertices_list[vi];
                    let inner = parse_inputs(verts);
                    for inner_in in &inner {
                        match inner_in.semantic.as_str() {
                            "POSITION" => position = Some(val),
                            "NORMAL" => {
                                if let Some(stream) = lookup_source(&ctx.sources, &inner_in.source) {
                                    normal = stream.vec3(val);
                                }
                            }
                            "TEXCOORD" => {
                                if let Some(stream) = lookup_source(&ctx.sources, &inner_in.source) {
                                    if let Some(uv) = stream.vec2(val) {
                                        uv_sets.insert(inner_in.set, uv);
                                    }
                                }
                            }
                            other => {
                                ctx.other_semantics.insert(other.to_string());
                            }
                        }
                    }
                    if position.is_none() {
                        position = Some(val);
                    }
                } else {
                    position = Some(val);
                }
            }
            "POSITION" => position = Some(val),
            "NORMAL" => {
                if let Some(stream) = lookup_source(&ctx.sources, &input.source) {
                    normal = stream.vec3(val);
                }
            }
            "TEXCOORD" => {
                if let Some(stream) = lookup_source(&ctx.sources, &input.source) {
                    if let Some(uv) = stream.vec2(val) {
                        uv_sets.insert(input.set, uv);
                    }
                }
            }
            other => {
                ctx.other_semantics.insert(other.to_string());
            }
        }
    }
    let position = position.ok_or_else(|| err(format!("geometry '{}': primitive has no POSITION/VERTEX input", ctx.geom_id)))?;
    if position >= ctx.positions.len() {
        return Err(err(format!("geometry '{}': position index {position} out of range {}", ctx.geom_id, ctx.positions.len())));
    }
    Ok(Corner { position, normal, uv_sets })
}

fn push_polygon(corners: Vec<Corner>, material_symbol: &Option<String>, out: &mut Vec<Polygon>, skipped: &mut usize) {
    if corners.len() < 3 {
        *skipped += 1;
        return;
    }
    let mut distinct = corners.iter().map(|c| c.position).collect::<BTreeSet<_>>();
    if distinct.len() < 3 {
        *skipped += 1;
        return;
    }
    distinct.clear();
    out.push(Polygon { material_symbol: material_symbol.clone(), corners });
}

fn parse_primitive(
    el: &XmlElement,
    tag: &str,
    ctx: &mut MeshGeomCtx<'_>,
    out: &mut Vec<Polygon>,
) -> Result<(), Error> {
    let inputs = parse_inputs(el);
    if inputs.is_empty() {
        ctx.warnings.push(format!("collada: geometry '{}': <{tag}> has no <input>, skipped", ctx.geom_id));
        return Ok(());
    }
    let stride = inputs.iter().map(|i| i.offset).max().unwrap_or(0) + 1;
    let material_symbol = attr(el, "material").map(str::to_owned);
    let skipped_start = ctx.skipped_degenerate;

    match tag {
        "triangles" => {
            let mut flat = Vec::new();
            for p in children(el, "p") {
                flat.extend(parse_usize_list(&text_of(p), "<triangles> <p>")?);
            }
            let declared_count = attr(el, "count").and_then(|c| c.parse::<usize>().ok());
            let tri_stride = 3usize.checked_mul(stride).ok_or_else(|| err("triangles stride overflow"))?;
            let tri_count = match declared_count {
                Some(c) => {
                    let expected = c.checked_mul(tri_stride).ok_or_else(|| err("triangles <p> expected length overflow"))?;
                    if flat.len() < expected {
                        return Err(err(format!("geometry '{}': <triangles> p has {} ints, expected {}", ctx.geom_id, flat.len(), expected)));
                    }
                    c
                }
                None => flat.len() / tri_stride,
            };
            for tri in 0..tri_count {
                let base = tri * tri_stride;
                let mut corners = Vec::with_capacity(3);
                for corner_i in 0..3 {
                    let start = base + corner_i * stride;
                    let row: Vec<usize> = flat[start..start + stride].to_vec();
                    corners.push(resolve_primitive_corner(&row, &inputs, ctx)?);
                }
                push_polygon(corners, &material_symbol, out, &mut ctx.skipped_degenerate);
            }
        }
        "polylist" => {
            let vcount_el = child(el, "vcount").ok_or_else(|| err(format!("geometry '{}': <polylist> missing <vcount>", ctx.geom_id)))?;
            let vcounts = parse_usize_list(&text_of(vcount_el), "<polylist> <vcount>")?;
            let mut flat = Vec::new();
            for p in children(el, "p") {
                flat.extend(parse_usize_list(&text_of(p), "<polylist> <p>")?);
            }
            let mut cursor = 0usize;
            for vc in vcounts {
                if vc == 0 {
                    continue;
                }
                let end = cursor.checked_add(vc * stride).ok_or_else(|| err("polylist cursor overflow"))?;
                let slice = flat.get(cursor..end).ok_or_else(|| err(format!("geometry '{}': <polylist> <p> truncated at cursor {cursor}", ctx.geom_id)))?;
                let mut corners = Vec::with_capacity(vc);
                for corner_i in 0..vc {
                    let start = corner_i * stride;
                    corners.push(resolve_primitive_corner(&slice[start..start + stride], &inputs, ctx)?);
                }
                cursor = end;
                push_polygon(corners, &material_symbol, out, &mut ctx.skipped_degenerate);
            }
        }
        "polygons" => {
            for p in children(el, "p") {
                let flat = parse_usize_list(&text_of(p), "<polygons> <p>")?;
                if flat.len() % stride != 0 {
                    return Err(err(format!("geometry '{}': <polygons> <p> length {} not divisible by stride {stride}", ctx.geom_id, flat.len())));
                }
                let count = flat.len() / stride;
                let mut corners = Vec::with_capacity(count);
                for ci in 0..count {
                    corners.push(resolve_primitive_corner(&flat[ci * stride..(ci + 1) * stride], &inputs, ctx)?);
                }
                push_polygon(corners, &material_symbol, out, &mut ctx.skipped_degenerate);
            }
            if elements(el).any(|c| local_name(&c.name) == "ph") {
                ctx.hole_polygons = true;
            }
        }
        "trifans" => {
            for p in children(el, "p") {
                let flat = parse_usize_list(&text_of(p), "<trifans> <p>")?;
                let count = flat.len() / stride;
                if count < 3 {
                    continue;
                }
                let row = |idx: usize| -> &[usize] { &flat[idx * stride..(idx + 1) * stride] };
                for i in 1..count - 1 {
                    let corners = vec![
                        resolve_primitive_corner(row(0), &inputs, ctx)?,
                        resolve_primitive_corner(row(i), &inputs, ctx)?,
                        resolve_primitive_corner(row(i + 1), &inputs, ctx)?,
                    ];
                    push_polygon(corners, &material_symbol, out, &mut ctx.skipped_degenerate);
                }
            }
        }
        "tristrips" => {
            for p in children(el, "p") {
                let flat = parse_usize_list(&text_of(p), "<tristrips> <p>")?;
                let count = flat.len() / stride;
                for i in 0..count.saturating_sub(2) {
                    let (a, b, c) = if i % 2 == 0 { (i, i + 1, i + 2) } else { (i + 1, i, i + 2) };
                    let corners = vec![
                        resolve_primitive_corner(&flat[a * stride..(a + 1) * stride], &inputs, ctx)?,
                        resolve_primitive_corner(&flat[b * stride..(b + 1) * stride], &inputs, ctx)?,
                        resolve_primitive_corner(&flat[c * stride..(c + 1) * stride], &inputs, ctx)?,
                    ];
                    push_polygon(corners, &material_symbol, out, &mut ctx.skipped_degenerate);
                }
            }
        }
        _ => {
            ctx.unsupported_prims.insert(tag.to_string());
        }
    }
    let skipped_now = ctx.skipped_degenerate - skipped_start;
    let _ = skipped_now;
    Ok(())
}

fn parse_geometry(el: &XmlElement, index: usize, warnings: &mut Vec<String>) -> Result<Option<Geometry>, Error> {
    let id = attr(el, "id").map(str::to_owned).unwrap_or_else(|| format!("geometry-{index}"));
    let name = attr(el, "name").map(str::to_owned);
    let Some(mesh) = child(el, "mesh") else {
        warnings.push(format!("collada: geometry '{id}' has no <mesh> (non-mesh geometry skipped)"));
        return Ok(None);
    };
    let mut geom_warnings = Vec::new();
    let sources = parse_sources(mesh, &mut geom_warnings)?;

    let vertices_list = children(mesh, "vertices");
    // Canonical POSITION source: first <vertices> POSITION input, else a direct POSITION input on a primitive.
    let mut pos_source_id = None;
    for verts in &vertices_list {
        for inp in parse_inputs(verts) {
            if inp.semantic == "POSITION" {
                pos_source_id = Some(inp.source);
                break;
            }
        }
        if pos_source_id.is_some() {
            break;
        }
    }
    if pos_source_id.is_none() {
        for prim in elements(mesh) {
            for inp in parse_inputs(prim) {
                if inp.semantic == "POSITION" {
                    pos_source_id = Some(inp.source);
                    break;
                }
            }
            if pos_source_id.is_some() {
                break;
            }
        }
    }
    let pos_source_id = pos_source_id.ok_or_else(|| err(format!("geometry '{id}' has no POSITION input")))?;
    let pos_stream = sources.get(&pos_source_id).ok_or_else(|| err(format!("geometry '{id}' POSITION source '{pos_source_id}' missing")))?;
    let mut positions = Vec::with_capacity(pos_stream.count());
    for i in 0..pos_stream.count() {
        let p = pos_stream.vec3(i).ok_or_else(|| err(format!("geometry '{id}' POSITION index {i} is not a vec3")))?;
        positions.push(p);
    }

    let mut ctx = MeshGeomCtx {
        geom_id: id.clone(),
        sources,
        vertices_list,
        positions,
        warnings: geom_warnings,
        other_semantics: BTreeSet::new(),
        fallback_vertices_used: false,
        skipped_degenerate: 0,
        unsupported_prims: BTreeSet::new(),
        hole_polygons: false,
    };

    let mut polygons = Vec::new();
    for child_el in elements(mesh) {
        let tag = local_name(&child_el.name);
        match tag {
            "source" | "vertices" => {}
            "triangles" | "polylist" | "polygons" | "trifans" | "tristrips" => parse_primitive(child_el, tag, &mut ctx, &mut polygons)?,
            other => {
                ctx.unsupported_prims.insert(other.to_string());
            }
        }
    }
    let positions = ctx.positions.clone();
    warnings.append(&mut ctx.warnings);
    if ctx.fallback_vertices_used {
        warnings.push(format!("collada: geometry '{id}' has VERTEX input source that does not match a local <vertices id>; used first mesh <vertices>"));
    }
    if ctx.skipped_degenerate > 0 {
        warnings.push(format!("collada: geometry '{id}' skipped {} degenerate face(s) with fewer than 3 distinct positions", ctx.skipped_degenerate));
    }
    if !ctx.other_semantics.is_empty() {
        let names: Vec<&str> = ctx.other_semantics.iter().map(String::as_str).collect();
        warnings.push(format!("collada: geometry '{id}' ignored non-position/normal/UV input semantics: {}", names.join(", ")));
    }
    if ctx.hole_polygons {
        warnings.push(format!("collada: geometry '{id}' <polygons> hole contours (<ph>) were not applied"));
    }
    if !ctx.unsupported_prims.is_empty() {
        let tags: Vec<&str> = ctx.unsupported_prims.iter().map(String::as_str).collect();
        warnings.push(format!("collada: geometry '{id}' ignored unsupported primitive/element tags: {}", tags.join(", ")));
    }
    if polygons.is_empty() {
        warnings.push(format!("collada: geometry '{id}' produced zero faces after primitive parsing"));
    }
    Ok(Some(Geometry { id, name, positions, polygons }))
}

fn parse_skin(el: &XmlElement, warnings: &mut Vec<String>) -> Result<SkinController, Error> {
    let source = strip_hash(attr(el, "source").ok_or_else(|| err("<skin> missing source attribute"))?).to_string();
    let sources = parse_sources(el, warnings)?;
    let bind_shape_matrix = match child(el, "bind_shape_matrix") {
        Some(b) => {
            let vals = parse_float_list(&text_of(b), "bind_shape_matrix")?;
            if vals.len() != 16 {
                return Err(err(format!("<bind_shape_matrix> has {} values, expected 16", vals.len())));
            }
            let mut m = [0.0; 16];
            m.copy_from_slice(&vals);
            m
        }
        None => identity_mat4(),
    };

    let joints_el = child(el, "joints").ok_or_else(|| err("<skin> missing <joints>"))?;
    let joint_inputs = parse_inputs(joints_el);
    let joint_spec = find_input(&joint_inputs, "JOINT").ok_or_else(|| err("<joints> missing JOINT input"))?;
    let ibm_spec = find_input(&joint_inputs, "INV_BIND_MATRIX").ok_or_else(|| err("<joints> missing INV_BIND_MATRIX input"))?;
    let joint_stream = sources.get(&joint_spec.source).ok_or_else(|| err(format!("<joints> JOINT source '{}' missing", joint_spec.source)))?;
    let ibm_stream = sources.get(&ibm_spec.source).ok_or_else(|| err(format!("<joints> INV_BIND_MATRIX source '{}' missing", ibm_spec.source)))?;
    let jc = joint_stream.count();
    let ic = ibm_stream.count();
    if jc != ic {
        warnings.push(format!("collada: <skin> JOINT count {jc} differs from INV_BIND_MATRIX count {ic}; using {min}", min = jc.min(ic)));
    }
    let n = jc.min(ic);
    let mut joints = Vec::with_capacity(n);
    let mut ibms = Vec::with_capacity(n);
    for i in 0..n {
        let jname = joint_stream.text(i).ok_or_else(|| err(format!("<skin> JOINT index {i} is not a Name_array entry")))?;
        let m = ibm_stream.mat4(i).ok_or_else(|| err(format!("<skin> INV_BIND_MATRIX index {i} lacks stride-16 float data")))?;
        joints.push(jname.to_string());
        ibms.push(m);
    }

    let mut vertex_weights = Vec::new();
    if let Some(vw) = child(el, "vertex_weights") {
        let vwi = parse_inputs(vw);
        let j_in = find_input(&vwi, "JOINT").ok_or_else(|| err("<vertex_weights> missing JOINT input"))?;
        let w_in = find_input(&vwi, "WEIGHT").ok_or_else(|| err("<vertex_weights> missing WEIGHT input"))?;
        let stride = vwi.iter().map(|i| i.offset).max().unwrap_or(0) + 1;
        let vcount = parse_usize_list(&text_of(child(vw, "vcount").ok_or_else(|| err("<vertex_weights> missing <vcount>"))?), "<vertex_weights> vcount")?;
        let mut vals = Vec::new();
        for v in children(vw, "v") {
            vals.extend(parse_usize_list(&text_of(v), "<vertex_weights> <v>")?);
        }
        let weight_stream = sources.get(&w_in.source).ok_or_else(|| err(format!("<vertex_weights> WEIGHT source '{}' missing", w_in.source)))?;
        let declared_vcount = attr(vw, "count").and_then(|c| c.parse::<usize>().ok());
        if let Some(dc) = declared_vcount {
            if dc != vcount.len() {
                warnings.push(format!("collada: <vertex_weights> count {dc} differs from vcount length {}", vcount.len()));
            }
        }
        let mut cursor = 0usize;
        for vc in vcount {
            let end = cursor.checked_add(vc * stride).ok_or_else(|| err("vertex_weights cursor overflow"))?;
            let slice = vals.get(cursor..end).ok_or_else(|| err("<vertex_weights> <v> array truncated"))?;
            let mut list = Vec::with_capacity(vc);
            for k in 0..vc {
                let j_raw = slice[k * stride + j_in.offset];
                let w_raw = slice[k * stride + w_in.offset];
                // JOINT entries index the JOINT source array (typically Name_array of joint sids).
                let j_idx = if let Some(name) = joint_stream.text(j_raw) {
                    joints.iter().position(|j| j == name).or_else(|| {
                        // Some files index directly into the skin JOINT order.
                        if j_raw < joints.len() { Some(j_raw) } else { None }
                    })
                } else if j_raw < joints.len() {
                    Some(j_raw)
                } else {
                    return Err(err(format!("<vertex_weights> joint index {j_raw} out of range 0..{}", joints.len())));
                };
                let Some(j_idx) = j_idx else {
                    return Err(err(format!("<vertex_weights> could not map joint entry {j_raw} to <skin> JOINT array")));
                };
                let weight = weight_stream.scalar(w_raw).ok_or_else(|| err(format!("<vertex_weights> weight index {w_raw} out of range")))?;
                if weight > 0.0 {
                    list.push((j_idx, weight));
                }
            }
            vertex_weights.push(list);
            cursor = end;
        }
    }

    Ok(SkinController { source, bind_shape_matrix, joints, inverse_bind_matrices: ibms, vertex_weights })
}

fn parse_morph(el: &XmlElement, warnings: &mut Vec<String>) -> Result<MorphController, Error> {
    let source = strip_hash(attr(el, "source").ok_or_else(|| err("<morph> missing source attribute"))?).to_string();
    let method = attr(el, "method").unwrap_or("NORMALIZED").to_string();
    let sources = parse_sources(el, warnings)?;
    let mut targets = Vec::new();
    if let Some(t) = child(el, "targets") {
        let inputs = parse_inputs(t);
        if let Some(mt) = find_input(&inputs, "MORPH_TARGET") {
            let stream = sources.get(&mt.source).ok_or_else(|| err(format!("<morph> MORPH_TARGET source '{}' missing", mt.source)))?;
            let weight_stream = find_input(&inputs, "MORPH_WEIGHT").and_then(|w| sources.get(&w.source));
            for i in 0..stream.count() {
                let raw = stream.text(i).ok_or_else(|| err(format!("<morph> MORPH_TARGET {i} is not an IDREF_array string")))?;
                let gid = strip_hash(raw.split_whitespace().next().unwrap_or(""));
                if gid.is_empty() {
                    continue;
                }
                let weight = weight_stream.and_then(|s| s.scalar(i)).unwrap_or(1.0);
                targets.push(MorphTarget { geometry: gid.to_string(), weight });
            }
        }
    }
    Ok(MorphController { source, method, targets })
}

fn parse_bind_material(el: Option<&XmlElement>) -> Vec<MaterialBinding> {
    let mut out = Vec::new();
    let Some(bm) = el else { return out };
    let mut scope = Vec::new();
    scope.push(bm);
    if let Some(tc) = child(bm, "technique_common") {
        scope.push(tc);
    }
    // Also scan custom techniques (<technique>) when technique_common is absent.
    for tech in children(bm, "technique") {
        scope.push(tech);
    }
    for parent in scope {
        for im in children(parent, "instance_material") {
            let symbol = attr(im, "symbol").unwrap_or("").to_string();
            let target = strip_hash(attr(im, "target").unwrap_or(""));
            if symbol.is_empty() || target.is_empty() {
                continue;
            }
            let vertex_inputs = children(im, "bind_vertex_input")
                .into_iter()
                .map(|b| BindVertexInput {
                    semantic: attr(b, "semantic").unwrap_or("").to_string(),
                    input_set: attr(b, "input_set").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0),
                })
                .collect();
            out.push(MaterialBinding { symbol, target: target.to_string(), vertex_inputs });
        }
    }
    out
}

fn parse_instance(el: &XmlElement, is_controller: bool) -> Option<NodeInstance> {
    let url = strip_hash(attr(el, "url").unwrap_or(""));
    if url.is_empty() {
        return None;
    }
    let materials = parse_bind_material(child(el, "bind_material"));
    if is_controller {
        let skeletons = children(el, "skeleton").into_iter().map(|s| strip_hash(&text_of(s)).to_string()).filter(|s| !s.is_empty()).collect();
        Some(NodeInstance::Controller { url: url.to_string(), materials, skeletons })
    } else {
        Some(NodeInstance::Geometry { url: url.to_string(), materials })
    }
}

fn parse_node_local_transforms(el: &XmlElement, warnings: &mut Vec<String>, label: &str) -> Result<Mat4Row, Error> {
    let mut local = identity_mat4();
    for ch in elements(el) {
        let tag = local_name(&ch.name);
        let m = match tag {
            "matrix" => {
                let vals = parse_float_list(&text_of(ch), &format!("node {label} <matrix>"))?;
                if vals.len() != 16 {
                    return Err(err(format!("node {label} <matrix> has {} values, expected 16", vals.len())));
                }
                let mut arr = [0.0; 16];
                arr.copy_from_slice(&vals);
                arr
            }
            "translate" => {
                let [x, y, z] = floats_exact::<3>(ch, &format!("node {label} <translate>"))?;
                [1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, y, 0.0, 0.0, 1.0, z, 0.0, 0.0, 0.0, 1.0]
            }
            "rotate" => {
                let [x, y, z, deg] = floats_exact::<4>(ch, &format!("node {label} <rotate>"))?;
                rotation_mat4(x, y, z, deg)
            }
            "scale" => {
                let [sx, sy, sz] = floats_exact::<3>(ch, &format!("node {label} <scale>"))?;
                [sx, 0.0, 0.0, 0.0, 0.0, sy, 0.0, 0.0, 0.0, 0.0, sz, 0.0, 0.0, 0.0, 0.0, 1.0]
            }
            "lookat" | "skew" => {
                warnings.push(format!("collada: node '{label}' uses unsupported <{tag}> transform (skipped)"));
                continue;
            }
            _ => continue,
        };
        local = mat4_mul(&local, &m);
    }
    Ok(local)
}

struct SceneBuilder<'a> {
    nodes: Vec<SceneNode>,
    lib_nodes: BTreeMap<String, &'a XmlElement>,
    warnings: Vec<String>,
}

impl<'a> SceneBuilder<'a> {
    fn add_node(&mut self, el: &'a XmlElement, parent: Option<usize>, lib_stack: &mut Vec<String>, depth: usize) -> Result<usize, Error> {
        if depth > MAX_NODE_DEPTH {
            return Err(err(format!("scene node nesting exceeds {MAX_NODE_DEPTH}")));
        }
        let label = attr(el, "id").or_else(|| attr(el, "sid")).or_else(|| attr(el, "name")).unwrap_or("<anonymous>");
        let local = parse_node_local_transforms(el, &mut self.warnings, label)?;
        let is_joint = attr(el, "type").is_some_and(|t| t.eq_ignore_ascii_case("JOINT"));
        let mut instances = Vec::new();
        for child_el in elements(el) {
            match local_name(&child_el.name) {
                "instance_geometry" => {
                    if let Some(inst) = parse_instance(child_el, false) {
                        instances.push(inst);
                    }
                }
                "instance_controller" => {
                    if let Some(inst) = parse_instance(child_el, true) {
                        instances.push(inst);
                    }
                }
                _ => {}
            }
        }
        let idx = self.nodes.len();
        self.nodes.push(SceneNode {
            id: attr(el, "id").map(str::to_owned),
            sid: attr(el, "sid").map(str::to_owned),
            name: attr(el, "name").map(str::to_owned),
            is_joint,
            parent,
            local,
            instances,
        });

        // Children in XML order: nested <node> and <instance_node>.
        for ch in elements(el) {
            match local_name(&ch.name) {
                "node" => {
                    self.add_node(ch, Some(idx), lib_stack, depth + 1)?;
                }
                "instance_node" => {
                    let url = strip_hash(attr(ch, "url").unwrap_or(""));
                    let Some(target) = self.lib_nodes.get(url).copied() else {
                        self.warnings.push(format!("collada: <instance_node url=\"#{url}\"> target not found in <library_nodes>, skipped"));
                        continue;
                    };
                    if lib_stack.iter().any(|existing| existing == url) {
                        self.warnings.push(format!("collada: cyclic <instance_node> reference `{url}` skipped"));
                        continue;
                    }
                    lib_stack.push(url.to_string());
                    self.add_node(target, Some(idx), lib_stack, depth + 1)?;
                    lib_stack.pop();
                }
                _ => {}
            }
        }
        Ok(idx)
    }
}

fn color4(el: &XmlElement, context: &str) -> Result<Option<[f64; 4]>, Error> {
    match child(el, "color") {
        Some(c) => Ok(Some(floats_exact::<4>(c, context)?)),
        None => Ok(None),
    }
}

fn single_float(el: &XmlElement, tag: &str, context: &str) -> Result<Option<f64>, Error> {
    match child(el, tag) {
        Some(sub) => {
            let raw = child(sub, "float").map(text_of).unwrap_or_else(|| text_of(sub));
            let vals = parse_float_list(&raw, context)?;
            Ok(vals.first().copied())
        }
        None => Ok(None),
    }
}

fn parse_effect(effect_id: &str, effect: &XmlElement, material_name: &str, warnings: &mut Vec<String>) -> Result<Material, Error> {
    let pc = child(effect, "profile_COMMON");
    let Some(pc) = pc else {
        warnings.push(format!("collada: effect '{effect_id}' has no profile_COMMON, default material values used"));
        return Ok(Material {
            id: effect_id.to_string(),
            name: material_name.to_string(),
            shading_model: "phong".into(),
            diffuse_color: None,
            diffuse_image: None,
            diffuse_texcoord: None,
            specular_color: None,
            shininess: None,
            emission_color: None,
            opacity: 1.0,
            double_sided: false,
        });
    };

    // sampler2D param id -> surface param id, surface param id -> image id.
    let mut sampler_to_surface: BTreeMap<String, String> = BTreeMap::new();
    let mut surface_to_image: BTreeMap<String, String> = BTreeMap::new();
    for np in children(pc, "newparam") {
        let Some(npid) = attr(np, "sid").or_else(|| attr(np, "id")) else { continue };
        if let Some(s) = child(np, "sampler2D") {
            if let Some(src) = child(s, "source") {
                sampler_to_surface.insert(npid.to_string(), text_of(src).trim().to_string());
            }
        }
        if let Some(surf) = child(np, "surface") {
            if let Some(init) = child(surf, "init_from") {
                surface_to_image.insert(npid.to_string(), strip_hash(text_of(init).trim()).to_string());
            }
        }
    }
    let resolve_texture = |tex_id: &str| -> String {
        if let Some(surf) = sampler_to_surface.get(tex_id) {
            if let Some(img) = surface_to_image.get(surf) {
                return img.clone();
            }
        }
        if let Some(img) = surface_to_image.get(tex_id) {
            return img.clone();
        }
        tex_id.to_string()
    };

    let technique = child(pc, "technique");
    let mut shading_el = None;
    let mut shading_model = "phong".to_string();
    if let Some(tech) = technique {
        for ch in elements(tech) {
            shading_model = local_name(&ch.name).to_string();
            shading_el = Some(ch);
            break;
        }
    }
    let mut diffuse_color = None;
    let mut diffuse_image = None;
    let mut diffuse_texcoord = None;
    let mut specular_color = None;
    let mut shininess = None;
    let mut emission_color = None;
    let mut opacity = 1.0;

    if let Some(sh) = shading_el {
        let ctx_label = format!("effect {effect_id}");
        if let Some(d) = child(sh, "diffuse") {
            diffuse_color = color4(d, &ctx_label)?;
            if let Some(tex) = child(d, "texture") {
                let raw_tex = attr(tex, "texture").unwrap_or("");
                if !raw_tex.is_empty() {
                    diffuse_image = Some(resolve_texture(raw_tex));
                }
                diffuse_texcoord = attr(tex, "texcoord").map(str::to_owned);
            }
        }
        if let Some(s) = child(sh, "specular") {
            specular_color = color4(s, &ctx_label)?;
        }
        shininess = single_float(sh, "shininess", &ctx_label)?;
        if let Some(e) = child(sh, "emission") {
            emission_color = color4(e, &ctx_label)?;
        }

        let transparent = child(sh, "transparent");
        let transparency_val = single_float(sh, "transparency", &ctx_label)?;
        if let (Some(tr), Some(tval)) = (transparent, transparency_val) {
            let opaque = attr(tr, "opaque").unwrap_or("A_ONE");
            let color = if let Some(c) = color4(tr, &ctx_label)? {
                c
            } else if let Some(fl) = single_float_in_children(tr, "float", &ctx_label)? {
                [fl, fl, fl, 1.0]
            } else {
                [1.0, 1.0, 1.0, 1.0]
            };
            opacity = match opaque {
                "A_ONE" => color[3] * tval,
                "RGB_ZERO" => 1.0 - color[0] * tval,
                "A_ZERO" => 1.0 - color[3] * tval,
                "RGB_ONE" => color[0] * tval,
                other => {
                    warnings.push(format!("collada: effect '{effect_id}' unknown <transparent opaque=\"{other}\">, treated as opaque"));
                    1.0
                }
            };
            opacity = opacity.clamp(0.0, 1.0);
        } else if transparent.is_none() && transparency_val.is_some() {
            opacity = transparency_val.unwrap_or(1.0).clamp(0.0, 1.0);
        }
    }

    let mut double_sided = false;
    if let Some(pc_root) = Some(pc) {
        for desc in descendants(pc_root) {
            if local_name(&desc.name) == "double_sided" {
                let t = text_of(desc);
                let trimmed = t.trim();
                let val = trimmed.parse::<f64>().map(|v| v > 0.5).unwrap_or(trimmed.eq_ignore_ascii_case("true"));
                double_sided = double_sided || val;
            }
        }
    }

    Ok(Material {
        id: effect_id.to_string(),
        name: material_name.to_string(),
        shading_model,
        diffuse_color,
        diffuse_image,
        diffuse_texcoord,
        specular_color,
        shininess,
        emission_color,
        opacity,
        double_sided,
    })
}

fn single_float_in_children(parent: &XmlElement, tag: &str, ctx: &str) -> Result<Option<f64>, Error> {
    match child(parent, tag) {
        Some(el) => Ok(parse_float_list(&text_of(el), ctx)?.first().copied()),
        None => Ok(None),
    }
}

fn descendants<'a>(root: &'a XmlElement) -> Vec<&'a XmlElement> {
    let mut out = Vec::new();
    let mut stack: Vec<&XmlElement> = elements(root).collect();
    while let Some(el) = stack.pop() {
        for ch in elements(el) {
            out.push(ch);
            stack.push(ch);
        }
    }
    out
}

pub(crate) fn parse_document(bytes: &[u8]) -> Result<ColladaDocument, Error> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(err(format!("input exceeds {MAX_INPUT_BYTES} byte limit")));
    }
    let text = std::str::from_utf8(bytes).map_err(|e| err(format!("file is not UTF-8: {e}")))?;
    let parsed = data_text_xml::parse(text).map_err(|e| {
        let short: String = e.chars().take(400).collect();
        err(format!("XML parse failed: {short}"))
    })?;
    let root_el: &XmlElement = match &parsed {
        XmlValue::Element(el) if local_name(&el.name) == "COLLADA" => el,
        XmlValue::Fragment(items) => items
            .iter()
            .find_map(|item| match item {
                XmlValue::Element(el) if local_name(&el.name) == "COLLADA" => Some(el),
                _ => None,
            })
            .ok_or_else(|| err("root <COLLADA> element not found"))?,
        XmlValue::Element(el) => return Err(err(format!("root element is <{}>, expected <COLLADA>", local_name(&el.name)))),
        _ => return Err(err("document contains no root element")),
    };

    let version = attr(root_el, "version").unwrap_or("1.4.1").to_string();
    let mut warnings = Vec::new();

    // Asset unit and up_axis.
    let mut unit_meter = 1.0f64;
    let mut up_axis = UpAxis::YUp;
    if let Some(asset) = child(root_el, "asset") {
        if let Some(unit) = child(asset, "unit") {
            if let Some(m) = attr(unit, "meter") {
                let parsed_m: f64 = m.parse().map_err(|_| err(format!("invalid <unit meter=\"{m}\">")))?;
                if !parsed_m.is_finite() || parsed_m <= 0.0 {
                    return Err(err(format!("<unit meter=\"{m}\"> must be finite and positive")));
                }
                unit_meter = parsed_m;
            }
        }
        if let Some(ua) = child(asset, "up_axis") {
            match text_of(ua).trim() {
                "X_UP" => up_axis = UpAxis::XUp,
                "Y_UP" => up_axis = UpAxis::YUp,
                "Z_UP" => up_axis = UpAxis::ZUp,
                other if !other.is_empty() => warnings.push(format!("collada: unknown <up_axis> {other}, defaulting to Y_UP")),
                _ => {}
            }
        }
    }

    // Images.
    let mut images = Vec::new();
    if let Some(lib) = child(root_el, "library_images") {
        for img in children(lib, "image") {
            let Some(id) = attr(img, "id") else {
                warnings.push("collada: <image> without id skipped".into());
                continue;
            };
            let init_from = child(img, "init_from").map(|el| text_of(el).trim().to_string()).unwrap_or_default();
            images.push(ImageResource { id: id.to_string(), init_from });
        }
    }

    // Effects (indexed by id).
    let mut effects_map: BTreeMap<&str, &XmlElement> = BTreeMap::new();
    if let Some(lib) = child(root_el, "library_effects") {
        for eff in children(lib, "effect") {
            if let Some(id) = attr(eff, "id") {
                if effects_map.insert(id, eff).is_some() {
                    warnings.push(format!("collada: duplicate <effect id=\"{id}\">, last kept"));
                }
            }
        }
    }

    // Materials with duplicate-id self-healing.
    let mut raw_materials: Vec<(&XmlElement, Option<Material>)> = Vec::new();
    if let Some(lib) = child(root_el, "library_materials") {
        for mat in children(lib, "material") {
            let Some(id) = attr(mat, "id") else {
                warnings.push("collada: <material> without id skipped".into());
                continue;
            };
            let display_name = attr(mat, "name").filter(|s| !s.trim().is_empty()).unwrap_or(id).to_string();
            let effect_url = child(mat, "instance_effect").and_then(|ie| attr(ie, "url")).map(strip_hash).map(str::to_owned);
            let parsed_opt = match &effect_url {
                Some(url) => match effects_map.get(url.as_str()) {
                    Some(eff) => Some(parse_effect(id, eff, &display_name, &mut warnings)?),
                    None => {
                        warnings.push(format!("collada: material '{id}' references missing effect '{url}'; using default material values"));
                        None
                    }
                },
                None => {
                    warnings.push(format!("collada: material '{id}' has no <instance_effect>; using default material values"));
                    None
                }
            };
            raw_materials.push((mat, parsed_opt));
        }
    }
    let mut canonical_idx: BTreeMap<String, usize> = BTreeMap::new();
    for (i, (el, opt)) in raw_materials.iter().enumerate() {
        let id = attr(el, "id").unwrap_or("");
        match canonical_idx.get(id) {
            None => {
                canonical_idx.insert(id.to_string(), i);
            }
            Some(&existing) => {
                let existing_valid = raw_materials[existing].1.is_some();
                if !existing_valid && opt.is_some() {
                    canonical_idx.insert(id.to_string(), i);
                }
            }
        }
    }
    let mut seen_raw_ids = BTreeSet::new();
    let mut duplicate_ids = BTreeSet::new();
    for (el, _) in &raw_materials {
        let id = attr(el, "id").unwrap_or("");
        if !seen_raw_ids.insert(id) {
            duplicate_ids.insert(id.to_string());
        }
    }
    if !duplicate_ids.is_empty() {
        let list: Vec<&str> = duplicate_ids.iter().map(String::as_str).collect();
        warnings.push(format!("collada: duplicate <material id> entries detected ({}): {} — resolved each id to its first valid effect entry", list.len(), list.join(", ")));
    }
    let mut materials = Vec::new();
    for (i, (el, opt)) in raw_materials.iter().enumerate() {
        let id = attr(el, "id").unwrap_or("");
        if canonical_idx.get(id).copied() != Some(i) {
            continue;
        }
        let m = match opt.clone() {
            Some(mut m) => {
                m.id = id.to_string();
                m
            }
            None => Material {
                id: id.to_string(),
                name: attr(el, "name").filter(|s| !s.trim().is_empty()).unwrap_or(id).to_string(),
                shading_model: "phong".into(),
                diffuse_color: None,
                diffuse_image: None,
                diffuse_texcoord: None,
                specular_color: None,
                shininess: None,
                emission_color: None,
                opacity: 1.0,
                double_sided: false,
            },
        };
        materials.push(m);
    }

    // Geometries.
    let mut geometries = Vec::new();
    let mut seen_geom_ids = BTreeSet::new();
    if let Some(lib) = child(root_el, "library_geometries") {
        for (i, g) in children(lib, "geometry").into_iter().enumerate() {
            if let Some(geom) = parse_geometry(g, i, &mut warnings)? {
                if !seen_geom_ids.insert(geom.id.clone()) {
                    return Err(err(format!("duplicate <geometry id=\"{}\">", geom.id)));
                }
                geometries.push(geom);
            }
        }
    }

    // Controllers.
    let mut controllers = Vec::new();
    if let Some(lib) = child(root_el, "library_controllers") {
        for (i, c) in children(lib, "controller").into_iter().enumerate() {
            let id = attr(c, "id").map(str::to_owned).unwrap_or_else(|| format!("controller-{i}"));
            if let Some(skin) = child(c, "skin") {
                controllers.push(Controller { id, kind: ControllerKind::Skin(parse_skin(skin, &mut warnings)?) });
            } else if let Some(morph) = child(c, "morph") {
                controllers.push(Controller { id, kind: ControllerKind::Morph(parse_morph(morph, &mut warnings)?) });
            } else {
                warnings.push(format!("collada: controller '{id}' has neither <skin> nor <morph>, skipped"));
            }
        }
    }

    // Library nodes for <instance_node> expansion.
    let mut lib_nodes: BTreeMap<String, &XmlElement> = BTreeMap::new();
    if let Some(lib) = child(root_el, "library_nodes") {
        for n in children(lib, "node") {
            if let Some(id) = attr(n, "id") {
                lib_nodes.insert(id.to_string(), n);
            }
        }
    }

    // Choose active <visual_scene> via <scene><instance_visual_scene>.
    let active_scene_url = child(root_el, "scene")
        .and_then(|sc| child(sc, "instance_visual_scene"))
        .and_then(|is| attr(is, "url"))
        .map(strip_hash);
    let mut scene_el = None;
    if let Some(lib) = child(root_el, "library_visual_scenes") {
        let scenes = children(lib, "visual_scene");
        if let Some(url) = active_scene_url {
            scene_el = scenes.iter().find(|s| attr(s, "id") == Some(url)).copied();
        }
        if scene_el.is_none() {
            scene_el = scenes.first().copied();
        }
        if scenes.len() > 1 {
            warnings.push(format!("collada: {} <visual_scene> libraries present; instantiated '{}'", scenes.len(), scene_el.and_then(|s| attr(s, "id")).unwrap_or("<first>")));
        }
    } else if let Some(vs) = child(root_el, "visual_scene") {
        scene_el = Some(vs);
    }

    let mut scene_builder = SceneBuilder { nodes: Vec::new(), lib_nodes, warnings: Vec::new() };
    let mut scene_roots = Vec::new();
    if let Some(vs) = scene_el {
        for ch in elements(vs) {
            if local_name(&ch.name) == "node" {
                let idx = scene_builder.add_node(ch, None, &mut Vec::new(), 0)?;
                scene_roots.push(idx);
            } else if local_name(&ch.name) == "instance_node" {
                let url = strip_hash(attr(ch, "url").unwrap_or(""));
                if let Some(target) = scene_builder.lib_nodes.get(url).copied() {
                    if !scene_builder.lib_nodes.contains_key(url) {
                        continue;
                    }
                    let idx = scene_builder.add_node(target, None, &mut vec![url.to_string()], 0)?;
                    scene_roots.push(idx);
                } else {
                    scene_builder.warnings.push(format!("collada: root <instance_node url=\"#{url}\"> not found in <library_nodes>"));
                }
            }
        }
    }
    warnings.extend(scene_builder.warnings);

    let mut animations_count = 0usize;
    if let Some(lib) = child(root_el, "library_animations") {
        // Count top-level and direct-child <animation> blocks (not per-channel leaf nodes).
        animations_count = children(lib, "animation").len() + children(lib, "animation").iter().map(|a| children(a, "animation").len()).sum::<usize>();
    }

    Ok(ColladaDocument {
        version,
        unit_meter,
        up_axis,
        geometries,
        images,
        materials,
        controllers,
        nodes: scene_builder.nodes,
        scene_roots,
        animations_count,
        warnings,
    })
}
