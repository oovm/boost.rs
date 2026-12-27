//! Native reader for Spine `.skel` binary skeletons (3.7, 4.0, 4.1, 4.2).
//!
//! Format identification follows the binary header's embedded version string rather than
//! the file extension (so `.skel`, `.skel.bytes`, or a renamed `.bin` all parse identically).
//! Output uses the shared `data-text-spine` model so JSON and binary sources converge.

use data_text_spine::model::{
    expand_draw_order, resolve_linked_meshes, BoneTimelineKind, BoneTransformMode, SpineAnimation,
    SpineAttachment, SpineBone, SpineBoneTimeline, SpineConstraintTimeline, SpineCurve,
    SpineCurveFrame, SpineDeformFrame, SpineDeformTimeline, SpineDrawOrderFrame, SpineEventDef,
    SpineEventFrame, SpineIkConstraint, SpineMesh, SpinePathConstraint, SpinePhysicsConstraint,
    SpineSequence, SpineSequenceFrame, SpineSequenceTimeline, SpineSkeleton, SpineSlot,
    SpineSlotTimeline, SpineTransformConstraint, SpineVertices, SpineSkin,
};
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct SpineBinaryError(pub String);

impl fmt::Display for SpineBinaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Spine binary error: {}", self.0)
    }
}

impl std::error::Error for SpineBinaryError {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpineBinaryOptions {
    /// Position scale factor (official runtimes default to `1.0`).
    pub scale: f32,
}

impl Default for SpineBinaryOptions {
    fn default() -> Self {
        Self { scale: 1.0 }
    }
}

/// Reads the version string from the header without full parsing. Returns `None` when bytes
/// do not look like a Spine `.skel` file (used for content-based probing regardless of extension).
fn plausible_skel_version(version: &str) -> bool {
    (version.starts_with("3.") || version.starts_with("4."))
        && version.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

pub fn probe_version(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 12 {
        return None;
    }
    // 4.x header: two i32 hash words followed by a length-prefixed version string.
    {
        let mut r4 = Reader::new(bytes);
        let found4 = (|| {
            let _low = r4.i32().ok()?;
            let _high = r4.i32().ok()?;
            r4.string().ok().flatten()
        })();
        if let Some(version) = found4 {
            if plausible_skel_version(&version) {
                return Some(version);
            }
        }
    }
    // 3.x (and earlier) header: length-prefixed hash string followed by version string.
    let mut r = Reader::new(bytes);
    let _hash = r.string().ok()?;
    let version = r.string().ok()??;
    if plausible_skel_version(&version) {
        return Some(version);
    }
    None
}

pub fn parse(bytes: &[u8]) -> Result<SpineSkeleton, SpineBinaryError> {
    parse_with_options(bytes, &SpineBinaryOptions::default())
}

pub fn parse_with_options(bytes: &[u8], options: &SpineBinaryOptions) -> Result<SpineSkeleton, SpineBinaryError> {
    if let Some(probed) = probe_version(bytes)
        && probed.starts_with("3.7")
    {
        return parse_37(bytes, options);
    }
    let mut r = Reader::new(bytes);
    let low = r.i32()? as u32;
    let high = r.i32()? as u32;
    let hash = if low == 0 && high == 0 { String::new() } else { format!("{high:x}{low:x}") };
    let version = r.string()?.ok_or_else(|| SpineBinaryError("skeleton version must not be null".into()))?;
    let family = if version.starts_with("4.0") {
        Family::V40
    } else if version.starts_with("4.1") {
        Family::V41
    } else if version.starts_with("4.2") {
        Family::V42
    } else {
        return Err(SpineBinaryError(format!("unsupported Spine binary version `{version}` (supported: 3.7, 4.0, 4.1, 4.2)")));
    };
    let scale = options.scale;
    let x = r.f32()?;
    let y = r.f32()?;
    let width = r.f32()?;
    let height = r.f32()?;
    let reference_scale = if family == Family::V42 { Some(r.f32()? * scale) } else { None };
    let nonessential = r.boolean()?;
    let mut fps = 30.0_f32;
    let mut images_path = None;
    let mut audio_path = None;
    if nonessential {
        fps = r.f32()?;
        images_path = r.string()?;
        audio_path = r.string()?;
    }
    let str_count = r.int(true)?;
    if str_count > bytes.len() {
        return Err(SpineBinaryError(format!("string table count {str_count} exceeds input size")));
    }
    for _ in 0..str_count {
        let s = r.string()?.ok_or_else(|| SpineBinaryError("string table entry must not be null".into()))?;
        r.strings.push(s);
    }

    // Bones
    let bone_count = r.int(true)?;
    if bone_count > bytes.len() {
        return Err(SpineBinaryError(format!("bone count {bone_count} exceeds input size")));
    }
    let mut bones = Vec::with_capacity(bone_count);
    for i in 0..bone_count {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("bone name must not be null".into()))?;
        let parent = if i == 0 { None } else { Some(r.int(true)?) };
        if let Some(p) = parent {
            if p >= i {
                return Err(SpineBinaryError(format!("bone `{name}` parent index {p} out of range")));
            }
        }
        let rotation = r.f32()?;
        let bx = r.f32()? * scale;
        let by = r.f32()? * scale;
        let scale_x = r.f32()?;
        let scale_y = r.f32()?;
        let shear_x = r.f32()?;
        let shear_y = r.f32()?;
        let length = r.f32()? * scale;
        let transform_mode = if family == Family::V42 {
            BoneTransformMode::from_index(r.byte()? as u8)
        } else {
            BoneTransformMode::from_index(r.int(true)? as u8)
        };
        let skin_required = r.boolean()?;
        let mut color = None;
        let mut icon = None;
        let mut visible = true;
        if nonessential {
            color = Some(r.i32()? as u32);
            if family == Family::V42 {
                icon = r.string()?;
                visible = r.boolean()?;
            }
        }
        bones.push(SpineBone {
            name,
            parent,
            length,
            x: bx,
            y: by,
            rotation,
            scale_x,
            scale_y,
            shear_x,
            shear_y,
            transform_mode,
            skin_required,
            color,
            inherit_label: if family == Family::V42 { Some(transform_mode.as_str().to_owned()) } else { None },
            icon,
            visible,
        });
    }

    // Slots
    let slot_count = r.int(true)?;
    if slot_count > bytes.len() {
        return Err(SpineBinaryError(format!("slot count {slot_count} exceeds input size")));
    }
    let mut slots = Vec::with_capacity(slot_count);
    for _ in 0..slot_count {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("slot name must not be null".into()))?;
        let bone = r.int(true)?;
        let color = rgba(r.i32()? as u32);
        let dark_raw = r.i32()?;
        let dark_color = if dark_raw == -1 {
            None
        } else {
            let u = dark_raw as u32;
            Some([((u >> 16) & 0xff) as f32 / 255.0, ((u >> 8) & 0xff) as f32 / 255.0, (u & 0xff) as f32 / 255.0])
        };
        let attachment = r.string_ref()?;
        let blend_idx = r.int(true)?;
        let blend_mode = match blend_idx {
            0 => "normal",
            1 => "additive",
            2 => "multiply",
            3 => "screen",
            _ => "normal",
        }
        .to_owned();
        let visible = if family == Family::V42 && nonessential { r.boolean()? } else { true };
        slots.push(SpineSlot { name, bone, color, dark_color, attachment, blend_mode, visible });
    }

