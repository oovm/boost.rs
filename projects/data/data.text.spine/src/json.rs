//! Spine JSON parser for versions 3.6, 3.7, 3.8, 4.0, 4.1, 4.2+.

use serde_json::Value;
use std::collections::BTreeMap;

use crate::model::*;

#[derive(Debug, Clone, PartialEq)]
pub struct SpineJsonError(pub String);

impl std::fmt::Display for SpineJsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Spine JSON parse error: {}", self.0)
    }
}

impl std::error::Error for SpineJsonError {}

fn num(obj: &Value, key: &str, default: f32) -> f32 {
    obj.get(key).and_then(Value::as_f64).map(|v| v as f32).unwrap_or(default)
}

fn opt_num(obj: &Value, key: &str) -> Option<f32> {
    obj.get(key).and_then(Value::as_f64).map(|v| v as f32)
}

fn bflag(obj: &Value, key: &str, default: bool) -> bool {
    obj.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn str_opt(obj: &Value, key: &str) -> Option<String> {
    obj.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn usize_field(obj: &Value, key: &str, default: usize) -> usize {
    obj.get(key).and_then(Value::as_u64).map(|v| v as usize).unwrap_or(default)
}

fn i32_field(obj: &Value, key: &str, default: i32) -> i32 {
    obj.get(key).and_then(Value::as_i64).map(|v| v as i32).unwrap_or(default)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses hex color (`#rrggbb`, `rrggbb`, `rrggbbaa`) to normalized floats.
pub fn parse_hex_color(s: &str) -> Option<[f32; 4]> {
    let h = s.strip_prefix('#').unwrap_or(s);
    if h.len() != 6 && h.len() != 8 {
        return None;
    }
    let bytes = h.as_bytes();
    let mut vals = Vec::with_capacity(h.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        vals.push((hi * 16 + lo) as f32 / 255.0);
    }
    let r = vals[0];
    let g = vals[1];
    let b = vals[2];
    let a = vals.get(3).copied().unwrap_or(1.0);
    Some([r, g, b, a])
}

fn color_or_white(obj: &Value, key: &str) -> [f32; 4] {
    str_opt(obj, key).and_then(|s| parse_hex_color(&s)).unwrap_or([1.0, 1.0, 1.0, 1.0])
}

fn parse_sequence(obj: &Value) -> Option<SpineSequence> {
    let seq = obj.get("sequence")?;
    if seq.is_null() {
        return None;
    }
    Some(SpineSequence {
        count: usize_field(seq, "count", 0),
        start: usize_field(seq, "start", 1),
        digits: usize_field(seq, "digits", 0),
        setup_index: usize_field(seq, "setup", 0),
    })
}

fn vec_f32(val: Option<&Value>) -> Vec<f32> {
    val.and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_f64).map(|v| v as f32).collect())
        .unwrap_or_default()
}

fn parse_vertices(raw: Option<&Value>, expected_vertex_count: usize, ctx: &str) -> Result<SpineVertices, SpineJsonError> {
    let flat = vec_f32(raw);
    let raw_len = raw.and_then(Value::as_array).map(Vec::len).unwrap_or(0);
    let vc = if expected_vertex_count > 0 { expected_vertex_count } else { flat.len() / 2 };
    let weighted = raw.is_some() && raw_len != vc * 2;
    if !weighted {
        if raw.is_some() && raw_len < vc * 2 {
            return Err(SpineJsonError(format!("{ctx}: unweighted vertices length {raw_len} < expected {}", vc * 2)));
        }
        return Ok(SpineVertices { vertex_count: vc, weighted: false, bones: Vec::new(), vertices: flat });
    }
    let mut bones = Vec::new();
    let mut vertices = Vec::new();
    let mut i = 0usize;
    let mut vertex_seen = 0usize;
    while i < flat.len() && vertex_seen < vc {
        let count = *flat.get(i).ok_or_else(|| SpineJsonError(format!("{ctx}: missing influence count")))? as usize;
        i += 1;
        bones.push(count);
        for _ in 0..count {
            if i + 3 > flat.len() {
                return Err(SpineJsonError(format!("{ctx}: truncated weighted vertex data")));
            }
            let bone_idx = flat[i] as usize;
            let x = flat[i + 1];
            let y = flat[i + 2];
            bones.push(bone_idx);
            vertices.push(x);
            vertices.push(y);
            vertices.push(flat[i + 3]); // weight
            i += 4;
        }
        vertex_seen += 1;
    }
    if vertex_seen != vc {
        return Err(SpineJsonError(format!("{ctx}: weighted vertex groups {vertex_seen} != expected {vc}")));
    }
    Ok(SpineVertices { vertex_count: vc, weighted: true, bones, vertices })
}

fn curve_spec(key_frame: &Value, components: usize) -> SpineCurve {
    match key_frame.get("curve") {
        None | Some(Value::Null) => SpineCurve::Linear,
        Some(Value::String(s)) if s == "stepped" => SpineCurve::Stepped,
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(components);
            for c in 0..components {
                let base = if arr.len() == 4 { 0 } else { c * 4 };
                if base + 4 <= arr.len() {
                    let n = |i: usize| arr[base + i].as_f64().unwrap_or(0.0) as f32;
                    out.push([n(0), n(1), n(2), n(3)]);
                } else {
                    out.push([0.0, 0.0, 1.0, 1.0]);
                }
            }
            SpineCurve::Bezier(out)
        }
        _ => SpineCurve::Linear,
    }
}

/// Maps a 4-channel 3.x transform-timeline curve (rotate, translate, scale, shear)
/// onto the 6-channel 4.x value order (rotate, x, y, scaleX, scaleY, shearY).
fn expand_four_channel_curve(curve: SpineCurve) -> SpineCurve {
    match curve {
        SpineCurve::Bezier(controls) if controls.len() >= 4 => {
            SpineCurve::Bezier(vec![controls[0], controls[1], controls[1], controls[2], controls[2], controls[3]])
        }
        other => other,
    }
}

fn bone_transform_from_json(obj: &Value) -> (BoneTransformMode, Option<String>) {
    if let Some(inherit) = obj.get("inherit").and_then(Value::as_str) {
        let mode = BoneTransformMode::from_name(inherit);
        return (mode, Some(inherit.to_owned()));
    }
    if let Some(n) = obj.get("transform").and_then(Value::as_u64) {
        return (BoneTransformMode::from_index(n as u8), None);
    }
    if let Some(s) = obj.get("transform").and_then(Value::as_str) {
        return (BoneTransformMode::from_name(s), None);
    }
    (BoneTransformMode::Normal, None)
}

fn find_bone_idx(bones: &[SpineBone], name: &str) -> Result<usize, SpineJsonError> {
    bones.iter().position(|b| b.name == name).ok_or_else(|| SpineJsonError(format!("unknown bone `{name}`")))
}

fn find_slot_idx(slots: &[SpineSlot], name: &str) -> Result<usize, SpineJsonError> {
    slots.iter().position(|s| s.name == name).ok_or_else(|| SpineJsonError(format!("unknown slot `{name}`")))
}