    // IK constraints
    let mut ik_constraints = Vec::new();
    for _ in 0..r.int(true)? {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("IK name must not be null".into()))?;
        let order = r.int(true)?;
        let skin_required_41 = if family != Family::V42 { r.boolean()? } else { false };
        let bones = read_index_list(&mut r)?;
        let target = r.int(true)?;
        if family == Family::V42 {
            let flags = r.byte()? as u8;
            let skin_required = flags & 1 != 0;
            let bend_positive = flags & 2 != 0;
            let compress = flags & 4 != 0;
            let stretch = flags & 8 != 0;
            let uniform = flags & 16 != 0;
            let mix = if flags & 32 != 0 { if flags & 64 != 0 { r.f32()? } else { 1.0 } } else { 0.0 };
            let softness = if flags & 128 != 0 { r.f32()? * scale } else { 0.0 };
            ik_constraints.push(SpineIkConstraint {
                name, order, skin_required, bones, target, mix, softness, bend_positive, compress, stretch, uniform,
            });
        } else {
            let mix = r.f32()?;
            let softness = r.f32()? * scale;
            let bend = r.byte()?;
            let compress = r.boolean()?;
            let stretch = r.boolean()?;
            let uniform = r.boolean()?;
            ik_constraints.push(SpineIkConstraint {
                name, order, skin_required: skin_required_41, bones, target, mix, softness,
                bend_positive: bend > 0, compress, stretch, uniform,
            });
        }
    }

    // Transform constraints
    let mut transform_constraints = Vec::new();
    for _ in 0..r.int(true)? {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("transform name must not be null".into()))?;
        let order = r.int(true)?;
        let skin_required_41 = if family != Family::V42 { r.boolean()? } else { false };
        let bones = read_index_list(&mut r)?;
        let target = r.int(true)?;
        if family == Family::V42 {
            let f1 = r.byte()? as u8;
            let skin_required = f1 & 1 != 0;
            let local = f1 & 2 != 0;
            let relative = f1 & 4 != 0;
            let offset_rotation = if f1 & 8 != 0 { r.f32()? } else { 0.0 };
            let offset_x = if f1 & 16 != 0 { r.f32()? * scale } else { 0.0 };
            let offset_y = if f1 & 32 != 0 { r.f32()? * scale } else { 0.0 };
            let offset_scale_x = if f1 & 64 != 0 { r.f32()? } else { 0.0 };
            let offset_scale_y = if f1 & 128 != 0 { r.f32()? } else { 0.0 };
            let f2 = r.byte()? as u8;
            let offset_shear_y = if f2 & 1 != 0 { r.f32()? } else { 0.0 };
            let mix_rotate = if f2 & 2 != 0 { r.f32()? } else { 0.0 };
            let mix_x = if f2 & 4 != 0 { r.f32()? } else { 0.0 };
            let mix_y = if f2 & 8 != 0 { r.f32()? } else { 0.0 };
            let mix_scale_x = if f2 & 16 != 0 { r.f32()? } else { 0.0 };
            let mix_scale_y = if f2 & 32 != 0 { r.f32()? } else { 0.0 };
            let mix_shear_y = if f2 & 64 != 0 { r.f32()? } else { 0.0 };
            transform_constraints.push(SpineTransformConstraint {
                name, order, skin_required, bones, target, local, relative,
                offset_rotation, offset_x, offset_y, offset_scale_x, offset_scale_y, offset_shear_y,
                mix_rotate, mix_x, mix_y, mix_scale_x, mix_scale_y, mix_shear_y,
            });
        } else {
            let local = r.boolean()?;
            let relative = r.boolean()?;
            let offset_rotation = r.f32()?;
            let offset_x = r.f32()? * scale;
            let offset_y = r.f32()? * scale;
            let offset_scale_x = r.f32()?;
            let offset_scale_y = r.f32()?;
            let offset_shear_y = r.f32()?;
            let mix_rotate = r.f32()?;
            let mix_x = r.f32()?;
            let mix_y = r.f32()?;
            let mix_scale_x = r.f32()?;
            let mix_scale_y = r.f32()?;
            let mix_shear_y = r.f32()?;
            transform_constraints.push(SpineTransformConstraint {
                name, order, skin_required: skin_required_41, bones, target, local, relative,
                offset_rotation, offset_x, offset_y, offset_scale_x, offset_scale_y, offset_shear_y,
                mix_rotate, mix_x, mix_y, mix_scale_x, mix_scale_y, mix_shear_y,
            });
        }
    }

    // Path constraints
    let mut path_constraints = Vec::new();
    for _ in 0..r.int(true)? {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("path name must not be null".into()))?;
        let order = r.int(true)?;
        let skin_required = r.boolean()?;
        let bones = read_index_list(&mut r)?;
        let target_slot = r.int(true)?;
        if family == Family::V42 {
            let flags = r.byte()? as u8;
            let position_mode = usize::from(flags & 1);
            let spacing_mode = usize::from((flags >> 1) & 3);
            let rotate_mode = usize::from((flags >> 3) & 3);
            let offset_rotation = if flags & 128 != 0 { r.f32()? } else { 0.0 };
            let mut position = r.f32()?;
            if position_mode == 0 {
                position *= scale;
            }
            let mut spacing = r.f32()?;
            if spacing_mode == 0 || spacing_mode == 1 {
                spacing *= scale;
            }
            let mix_rotate = r.f32()?;
            let mix_x = r.f32()?;
            let mix_y = r.f32()?;
            path_constraints.push(SpinePathConstraint {
                name, order, skin_required, bones, target_slot, position_mode, spacing_mode,
                rotate_mode, offset_rotation, position, spacing, mix_rotate, mix_x, mix_y,
            });
        } else {
            let position_mode = r.int(true)?;
            let spacing_mode = r.int(true)?;
            let rotate_mode = r.int(true)?;
            let offset_rotation = r.f32()?;
            let mut position = r.f32()?;
            if position_mode == 0 {
                position *= scale;
            }
            let mut spacing = r.f32()?;
            if spacing_mode == 0 || spacing_mode == 1 {
                spacing *= scale;
            }
            let mix_rotate = r.f32()?;
            let mix_x = r.f32()?;
            let mix_y = r.f32()?;
            path_constraints.push(SpinePathConstraint {
                name, order, skin_required, bones, target_slot, position_mode, spacing_mode,
                rotate_mode, offset_rotation, position, spacing, mix_rotate, mix_x, mix_y,
            });
        }
    }

    // Physics constraints (4.2+)
    let mut physics_constraints = Vec::new();
    if family == Family::V42 {
        for _ in 0..r.int(true)? {
            let name = r.string()?.ok_or_else(|| SpineBinaryError("physics name must not be null".into()))?;
            let order = r.int(true)?;
            let bone = r.int(true)?;
            let flags = r.byte()? as u8;
            let skin_required = flags & 1 != 0;
            let px = if flags & 2 != 0 { r.f32()? * scale } else { 0.0 };
            let py = if flags & 4 != 0 { r.f32()? * scale } else { 0.0 };
            let rotation = if flags & 8 != 0 { r.f32()? } else { 0.0 };
            let length_scale = if flags & 16 != 0 { r.f32()? } else { 0.0 };
            if flags & 32 != 0 {
                let _shear_x = r.f32()?;
            }
            if flags & 64 != 0 {
                let _limit = r.f32()?;
            }
            let step_div = r.u8()? as f32;
            let step = if step_div > 0.0 { 1.0 / step_div } else { 0.0 };
            let inertia = r.f32()?;
            let strength = r.f32()?;
            let damping = r.f32()?;
            let mass_inverse = if flags & 128 != 0 { r.f32()? } else { 1.0 };
            let wind = r.f32()?;
            let gravity = r.f32()?;
            let flags2 = r.byte()? as u8;
            let mix = if flags2 & 128 != 0 { r.f32()? } else { 1.0 };
            physics_constraints.push(SpinePhysicsConstraint {
                name, order, skin_required, bone, x: px, y: py, rotation, strength, damping,
                mass: if mass_inverse != 0.0 { 1.0 / mass_inverse } else { 1.0 },
                wind, gravity, inertia, mix, length_scale, step,
            });
        }
    }

    // Skins: default skin placed at index 0 when present (matches linked mesh fallback).
    let mut skins: Vec<SpineSkin> = Vec::new();
    let default_slot_count = r.int(true)?;
    if default_slot_count > 0 {
        let mut skin = SpineSkin::new("default");
        read_skin_slots(&mut r, &mut skin, default_slot_count, family, nonessential, scale)?;
        skins.push(skin);
    }
    for _ in 0..r.int(true)? {
        let name = if family == Family::V42 {
            r.string()?.ok_or_else(|| SpineBinaryError("skin name must not be null".into()))?
        } else {
            r.string_ref()?.ok_or_else(|| SpineBinaryError("skin name ref must not be null".into()))?
        };
        let mut skin = SpineSkin::new(name);
        if family == Family::V42 && nonessential {
            skin.color = Some(rgba(r.i32()? as u32));
        }
        skin.bones = read_index_list(&mut r)?;
        skin.ik = read_index_list(&mut r)?;
        skin.transform = read_index_list(&mut r)?;
        skin.path = read_index_list(&mut r)?;
        if family == Family::V42 {
            skin.physics = read_index_list(&mut r)?;
        }
        let slot_count = r.int(true)?;
        read_skin_slots(&mut r, &mut skin, slot_count, family, nonessential, scale)?;
        skins.push(skin);
    }

    // Convert 4.2 linked-mesh skinIndex placeholders into skin names, then resolve linked meshes.
    let skin_names: Vec<String> = skins.iter().map(|s| s.name.clone()).collect();
    for skin in skins.iter_mut() {
        for map in skin.slots.values_mut() {
            for att in map.values_mut() {
                if let SpineAttachment::Mesh(m) = att {
                    if let Some(rest) = m.linked_skin.as_deref().and_then(|s| s.strip_prefix("@idx:")) {
                        if let Ok(idx) = rest.parse::<usize>() {
                            m.linked_skin = skin_names.get(idx).cloned();
                        } else {
                            m.linked_skin = None;
                        }
                    }
                }
            }
        }
    }
    resolve_linked_meshes(&mut skins).map_err(SpineBinaryError)?;

    // Events
    let mut events = Vec::new();
    for _ in 0..r.int(true)? {
        let name = if family == Family::V42 {
            r.string()?.ok_or_else(|| SpineBinaryError("event name must not be null".into()))?
        } else {
            r.string_ref()?.ok_or_else(|| SpineBinaryError("event name ref must not be null".into()))?
        };
        let int_value = r.int_signed(false)?;
        let float_value = r.f32()?;
        let string_value = r.string()?.unwrap_or_default();
        let audio_path = r.string()?;
        let (volume, balance) = if audio_path.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
            (r.f32()?, r.f32()?)
        } else {
            (1.0, 0.0)
        };
        events.push(SpineEventDef { name, int_value, float_value, string_value, audio_path, volume, balance });
    }

    // Animations
    let mut animations = Vec::new();
    let anim_count = r.int(true)?;
    for _ in 0..anim_count {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("animation name must not be null".into()))?;
        let anim = read_animation(&mut r, name, &skins, &slots, &path_constraints, &events, family, scale)?;
        animations.push(anim);
    }

    Ok(SpineSkeleton {
        version,
        hash,
        x,
        y,
        width,
        height,
        fps,
        images_path,
        audio_path,
        reference_scale,
        bones,
        slots,
        ik_constraints,
        transform_constraints,
        path_constraints,
        physics_constraints,
        skins,
        events,
        animations,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    V40,
    V41,
    V42,
}

fn rgba(c: u32) -> [f32; 4] {
    [
        ((c >> 24) & 0xff) as f32 / 255.0,
        ((c >> 16) & 0xff) as f32 / 255.0,
        ((c >> 8) & 0xff) as f32 / 255.0,
        (c & 0xff) as f32 / 255.0,
    ]
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    strings: Vec<String>,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, strings: Vec::new() }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], SpineBinaryError> {
        let end = self.pos.checked_add(n).ok_or_else(|| SpineBinaryError("position overflow".into()))?;
        if end > self.data.len() {
            return Err(SpineBinaryError(format!("unexpected EOF at byte {} (need {n} bytes)", self.pos)));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, SpineBinaryError> {
        Ok(self.take(1)?[0])
    }

    fn byte(&mut self) -> Result<i8, SpineBinaryError> {
        Ok(self.u8()? as i8)
    }

    fn boolean(&mut self) -> Result<bool, SpineBinaryError> {
        Ok(self.u8()? != 0)
    }

    fn i16(&mut self) -> Result<i16, SpineBinaryError> {
        let b = self.take(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn i32(&mut self) -> Result<i32, SpineBinaryError> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn f32(&mut self) -> Result<f32, SpineBinaryError> {
        Ok(f32::from_bits(self.i32()? as u32))
    }

    fn varint_u32(&mut self) -> Result<u32, SpineBinaryError> {
        let mut result: u32 = 0;
        for shift in [0u32, 7, 14, 21, 28] {
            let b = self.u8()?;
            result |= u32::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(result);
            }
        }
        Err(SpineBinaryError("varint exceeds 5 bytes".into()))
    }

    fn int(&mut self, optimize_positive: bool) -> Result<usize, SpineBinaryError> {
        let result = self.varint_u32()?;
        if optimize_positive {
            Ok(result as usize)
        } else {
            let decoded = ((result >> 1) as i32) ^ -((result & 1) as i32);
            Ok(decoded.max(0) as usize)
        }
    }

    fn int_signed(&mut self, optimize_positive: bool) -> Result<i32, SpineBinaryError> {
        let result = self.varint_u32()?;
        if optimize_positive {
            Ok(result as i32)
        } else {
            Ok(((result >> 1) as i32) ^ -((result & 1) as i32))
        }
    }

    fn string(&mut self) -> Result<Option<String>, SpineBinaryError> {
        let byte_count = self.int(true)?;
        if byte_count == 0 {
            return Ok(None);
        }
        if byte_count == 1 {
            return Ok(Some(String::new()));
        }
        let bytes = self.take(byte_count - 1)?;
        String::from_utf8(bytes.to_vec())
            .map(Some)
            .map_err(|e| SpineBinaryError(format!("invalid UTF-8 string: {e}")))
    }

    fn string_ref(&mut self) -> Result<Option<String>, SpineBinaryError> {
        let idx = self.int(true)?;
        if idx == 0 {
            return Ok(None);
        }
        self.strings
            .get(idx - 1)
            .cloned()
            .map(Some)
            .ok_or_else(|| SpineBinaryError(format!("string ref index {idx} out of range ({})", self.strings.len())))
    }

    fn floats(&mut self, n: usize, scale: f32) -> Result<Vec<f32>, SpineBinaryError> {
        if n > self.data.len() / 4 + 1 {
            return Err(SpineBinaryError(format!("float array length {n} exceeds remaining bytes")));
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.f32()? * scale);
        }
        Ok(out)
    }

    fn short_array(&mut self) -> Result<Vec<u32>, SpineBinaryError> {
        let n = self.int(true)?;
        if n > self.data.len() / 2 + 1 {
            return Err(SpineBinaryError(format!("short array length {n} exceeds remaining bytes")));
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.i16()? as u32);
        }
        Ok(out)
    }
}

fn read_index_list(r: &mut Reader<'_>) -> Result<Vec<usize>, SpineBinaryError> {
    let n = r.int(true)?;
    if n > r.data.len() {
        return Err(SpineBinaryError(format!("index list length {n} exceeds input size")));
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(r.int(true)?);
    }
    Ok(out)
}

fn read_sequence(r: &mut Reader<'_>, has_flag_byte: bool) -> Result<Option<SpineSequence>, SpineBinaryError> {
    if has_flag_byte && !r.boolean()? {
        return Ok(None);
    }
    let count = r.int(true)?;
    let start = r.int(true)?;
    let digits = r.int(true)?;
    let setup_index = r.int(true)?;
    Ok(Some(SpineSequence { count, start, digits, setup_index }))
}

fn read_vertex_payload(r: &mut Reader<'_>, vertex_count: usize, weighted: bool, scale: f32) -> Result<SpineVertices, SpineBinaryError> {
    if vertex_count > r.data.len() {
        return Err(SpineBinaryError(format!("vertex count {vertex_count} exceeds input size")));
    }
    let mut bones = Vec::new();
    let mut vertices = Vec::new();
    if !weighted {
        vertices = r.floats(vertex_count * 2, scale)?;
    } else {
        for _ in 0..vertex_count {
            let bc = r.int(true)?;
            bones.push(bc);
            for _ in 0..bc {
                bones.push(r.int(true)?);
                vertices.push(r.f32()? * scale);
                vertices.push(r.f32()? * scale);
                vertices.push(r.f32()?);
            }
        }
    }
    Ok(SpineVertices { vertex_count, weighted, bones, vertices })
}

/// 4.0/4.1 `readVertices(input, vertexCount)`: caller already read `vertexCount`, then reads `weighted` bool.
fn read_vertices_40_41(r: &mut Reader<'_>, vertex_count: usize, scale: f32) -> Result<SpineVertices, SpineBinaryError> {
    let weighted = r.boolean()?;
    read_vertex_payload(r, vertex_count, weighted, scale)
}


fn read_vertices_37(r: &mut Reader<'_>, vertex_count: usize, scale: f32) -> Result<SpineVertices, SpineBinaryError> {
    read_vertices_40_41(r, vertex_count, scale)
}