fn find_ik_idx(list: &[SpineIkConstraint], name: &str) -> Result<usize, SpineJsonError> {
    list.iter().position(|c| c.name == name).ok_or_else(|| SpineJsonError(format!("unknown ik constraint `{name}`")))
}

fn find_transform_idx(list: &[SpineTransformConstraint], name: &str) -> Result<usize, SpineJsonError> {
    list.iter().position(|c| c.name == name).ok_or_else(|| SpineJsonError(format!("unknown transform constraint `{name}`")))
}

fn find_path_idx(list: &[SpinePathConstraint], name: &str) -> Result<usize, SpineJsonError> {
    list.iter().position(|c| c.name == name).ok_or_else(|| SpineJsonError(format!("unknown path constraint `{name}`")))
}

fn blend_mode_name(obj: &Value) -> String {
    match obj.get("blend") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => match n.as_u64().unwrap_or(0) {
            1 => "additive".into(),
            2 => "multiply".into(),
            3 => "screen".into(),
            _ => "normal".into(),
        },
        _ => "normal".into(),
    }
}

fn parse_attachment(
    key: &str,
    obj: &Value,
    slots: &[SpineSlot],
    bone_hint: usize,
) -> Result<SpineAttachment, SpineJsonError> {
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("region").to_ascii_lowercase();
    let att_name = str_opt(obj, "name").unwrap_or_else(|| key.to_owned());
    let color = color_or_white(obj, "color");
    match kind.as_str() {
        "region" => Ok(SpineAttachment::Region {
            name: att_name,
            path: str_opt(obj, "path").unwrap_or_else(|| key.to_owned()),
            rotation: num(obj, "rotation", 0.0),
            x: num(obj, "x", 0.0),
            y: num(obj, "y", 0.0),
            scale_x: num(obj, "scaleX", 1.0),
            scale_y: num(obj, "scaleY", 1.0),
            width: num(obj, "width", 0.0),
            height: num(obj, "height", 0.0),
            color,
            sequence: parse_sequence(obj),
        }),
        "mesh" if obj.get("parent").is_some() => {
            Ok(SpineAttachment::Mesh(SpineMesh {
                name: att_name,
                path: str_opt(obj, "path").unwrap_or_else(|| key.to_owned()),
                color,
                vertex_count: 0,
                uvs: Vec::new(),
                triangles: Vec::new(),
                hull_length: 0,
                vertices: SpineVertices::default(),
                edges: Vec::new(),
                width: num(obj, "width", 0.0),
                height: num(obj, "height", 0.0),
                sequence: parse_sequence(obj),
                linked_parent: str_opt(obj, "parent"),
                linked_skin: str_opt(obj, "skin"),
                inherit_timelines: bflag(obj, "timelines", true),
            }))
        }
        "linkedmesh" => Ok(SpineAttachment::Mesh(SpineMesh {
            name: att_name,
            path: str_opt(obj, "path").unwrap_or_else(|| key.to_owned()),
            color,
            vertex_count: 0,
            uvs: Vec::new(),
            triangles: Vec::new(),
            hull_length: 0,
            vertices: SpineVertices::default(),
            edges: Vec::new(),
            width: num(obj, "width", 0.0),
            height: num(obj, "height", 0.0),
            sequence: parse_sequence(obj),
            linked_parent: str_opt(obj, "parent"),
            linked_skin: str_opt(obj, "skin"),
            inherit_timelines: bflag(obj, "timelines", true),
        })),
        "mesh" => {
            let uvs = vec_f32(obj.get("uvs"));
            let vertex_count = if uvs.len() % 2 == 0 { uvs.len() / 2 } else { usize_field(obj, "vertexCount", uvs.len() / 2) };
            let vertices = parse_vertices(obj.get("vertices"), vertex_count, "mesh.vertices")?;
            let triangles = vec_f32(obj.get("triangles")).into_iter().map(|v| v as u32).collect();
            let edges = vec_f32(obj.get("edges")).into_iter().map(|v| v as u32).collect();
            Ok(SpineAttachment::Mesh(SpineMesh {
                name: att_name,
                path: str_opt(obj, "path").unwrap_or_else(|| key.to_owned()),
                color,
                vertex_count,
                uvs,
                triangles,
                hull_length: usize_field(obj, "hull", 0),
                vertices,
                edges,
                width: num(obj, "width", 0.0),
                height: num(obj, "height", 0.0),
                sequence: parse_sequence(obj),
                linked_parent: None,
                linked_skin: None,
                inherit_timelines: true,
            }))
        }
        "boundingbox" | "bounding_box" => {
            let vc = usize_field(obj, "vertexCount", vec_f32(obj.get("vertices")).len() / 2);
            Ok(SpineAttachment::BoundingBox {
                name: att_name,
                vertices: parse_vertices(obj.get("vertices"), vc, "boundingbox.vertices")?,
                color,
            })
        }
        "path" => {
            let vc = usize_field(obj, "vertexCount", vec_f32(obj.get("vertices")).len() / 2);
            Ok(SpineAttachment::Path {
                name: att_name,
                closed: bflag(obj, "closed", false),
                constant_speed: bflag(obj, "constantSpeed", true),
                vertices: parse_vertices(obj.get("vertices"), vc, "path.vertices")?,
                lengths: vec_f32(obj.get("lengths")),
                color,
            })
        }
        "point" => Ok(SpineAttachment::Point {
            name: att_name,
            x: num(obj, "x", 0.0),
            y: num(obj, "y", 0.0),
            rotation: num(obj, "rotation", 0.0),
            color,
        }),
        "clipping" => {
            let vc = usize_field(obj, "vertexCount", vec_f32(obj.get("vertices")).len() / 2);
            let end_slot = str_opt(obj, "end")
                .and_then(|s| slots.iter().position(|sl| sl.name == s))
                .or_else(|| obj.get("endSlot").and_then(Value::as_u64).map(|n| n as usize));
            Ok(SpineAttachment::Clipping {
                name: att_name,
                end_slot,
                vertices: parse_vertices(obj.get("vertices"), vc, "clipping.vertices")?,
                color,
            })
        }
        _ => {
            let _ = bone_hint;
            Err(SpineJsonError(format!("unsupported attachment type `{kind}` for `{key}`")))
        }
    }
}

/// Parses Spine skeleton JSON bytes (UTF-8).
pub fn parse_json(text: &str) -> Result<SpineSkeleton, SpineJsonError> {
    let root: Value = serde_json::from_str(text).map_err(|e| SpineJsonError(e.to_string()))?;
    parse_value(&root)
}