/// Parses a Spine 3.7 `.skel` stream (official 3.7 `SkeletonBinary` binary contract).
fn parse_37(bytes: &[u8], options: &SpineBinaryOptions) -> Result<SpineSkeleton, SpineBinaryError> {
    let mut r = Reader::new(bytes);
    let hash = r.string()?.unwrap_or_default();
    let version = r.string()?.ok_or_else(|| SpineBinaryError("skeleton version must not be null".into()))?;
    if !version.starts_with("3.7") {
        return Err(SpineBinaryError(format!("expected Spine 3.7 binary header, got `{version}`")));
    }
    let scale = options.scale;
    let width = r.f32()?;
    let height = r.f32()?;
    let nonessential = r.boolean()?;
    let mut fps = 30.0_f32;
    let mut images_path = None;
    let mut audio_path = None;
    if nonessential {
        fps = r.f32()?;
        images_path = r.string()?;
        audio_path = r.string()?;
    }

    // Bones (3.7 has no skinRequired boolean in the binary bone record).
    let bone_count = r.int(true)?;
    if bone_count > bytes.len() {
        return Err(SpineBinaryError(format!("bone count {bone_count} exceeds input size")));
    }
    let mut bones = Vec::with_capacity(bone_count);
    for i in 0..bone_count {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("bone name must not be null".into()))?;
        let parent = if i == 0 { None } else { Some(r.int(true)?) };
        if let Some(p) = parent {
            if p >= i {
                return Err(SpineBinaryError(format!("bone `{name}` parent index {p} out of range")));
            }
        }
        let rotation = r.f32()?;
        let bx = r.f32()? * scale;
        let by = r.f32()? * scale;
        let scale_x = r.f32()?;
        let scale_y = r.f32()?;
        let shear_x = r.f32()?;
        let shear_y = r.f32()?;
        let length = r.f32()? * scale;
        let transform_mode = BoneTransformMode::from_index(r.int(true)? as u8);
        let color = if nonessential { Some(r.i32()? as u32) } else { None };
        bones.push(SpineBone {
            name, parent, length, x: bx, y: by, rotation, scale_x, scale_y, shear_x, shear_y,
            transform_mode, skin_required: false, color, inherit_label: None, icon: None, visible: true,
        });
    }

    // Slots
    let slot_count = r.int(true)?;
    if slot_count > bytes.len() {
        return Err(SpineBinaryError(format!("slot count {slot_count} exceeds input size")));
    }
    let mut slots = Vec::with_capacity(slot_count);
    for _ in 0..slot_count {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("slot name must not be null".into()))?;
        let bone = r.int(true)?;
        let color = rgba(r.i32()? as u32);
        let dark_raw = r.i32()?;
        let dark_color = if dark_raw == -1 {
            None
        } else {
            let u = dark_raw as u32;
            Some([((u >> 16) & 0xff) as f32 / 255.0, ((u >> 8) & 0xff) as f32 / 255.0, (u & 0xff) as f32 / 255.0])
        };
        let attachment = r.string()?;
        let blend_idx = r.int(true)?;
        let blend_mode = match blend_idx {
            0 => "normal",
            1 => "additive",
            2 => "multiply",
            3 => "screen",
            _ => "normal",
        }
        .to_owned();
        slots.push(SpineSlot { name, bone, color, dark_color, attachment, blend_mode, visible: true });
    }

    // IK constraints (3.7: mix, bendDirection sbyte, compress, stretch, uniform; no softness field).
    let mut ik_constraints = Vec::new();
    for _ in 0..r.int(true)? {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("IK name must not be null".into()))?;
        let order = r.int(true)?;
        let bones = read_index_list(&mut r)?;
        let target = r.int(true)?;
        let mix = r.f32()?;
        let bend = r.byte()?;
        let compress = r.boolean()?;
        let stretch = r.boolean()?;
        let uniform = r.boolean()?;
        ik_constraints.push(SpineIkConstraint {
            name, order, skin_required: false, bones, target, mix, softness: 0.0,
            bend_positive: bend > 0, compress, stretch, uniform,
        });
    }

    // Transform constraints (3.7: single scaleMix and 4 mixes total).
    let mut transform_constraints = Vec::new();
    for _ in 0..r.int(true)? {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("transform name must not be null".into()))?;
        let order = r.int(true)?;
        let bones = read_index_list(&mut r)?;
        let target = r.int(true)?;
        let local = r.boolean()?;
        let relative = r.boolean()?;
        let offset_rotation = r.f32()?;
        let offset_x = r.f32()? * scale;
        let offset_y = r.f32()? * scale;
        let offset_scale_x = r.f32()?;
        let offset_scale_y = r.f32()?;
        let offset_shear_y = r.f32()?;
        let mix_rotate = r.f32()?;
        let mix_x = r.f32()?;
        let mix_scale = r.f32()?;
        let mix_shear_y = r.f32()?;
        transform_constraints.push(SpineTransformConstraint {
            name, order, skin_required: false, bones, target, local, relative,
            offset_rotation, offset_x, offset_y, offset_scale_x, offset_scale_y, offset_shear_y,
            mix_rotate, mix_x, mix_y: mix_x, mix_scale_x: mix_scale, mix_scale_y: mix_scale, mix_shear_y,
        });
    }

    // Path constraints (3.7: no skinRequired bool; mixRotate + translateMix only).
    let mut path_constraints = Vec::new();
    for _ in 0..r.int(true)? {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("path name must not be null".into()))?;
        let order = r.int(true)?;
        let bones = read_index_list(&mut r)?;
        let target_slot = r.int(true)?;
        let position_mode = r.int(true)?;
        let spacing_mode = r.int(true)?;
        let rotate_mode = r.int(true)?;
        let offset_rotation = r.f32()?;
        let mut position = r.f32()?;
        if position_mode == 0 {
            position *= scale;
        }
        let mut spacing = r.f32()?;
        if spacing_mode == 0 || spacing_mode == 1 {
            spacing *= scale;
        }
        let mix_rotate = r.f32()?;
        let mix_x = r.f32()?;
        path_constraints.push(SpinePathConstraint {
            name, order, skin_required: false, bones, target_slot, position_mode, spacing_mode,
            rotate_mode, offset_rotation, position, spacing, mix_rotate, mix_x, mix_y: 0.0,
        });
    }

    // Skins: 3.7 skins carry only slot/attachment maps (no constraint index lists or color).
    let mut skins: Vec<SpineSkin> = Vec::new();
    let default_slot_count = r.int(true)?;
    {
        let mut skin = SpineSkin::new("default");
        if default_slot_count > 0 {
            read_skin_slots_37(&mut r, &mut skin, default_slot_count, nonessential, scale)?;
        }
        skins.push(skin);
    }
    for _ in 0..r.int(true)? {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("skin name must not be null".into()))?;
        let slot_count = r.int(true)?;
        let mut skin = SpineSkin::new(name);
        read_skin_slots_37(&mut r, &mut skin, slot_count, nonessential, scale)?;
        skins.push(skin);
    }
    resolve_linked_meshes(&mut skins).map_err(SpineBinaryError)?;

    // Events
    let mut events = Vec::new();
    for _ in 0..r.int(true)? {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("event name must not be null".into()))?;
        let int_value = r.int_signed(false)?;
        let float_value = r.f32()?;
        let string_value = r.string()?.unwrap_or_default();
        let audio_path = r.string()?;
        let (volume, balance) = if audio_path.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
            (r.f32()?, r.f32()?)
        } else {
            (1.0, 0.0)
        };
        events.push(SpineEventDef { name, int_value, float_value, string_value, audio_path, volume, balance });
    }

    // Animations
    let mut animations = Vec::new();
    let anim_count = r.int(true)?;
    for _ in 0..anim_count {
        let name = r.string()?.ok_or_else(|| SpineBinaryError("animation name must not be null".into()))?;
        let anim = read_animation_37(&mut r, name, &skins, &slots, &path_constraints, &events, scale)?;
        animations.push(anim);
    }

    Ok(SpineSkeleton {
        version, hash, x: 0.0, y: 0.0, width, height, fps, images_path, audio_path,
        reference_scale: None, bones, slots, ik_constraints, transform_constraints, path_constraints,
        physics_constraints: Vec::new(), skins, events, animations,
    })
}

fn read_skin_slots_37(
    r: &mut Reader<'_>,
    skin: &mut SpineSkin,
    slot_count: usize,
    nonessential: bool,
    scale: f32,
) -> Result<(), SpineBinaryError> {
    for _ in 0..slot_count {
        let slot_index = r.int(true)?;
        let nn = r.int(true)?;
        for _ in 0..nn {
            let key = r.string()?.ok_or_else(|| SpineBinaryError("attachment key must not be null".into()))?;
            let att = read_attachment_37(r, &key, nonessential, scale)?;
            skin.slots.entry(slot_index).or_default().insert(key, att);
        }
    }
    Ok(())
}

fn read_attachment_37(
    r: &mut Reader<'_>,
    attachment_name: &str,
    nonessential: bool,
    scale: f32,
) -> Result<SpineAttachment, SpineBinaryError> {
    let name = r.string()?.unwrap_or_else(|| attachment_name.to_owned());
    let ty = r.byte()?;
    match ty {
        0 => {
            let path = r.string()?.unwrap_or_else(|| name.clone());
            let rotation = r.f32()?;
            let x = r.f32()? * scale;
            let y = r.f32()? * scale;
            let scale_x = r.f32()?;
            let scale_y = r.f32()?;
            let width = r.f32()? * scale;
            let height = r.f32()? * scale;
            let color = rgba(r.i32()? as u32);
            Ok(SpineAttachment::Region { name, path, rotation, x, y, scale_x, scale_y, width, height, color, sequence: None })
        }
        1 => {
            let vertex_count = r.int(true)?;
            let vertices = read_vertices_37(r, vertex_count, scale)?;
            let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
            Ok(SpineAttachment::BoundingBox { name, vertices, color })
        }
        2 => {
            let path = r.string()?.unwrap_or_else(|| name.clone());
            let color = rgba(r.i32()? as u32);
            let vertex_count = r.int(true)?;
            let uvs = r.floats(vertex_count * 2, 1.0)?;
            let triangles = r.short_array()?;
            let vertices = read_vertices_37(r, vertex_count, scale)?;
            let hull_length = r.int(true)?;
            let mut edges = Vec::new();
            let mut width = 0.0;
            let mut height = 0.0;
            if nonessential {
                edges = r.short_array()?;
                width = r.f32()? * scale;
                height = r.f32()? * scale;
            }
            Ok(SpineAttachment::Mesh(SpineMesh {
                name, path, color, vertex_count, uvs, triangles, hull_length, vertices, edges,
                width, height, sequence: None, linked_parent: None, linked_skin: None, inherit_timelines: true,
            }))
        }
        3 => {
            let path = r.string()?.unwrap_or_else(|| name.clone());
            let color = rgba(r.i32()? as u32);
            let skin_name = r.string()?.unwrap_or_else(|| "default".to_owned());
            let parent = r.string()?.ok_or_else(|| SpineBinaryError("linked parent mesh name must not be null".into()))?;
            let inherit_timelines = r.boolean()?;
            let mut width = 0.0;
            let mut height = 0.0;
            if nonessential {
                width = r.f32()? * scale;
                height = r.f32()? * scale;
            }
            Ok(SpineAttachment::Mesh(SpineMesh {
                name, path, color, vertex_count: 0, uvs: Vec::new(), triangles: Vec::new(),
                hull_length: 0, vertices: SpineVertices::default(), edges: Vec::new(), width, height, sequence: None,
                linked_parent: Some(parent), linked_skin: Some(skin_name), inherit_timelines,
            }))
        }
        4 => {
            let closed = r.boolean()?;
            let constant_speed = r.boolean()?;
            let vertex_count = r.int(true)?;
            let vertices = read_vertices_37(r, vertex_count, scale)?;
            let lengths = r.floats(vertex_count / 3, scale)?;
            let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
            Ok(SpineAttachment::Path { name, closed, constant_speed, vertices, lengths, color })
        }
        5 => {
            let rotation = r.f32()?;
            let x = r.f32()? * scale;
            let y = r.f32()? * scale;
            let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
            Ok(SpineAttachment::Point { name, x, y, rotation, color })
        }
        6 => {
            let end_slot_index = r.int(true)?;
            let vertex_count = r.int(true)?;
            let vertices = read_vertices_37(r, vertex_count, scale)?;
            let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
            Ok(SpineAttachment::Clipping { name, end_slot: Some(end_slot_index), vertices, color })
        }
        other => Err(SpineBinaryError(format!("unknown 3.7 attachment type {other}"))),
    }
}

// 3.7 per-frame curve block (CurveTimeline.SetCurve): 1 byte type, bezier carries shared cx1, cy1, cx2, cy2.
fn read_curve_37(r: &mut Reader<'_>, comp_count: usize) -> Result<SpineCurve, SpineBinaryError> {
    let curve_type = r.byte()?;
    Ok(match curve_type {
        1 => SpineCurve::Stepped,
        2 => {
            let p = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
            SpineCurve::Bezier(vec![p; comp_count.max(1)])
        }
        _ => SpineCurve::Linear,
    })
}