pub fn parse_value(root: &Value) -> Result<SpineSkeleton, SpineJsonError> {
    if root.get("skeleton").is_none() && root.get("bones").is_none() {
        return Err(SpineJsonError("missing Spine `skeleton` header / `bones` root".into()));
    }
    let header = root.get("skeleton").cloned().unwrap_or(Value::Null);
    let version = str_opt(&header, "spine").unwrap_or_else(|| "unknown".to_owned());
    let mut bones = Vec::new();
    if let Some(arr) = root.get("bones").and_then(Value::as_array) {
        for b in arr {
            let name = str_opt(b, "name").unwrap_or_default();
            let parent = match str_opt(b, "parent") {
                Some(p) => Some(bones.iter().position(|x: &SpineBone| x.name == p).ok_or_else(|| SpineJsonError(format!("bone `{name}` has unknown parent `{p}`")))?),
                None => None,
            };
            let (transform_mode, inherit_label) = bone_transform_from_json(b);
            bones.push(SpineBone {
                name,
                parent,
                length: num(b, "length", 0.0),
                x: num(b, "x", 0.0),
                y: num(b, "y", 0.0),
                rotation: num(b, "rotation", 0.0),
                scale_x: num(b, "scaleX", 1.0),
                scale_y: num(b, "scaleY", 1.0),
                shear_x: num(b, "shearX", 0.0),
                shear_y: num(b, "shearY", 0.0),
                transform_mode,
                skin_required: bflag(b, "skin", false),
                color: None,
                inherit_label,
                icon: str_opt(b, "icon"),
                visible: bflag(b, "visible", true),
            });
        }
    }

    let mut slots = Vec::new();
    if let Some(arr) = root.get("slots").and_then(Value::as_array) {
        for s in arr {
            let bone_name = str_opt(s, "bone").unwrap_or_default();
            let bone = find_bone_idx(&bones, &bone_name)?;
            slots.push(SpineSlot {
                name: str_opt(s, "name").unwrap_or_default(),
                bone,
                color: color_or_white(s, "color"),
                dark_color: str_opt(s, "dark").and_then(|h| parse_hex_color(&h)).map(|c| [c[0], c[1], c[2]]),
                attachment: str_opt(s, "attachment"),
                blend_mode: blend_mode_name(s),
                visible: bflag(s, "visible", true),
            });
        }
    }

    let mut ik_constraints = Vec::new();
    if let Some(arr) = root.get("ik").and_then(Value::as_array) {
        for c in arr {
            let bones_idx = c.get("bones").and_then(Value::as_array).map(|a| {
                a.iter().filter_map(Value::as_str).filter_map(|n| bones.iter().position(|b| b.name == n)).collect()
            }).unwrap_or_default();
            let target = str_opt(c, "target").and_then(|n| bones.iter().position(|b| b.name == n)).unwrap_or(0);
            let bend_positive = if let Some(bp) = c.get("bendPositive") {
                bp.as_bool().unwrap_or(true)
            } else if let Some(bd) = c.get("bendDirection").and_then(Value::as_i64) {
                bd >= 0
            } else {
                true
            };
            ik_constraints.push(SpineIkConstraint {
                name: str_opt(c, "name").unwrap_or_default(),
                order: usize_field(c, "order", 0),
                skin_required: bflag(c, "skin", false),
                bones: bones_idx,
                target,
                mix: num(c, "mix", 1.0),
                softness: num(c, "softness", 0.0),
                bend_positive,
                compress: bflag(c, "compress", false),
                stretch: bflag(c, "stretch", false),
                uniform: bflag(c, "uniform", false),
            });
        }
    }

    let mut transform_constraints = Vec::new();
    if let Some(arr) = root.get("transform").and_then(Value::as_array) {
        for c in arr {
            let bones_idx = c.get("bones").and_then(Value::as_array).map(|a| {
                a.iter().filter_map(Value::as_str).filter_map(|n| bones.iter().position(|b| b.name == n)).collect()
            }).unwrap_or_default();
            let target = str_opt(c, "target").and_then(|n| bones.iter().position(|b| b.name == n)).unwrap_or(0);
            transform_constraints.push(SpineTransformConstraint {
                name: str_opt(c, "name").unwrap_or_default(),
                order: usize_field(c, "order", 0),
                skin_required: bflag(c, "skin", false),
                bones: bones_idx,
                target,
                local: bflag(c, "local", false),
                relative: bflag(c, "relative", false),
                offset_rotation: num(c, "rotation", num(c, "offsetRotation", 0.0)),
                offset_x: num(c, "x", num(c, "offsetX", 0.0)),
                offset_y: num(c, "y", num(c, "offsetY", 0.0)),
                offset_scale_x: num(c, "scaleX", num(c, "offsetScaleX", 0.0)),
                offset_scale_y: num(c, "scaleY", num(c, "offsetScaleY", 0.0)),
                offset_shear_y: num(c, "shearY", num(c, "offsetShearY", 0.0)),
                // 4.x: mixRotate/mixX/mixY/mixScaleX/mixScaleY/mixShearY.
                // 3.x: rotateMix/translateMix/scaleMix/shearMix (omitted = 1.0).
                mix_rotate: num(c, "mixRotate", num(c, "rotateMix", 1.0)),
                mix_x: num(c, "mixX", num(c, "translateMix", 1.0)),
                mix_y: num(c, "mixY", num(c, "mixX", num(c, "translateMix", 1.0))),
                mix_scale_x: num(c, "mixScaleX", num(c, "scaleMix", 1.0)),
                mix_scale_y: num(c, "mixScaleY", num(c, "mixScaleX", num(c, "scaleMix", 1.0))),
                mix_shear_y: num(c, "mixShearY", num(c, "shearMix", 1.0)),
            });
        }
    }

    let mut path_constraints = Vec::new();
    if let Some(arr) = root.get("path").and_then(Value::as_array) {
        for c in arr {
            let bones_idx = c.get("bones").and_then(Value::as_array).map(|a| {
                a.iter().filter_map(Value::as_str).filter_map(|n| bones.iter().position(|b| b.name == n)).collect()
            }).unwrap_or_default();
            let target_slot = str_opt(c, "target")
                .or_else(|| str_opt(c, "slot"))
                .and_then(|n| slots.iter().position(|s| s.name == n))
                .unwrap_or(0);
            let mix_x = num(c, "mixX", num(c, "translateMix", 1.0));
            path_constraints.push(SpinePathConstraint {
                name: str_opt(c, "name").unwrap_or_default(),
                order: usize_field(c, "order", 0),
                skin_required: bflag(c, "skin", false),
                bones: bones_idx,
                target_slot,
                // Official numeric enum values shared with the binary parser.
                position_mode: c.get("positionMode").and_then(Value::as_str).map(|s| if s.eq_ignore_ascii_case("fixed") { 0 } else { 1 }).unwrap_or_else(|| c.get("positionMode").and_then(Value::as_u64).unwrap_or(1) as usize),
                spacing_mode: c.get("spacingMode").and_then(Value::as_str).map(|s| match s.to_ascii_lowercase().as_str() { "fixed" => 1, "percent" => 2, "proportional" => 3, _ => 0 }).unwrap_or_else(|| c.get("spacingMode").and_then(Value::as_u64).unwrap_or(0) as usize),
                rotate_mode: c.get("rotateMode").and_then(Value::as_str).map(|s| match s.to_ascii_lowercase().as_str() { "chain" => 1, "chainscale" => 2, _ => 0 }).unwrap_or_else(|| c.get("rotateMode").and_then(Value::as_u64).unwrap_or(0) as usize),
                offset_rotation: num(c, "offsetRotation", 0.0),
                position: num(c, "position", 0.0),
                spacing: num(c, "spacing", 0.0),
                mix_rotate: num(c, "mixRotate", 1.0),
                mix_x,
                mix_y: num(c, "mixY", mix_x),
            });
        }
    }

    let mut events = Vec::new();
    if let Some(obj) = root.get("events").and_then(Value::as_object) {
        for (name, e) in obj {
            events.push(SpineEventDef {
                name: name.clone(),
                int_value: i32_field(e, "int", 0),
                float_value: num(e, "float", 0.0),
                string_value: str_opt(e, "string").unwrap_or_default(),
                audio_path: str_opt(e, "audio"),
                volume: num(e, "volume", 1.0),
                balance: num(e, "balance", 0.0),
            });
        }
    }

    let mut skins: Vec<SpineSkin> = Vec::new();
    if let Some(skins_val) = root.get("skins") {
        if let Some(arr) = skins_val.as_array() {
            // Spine 4.x array form.
            for s in arr {
                let name = str_opt(s, "name").unwrap_or_else(|| "default".into());
                let mut skin = SpineSkin::new(&name);
                skin.bones = s.get("bones").and_then(Value::as_array).map(|a| {
                    a.iter().filter_map(Value::as_str).filter_map(|n| bones.iter().position(|b| b.name == n)).collect()
                }).unwrap_or_default();
                skin.ik = s.get("ik").and_then(Value::as_array).map(|a| {
                    a.iter().filter_map(Value::as_str).filter_map(|n| ik_constraints.iter().position(|c| c.name == n)).collect()
                }).unwrap_or_default();
                skin.transform = s.get("transform").and_then(Value::as_array).map(|a| {
                    a.iter().filter_map(Value::as_str).filter_map(|n| transform_constraints.iter().position(|c| c.name == n)).collect()
                }).unwrap_or_default();
                skin.path = s.get("path").and_then(Value::as_array).map(|a| {
                    a.iter().filter_map(Value::as_str).filter_map(|n| path_constraints.iter().position(|c| c.name == n)).collect()
                }).unwrap_or_default();
                let attachments_root = s.get("attachments").unwrap_or(s);
                if let Some(slot_map) = attachments_root.as_object() {
                    for (slot_name, entries) in slot_map {
                        if matches!(slot_name.as_str(), "name" | "bones" | "ik" | "transform" | "path" | "physics" | "attachments") && entries.is_string() {
                            continue;
                        }
                        let Ok(slot_idx) = find_slot_idx(&slots, slot_name) else { continue };
                        if let Some(entries_obj) = entries.as_object() {
                            let mut amap = BTreeMap::new();
                            for (key, a) in entries_obj {
                                if let Ok(att) = parse_attachment(key, a, &slots, 0) {
                                    amap.insert(key.clone(), att);
                                }
                            }
                            if !amap.is_empty() {
                                skin.slots.insert(slot_idx, amap);
                            }
                        }
                    }
                }
                skins.push(skin);
            }
        } else if let Some(obj) = skins_val.as_object() {
            // Spine 3.x map form.
            for (name, entries_root) in obj {
                let mut skin = SpineSkin::new(name);
                if let Some(slot_map) = entries_root.as_object() {
                    for (slot_name, entries) in slot_map {
                        let slot_idx = find_slot_idx(&slots, slot_name)?;
                        if let Some(entries_obj) = entries.as_object() {
                            let mut amap = BTreeMap::new();
                            for (key, a) in entries_obj {
                                let att = parse_attachment(key, a, &slots, 0)?;
                                amap.insert(key.clone(), att);
                            }
                            skin.slots.insert(slot_idx, amap);
                        }
                    }
                }
                skins.push(skin);
            }
        }
    }

    resolve_linked_meshes(&mut skins).map_err(SpineJsonError)?;

    let mut animations = Vec::new();
    if let Some(anims) = root.get("animations").and_then(Value::as_object) {
        for (anim_name, a) in anims {
            animations.push(parse_animation(
                anim_name,
                a,
                &bones,
                &slots,
                &ik_constraints,
                &transform_constraints,
                &path_constraints,
                &skins,
                &events,
            )?);
        }
    }

    Ok(SpineSkeleton {
        version,
        hash: str_opt(&header, "hash").unwrap_or_default(),
        x: num(&header, "x", 0.0),
        y: num(&header, "y", 0.0),
        width: num(&header, "width", 0.0),
        height: num(&header, "height", 0.0),
        fps: num(&header, "fps", 30.0),
        images_path: str_opt(&header, "images"),
        audio_path: str_opt(&header, "audio"),
        reference_scale: opt_num(&header, "referenceScale"),
        bones,
        slots,
        ik_constraints,
        transform_constraints,
        path_constraints,
        physics_constraints: Vec::new(),
        skins,
        events,
        animations,
    })
}