fn read_timeline_37(
    r: &mut Reader<'_>,
    frame_count: usize,
    comp_count: usize,
    scale_for_component: &[f32],
) -> Result<Vec<SpineCurveFrame>, SpineBinaryError> {
    let mut frames = Vec::with_capacity(frame_count);
    for frame in 0..frame_count {
        let time = r.f32()?;
        let mut values = Vec::with_capacity(comp_count);
        for i in 0..comp_count {
            let sc = scale_for_component.get(i).copied().unwrap_or(1.0);
            values.push(r.f32()? * sc);
        }
        let curve = if frame + 1 < frame_count { read_curve_37(r, comp_count)? } else { SpineCurve::Linear };
        frames.push(SpineCurveFrame { time, values, curve });
    }
    Ok(frames)
}

fn read_animation_37(
    r: &mut Reader<'_>,
    name: String,
    skins: &[SpineSkin],
    slots: &[SpineSlot],
    path_constraints: &[SpinePathConstraint],
    events: &[SpineEventDef],
    scale: f32,
) -> Result<SpineAnimation, SpineBinaryError> {
    let mut out = SpineAnimation { name, ..Default::default() };
    let slot_count = slots.len();
    let default_skin_idx = skins.iter().position(|s| s.name == "default").unwrap_or(0);

    // Slot timelines (3.7 types: 0 attachment, 1 color, 2 two-color; per-frame curve blocks).
    for _ in 0..r.int(true)? {
        let slot_index = r.int(true)?;
        for _ in 0..r.int(true)? {
            let timeline_type = r.byte()?;
            let frame_count = r.int(true)?;
            match timeline_type {
                0 => {
                    let mut times = Vec::with_capacity(frame_count);
                    let mut names = Vec::with_capacity(frame_count);
                    for _ in 0..frame_count {
                        times.push(r.f32()?);
                        names.push(r.string()?);
                    }
                    let frames = times.iter().map(|&t| SpineCurveFrame { time: t, values: Vec::new(), curve: SpineCurve::Stepped }).collect();
                    out.slot_timelines.push(SpineSlotTimeline {
                        slot_index, kind: "attachment".into(), frames, attachment_names: names, sequence_frames: Vec::new(),
                    });
                }
                1 | 2 => {
                    let mut frames = Vec::with_capacity(frame_count);
                    for frame in 0..frame_count {
                        let time = r.f32()?;
                        let u = r.i32()? as u32;
                        let c = [
                            ((u >> 24) & 0xff) as f32 / 255.0,
                            ((u >> 16) & 0xff) as f32 / 255.0,
                            ((u >> 8) & 0xff) as f32 / 255.0,
                            (u & 0xff) as f32 / 255.0,
                        ];
                        let (values, comp) = if timeline_type == 2 {
                            let u2 = r.i32()? as u32;
                            (vec![
                                c[0], c[1], c[2], c[3],
                                ((u2 >> 16) & 0xff) as f32 / 255.0,
                                ((u2 >> 8) & 0xff) as f32 / 255.0,
                                (u2 & 0xff) as f32 / 255.0,
                            ], 7usize)
                        } else {
                            (c.to_vec(), 4usize)
                        };
                        let curve = if frame + 1 < frame_count { read_curve_37(r, comp)? } else { SpineCurve::Linear };
                        frames.push(SpineCurveFrame { time, values, curve });
                    }
                    out.slot_timelines.push(SpineSlotTimeline {
                        slot_index, kind: if timeline_type == 2 { "rgba2" } else { "rgba" }.into(),
                        frames, attachment_names: Vec::new(), sequence_frames: Vec::new(),
                    });
                }
                other => return Err(SpineBinaryError(format!("unknown 3.7 slot timeline type {other}"))),
            }
        }
    }

    // Bone timelines (3.7 types: 0 rotate, 1 translate, 2 scale, 3 shear).
    for _ in 0..r.int(true)? {
        let bone_index = r.int(true)?;
        for _ in 0..r.int(true)? {
            let ty = r.byte()?;
            let frame_count = r.int(true)?;
            let (kind, comp, sc): (BoneTimelineKind, usize, Vec<f32>) = match ty {
                0 => (BoneTimelineKind::Rotate, 1, vec![1.0]),
                1 => (BoneTimelineKind::Translate, 2, vec![scale, scale]),
                2 => (BoneTimelineKind::Scale, 2, vec![1.0, 1.0]),
                3 => (BoneTimelineKind::Shear, 2, vec![1.0, 1.0]),
                other => return Err(SpineBinaryError(format!("unknown 3.7 bone timeline type {other}"))),
            };
            let frames = read_timeline_37(r, frame_count, comp, &sc)?;
            out.bone_timelines.push(SpineBoneTimeline { bone_index, kind, frames, inherit_modes: Vec::new() });
        }
    }

    // IK constraint timelines
    for _ in 0..r.int(true)? {
        let index = r.int(true)?;
        let frame_count = r.int(true)?;
        let mut frames = Vec::with_capacity(frame_count);
        let mut bend_positive = Vec::with_capacity(frame_count);
        let mut compress = Vec::with_capacity(frame_count);
        let mut stretch = Vec::with_capacity(frame_count);
        for frame in 0..frame_count {
            let time = r.f32()?;
            let mix = r.f32()?;
            let bend = r.byte()?;
            let compress_v = r.boolean()?;
            let stretch_v = r.boolean()?;
            bend_positive.push(bend > 0);
            compress.push(compress_v);
            stretch.push(stretch_v);
            let curve = if frame + 1 < frame_count { read_curve_37(r, 2)? } else { SpineCurve::Linear };
            frames.push(SpineCurveFrame { time, values: vec![mix, 0.0], curve });
        }
        out.ik_timelines.push(SpineConstraintTimeline {
            index, kind: "ik".into(), frames, bend_positive, compress, stretch,
        });
    }

    // Transform constraint timelines (time, rotateMix, translateMix, scaleMix, shearMix).
    for _ in 0..r.int(true)? {
        let index = r.int(true)?;
        let frame_count = r.int(true)?;
        let frames = read_timeline_37(r, frame_count, 4, &[1.0; 4])?;
        out.transform_timelines.push(SpineConstraintTimeline {
            index, kind: "transform".into(), frames, bend_positive: Vec::new(), compress: Vec::new(), stretch: Vec::new(),
        });
    }

    // Path constraint timelines
    for _ in 0..r.int(true)? {
        let index = r.int(true)?;
        let pos_scale = path_constraints.get(index).map(|p| if p.position_mode == 0 { scale } else { 1.0 }).unwrap_or(1.0);
        let sp_scale = path_constraints.get(index).map(|p| if p.spacing_mode == 0 || p.spacing_mode == 1 { scale } else { 1.0 }).unwrap_or(1.0);
        for _ in 0..r.int(true)? {
            let ty = r.byte()?;
            let frame_count = r.int(true)?;
            let (kind, comp, sc) = match ty {
                0 => ("path-position", 1usize, vec![pos_scale]),
                1 => ("path-spacing", 1, vec![sp_scale]),
                2 => ("path-mix", 2, vec![1.0, 1.0]),
                other => return Err(SpineBinaryError(format!("unknown 3.7 path timeline type {other}"))),
            };
            let frames = read_timeline_37(r, frame_count, comp, &sc)?;
            out.path_timelines.push(SpineConstraintTimeline { index, kind: kind.into(), frames, bend_positive: Vec::new(), compress: Vec::new(), stretch: Vec::new() });
        }
    }

    // Deform timelines (3.7: skinIndex -> slotIndex -> attachmentName string -> frameCount -> (time, count[, start], floats) -> curve).
    for _ in 0..r.int(true)? {
        let skin_index = r.int(true)?;
        let skin_name = skins.get(skin_index).map(|s| s.name.clone()).unwrap_or_default();
        for _ in 0..r.int(true)? {
            let slot_index = r.int(true)?;
            for _ in 0..r.int(true)? {
                let attachment_name = r.string()?.ok_or_else(|| SpineBinaryError("deform attachment name must not be null".into()))?;
                let vsrc = find_attachment_vertices(skins, default_skin_idx, skin_index, slot_index, &attachment_name)
                    .ok_or_else(|| SpineBinaryError(format!("deform attachment `{skin_name}/{slot_index}/{attachment_name}` not found")))?;
                let frame_count = r.int(true)?;
                let base_xy = vsrc.base_deform_xy();
                let deform_len = base_xy.len();
                let weighted = vsrc.weighted;
                let mut frames = Vec::with_capacity(frame_count);
                for frame in 0..frame_count {
                    let time = r.f32()?;
                    let end = r.int(true)?;
                    let mut offsets = vec![0.0_f32; deform_len];
                    if end != 0 {
                        let start = r.int(true)?;
                        let end_idx = start.checked_add(end).ok_or_else(|| SpineBinaryError("deform offset overflow".into()))?;
                        if end_idx > deform_len {
                            return Err(SpineBinaryError(format!("deform range {start}..{end_idx} exceeds {deform_len}")));
                        }
                        for slot_val in offsets.iter_mut().take(end_idx).skip(start) {
                            *slot_val = r.f32()? * scale;
                        }
                    }
                    let positions: Vec<f32> = base_xy.iter().zip(offsets.iter()).map(|(b, o)| b + o).collect();
                    let curve = if frame + 1 < frame_count { read_curve_37(r, 1)? } else { SpineCurve::Linear };
                    frames.push(SpineDeformFrame { time, curve, positions });
                }
                out.deform_timelines.push(SpineDeformTimeline {
                    skin_name: skin_name.clone(),
                    slot_index,
                    attachment_name: attachment_name.clone(),
                    weighted,
                    pair_to_vertex_and_bone: vsrc.pair_to_vertex_and_bone(),
                    frames,
                });
            }
        }
    }

    // Draw order timeline
    for _ in 0..r.int(true)? {
        let time = r.f32()?;
        let offset_count = r.int(true)?;
        let mut offsets = Vec::with_capacity(offset_count);
        for _ in 0..offset_count {
            let slot_index = r.int(true)?;
            let offset = r.int_signed(true)?;
            offsets.push((slot_index, offset));
        }
        out.draw_order.push(SpineDrawOrderFrame { time, draw_order: expand_draw_order(slot_count, &offsets) });
    }

    // Event timeline (3.7: stringValue has bool presence flag, audio volume/balance if event def has audio).
    let event_count = r.int(true)?;
    for _ in 0..event_count {
        let time = r.f32()?;
        let event_index = r.int(true)?;
        let def = events.get(event_index).cloned().unwrap_or(SpineEventDef {
            name: String::new(), int_value: 0, float_value: 0.0, string_value: String::new(),
            audio_path: None, volume: 1.0, balance: 0.0,
        });
        let int_value = r.int_signed(false)?;
        let float_value = r.f32()?;
        let string_value = if r.boolean()? { r.string()?.unwrap_or_default() } else { def.string_value.clone() };
        let (volume, balance) = if def.audio_path.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
            (r.f32()?, r.f32()?)
        } else {
            (def.volume, def.balance)
        };
        out.events.push(SpineEventFrame { time, event_name: def.name, int_value, float_value, string_value, volume, balance });
    }

    Ok(out)
}

/// 4.2 `readVertices(input, weighted)`: reads `vertexCount` varint inside, weighted comes from flags.
fn read_vertices_42(r: &mut Reader<'_>, weighted: bool, scale: f32) -> Result<SpineVertices, SpineBinaryError> {
    let vertex_count = r.int(true)?;
    read_vertex_payload(r, vertex_count, weighted, scale)
}

fn read_skin_slots(
    r: &mut Reader<'_>,
    skin: &mut SpineSkin,
    slot_count: usize,
    family: Family,
    nonessential: bool,
    scale: f32,
) -> Result<(), SpineBinaryError> {
    for _ in 0..slot_count {
        let slot_index = r.int(true)?;
        let nn = r.int(true)?;
        for _ in 0..nn {
            let key = r.string_ref()?.ok_or_else(|| SpineBinaryError("attachment key ref must not be null".into()))?;
            let att = read_attachment(r, &key, family, nonessential, scale)?;
            skin.slots.entry(slot_index).or_default().insert(key, att);
        }
    }
    Ok(())
}