#[allow(clippy::too_many_arguments)]
fn parse_animation(
    anim_name: &str,
    a: &Value,
    bones: &[SpineBone],
    slots: &[SpineSlot],
    ik: &[SpineIkConstraint],
    transform: &[SpineTransformConstraint],
    path: &[SpinePathConstraint],
    skins: &[SpineSkin],
    events: &[SpineEventDef],
) -> Result<SpineAnimation, SpineJsonError> {
    let mut out = SpineAnimation { name: anim_name.to_owned(), ..SpineAnimation::default() };

    // Slots.
    if let Some(slot_map) = a.get("slots").and_then(Value::as_object) {
        for (slot_name, timelines) in slot_map {
            let slot_index = find_slot_idx(slots, slot_name)?;
            if let Some(tmap) = timelines.as_object() {
                for (tkind, raw_frames) in tmap {
                    let Some(arr) = raw_frames.as_array() else { continue };
                    if arr.is_empty() {
                        continue;
                    }
                    let norm_kind = match tkind.as_str() {
                        "color" => "rgba",
                        "twoColor" => "rgba2",
                        other => other,
                    };
                    match norm_kind {
                        "attachment" => {
                            let frames: Vec<SpineCurveFrame> = arr.iter().map(|f| SpineCurveFrame {
                                time: num(f, "time", 0.0),
                                values: Vec::new(),
                                curve: SpineCurve::Stepped,
                            }).collect();
                            let names: Vec<Option<String>> = arr.iter().map(|f| f.get("name").and_then(Value::as_str).map(str::to_owned)).collect();
                            out.slot_timelines.push(SpineSlotTimeline {
                                slot_index,
                                kind: "attachment".into(),
                                frames,
                                attachment_names: names,
                                sequence_frames: Vec::new(),
                            });
                        }
                        "rgba" | "rgb" | "alpha" | "rgba2" | "rgb2" => {
                            let (components, values): (usize, Vec<Vec<f32>>) = match norm_kind {
                                "rgba" => (4, arr.iter().map(|f| {
                                    let c = color_or_white(f, "color");
                                    vec![c[0], c[1], c[2], c[3]]
                                }).collect()),
                                "rgb" => (3, arr.iter().map(|f| {
                                    let c = color_or_white(f, "color");
                                    vec![c[0], c[1], c[2]]
                                }).collect()),
                                "alpha" => (1, arr.iter().map(|f| vec![num(f, "value", 1.0)]).collect()),
                                "rgba2" => (7, arr.iter().map(|f| {
                                    let l = str_opt(f, "light").and_then(|h| parse_hex_color(&h)).unwrap_or([1.0, 1.0, 1.0, 1.0]);
                                    let d = str_opt(f, "dark").and_then(|h| parse_hex_color(&h)).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                                    vec![l[0], l[1], l[2], l[3], d[0], d[1], d[2]]
                                }).collect()),
                                _ => (6, arr.iter().map(|f| {
                                    let l = str_opt(f, "light").and_then(|h| parse_hex_color(&h)).unwrap_or([1.0, 1.0, 1.0, 1.0]);
                                    let d = str_opt(f, "dark").and_then(|h| parse_hex_color(&h)).unwrap_or([0.0, 0.0, 0.0, 1.0]);
                                    vec![l[0], l[1], l[2], d[0], d[1], d[2]]
                                }).collect()),
                            };
                            let frames = arr.iter().enumerate().map(|(i, f)| SpineCurveFrame {
                                time: num(f, "time", 0.0),
                                values: values[i].clone(),
                                curve: curve_spec(f, components),
                            }).collect();
                            out.slot_timelines.push(SpineSlotTimeline {
                                slot_index,
                                kind: norm_kind.to_owned(),
                                frames,
                                attachment_names: Vec::new(),
                                sequence_frames: Vec::new(),
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // Bones.
    if let Some(bone_map) = a.get("bones").and_then(Value::as_object) {
        for (bone_name, timelines) in bone_map {
            let bone_index = find_bone_idx(bones, bone_name)?;
            if let Some(tmap) = timelines.as_object() {
                for (kind_str, raw) in tmap {
                    let kind = match kind_str.to_ascii_lowercase().as_str() {
                        "rotate" => BoneTimelineKind::Rotate,
                        "translate" => BoneTimelineKind::Translate,
                        "translatex" => BoneTimelineKind::TranslateX,
                        "translatey" => BoneTimelineKind::TranslateY,
                        "scale" => BoneTimelineKind::Scale,
                        "scalex" => BoneTimelineKind::ScaleX,
                        "scaley" => BoneTimelineKind::ScaleY,
                        "shear" => BoneTimelineKind::Shear,
                        "shearx" => BoneTimelineKind::ShearX,
                        "sheary" => BoneTimelineKind::ShearY,
                        "inherit" => BoneTimelineKind::Inherit,
                        _ => continue,
                    };
                    let Some(arr) = raw.as_array() else { continue };
                    if arr.is_empty() {
                        continue;
                    }
                    let components = kind.value_count();
                    let mut frames = Vec::with_capacity(arr.len());
                    let mut modes = Vec::with_capacity(arr.len());
                    for f in arr {
                        let vals = match kind {
                            BoneTimelineKind::Rotate => vec![num(f, "value", 0.0)],
                            BoneTimelineKind::Translate | BoneTimelineKind::Shear => vec![num(f, "x", 0.0), num(f, "y", 0.0)],
                            BoneTimelineKind::Scale => vec![num(f, "x", 1.0), num(f, "y", 1.0)],
                            BoneTimelineKind::TranslateX | BoneTimelineKind::ShearX => vec![num(f, "value", 0.0)],
                            BoneTimelineKind::ScaleX | BoneTimelineKind::ScaleY => vec![num(f, "value", 1.0)],
                            BoneTimelineKind::TranslateY | BoneTimelineKind::ShearY => vec![num(f, "value", 0.0)],
                            BoneTimelineKind::Inherit => Vec::new(),
                        };
                        modes.push(num(f, "mode", 0.0) as u8);
                        frames.push(SpineCurveFrame { time: num(f, "time", 0.0), values: vals, curve: curve_spec(f, components) });
                    }
                    out.bone_timelines.push(SpineBoneTimeline { bone_index, kind, frames, inherit_modes: modes });
                }
            }
        }
    }

    // IK / transform constraints.
    if let Some(map) = a.get("ik").and_then(Value::as_object) {
        for (cname, raw) in map {
            let index = find_ik_idx(ik, cname)?;
            if let Some(arr) = raw.as_array() {
                if arr.is_empty() { continue; }
                let frames = arr.iter().map(|f| SpineCurveFrame {
                    time: num(f, "time", 0.0),
                    values: vec![num(f, "mix", 1.0), num(f, "softness", 0.0)],
                    curve: curve_spec(f, 2),
                }).collect();
                out.ik_timelines.push(SpineConstraintTimeline {
                    index,
                    kind: "ik".into(),
                    frames,
                    bend_positive: arr.iter().map(|f| bflag(f, "bendPositive", true)).collect(),
                    compress: arr.iter().map(|f| bflag(f, "compress", false)).collect(),
                    stretch: arr.iter().map(|f| bflag(f, "stretch", false)).collect(),
                });
            }
        }
    }
    if let Some(map) = a.get("transform").and_then(Value::as_object) {
        for (cname, raw) in map {
            let index = find_transform_idx(transform, cname)?;
            if let Some(arr) = raw.as_array() {
                if arr.is_empty() { continue; }
                let uses_4x_names = arr.iter().any(|f| {
                    f.get("mixRotate").is_some()
                        || f.get("mixX").is_some()
                        || f.get("mixY").is_some()
                        || f.get("mixScaleX").is_some()
                        || f.get("mixScaleY").is_some()
                        || f.get("mixShearY").is_some()
                });
                let frames = if uses_4x_names {
                    arr.iter().map(|f| {
                        let mx = num(f, "mixX", 1.0);
                        let msx = num(f, "mixScaleX", 1.0);
                        SpineCurveFrame {
                            time: num(f, "time", 0.0),
                            values: vec![num(f, "mixRotate", 1.0), mx, num(f, "mixY", mx), msx, num(f, "mixScaleY", msx), num(f, "mixShearY", 1.0)],
                            curve: curve_spec(f, 6),
                        }
                    }).collect()
                } else {
                    // Spine 3.x writes four mixes (rotateMix, translateMix, scaleMix, shearMix); 1.0 when omitted.
                    arr.iter().map(|f| {
                        let rotate = num(f, "rotateMix", 1.0);
                        let translate = num(f, "translateMix", 1.0);
                        let scale = num(f, "scaleMix", 1.0);
                        let shear = num(f, "shearMix", 1.0);
                        SpineCurveFrame {
                            time: num(f, "time", 0.0),
                            values: vec![rotate, translate, translate, scale, scale, shear],
                            curve: expand_four_channel_curve(curve_spec(f, 4)),
                        }
                    }).collect()
                };
                out.transform_timelines.push(SpineConstraintTimeline { index, kind: "transform".into(), frames, bend_positive: Vec::new(), compress: Vec::new(), stretch: Vec::new() });
            }
        }
    }
    if let Some(map) = a.get("path").and_then(Value::as_object) {
        for (cname, raw) in map {
            let index = find_path_idx(path, cname)?;
            if let Some(tmap) = raw.as_object() {
                for (kind_str, arr_v) in tmap {
                    let Some(arr) = arr_v.as_array() else { continue };
                    if arr.is_empty() { continue; }
                    let (kind, components) = match kind_str.to_ascii_lowercase().as_str() {
                        "position" => ("path-position", 1usize),
                        "spacing" => ("path-spacing", 1),
                        "mix" => ("path-mix", 3),
                        _ => continue,
                    };
                    let frames = arr.iter().map(|f| {
                        let vals = match components {
                            1 if kind == "path-position" => vec![num(f, "position", num(f, "value", 0.0))],
                            1 => vec![num(f, "spacing", num(f, "value", 0.0))],
                            _ => {
                                let mx = num(f, "mixX", 1.0);
                                vec![num(f, "mixRotate", 1.0), mx, num(f, "mixY", mx)]
                            }
                        };
                        SpineCurveFrame { time: num(f, "time", 0.0), values: vals, curve: curve_spec(f, components) }
                    }).collect();
                    out.path_timelines.push(SpineConstraintTimeline { index, kind: kind.into(), frames, bend_positive: Vec::new(), compress: Vec::new(), stretch: Vec::new() });
                }
            }
        }
    }

    // Deform / attachments + sequence.
    let attachments_section = a.get("attachments").and_then(Value::as_object);
    if let Some(att_map) = attachments_section {
        for (skin_name, slot_obj) in att_map {
            if let Some(slot_map) = slot_obj.as_object() {
                for (slot_name, att_obj) in slot_map {
                    let slot_index = find_slot_idx(slots, slot_name)?;
                    if let Some(att_map) = att_obj.as_object() {
                        for (att_key, body) in att_map {
                            if let Some(deform_arr) = body.get("deform").and_then(Value::as_array) {
                                push_deform_timeline(
                                    &mut out,
                                    skins,
                                    skin_name,
                                    slot_index,
                                    slot_name,
                                    att_key,
                                    deform_arr,
                                )?;
                            }
                            if let Some(seq_arr) = body.get("sequence").and_then(Value::as_array) {
                                let skin = skins
                                    .iter()
                                    .find(|s| s.name == *skin_name)
                                    .or_else(|| skins.iter().find(|s| s.name == "default"))
                                    .or_else(|| skins.first())
                                    .ok_or_else(|| {
                                        SpineJsonError(format!("sequence targets missing skin `{skin_name}`"))
                                    })?;
                                let frames = seq_arr.iter().map(|f| {
                                    let raw_idx = i32_field(f, "index", i32_field(f, "modeAndIndex", 0));
                                    let (mode, index) = if f.get("mode").is_some() {
                                        (num(f, "mode", 0.0) as u32, i32_field(f, "index", 0))
                                    } else {
                                        (raw_idx as u32 & 0xf, raw_idx >> 4)
                                    };
                                    SpineSequenceFrame { time: num(f, "time", 0.0), mode, index, delay: num(f, "delay", 0.0) }
                                }).collect();
                                out.sequence_timelines.push(SpineSequenceTimeline {
                                    skin_name: skin.name.clone(),
                                    slot_index,
                                    attachment_name: att_key.clone(),
                                    frames,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // Spine 3.7/3.8 JSON stores deform timelines at animation.deform[skin][slot][attachment] = frames.
    if let Some(deform_map) = a.get("deform").and_then(Value::as_object) {
        for (skin_name, slot_obj) in deform_map {
            let Some(slot_map) = slot_obj.as_object() else { continue };
            for (slot_name, att_obj) in slot_map {
                let slot_index = find_slot_idx(slots, slot_name)?;
                let Some(att_map) = att_obj.as_object() else { continue };
                for (att_key, raw_frames) in att_map {
                    let Some(deform_arr) = raw_frames.as_array() else { continue };
                    if deform_arr.is_empty() {
                        continue;
                    }
                    push_deform_timeline(
                        &mut out,
                        skins,
                        skin_name,
                        slot_index,
                        slot_name,
                        att_key,
                        deform_arr,
                    )?;
                }
            }
        }
    }

    // Draw order.
    if let Some(arr) = a.get("draworder").or_else(|| a.get("drawOrder")).and_then(Value::as_array) {
        for f in arr {
            let offsets: Vec<(usize, i32)> = f
                .get("offsets")
                .and_then(Value::as_array)
                .map(|oa| {
                    oa.iter().filter_map(|item| {
                        let slot_idx = str_opt(item, "slot").and_then(|sn| slots.iter().position(|s| s.name == sn))?;
                        let off = item.get("offset").and_then(Value::as_i64).unwrap_or(0) as i32;
                        Some((slot_idx, off))
                    }).collect()
                })
                .unwrap_or_default();
            out.draw_order.push(SpineDrawOrderFrame { time: num(f, "time", 0.0), draw_order: expand_draw_order(slots.len(), &offsets) });
        }
    }

    // Events.
    if let Some(arr) = a.get("events").and_then(Value::as_array) {
        for f in arr {
            let name = str_opt(f, "name").unwrap_or_default();
            let def = events.iter().find(|e| e.name == name);
            out.events.push(SpineEventFrame {
                time: num(f, "time", 0.0),
                event_name: name,
                int_value: i32_field(f, "int", def.map(|d| d.int_value).unwrap_or(0)),
                float_value: num(f, "float", def.map(|d| d.float_value).unwrap_or(0.0)),
                string_value: str_opt(f, "string").unwrap_or_else(|| def.map(|d| d.string_value.clone()).unwrap_or_default()),
                volume: num(f, "volume", def.map(|d| d.volume).unwrap_or(1.0)),
                balance: num(f, "balance", def.map(|d| d.balance).unwrap_or(0.0)),
            });
        }
    }

    Ok(out)
}

fn push_deform_timeline(
    out: &mut SpineAnimation,
    skins: &[SpineSkin],
    skin_name: &str,
    slot_index: usize,
    slot_name: &str,
    att_key: &str,
    deform_arr: &[Value],
) -> Result<(), SpineJsonError> {
    let Some(skin) = skins
        .iter()
        .find(|s| s.name == skin_name)
        .or_else(|| skins.iter().find(|s| s.name == "default"))
        .or_else(|| skins.first())
    else {
        return Err(SpineJsonError(format!(
            "deform targets missing attachment `{skin_name}/{slot_name}/{att_key}`"
        )));
    };
    let Some(att) = skin.find(slot_index, att_key).or_else(|| {
        skins
            .iter()
            .find(|s| s.name == "default")
            .and_then(|s| s.find(slot_index, att_key))
    }) else {
        return Err(SpineJsonError(format!(
            "deform targets missing attachment `{skin_name}/{slot_name}/{att_key}`"
        )));
    };
    let Some(vsrc) = attachment_vertices(att) else {
        return Err(SpineJsonError(format!(
            "deform targets non-vertex attachment `{skin_name}/{slot_name}/{att_key}`"
        )));
    };
    let base_xy = vsrc.base_deform_xy();
    let mut frames = Vec::with_capacity(deform_arr.len());
    for f in deform_arr {
        let mut offsets = vec![0.0_f32; base_xy.len()];
        if let Some(arr) = f.get("vertices").and_then(Value::as_array) {
            let start = usize_field(f, "offset", 0);
            for (k, v) in arr.iter().enumerate() {
                if let (Some(dst), Some(src)) = (offsets.get_mut(start + k), v.as_f64()) {
                    *dst = src as f32;
                }
            }
        }
        let positions = base_xy.iter().zip(offsets.iter()).map(|(b, o)| b + o).collect();
        frames.push(SpineDeformFrame {
            time: num(f, "time", 0.0),
            curve: curve_spec(f, 1),
            positions,
        });
    }
    out.deform_timelines.push(SpineDeformTimeline {
        skin_name: skin.name.clone(),
        slot_index,
        attachment_name: att_key.to_owned(),
        weighted: vsrc.weighted,
        pair_to_vertex_and_bone: vsrc.pair_to_vertex_and_bone(),
        frames,
    });
    Ok(())
}

/// Returns vertex storage for mesh / boundingbox / path / clipping attachments.
pub fn attachment_vertices(att: &SpineAttachment) -> Option<&SpineVertices> {
    match att {
        SpineAttachment::Mesh(m) => Some(&m.vertices),
        SpineAttachment::BoundingBox { vertices, .. }
        | SpineAttachment::Path { vertices, .. }
        | SpineAttachment::Clipping { vertices, .. } => Some(vertices),
        _ => None,
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::curve::sample_deform_positions;

    #[test]
    fn spine_v3_map_skins_and_v4_array_skins_linked_mesh_deform_draworder() {
        // 4.x array skin with linked mesh and deform timeline.
        let text4 = r##"{
  "skeleton": { "spine": "4.1", "width": 100, "height": 200 },
  "bones": [ { "name": "root" }, { "name": "arm", "parent": "root", "length": 20, "x": 10, "y": 5, "rotation": 30, "scaleX": 1, "scaleY": 1 } ],
  "slots": [ { "name": "s0", "bone": "root", "attachment": "a0" }, { "name": "s1", "bone": "arm", "attachment": "m0" } ],
  "skins": [
    { "name": "default", "attachments": {
      "s0": { "a0": { "type": "region", "path": "img/a0", "width": 40, "height": 50, "x": 2, "rotation": 15, "color": "ff00ff80" } },
      "s1": {
        "m0": { "type": "mesh", "uvs": [0,0, 1,0, 1,1, 0,1], "triangles": [0,1,2, 0,2,3], "vertices": [1,0, 21,0, 21,20, 1,20], "hull": 4 },
        "l0": { "type": "linkedmesh", "parent": "m0", "path": "img/other", "timelines": false }
      }
    } }
  ],
  "animations": {
    "walk": {
      "bones": {
        "arm": {
          "rotate": [ { "time": 0, "value": 0 }, { "time": 1, "value": 30, "curve": "stepped" } ],
          "scale": [ { "x": 2, "y": 3 }, { "time": 1, "x": 1, "y": 1 } ]
        }
      },
      "attachments": {
        "default": { "s1": { "m0": { "deform": [ { "time": 0 }, { "time": 1, "vertices": [5, 6], "offset": 2 } ] } } }
      },
      "draworder": [ { "time": 0.5, "offsets": [ { "slot": "s1", "offset": -1 } ] } ]
    }
  }
}"##;
        let sk = parse_json(text4).expect("json 4 parse");
        assert_eq!(sk.version, "4.1");
        assert_eq!(sk.bones[1].parent, Some(0));
        let region = sk.default_skin().unwrap().find(0, "a0").unwrap();
        assert!(matches!(region, SpineAttachment::Region { color, .. } if (color[3] - 128.0/255.0).abs() < 1e-4));
        let lmesh = sk.default_skin().unwrap().find(1, "l0").unwrap();
        if let SpineAttachment::Mesh(m) = lmesh {
            assert_eq!(m.uvs, vec![0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0]);
            assert_eq!(m.vertices.vertex_count, 4);
            assert_eq!(m.linked_parent.as_deref(), Some("m0"));
            assert!(!m.inherit_timelines);
            assert_eq!(m.path, "img/other");
        } else {
            panic!("expected mesh");
        }
        let anim = sk.animation("walk").unwrap();
        assert!((anim.duration() - 1.0).abs() < 1e-6);
        assert_eq!(anim.draw_order[0].draw_order, vec![1, 0]);
        let d0 = sample_deform_positions(&anim.deform_timelines[0].frames, 0.5);
        // Frame 0 base = [1,0,21,0,21,20,1,20]; frame 1 adds (5,6) at offset 2 -> indices 2,3 = (26,6).
        assert!((d0[2] - 23.5).abs() < 1e-3, "offset 0.5 deform expected ~23.5, got {}", d0[2]);
        assert!((d0[3] - 3.0).abs() < 1e-3, "offset 0.5 deform expected ~3.0, got {}", d0[3]);

        // 3.8 map skins + rotate curve array.
        let text38 = r##"{
  "skeleton": { "spine": "3.8.75" },
  "bones": [ { "name": "root" }, { "name": "b1", "parent": "root", "transform": "noRotationOrReflection" } ],
  "slots": [ { "name": "s0", "bone": "b1" } ],
  "skins": { "default": { "s0": { "r": { "width": 10, "height": 20 } } } },
  "animations": { "a": { "bones": { "b1": { "rotate": [ { "time": 0, "value": 0, "curve": [0.25, 5, 0.75, 25] }, { "time": 1, "value": 30 } ] } } } }
}"##;
        let sk38 = parse_json(text38).expect("json 3.8 parse");
        assert_eq!(sk38.skins[0].name, "default");
        assert_eq!(sk38.bones[1].transform_mode, BoneTransformMode::NoRotationOrReflection);
        let bt = &sk38.animation("a").unwrap().bone_timelines[0];
        assert_eq!(bt.kind, BoneTimelineKind::Rotate);
        assert!(matches!(bt.frames[0].curve, SpineCurve::Bezier(_)));

        // 3.8 transform constraints use rotateMix/translateMix/scaleMix/shearMix in setup and timelines.
        let text38_transform = r##"{
  "skeleton": { "spine": "3.8.75" },
  "bones": [ { "name": "root" }, { "name": "b1", "parent": "root" } ],
  "slots": [ { "name": "s0", "bone": "b1" } ],
  "skins": { "default": { "s0": { "r": { "width": 10, "height": 20 } } } },
  "transform": [ { "name": "tc", "order": 1, "bones": ["b1"], "target": "root", "rotateMix": 0.04, "translateMix": 0.3, "scaleMix": 0, "shearMix": 0.6 } ],
  "animations": { "a": { "transform": { "tc": [ { "time": 0.5 }, { "time": 1, "rotateMix": 0.2, "translateMix": 0.4, "scaleMix": 0.6, "shearMix": 0.8 } ] } } }
}"##;
        let sk_t = parse_json(text38_transform).expect("json 3.8 transform parse");
        let tc = &sk_t.transform_constraints[0];
        assert!((tc.mix_rotate - 0.04).abs() < 1e-6);
        assert!((tc.mix_x - 0.3).abs() < 1e-6 && (tc.mix_y - 0.3).abs() < 1e-6);
        assert!(tc.mix_scale_x.abs() < 1e-6 && tc.mix_scale_y.abs() < 1e-6);
        assert!((tc.mix_shear_y - 0.6).abs() < 1e-6);
        let tt = &sk_t.animation("a").unwrap().transform_timelines[0];
        assert_eq!(tt.frames.len(), 2);
        assert!(tt.frames[0].values.iter().all(|v| (*v - 1.0).abs() < 1e-6));
        assert!((tt.frames[1].values[0] - 0.2).abs() < 1e-6);
        assert!((tt.frames[1].values[1] - 0.4).abs() < 1e-6 && (tt.frames[1].values[2] - 0.4).abs() < 1e-6);
        assert!((tt.frames[1].values[3] - 0.6).abs() < 1e-6 && (tt.frames[1].values[4] - 0.6).abs() < 1e-6);
        assert!((tt.frames[1].values[5] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn path_constraint_json_defaults_and_modes_follow_official_runtime() {
        let text = r##"{
  "skeleton": { "spine": "4.2.43" },
  "bones": [ { "name": "root" }, { "name": "flower" } ],
  "slots": [ { "name": "other", "bone": "root" }, { "name": "path_slot", "bone": "root", "attachment": "flower" } ],
  "skins": [ { "name": "default", "attachments": { "path_slot": { "flower": { "type": "path", "lengths": [10], "vertexCount": 3, "vertices": [0,0, 1,0, 2,0] } } } } ],
  "path": [
    { "name": "p0", "order": 0, "bones": ["flower"], "target": "path_slot", "mixRotate": 1, "mixX": 1 },
    { "name": "p1", "order": 1, "bones": ["flower"], "target": "path_slot", "positionMode": "fixed", "spacingMode": "proportional", "rotateMode": "chainScale", "mixX": 0.5 }
  ]
}"##;
        let sk = parse_json(text).expect("path json parse");
        assert_eq!(sk.path_constraints.len(), 2);
        let p0 = &sk.path_constraints[0];
        assert_eq!(p0.target_slot, 1);
        assert_eq!(p0.position_mode, 1);
        assert_eq!(p0.spacing_mode, 0);
        assert_eq!(p0.rotate_mode, 0);
        assert!((p0.mix_x - 1.0).abs() < 1e-6 && (p0.mix_y - 1.0).abs() < 1e-6);
        let p1 = &sk.path_constraints[1];
        assert_eq!(p1.position_mode, 0);
        assert_eq!(p1.spacing_mode, 3);
        assert_eq!(p1.rotate_mode, 2);
        assert!((p1.mix_x - 0.5).abs() < 1e-6 && (p1.mix_y - 0.5).abs() < 1e-6);
        let att = sk.default_skin().unwrap().find(1, "flower").unwrap();
        assert!(matches!(att, SpineAttachment::Path { constant_speed: true, .. }));
    }

    #[test]
    fn two_color_slot_timeline_maps_to_rgba2() {
        let text = r##"{
  "skeleton": { "spine": "4.2.43" },
  "bones": [ { "name": "root" } ],
  "slots": [ { "name": "s0", "bone": "root", "color": "ffffffff", "dark": "112233" } ],
  "skins": [ { "name": "default", "attachments": { "s0": { "r": { "width": 10, "height": 10 } } } } ],
  "animations": { "a": {
    "slots": { "s0": { "twoColor": [
      { "time": 0, "light": "ffffffff", "dark": "112233" },
      { "time": 0.5, "light": "80808080", "dark": "ff8040" }
    ] } }
  } }
}"##;
        let sk = parse_json(text).expect("twoColor json parse");
        assert_eq!(sk.slots[0].dark_color, Some([0x11 as f32 / 255.0, 0x22 as f32 / 255.0, 0x33 as f32 / 255.0]));
        let anim = sk.animation("a").unwrap();
        let tl = anim.slot_timelines.iter().find(|t| t.kind == "rgba2").expect("twoColor mapped to rgba2");
        assert_eq!(tl.frames.len(), 2);
        assert_eq!(tl.frames[1].values.len(), 7);
        assert!((tl.frames[1].values[3] - 0x80 as f32 / 255.0).abs() < 1e-4, "light alpha preserved");
        assert!((tl.frames[1].values[4] - 1.0).abs() < 1e-4, "dark red preserved");
        assert!((tl.frames[1].values[5] - 0x80 as f32 / 255.0).abs() < 1e-4, "dark green preserved");
        assert!((tl.frames[1].values[6] - 0x40 as f32 / 255.0).abs() < 1e-4, "dark blue preserved");
    }

    #[test]
    fn spine_38_legacy_deform_section_parses_ffd_mesh_timeline() {
        let text = r##"{
  "skeleton": { "spine": "3.8.75" },
  "bones": [ { "name": "root" } ],
  "slots": [ { "name": "s1", "bone": "root", "attachment": "m0" } ],
  "skins": {
    "default": {},
    "01": { "s1": { "m0": {
      "type": "mesh",
      "uvs": [0,0, 1,0, 1,1, 0,1],
      "triangles": [0,1,2, 0,2,3],
      "vertices": [1,0, 21,0, 21,20, 1,20],
      "hull": 4
    } } }
  },
  "animations": { "action": { "deform": { "01": { "s1": { "m0": [
    { "time": 0.6 },
    { "time": 1.5, "offset": 2, "vertices": [5, 6] }
  ] } } } } }
}"##;
        let sk = parse_json(text).expect("3.8 legacy deform parse");
        let anim = sk.animation("action").unwrap();
        assert_eq!(anim.deform_timelines.len(), 1);
        let tl = &anim.deform_timelines[0];
        assert_eq!(tl.skin_name, "01");
        assert_eq!(tl.slot_index, 0);
        assert_eq!(tl.attachment_name, "m0");
        assert!(!tl.weighted);
        assert_eq!(tl.frames.len(), 2);
        let mid = sample_deform_positions(&tl.frames, 1.05);
        assert!((mid[2] - 23.5).abs() < 1e-3, "t=1.05 expected x=23.5, got {}", mid[2]);
        assert!((mid[3] - 3.0).abs() < 1e-3, "t=1.05 expected y=3.0, got {}", mid[3]);
        let end = sample_deform_positions(&tl.frames, 1.5);
        assert!((end[2] - 26.0).abs() < 1e-3 && (end[3] - 6.0).abs() < 1e-3);
    }
}