fn read_attachment(
    r: &mut Reader<'_>,
    attachment_name: &str,
    family: Family,
    nonessential: bool,
    scale: f32,
) -> Result<SpineAttachment, SpineBinaryError> {
    if family == Family::V42 {
        let flags = r.byte()? as u8;
        let name = if flags & 8 != 0 {
            r.string_ref()?.ok_or_else(|| SpineBinaryError("attachment name ref must not be null".into()))?
        } else {
            attachment_name.to_owned()
        };
        let ty = flags & 7;
        return match ty {
            0 => {
                let path = if flags & 16 != 0 { r.string_ref()? } else { None }.unwrap_or_else(|| name.clone());
                let color = if flags & 32 != 0 { rgba(r.i32()? as u32) } else { [1.0; 4] };
                let sequence = if flags & 64 != 0 { read_sequence(r, false)? } else { None };
                let rotation = if flags & 128 != 0 { r.f32()? } else { 0.0 };
                let x = r.f32()? * scale;
                let y = r.f32()? * scale;
                let scale_x = r.f32()?;
                let scale_y = r.f32()?;
                let width = r.f32()? * scale;
                let height = r.f32()? * scale;
                Ok(SpineAttachment::Region { name, path, rotation, x, y, scale_x, scale_y, width, height, color, sequence })
            }
            1 => {
                let vertices = read_vertices_42(r, flags & 16 != 0, scale)?;
                let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
                Ok(SpineAttachment::BoundingBox { name, vertices, color })
            }
            2 => {
                let path = if flags & 16 != 0 { r.string_ref()? } else { None }.unwrap_or_else(|| name.clone());
                let color = if flags & 32 != 0 { rgba(r.i32()? as u32) } else { [1.0; 4] };
                let sequence = if flags & 64 != 0 { read_sequence(r, false)? } else { None };
                let hull_length = r.int(true)?;
                let vertices = read_vertices_42(r, flags & 128 != 0, scale)?;
                let uvs = r.floats(vertices.vertex_count * 2, 1.0)?;
                let tri_len_signed = (vertices.vertex_count * 2) as i64 - hull_length as i64 - 2;
                if tri_len_signed < 0 {
                    return Err(SpineBinaryError(format!("invalid mesh hull {hull_length} for {} vertices", vertices.vertex_count)));
                }
                let mut triangles = Vec::with_capacity(tri_len_signed as usize * 3);
                for _ in 0..(tri_len_signed as usize * 3) {
                    triangles.push(r.int(true)? as u32);
                }
                let mut edges = Vec::new();
                let mut width = 0.0;
                let mut height = 0.0;
                if nonessential {
                    let edge_count = r.int(true)?;
                    for _ in 0..edge_count {
                        edges.push(r.int(true)? as u32);
                    }
                    width = r.f32()? * scale;
                    height = r.f32()? * scale;
                }
                Ok(SpineAttachment::Mesh(SpineMesh {
                    name, path, color, vertex_count: vertices.vertex_count, uvs, triangles,
                    hull_length, vertices, edges, width, height, sequence,
                    linked_parent: None, linked_skin: None, inherit_timelines: true,
                }))
            }
            3 => {
                let path = if flags & 16 != 0 { r.string_ref()? } else { None }.unwrap_or_else(|| name.clone());
                let color = if flags & 32 != 0 { rgba(r.i32()? as u32) } else { [1.0; 4] };
                let sequence = if flags & 64 != 0 { read_sequence(r, false)? } else { None };
                let inherit_timelines = flags & 128 != 0;
                let skin_index = r.int(true)?;
                let parent = r.string_ref()?;
                let mut width = 0.0;
                let mut height = 0.0;
                if nonessential {
                    width = r.f32()? * scale;
                    height = r.f32()? * scale;
                }
                Ok(SpineAttachment::Mesh(SpineMesh {
                    name, path, color, vertex_count: 0, uvs: Vec::new(), triangles: Vec::new(),
                    hull_length: 0, vertices: SpineVertices::default(), edges: Vec::new(), width, height, sequence,
                    linked_parent: parent, linked_skin: Some(format!("@idx:{skin_index}")), inherit_timelines,
                }))
            }
            4 => {
                let closed = flags & 16 != 0;
                let constant_speed = flags & 32 != 0;
                let vertices = read_vertices_42(r, flags & 64 != 0, scale)?;
                let length_count = (vertices.vertex_count * 2) / 6;
                let lengths = r.floats(length_count, scale)?;
                let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
                Ok(SpineAttachment::Path { name, closed, constant_speed, vertices, lengths, color })
            }
            5 => {
                let rotation = r.f32()?;
                let x = r.f32()? * scale;
                let y = r.f32()? * scale;
                let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
                Ok(SpineAttachment::Point { name, x, y, rotation, color })
            }
            6 => {
                let end_slot_index = r.int(true)?;
                let vertices = read_vertices_42(r, flags & 16 != 0, scale)?;
                let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
                Ok(SpineAttachment::Clipping { name, end_slot: Some(end_slot_index), vertices, color })
            }
            other => Err(SpineBinaryError(format!("unknown 4.2 attachment type {other}"))),
        };
    }

    // 4.0 / 4.1
    let name = r.string_ref()?.unwrap_or_else(|| attachment_name.to_owned());
    let ty = r.byte()? as u8;
    match ty {
        0 => {
            let path = r.string_ref()?.unwrap_or_else(|| name.clone());
            let rotation = r.f32()?;
            let x = r.f32()? * scale;
            let y = r.f32()? * scale;
            let scale_x = r.f32()?;
            let scale_y = r.f32()?;
            let width = r.f32()? * scale;
            let height = r.f32()? * scale;
            let color = rgba(r.i32()? as u32);
            let sequence = if family == Family::V41 { read_sequence(r, true)? } else { None };
            Ok(SpineAttachment::Region { name, path, rotation, x, y, scale_x, scale_y, width, height, color, sequence })
        }
        1 => {
            let vertex_count = r.int(true)?;
            let vertices = read_vertices_40_41(r, vertex_count, scale)?;
            let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
            Ok(SpineAttachment::BoundingBox { name, vertices, color })
        }
        2 => {
            let path = r.string_ref()?.unwrap_or_else(|| name.clone());
            let color = rgba(r.i32()? as u32);
            let vertex_count = r.int(true)?;
            let uvs = r.floats(vertex_count * 2, 1.0)?;
            let triangles = r.short_array()?;
            let vertices = read_vertices_40_41(r, vertex_count, scale)?;
            let hull_length = r.int(true)?;
            let sequence = if family == Family::V41 { read_sequence(r, true)? } else { None };
            let mut edges = Vec::new();
            let mut width = 0.0;
            let mut height = 0.0;
            if nonessential {
                edges = r.short_array()?;
                width = r.f32()? * scale;
                height = r.f32()? * scale;
            }
            Ok(SpineAttachment::Mesh(SpineMesh {
                name, path, color, vertex_count, uvs, triangles, hull_length, vertices, edges,
                width, height, sequence, linked_parent: None, linked_skin: None, inherit_timelines: true,
            }))
        }
        3 => {
            let path = r.string_ref()?.unwrap_or_else(|| name.clone());
            let color = rgba(r.i32()? as u32);
            let skin_ref = r.string_ref()?;
            let parent = r.string_ref()?;
            let inherit_timelines = r.boolean()?;
            let sequence = if family == Family::V41 { read_sequence(r, true)? } else { None };
            let mut width = 0.0;
            let mut height = 0.0;
            if nonessential {
                width = r.f32()? * scale;
                height = r.f32()? * scale;
            }
            Ok(SpineAttachment::Mesh(SpineMesh {
                name, path, color, vertex_count: 0, uvs: Vec::new(), triangles: Vec::new(),
                hull_length: 0, vertices: SpineVertices::default(), edges: Vec::new(), width, height, sequence,
                linked_parent: parent, linked_skin: skin_ref, inherit_timelines,
            }))
        }
        4 => {
            let closed = r.boolean()?;
            let constant_speed = r.boolean()?;
            let vertex_count = r.int(true)?;
            let vertices = read_vertices_40_41(r, vertex_count, scale)?;
            let lengths = r.floats(vertex_count / 3, scale)?;
            let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
            Ok(SpineAttachment::Path { name, closed, constant_speed, vertices, lengths, color })
        }
        5 => {
            let rotation = r.f32()?;
            let x = r.f32()? * scale;
            let y = r.f32()? * scale;
            let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
            Ok(SpineAttachment::Point { name, x, y, rotation, color })
        }
        6 => {
            let end_slot_index = r.int(true)?;
            let vertex_count = r.int(true)?;
            let vertices = read_vertices_40_41(r, vertex_count, scale)?;
            let color = if nonessential { rgba(r.i32()? as u32) } else { [1.0; 4] };
            Ok(SpineAttachment::Clipping { name, end_slot: Some(end_slot_index), vertices, color })
        }
        other => Err(SpineBinaryError(format!("unknown 4.0/4.1 attachment type {other}"))),
    }
}

fn find_attachment_vertices(skins: &[SpineSkin], default_skin_idx: usize, skin_index: usize, slot: usize, name: &str) -> Option<SpineVertices> {
    let att = skins
        .get(skin_index)
        .and_then(|s| s.find(slot, name))
        .or_else(|| skins.get(default_skin_idx).and_then(|s| s.find(slot, name)))?;
    match att {
        SpineAttachment::Mesh(m) => Some(m.vertices.clone()),
        SpineAttachment::BoundingBox { vertices, .. }
        | SpineAttachment::Path { vertices, .. }
        | SpineAttachment::Clipping { vertices, .. } => Some(vertices.clone()),
        _ => None,
    }
}

fn read_bezier_points(r: &mut Reader<'_>, comp_count: usize, cy_scale: f32) -> Result<Vec<[f32; 4]>, SpineBinaryError> {
    let mut controls = Vec::with_capacity(comp_count);
    for _ in 0..comp_count {
        controls.push([r.f32()?, r.f32()? * cy_scale, r.f32()?, r.f32()? * cy_scale]);
    }
    Ok(controls)
}

fn read_timeline_n(
    r: &mut Reader<'_>,
    frame_count: usize,
    components: usize,
    scale_for_component: &[f32],
) -> Result<Vec<SpineCurveFrame>, SpineBinaryError> {
    if frame_count == 0 {
        return Ok(Vec::new());
    }
    let mut frames = Vec::with_capacity(frame_count);
    let mut time = r.f32()?;
    let mut values = Vec::with_capacity(components);
    for sc in scale_for_component.iter().take(components) {
        values.push(r.f32()? * sc);
    }
    for frame in 0..frame_count {
        if frame == frame_count - 1 {
            frames.push(SpineCurveFrame { time, values, curve: SpineCurve::Linear });
            break;
        }
        let time2 = r.f32()?;
        let mut values2 = Vec::with_capacity(components);
        for sc in scale_for_component.iter().take(components) {
            values2.push(r.f32()? * sc);
        }
        let curve_type = r.byte()? as u8;
        let curve = match curve_type {
            1 => SpineCurve::Stepped,
            2 => SpineCurve::Bezier(read_bezier_points(r, components, scale_for_component[0])?),
            _ => SpineCurve::Linear,
        };
        frames.push(SpineCurveFrame { time, values, curve });
        time = time2;
        values = values2;
    }
    Ok(frames)
}

#[allow(clippy::too_many_arguments)]
fn read_animation(
    r: &mut Reader<'_>,
    name: String,
    skins: &[SpineSkin],
    slots: &[SpineSlot],
    path_constraints: &[SpinePathConstraint],
    events: &[SpineEventDef],
    family: Family,
    scale: f32,
) -> Result<SpineAnimation, SpineBinaryError> {
    let _timeline_total = r.int(true)?;
    let mut out = SpineAnimation { name, ..Default::default() };
    let slot_count = slots.len();
    let default_skin_idx = skins.iter().position(|s| s.name == "default").unwrap_or(0);

    // Slot timelines
    for _ in 0..r.int(true)? {
        let slot_index = r.int(true)?;
        for _ in 0..r.int(true)? {
            let timeline_type = r.byte()? as u8;
            let frame_count = r.int(true)?;
            match timeline_type {
                0 => {
                    let mut times = Vec::with_capacity(frame_count);
                    let mut names = Vec::with_capacity(frame_count);
                    for _ in 0..frame_count {
                        times.push(r.f32()?);
                        names.push(r.string_ref()?);
                    }
                    let frames = times.iter().map(|&t| SpineCurveFrame { time: t, values: Vec::new(), curve: SpineCurve::Stepped }).collect();
                    out.slot_timelines.push(SpineSlotTimeline {
                        slot_index, kind: "attachment".into(), frames, attachment_names: names, sequence_frames: Vec::new(),
                    });
                }
                1 | 3 | 4 => {
                    let comp = match timeline_type { 1 => 4usize, 3 => 7, _ => 6 };
                    let _bezier_count = r.int(true)?;
                    let frames = read_slot_color_frames(r, frame_count, comp)?;
                    let kind = match timeline_type { 1 => "rgba", 3 => "rgba2", _ => "rgb2" };
                    out.slot_timelines.push(SpineSlotTimeline {
                        slot_index, kind: kind.into(), frames, attachment_names: Vec::new(), sequence_frames: Vec::new(),
                    });
                }
                2 => {
                    let _bezier_count = r.int(true)?;
                    let frames = read_slot_color_frames(r, frame_count, 3)?;
                    out.slot_timelines.push(SpineSlotTimeline {
                        slot_index, kind: "rgb".into(), frames, attachment_names: Vec::new(), sequence_frames: Vec::new(),
                    });
                }
                5 => {
                    let _bezier_count = r.int(true)?;
                    let frames = read_slot_color_frames(r, frame_count, 1)?;
                    out.slot_timelines.push(SpineSlotTimeline {
                        slot_index, kind: "alpha".into(), frames, attachment_names: Vec::new(), sequence_frames: Vec::new(),
                    });
                }
                other => return Err(SpineBinaryError(format!("unknown slot timeline type {other}"))),
            }
        }
    }

    // Bone timelines
    for _ in 0..r.int(true)? {
        let bone_index = r.int(true)?;
        for _ in 0..r.int(true)? {
            let ty = r.byte()? as u8;
            let frame_count = r.int(true)?;
            if family == Family::V42 && ty == 10 {
                let mut frames = Vec::with_capacity(frame_count);
                let mut modes = Vec::with_capacity(frame_count);
                for _ in 0..frame_count {
                    let time = r.f32()?;
                    let mode = r.u8()?;
                    modes.push(mode);
                    frames.push(SpineCurveFrame { time, values: Vec::new(), curve: SpineCurve::Stepped });
                }
                out.bone_timelines.push(SpineBoneTimeline { bone_index, kind: BoneTimelineKind::Inherit, frames, inherit_modes: modes });
                continue;
            }
            let _bezier_count = r.int(true)?;
            let (kind, comp, sc): (BoneTimelineKind, usize, Vec<f32>) = match ty {
                0 => (BoneTimelineKind::Rotate, 1, vec![1.0]),
                1 => (BoneTimelineKind::Translate, 2, vec![scale, scale]),
                2 => (BoneTimelineKind::TranslateX, 1, vec![scale]),
                3 => (BoneTimelineKind::TranslateY, 1, vec![scale]),
                4 => (BoneTimelineKind::Scale, 2, vec![1.0, 1.0]),
                5 => (BoneTimelineKind::ScaleX, 1, vec![1.0]),
                6 => (BoneTimelineKind::ScaleY, 1, vec![1.0]),
                7 => (BoneTimelineKind::Shear, 2, vec![1.0, 1.0]),
                8 => (BoneTimelineKind::ShearX, 1, vec![1.0]),
                9 => (BoneTimelineKind::ShearY, 1, vec![1.0]),
                other => return Err(SpineBinaryError(format!("unknown bone timeline type {other}"))),
            };
            let frames = read_timeline_n(r, frame_count, comp, &sc)?;
            out.bone_timelines.push(SpineBoneTimeline { bone_index, kind, frames, inherit_modes: Vec::new() });
        }
    }

    // IK constraint timelines
    for _ in 0..r.int(true)? {
        let index = r.int(true)?;
        let frame_count = r.int(true)?;
        let _bezier_count = r.int(true)?;
        let mut frames = Vec::with_capacity(frame_count);
        let mut bend_positive = Vec::with_capacity(frame_count);
        let mut compress = Vec::with_capacity(frame_count);
        let mut stretch = Vec::with_capacity(frame_count);
        if family == Family::V42 {
            let mut flags = r.byte()? as u8;
            let mut time = r.f32()?;
            let mut mix = if flags & 1 != 0 { if flags & 2 != 0 { r.f32()? } else { 1.0 } } else { 0.0 };
            let mut softness = if flags & 4 != 0 { r.f32()? * scale } else { 0.0 };
            for frame in 0..frame_count {
                bend_positive.push(flags & 8 != 0);
                compress.push(flags & 16 != 0);
                stretch.push(flags & 32 != 0);
                if frame == frame_count - 1 {
                    frames.push(SpineCurveFrame { time, values: vec![mix, softness], curve: SpineCurve::Linear });
                    break;
                }
                let next_flags = r.byte()? as u8;
                let time2 = r.f32()?;
                let mix2 = if next_flags & 1 != 0 { if next_flags & 2 != 0 { r.f32()? } else { 1.0 } } else { 0.0 };
                let softness2 = if next_flags & 4 != 0 { r.f32()? * scale } else { 0.0 };
                let curve = if next_flags & 64 != 0 {
                    SpineCurve::Stepped
                } else if next_flags & 128 != 0 {
                    SpineCurve::Bezier(read_bezier_points(r, 2, scale)?)
                } else {
                    SpineCurve::Linear
                };
                frames.push(SpineCurveFrame { time, values: vec![mix, softness], curve });
                time = time2;
                mix = mix2;
                softness = softness2;
                flags = next_flags;
            }
        } else {
            let mut time = r.f32()?;
            let mut mix = r.f32()?;
            let mut softness = r.f32()? * scale;
            for frame in 0..frame_count {
                let bend = r.byte()?;
                let comp_flag = r.boolean()?;
                let stretch_flag = r.boolean()?;
                bend_positive.push(bend > 0);
                compress.push(comp_flag);
                stretch.push(stretch_flag);
                if frame == frame_count - 1 {
                    frames.push(SpineCurveFrame { time, values: vec![mix, softness], curve: SpineCurve::Linear });
                    break;
                }
                let time2 = r.f32()?;
                let mix2 = r.f32()?;
                let softness2 = r.f32()? * scale;
                let curve_type = r.byte()? as u8;
                let curve = match curve_type {
                    1 => SpineCurve::Stepped,
                    2 => {
                        let c0 = read_bezier_points(r, 1, 1.0)?;
                        let mut c1 = read_bezier_points(r, 1, scale)?;
                        let mut all = c0;
                        all.append(&mut c1);
                        SpineCurve::Bezier(all)
                    }
                    _ => SpineCurve::Linear,
                };
                frames.push(SpineCurveFrame { time, values: vec![mix, softness], curve });
                time = time2;
                mix = mix2;
                softness = softness2;
            }
        }
        out.ik_timelines.push(SpineConstraintTimeline { index, kind: "ik".into(), frames, bend_positive, compress, stretch });
    }

    // Transform constraint timelines
    for _ in 0..r.int(true)? {
        let index = r.int(true)?;
        let frame_count = r.int(true)?;
        let _bezier_count = r.int(true)?;
        let frames = read_timeline_n(r, frame_count, 6, &[1.0; 6])?;
        out.transform_timelines.push(SpineConstraintTimeline { index, kind: "transform".into(), frames, bend_positive: Vec::new(), compress: Vec::new(), stretch: Vec::new() });
    }

    // Path constraint timelines
    for _ in 0..r.int(true)? {
        let index = r.int(true)?;
        let pos_scale = path_constraints.get(index).map(|p| if p.position_mode == 0 { scale } else { 1.0 }).unwrap_or(1.0);
        let sp_scale = path_constraints.get(index).map(|p| if p.spacing_mode == 0 || p.spacing_mode == 1 { scale } else { 1.0 }).unwrap_or(1.0);
        for _ in 0..r.int(true)? {
            let ty = r.byte()? as u8;
            let frame_count = r.int(true)?;
            let _bezier_count = r.int(true)?;
            let (kind, comp, sc) = match ty {
                0 => ("path-position", 1usize, vec![pos_scale]),
                1 => ("path-spacing", 1, vec![sp_scale]),
                2 => ("path-mix", 3, vec![1.0, 1.0, 1.0]),
                other => return Err(SpineBinaryError(format!("unknown path timeline type {other}"))),
            };
            let frames = read_timeline_n(r, frame_count, comp, &sc)?;
            out.path_timelines.push(SpineConstraintTimeline { index, kind: kind.into(), frames, bend_positive: Vec::new(), compress: Vec::new(), stretch: Vec::new() });
        }
    }

    // Physics constraint timelines (4.2+)
    if family == Family::V42 {
        for _ in 0..r.int(true)? {
            let index = r.int(true)?.saturating_sub(1);
            for _ in 0..r.int(true)? {
                let ty = r.byte()? as u8;
                let frame_count = r.int(true)?;
                if ty == 8 {
                    let mut frames = Vec::with_capacity(frame_count);
                    for _ in 0..frame_count {
                        frames.push(SpineCurveFrame { time: r.f32()?, values: Vec::new(), curve: SpineCurve::Stepped });
                    }
                    out.physics_timelines.push(SpineConstraintTimeline { index, kind: "physics-reset".into(), frames, bend_positive: Vec::new(), compress: Vec::new(), stretch: Vec::new() });
                    continue;
                }
                let _bezier_count = r.int(true)?;
                let kind = match ty {
                    0 => "physics-inertia",
                    1 => "physics-strength",
                    2 => "physics-damping",
                    4 => "physics-mass",
                    5 => "physics-wind",
                    6 => "physics-gravity",
                    7 => "physics-mix",
                    other => return Err(SpineBinaryError(format!("unknown physics timeline type {other}"))),
                };
                let frames = read_timeline_n(r, frame_count, 1, &[1.0])?;
                out.physics_timelines.push(SpineConstraintTimeline { index, kind: kind.into(), frames, bend_positive: Vec::new(), compress: Vec::new(), stretch: Vec::new() });
            }
        }
    }

    // Deform / sequence timelines
    for _ in 0..r.int(true)? {
        let skin_index = r.int(true)?;
        let skin_name = skins.get(skin_index).map(|s| s.name.clone()).unwrap_or_default();
        for _ in 0..r.int(true)? {
            let slot_index = r.int(true)?;
            for _ in 0..r.int(true)? {
                let attachment_name = r.string_ref()?.ok_or_else(|| SpineBinaryError("deform attachment name must not be null".into()))?;
                let vsrc = find_attachment_vertices(skins, default_skin_idx, skin_index, slot_index, &attachment_name)
                    .ok_or_else(|| SpineBinaryError(format!("deform attachment `{skin_name}/{slot_index}/{attachment_name}` not found")))?;
                let timeline_type = if family == Family::V40 { 0 } else { r.byte()? as u8 };
                let frame_count = r.int(true)?;
                match timeline_type {
                    0 => {
                        let base_xy = vsrc.base_deform_xy();
                        let deform_len = base_xy.len();
                        let weighted = vsrc.weighted;
                        let _bezier_count = r.int(true)?;
                        let mut time = r.f32()?;
                        let mut frames = Vec::with_capacity(frame_count);
                        for frame in 0..frame_count {
                            let end = r.int(true)?;
                            let mut offsets = vec![0.0_f32; deform_len];
                            if end != 0 {
                                let start = r.int(true)?;
                                let end_idx = start.checked_add(end).ok_or_else(|| SpineBinaryError("deform offset overflow".into()))?;
                                if end_idx > deform_len {
                                    return Err(SpineBinaryError(format!("deform range {start}..{end_idx} exceeds {deform_len}")));
                                }
                                for slot_val in offsets.iter_mut().take(end_idx).skip(start) {
                                    *slot_val = r.f32()? * scale;
                                }
                            }
                            let positions: Vec<f32> = base_xy.iter().zip(offsets.iter()).map(|(b, o)| b + o).collect();
                            if frame == frame_count - 1 {
                                frames.push(SpineDeformFrame { time, curve: SpineCurve::Linear, positions });
                                break;
                            }
                            let time2 = r.f32()?;
                            let curve_type = r.byte()? as u8;
                            let curve = match curve_type {
                                1 => SpineCurve::Stepped,
                                2 => SpineCurve::Bezier(read_bezier_points(r, 1, 1.0)?),
                                _ => SpineCurve::Linear,
                            };
                            frames.push(SpineDeformFrame { time, curve, positions });
                            time = time2;
                        }
                        out.deform_timelines.push(SpineDeformTimeline {
                            skin_name: skin_name.clone(),
                            slot_index,
                            attachment_name: attachment_name.clone(),
                            weighted,
                            pair_to_vertex_and_bone: vsrc.pair_to_vertex_and_bone(),
                            frames,
                        });
                    }
                    1 => {
                        let mut frames = Vec::with_capacity(frame_count);
                        for _ in 0..frame_count {
                            let time = r.f32()?;
                            let raw = r.i32()? as u32;
                            let delay = r.f32()?;
                            frames.push(SpineSequenceFrame { time, mode: raw & 0xf, index: (raw >> 4) as i32, delay });
                        }
                        out.sequence_timelines.push(SpineSequenceTimeline {
                            skin_name: skin_name.clone(), slot_index, attachment_name: attachment_name.clone(), frames,
                        });
                    }
                    other => return Err(SpineBinaryError(format!("unknown attachment timeline type {other}"))),
                }
            }
        }
    }

    // Draw order timeline
    let draw_order_count = r.int(true)?;
    for _ in 0..draw_order_count {
        let time = r.f32()?;
        let offset_count = r.int(true)?;
        let mut offsets = Vec::with_capacity(offset_count);
        for _ in 0..offset_count {
            let slot_index = r.int(true)?;
            let offset = r.int_signed(true)?;
            offsets.push((slot_index, offset));
        }
        out.draw_order.push(SpineDrawOrderFrame { time, draw_order: expand_draw_order(slot_count, &offsets) });
    }

    // Event timeline
    let event_count = r.int(true)?;
    for _ in 0..event_count {
        let time = r.f32()?;
        let event_index = r.int(true)?;
        let def = events.get(event_index).cloned().unwrap_or(SpineEventDef {
            name: String::new(), int_value: 0, float_value: 0.0, string_value: String::new(),
            audio_path: None, volume: 1.0, balance: 0.0,
        });
        let int_value = r.int_signed(false)?;
        let float_value = r.f32()?;
        let string_value = if family == Family::V42 {
            r.string()?.unwrap_or_else(|| def.string_value.clone())
        } else if r.boolean()? {
            r.string()?.unwrap_or_default()
        } else {
            def.string_value.clone()
        };
        let (volume, balance) = if def.audio_path.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
            (r.f32()?, r.f32()?)
        } else {
            (def.volume, def.balance)
        };
        out.events.push(SpineEventFrame { time, event_name: def.name, int_value, float_value, string_value, volume, balance });
    }

    Ok(out)
}

fn read_slot_color_frames(r: &mut Reader<'_>, frame_count: usize, comp: usize) -> Result<Vec<SpineCurveFrame>, SpineBinaryError> {
    if frame_count == 0 {
        return Ok(Vec::new());
    }
    let mut frames = Vec::with_capacity(frame_count);
    let mut time = r.f32()?;
    let mut values = Vec::with_capacity(comp);
    for _ in 0..comp {
        values.push(f32::from(r.u8()?) / 255.0);
    }
    for frame in 0..frame_count {
        if frame == frame_count - 1 {
            frames.push(SpineCurveFrame { time, values, curve: SpineCurve::Linear });
            break;
        }
        let time2 = r.f32()?;
        let mut next = Vec::with_capacity(comp);
        for _ in 0..comp {
            next.push(f32::from(r.u8()?) / 255.0);
        }
        let curve_type = r.byte()? as u8;
        let curve = match curve_type {
            1 => SpineCurve::Stepped,
            2 => SpineCurve::Bezier(read_bezier_points(r, comp, 1.0)?),
            _ => SpineCurve::Linear,
        };
        frames.push(SpineCurveFrame { time, values, curve });
        time = time2;
        values = next;
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use data_text_spine::curve::{sample_curve_frames, sample_deform_positions};

    struct Writer {
        buf: Vec<u8>,
        strings: Vec<String>,
    }

    impl Writer {
        fn new() -> Self {
            Self { buf: Vec::new(), strings: Vec::new() }
        }
        fn u8(&mut self, v: u8) { self.buf.push(v); }
        fn bool(&mut self, v: bool) { self.buf.push(u8::from(v)); }
        fn i16(&mut self, v: i16) { self.buf.extend_from_slice(&v.to_be_bytes()); }
        fn i32(&mut self, v: i32) { self.buf.extend_from_slice(&v.to_be_bytes()); }
        fn f32(&mut self, v: f32) { self.buf.extend_from_slice(&v.to_be_bytes()); }
        fn varint(&mut self, mut v: u32) {
            loop {
                if v & !0x7f == 0 {
                    self.buf.push(v as u8);
                    break;
                } else {
                    self.buf.push(((v & 0x7f) | 0x80) as u8);
                    v >>= 7;
                }
            }
        }
        fn int(&mut self, v: i32, opt: bool) {
            if opt { self.varint(v as u32); } else { self.varint(((v << 1) ^ (v >> 31)) as u32); }
        }
        fn string(&mut self, s: Option<&str>) {
            match s {
                None => self.varint(0),
                Some("") => self.varint(1),
                Some(s) => {
                    self.varint((s.len() + 1) as u32);
                    self.buf.extend_from_slice(s.as_bytes());
                }
            }
        }
        fn intern(&mut self, s: &str) -> u32 {
            if let Some(i) = self.strings.iter().position(|x| x == s) {
                return (i + 1) as u32;
            }
            self.strings.push(s.to_owned());
            self.strings.len() as u32
        }
        fn sref(&mut self, s: Option<&str>) {
            match s {
                None => self.varint(0),
                Some(s) => { let idx = self.intern(s); self.varint(idx); }
            }
        }
        fn string_table(&mut self) {
            self.varint(self.strings.len() as u32);
            let strings = self.strings.clone();
            for s in strings {
                self.string(Some(&s));
            }
        }
    }

    fn build_fixture(version: &str) -> Vec<u8> {
        let is40 = version.starts_with("4.0");
        let is42 = version.starts_with("4.2");
        let nonessential = true;
        let mut w = Writer::new();
        for s in ["body", "body.png", "link", "footstep"] {
            w.intern(s);
        }
        w.i32(0x12345678);
        w.i32(0x11223344);
        w.string(Some(version));
        w.f32(0.0); w.f32(0.0); w.f32(200.0); w.f32(300.0);
        if is42 { w.f32(1.0); } // referenceScale
        w.bool(nonessential);
        w.f32(30.0);
        w.string(Some("images/"));
        w.string(Some("audio/"));
        w.string_table();

        // 2 bones
        w.varint(2);
        w.string(Some("root"));
        w.f32(0.0); w.f32(0.0); w.f32(10.0);
        w.f32(1.0); w.f32(1.0); w.f32(0.0); w.f32(0.0);
        w.f32(50.0);
        if is42 { w.u8(0); } else { w.varint(0); }
        w.bool(false);
        if nonessential {
            w.i32(0x8080ff80u32 as i32);
            if is42 { w.string(None); w.bool(true); }
        }

        w.string(Some("child"));
        w.varint(0);
        w.f32(90.0); w.f32(20.0); w.f32(5.0);
        w.f32(1.0); w.f32(1.0); w.f32(0.0); w.f32(0.0);
        w.f32(30.0);
        if is42 { w.u8(1); } else { w.varint(1); }
        w.bool(false);
        if nonessential {
            w.i32(-1);
            if is42 { w.string(None); w.bool(true); }
        }

        // 1 slot
        w.varint(1);
        w.string(Some("slotA"));
        w.varint(0);
        w.i32(0xffffffffu32 as i32);
        w.i32(-1);
        w.sref(Some("body"));
        w.varint(0);
        if is42 && nonessential { w.bool(true); }

        // Constraints: ik=0, transform=0, path=0
        w.varint(0); w.varint(0); w.varint(0);
        if is42 {
            w.varint(1); // physics count
            w.string(Some("physHair"));
            w.varint(0); // order
            w.varint(1); // bone index 1
            w.u8(2 | 128); // x present + massInverse present
            w.f32(5.0); // x
            w.u8(60); // step = 1/60
            w.f32(0.8); w.f32(0.5); w.f32(0.2); // inertia strength damping
            w.f32(2.0); // massInverse
            w.f32(0.0); w.f32(0.0); // wind gravity
            w.u8(128); // mix present
            w.f32(0.5);
        }

        // Default skin: 1 slot, 2 attachments (mesh "body", linkedmesh "link")
        w.varint(1);
        w.varint(0); // slotIndex 0
        w.varint(2); // 2 attachments
        // "body" Mesh
        w.sref(Some("body"));
        if is42 {
            w.u8(2 | 32); // Mesh type=2, color flag(32), unweighted, no path/seq/name ref
            w.i32(0xffffffffu32 as i32);
            w.varint(4); // hullLength (vertex count) = 4
            w.varint(4); // vertexCount = 4 (inside readVertices, NO weighted bool)
            for v in [(-10.0, -10.0), (10.0, -10.0), (10.0, 10.0), (-10.0, 10.0)] {
                w.f32(v.0); w.f32(v.1);
            }
            for uv in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
                w.f32(uv.0); w.f32(uv.1);
            }
            for t in [0u32, 1, 2, 0, 2, 3] { w.varint(t); } // 6 triangle indices (no count prefix)
            w.varint(0); // nonessential edge count = 0
            w.f32(20.0); w.f32(20.0); // width height
        } else {
            w.sref(None); // attachment internal name ref -> None falls back to map key
            w.u8(2); // Mesh type
            w.sref(Some("body.png")); // path ref
            w.i32(0xffffffffu32 as i32);
            w.varint(4); // vertexCount
            for uv in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
                w.f32(uv.0); w.f32(uv.1);
            }
            w.varint(6); // shortArray count = 6
            for t in [0i16, 1, 2, 0, 2, 3] { w.i16(t); }
            w.bool(false); // weighted = false (inside readVertices AFTER vertexCount)
            for v in [(-10.0, -10.0), (10.0, -10.0), (10.0, 10.0), (-10.0, 10.0)] {
                w.f32(v.0); w.f32(v.1);
            }
            w.varint(4); // hullLength
            if !is40 { w.bool(false); } // 4.1 sequence flag
            w.varint(0); // nonessential edges shortArray count
            w.f32(20.0); w.f32(20.0);
        }
        // "link" LinkedMesh
        w.sref(Some("link"));
        if is42 {
            w.u8(3 | 32 | 128); // LinkedMesh type 3, color(32), inheritTimelines(128)
            w.i32(0xffffffffu32 as i32);
            w.varint(0); // skinIndex = 0 (default skin)
            w.sref(Some("body")); // parent
            w.f32(20.0); w.f32(20.0);
        } else {
            w.sref(None); // attachment internal name ref -> fallback "link"
            w.u8(3);
            w.sref(Some("body")); // path ref
            w.i32(0xffffffffu32 as i32);
            w.sref(None); // skin ref None = default skin
            w.sref(Some("body")); // parent ref
            w.bool(true); // inheritTimelines / inheritDeform
            if !is40 { w.bool(false); } // 4.1 sequence
            w.f32(20.0); w.f32(20.0);
        }

        // Named skins count = 0
        w.varint(0);

        // Events: 1 def "footstep" with audioPath
        w.varint(1);
        if is42 { w.string(Some("footstep")); } else { w.sref(Some("footstep")); }
        w.int(5, false);
        w.f32(1.5);
        w.string(Some("step")); // stringValue
        w.string(Some("step.wav")); // audioPath (non-empty)
        w.f32(0.9); w.f32(0.0); // volume balance

        // 1 animation "walk"
        w.varint(1);
        w.string(Some("walk"));
        // timeline count informational: slot(2)+bone(1)+physics(is42?1:0)+deform(1)+draworder(1)+event(1)
        let tl_count = 5 + if is42 { 1 } else { 0 };
        w.varint(tl_count);

        // Slot timelines: 1 slot, 2 timelines (attachment, rgba)
        w.varint(1);
        w.varint(0); // slotIndex
        w.varint(2); // nn
        // attachment timeline
        w.u8(0); // SLOT_ATTACHMENT
        w.varint(2); // frameCount
        w.f32(0.0); w.sref(Some("body"));
        w.f32(0.5); w.sref(Some("link"));
        // rgba timeline
        w.u8(1); // SLOT_RGBA
        w.varint(2); // frameCount
        w.varint(4); // bezierCount
        w.f32(0.0); // time
        w.u8(255); w.u8(255); w.u8(255); w.u8(255);
        // frame 0 -> 1: time2, next rgba, curve byte + 4 beziers (4*4 floats)
        w.f32(1.0);
        w.u8(255); w.u8(0); w.u8(0); w.u8(128);
        w.u8(2); // bezier curve
        for _ in 0..4 {
            w.f32(0.33); w.f32(0.25); w.f32(0.67); w.f32(0.75);
        }

        // Bone timelines: 1 bone, 1 timeline (rotate)
        w.varint(1);
        w.varint(1); // boneIndex = 1 (child)
        w.varint(1); // nn
        w.u8(0); // BONE_ROTATE
        w.varint(2); // frameCount
        w.varint(0); // bezierCount
        w.f32(0.0); w.f32(0.0); // t0, v0
        w.f32(1.0); w.f32(45.0); w.u8(0); // t1, v1, linear curve

        // IK=0, Transform=0, Path=0
        w.varint(0); w.varint(0); w.varint(0);

        if is42 {
            // Physics timelines: count=1, index=1 (0-based 0), nn=1, type=0 inertia, frameCount=2, bezier=0
            w.varint(1);
            w.varint(1);
            w.varint(1);
            w.u8(0);
            w.varint(2);
            w.varint(0);
            w.f32(0.0); w.f32(0.8);
            w.f32(1.0); w.f32(0.4); w.u8(0);
        }

        // Deform timelines: skinCount=1, skinIndex=0, slotCount=1, slotIndex=0, attCount=1
        w.varint(1);
        w.varint(0);
        w.varint(1);
        w.varint(0);
        w.varint(1);
        w.sref(Some("body"));
        if !is40 { w.u8(0); } // ATTACHMENT_DEFORM (4.1/4.2 only)
        w.varint(2); // frameCount
        w.varint(1); // bezierCount
        w.f32(0.0); // time
        // frame 0: end=0 (use base positions)
        w.varint(0);
        // non-last frame: time2, curve byte (linear)
        w.f32(1.0); w.u8(0);
        // last frame: end=2 floats at start=0 -> offsets [5, 5]
        w.varint(2); w.varint(0);
        w.f32(5.0); w.f32(5.0);

        // Draw order: 1 frame at t=0.25 with 1 offset (slot 0, offset 0)
        w.varint(1);
        w.f32(0.25);
        w.varint(1);
        w.varint(0);
        w.int(0, false);

        // Events: 1 frame
        w.varint(1);
        w.f32(0.25);
        w.varint(0); // eventData index 0
        w.int(7, false); // intValue zigzag
        w.f32(2.5);
        if is42 {
            w.string(Some("hi"));
        } else {
            w.bool(true);
            w.string(Some("hi"));
        }
        w.f32(0.7); w.f32(0.2); // volume, balance

        w.buf
    }

    #[test]
    fn parses_skel_40_41_42_with_identical_model_semantics() {
        for version in ["4.0.64", "4.1.24", "4.2.33"] {
            let bytes = build_fixture(version);
            assert_eq!(probe_version(&bytes).as_deref(), Some(version));
            let skel = parse(&bytes).unwrap_or_else(|e| panic!("{version} parse failed: {e}"));
            assert_eq!(skel.version, version);
            assert_eq!(skel.bones.len(), 2);
            assert_eq!(skel.bones[1].name, "child");
            assert_eq!(skel.bones[1].parent, Some(0));
            assert!((skel.bones[1].x - 20.0).abs() < 1e-6);
            assert_eq!(skel.bones[1].transform_mode, BoneTransformMode::OnlyTranslation);
            assert_eq!(skel.slots.len(), 1);
            assert_eq!(skel.slots[0].attachment.as_deref(), Some("body"));
            assert_eq!(skel.skins.len(), 1);
            assert_eq!(skel.skins[0].name, "default");

            // Linked mesh resolved with parent geometry.
            let link = skel.skins[0].find(0, "link").expect("link attachment");
            match link {
                SpineAttachment::Mesh(m) => {
                    assert_eq!(m.vertex_count, 4);
                    assert_eq!(m.triangles, vec![0, 1, 2, 0, 2, 3]);
                    assert_eq!(m.linked_parent.as_deref(), Some("body"));
                    assert_eq!(m.vertices.vertices, vec![-10.0, -10.0, 10.0, -10.0, 10.0, 10.0, -10.0, 10.0]);
                }
                other => panic!("expected mesh link, got {other:?}"),
            }

            let anim = skel.animation("walk").expect("walk animation");
            assert!((anim.duration() - 1.0).abs() < 1e-5);
            assert_eq!(anim.bone_timelines.len(), 1);
            let rot = sample_curve_frames(&anim.bone_timelines[0].frames, 0.5, 1);
            assert!((rot[0] - 22.5).abs() < 1e-4, "rotate sample {rot:?}");

            // Slot attachment timeline switches from body to link at t=0.5.
            let att_tl = anim.slot_timelines.iter().find(|t| t.kind == "attachment").unwrap();
            assert_eq!(att_tl.attachment_names, vec![Some("body".into()), Some("link".into())]);
            let rgba_tl = anim.slot_timelines.iter().find(|t| t.kind == "rgba").unwrap();
            assert!(matches!(rgba_tl.frames[0].curve, SpineCurve::Bezier(_)));

            // Deform positions resolved to absolute base+offset pairs.
            assert_eq!(anim.deform_timelines.len(), 1);
            let dt = &anim.deform_timelines[0];
            assert_eq!(dt.frames[0].positions, vec![-10.0, -10.0, 10.0, -10.0, 10.0, 10.0, -10.0, 10.0]);
            assert_eq!(dt.frames[1].positions[0], -5.0);
            assert_eq!(dt.frames[1].positions[1], -5.0);
            let mid = sample_deform_positions(&dt.frames, 0.5);
            assert!((mid[0] - (-7.5)).abs() < 1e-4, "deform midpoint {mid:?}");

            assert_eq!(anim.draw_order.len(), 1);
            assert_eq!(anim.draw_order[0].draw_order, vec![0]);

            assert_eq!(skel.events.len(), 1);
            assert_eq!(skel.events[0].name, "footstep");
            assert_eq!(skel.events[0].int_value, 5);
            assert_eq!(anim.events.len(), 1);
            assert_eq!(anim.events[0].int_value, 7);
            assert_eq!(anim.events[0].string_value, "hi");
            assert!((anim.events[0].volume - 0.7).abs() < 1e-5);

            if version.starts_with("4.2") {
                assert_eq!(skel.physics_constraints.len(), 1);
                assert_eq!(skel.physics_constraints[0].name, "physHair");
                assert!((skel.physics_constraints[0].x - 5.0).abs() < 1e-5);
                assert!((skel.physics_constraints[0].mass - 0.5).abs() < 1e-5);
                assert!((skel.physics_constraints[0].mix - 0.5).abs() < 1e-5);
                assert_eq!(anim.physics_timelines.len(), 1);
                assert_eq!(anim.physics_timelines[0].index, 0);
            } else {
                assert!(skel.physics_constraints.is_empty());
                assert!(anim.physics_timelines.is_empty());
            }
        }
    }

    #[test]
    fn rejects_truncated_garbage_and_unsupported_versions_without_panic() {
        let bytes = build_fixture("4.1.24");
        // Truncate at many offsets: must never panic, always return Err (except rare self-contained prefix? verify full length needed).
        for cut in [0usize, 4, 10, 40, 80, 120, bytes.len() / 2, bytes.len() - 1] {
            assert!(parse(&bytes[..cut]).is_err(), "expected error for truncation at {cut}");
        }
        assert!(parse(&[0xff; 64]).is_err());
        assert!(probe_version(&[0xff; 64]).is_none());

        // Rewrite version string "4.1.24" -> "3.8.99" (same byte length) to trigger unsupported-version error.
        let mut wrong = build_fixture("4.0.64");
        let pos = 8;
        // Replace embedded string bytes by rebuilding via find of "4.0.64" payload:
        let needle = b"4.0.64";
        let idx = wrong.windows(needle.len()).position(|w| w == needle).unwrap();
        let _ = pos;
        wrong[idx..idx + 6].copy_from_slice(b"3.8.99");
        let err = parse(&wrong).unwrap_err();
        assert!(err.0.contains("unsupported Spine binary version"));
        assert_eq!(probe_version(&wrong).as_deref(), Some("3.8.99"));
    }

    struct W37 { buf: Vec<u8> }
    impl W37 {
        fn u8(&mut self, v: u8) { self.buf.push(v); }
        fn bool(&mut self, v: bool) { self.buf.push(u8::from(v)); }
        fn i32(&mut self, v: i32) { self.buf.extend_from_slice(&v.to_be_bytes()); }
        fn f32(&mut self, v: f32) { self.buf.extend_from_slice(&v.to_be_bytes()); }
        fn varint(&mut self, mut v: u32) {
            loop {
                if v & !0x7f == 0 { self.buf.push(v as u8); break; }
                self.buf.push(((v & 0x7f) | 0x80) as u8);
                v >>= 7;
            }
        }
        fn string(&mut self, s: Option<&str>) {
            match s {
                None => self.varint(0),
                Some("") => self.varint(1),
                Some(s) => { self.varint((s.len() + 1) as u32); self.buf.extend_from_slice(s.as_bytes()); }
            }
        }
        fn curve_bezier(&mut self) { self.u8(2); self.f32(0.25); self.f32(0.1); self.f32(0.75); self.f32(0.9); }
    }

    fn build_37_fixture() -> Vec<u8> {
        let mut w = W37 { buf: Vec::new() };
        w.string(Some("hash123"));
        w.string(Some("3.7.93"));
        w.f32(200.0); w.f32(300.0);
        w.bool(true);
        w.f32(30.0);
        w.string(Some("images/"));
        w.string(Some("audio/"));
        // bones: root + child
        w.varint(2);
        w.string(Some("root"));
        w.f32(0.0); w.f32(0.0); w.f32(10.0); w.f32(1.0); w.f32(1.0); w.f32(0.0); w.f32(0.0); w.f32(50.0);
        w.varint(0); w.i32(-1); // transformMode varint, nonessential color
        w.string(Some("child"));
        w.varint(0);
        w.f32(45.0); w.f32(20.0); w.f32(0.0); w.f32(1.0); w.f32(1.0); w.f32(0.0); w.f32(0.0); w.f32(30.0);
        w.varint(0); w.i32(-1);
        // slots: 1 slot on bone 1
        w.varint(1);
        w.string(Some("bodySlot")); w.varint(1); w.i32(0xffffffffu32 as i32); w.i32(-1);
        w.string(Some("body")); w.varint(0);
        // IK, transform, path counts = 0
        w.varint(0); w.varint(0); w.varint(0);
        // default skin: 1 slot entry, region "body"
        w.varint(1);
        w.varint(0); w.varint(1);
        w.string(Some("body")); // key
        w.string(None); // name null -> use key
        w.u8(0); // Region type
        w.string(None); // path null -> name
        w.f32(10.0); w.f32(2.0); w.f32(3.0); w.f32(1.0); w.f32(1.0); w.f32(64.0); w.f32(32.0); w.i32(0xffffffffu32 as i32);
        // named skins count = 0
        w.varint(0);
        // events: 1 with audio
        w.varint(1);
        w.string(Some("hit")); w.int_signed_for_test(-3); w.f32(2.5); w.string(Some("str")); w.string(Some("hit.wav")); w.f32(0.8); w.f32(-0.2);
        // animations: 1
        w.varint(1);
        w.string(Some("idle"));
        // slot timelines: 1 slot with 1 attachment timeline (2 frames)
        w.varint(1);
        w.varint(0);
        w.varint(1);
        w.u8(0); w.varint(2);
        w.f32(0.0); w.string(Some("body"));
        w.f32(1.0); w.string(None);
        // bone timelines: 1 bone (index 1) with 1 rotate timeline (2 frames + bezier)
        w.varint(1);
        w.varint(1);
        w.varint(1);
        w.u8(0); w.varint(2);
        w.f32(0.0); w.f32(5.0); w.curve_bezier();
        w.f32(1.0); w.f32(25.0);
        // IK/transform/path timelines = 0
        w.varint(0); w.varint(0); w.varint(0);
        // deform = 0, draw order = 0
        w.varint(0); w.varint(0);
        // event timeline: 1 frame
        w.varint(1);
        w.f32(0.5); w.varint(0); w.int_signed_for_test(9); w.f32(3.0); w.bool(true); w.string(Some("custom")); w.f32(0.5); w.f32(0.1);
        w.buf
    }

    trait W37Extra { fn int_signed_for_test(&mut self, v: i32); }
    impl W37Extra for W37 {
        fn int_signed_for_test(&mut self, v: i32) {
            let u = ((v as u32) << 1) ^ ((v >> 31) as u32);
            self.varint(u);
        }
    }

    #[test]
    fn parses_spine_37_binary_header_skin_timelines_and_eof() {
        let bytes = build_37_fixture();
        assert_eq!(probe_version(&bytes).as_deref(), Some("3.7.93"));
        let sk = parse(&bytes).expect("3.7 fixture parses");
        assert_eq!(sk.version, "3.7.93");
        assert_eq!(sk.bones.len(), 2);
        assert_eq!(sk.slots.len(), 1);
        assert_eq!(sk.slots[0].attachment.as_deref(), Some("body"));
        assert_eq!(sk.animations.len(), 1);
        let anim = &sk.animations[0];
        assert_eq!(anim.bone_timelines.len(), 1);
        assert_eq!(anim.slot_timelines.len(), 1);
        assert_eq!(anim.events.len(), 1);
        assert_eq!(anim.events[0].string_value, "custom");
        assert!((anim.events[0].volume - 0.5).abs() < 1e-5);
        match &anim.bone_timelines[0].frames[0].curve {
            SpineCurve::Bezier(c) => assert!((c[0][0] - 0.25).abs() < 1e-6 && (c[0][3] - 0.9).abs() < 1e-6),
            other => panic!("expected bezier curve, got {other:?}"),
        }
        // Truncations must fail without panicking.
        for cut in [1usize, 4, 20, 80, bytes.len() / 2, bytes.len() - 3] {
            assert!(parse(&bytes[..cut]).is_err(), "expected error at cut {cut}");
        }
    }
}
