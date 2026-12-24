//! The staged PMD import pipeline.
//!
//! 1. [`probe`] — signature, version and header recognition.
//! 2. [`import_pmd`] — read vertices, faces, materials, retained bones, resolve
//!    textures and publish the neutral document only after every bound, index
//!    and budget check has passed.

use std::collections::BTreeMap;

use data_binary_core::BudgetTracker;
use data_binary_pmx::{
    BuildMode, DecodedTexture, FaceRecord, ImageFormat, LossEntry, LossReport, MemoryResolver,
    ResourceResolver, SphereMode, SourceMapping, TextureDecodeState, TextureRecord, VertexRecord,
    detect, normalize_uri, resolve_disambiguated, with_extension_hint,
};
use media_image::{DecodeLimits, DecodedImage};

use crate::error::{ErrorDisposition, PmdError, PmdErrorCode};
use crate::model::{pmd_deform, unevaluated_sections, PmdDocument, PmdHeader, PmdMaterialRecord, PmdProbe, PmdBoneRecord};
use crate::reader::{NeverCancel, Reader};

const MAGIC: [u8; 3] = *b"Pmd";
const VERSION_1_0: f32 = 1.0;
const NAME_LEN: usize = 20;
const COMMENT_LEN: usize = 256;
const TEXTURE_PATH_LEN: usize = 200;
const BONE_NAME_LEN: usize = 20;

/// Stage 1: recognize the signature and read the validated header.
pub fn probe(bytes: &[u8]) -> Result<PmdProbe, PmdError> {
    if bytes.len() < 3 {
        return Err(PmdError::fatal(PmdErrorCode::Truncated, "source is shorter than the PMD magic").at_offset(0));
    }
    if bytes[..3] != MAGIC {
        return Err(PmdError::fatal(PmdErrorCode::MagicMismatch, "leading bytes are not `Pmd`").at_offset(0));
    }
    let budget = BudgetTracker::default();
    let mut reader = Reader::new(bytes, budget, &NeverCancel);
    reader.skip(3)?;
    let version = reader.f32()?;
    if (version - VERSION_1_0).abs() > f32::EPSILON {
        return Err(PmdError::fatal(PmdErrorCode::UnsupportedVersion, format!("unsupported PMD version {version}")).at_offset(3));
    }
    let model_name = reader.fixed_string(NAME_LEN)?;
    let comment = reader.fixed_string(COMMENT_LEN)?;
    Ok(PmdProbe { header: PmdHeader { version, model_name, comment } })
}

/// One-shot: read the full PMD snapshot, resolve textures and publish the
/// neutral document. The document is published only if every stage succeeds.
pub fn import_pmd(bytes: &[u8], resolver: &dyn ResourceResolver, mode: BuildMode) -> Result<PmdDocument, PmdError> {
    let probe = probe(bytes)?;
    let budget = BudgetTracker::default();
    let mut reader = Reader::new(bytes, budget, &NeverCancel);

    reader.skip(3)?; // magic
    reader.skip(4)?; // version
    reader.skip(NAME_LEN)?;
    reader.skip(COMMENT_LEN)?;

    // Vertices.
    let vertex_count = reader.i32()?;
    if vertex_count < 0 {
        return Err(PmdError::fatal(PmdErrorCode::MalformedSegment, "negative vertex count").at_segment("vertex"));
    }
    let mut vertices = Vec::with_capacity(vertex_count as usize);
    for source in 0..vertex_count {
        let position = reader.vec3()?;
        let normal = reader.vec3()?;
        let uv = {
            let x = reader.f32()?;
            let y = reader.f32()?;
            [x, y]
        };
        let bone1 = reader.i16()?;
        let bone2 = reader.i16()?;
        let weight = reader.u8()?;
        let _edge = reader.u8()?;
        vertices.push(VertexRecord {
            source_index: source as u32,
            position,
            normal,
            uv,
            additional_uv: Vec::new(),
            deform: pmd_deform(bone1, bone2, weight),
            edge_weight: 0.0,
        });
    }

    // Face indices: a count of u16 entries, grouped in triples.
    let face_index_count = reader.i32()?;
    if face_index_count < 0 || face_index_count % 3 != 0 {
        return Err(PmdError::fatal(PmdErrorCode::MalformedSegment, "face index count must be a non-negative multiple of 3")
            .at_segment("face"));
    }
    let mut indices: Vec<u32> = Vec::with_capacity(face_index_count as usize);
    for _ in 0..face_index_count {
        let index = reader.u16()? as u32;
        if index as i64 >= vertex_count as i64 {
            return Err(PmdError::fatal(PmdErrorCode::IndexOutOfRange, "face corner vertex index exceeds the vertex table")
                .at_segment("face")
                .with_context("vertex", index.to_string()));
        }
        indices.push(index);
    }
    let mut faces = Vec::with_capacity(indices.len() / 3);
    for (source, chunk) in indices.chunks(3).enumerate() {
        let corner = [chunk[0], chunk[1], chunk[2]];
        let degenerate = corner[0] == corner[1] || corner[1] == corner[2] || corner[0] == corner[2];
        faces.push(FaceRecord { source_index: source as u32, corners: corner, material: -1, degenerate });
    }

    // Materials, with raw texture/sphere paths retained for the texture table.
    let material_count = reader.i32()?;
    if material_count < 0 {
        return Err(PmdError::fatal(PmdErrorCode::MalformedSegment, "negative material count").at_segment("material"));
    }
    let mut raw_materials: Vec<RawMaterial> = Vec::with_capacity(material_count as usize);
    for _ in 0..material_count {
        let diffuse = reader.vec4()?;
        let specular = reader.vec3()?;
        let specular_power = reader.f32()?;
        let ambient = reader.vec3()?;
        let texture_path = reader.fixed_string(TEXTURE_PATH_LEN)?;
        let sphere_path = reader.fixed_string(TEXTURE_PATH_LEN)?;
        let sphere_mode = match reader.u8()? {
            0 => SphereMode::None,
            1 => SphereMode::Multiply,
            2 => SphereMode::Additive,
            other => {
                return Err(PmdError::fatal(PmdErrorCode::MalformedSegment, "unknown sphere mode byte")
                    .at_segment("material")
                    .with_context("sphere_mode", other.to_string()));
            }
        };
        let shared_toon_byte = reader.u8()?;
        // PMD convention: shared toon index 0 selects the blank built-in toon,
        // so it is recorded as "no reference"; 1..=9 are retained entries.
        let shared_toon = if shared_toon_byte == 0 { -1 } else { shared_toon_byte as i64 };
        let edge_flag = reader.u8()? != 0;
        let membrane_flag = reader.u8()? != 0;
        let face_count = reader.i32()?;
        raw_materials.push(RawMaterial {
            diffuse,
            specular,
            specular_power,
            ambient,
            texture_path,
            sphere_path,
            sphere_mode,
            shared_toon,
            edge_flag,
            membrane_flag,
            face_count,
            main_texture: -1,
            sphere_texture: -1,
        });
    }

    // Retained bones; the skeleton section itself is unevaluated.
    let bone_count = reader.i16()?;
    let mut bones = Vec::with_capacity(bone_count.max(0) as usize);
    for source in 0..bone_count.max(0) {
        let name = reader.fixed_string(BONE_NAME_LEN)?;
        let parent = reader.i16()?;
        let child = reader.i16()?;
        let _length = reader.i16()?;
        let bone_type = reader.u8()?;
        let ik_target = reader.i16()?;
        bones.push(PmdBoneRecord { source_index: source as u32, name, parent, child, bone_type, ik_target });
    }

    // Build the implicit texture table from material texture/sphere paths.
    let mut texture_slots: Vec<TextureSlot> = Vec::new();
    let mut texture_index: BTreeMap<String, i64> = BTreeMap::new();
    for raw in &mut raw_materials {
        raw.main_texture = intern_texture(&mut texture_slots, &mut texture_index, &raw.texture_path)?;
        raw.sphere_texture = intern_texture(&mut texture_slots, &mut texture_index, &raw.sphere_path)?;
    }

    // Resolve and decode every texture slot.
    let mut diagnostics: Vec<PmdError> = Vec::new();
    let mut textures: Vec<TextureRecord> = Vec::with_capacity(texture_slots.len());
    for (source, slot) in texture_slots.iter().enumerate() {
        textures.push(resolve_slot(resolver, source, slot, &mut diagnostics)?);
    }

    // Assign materials to face ranges.
    let mut materials = Vec::with_capacity(raw_materials.len());
    let mut face_cursor: usize = 0;
    for (source, raw) in raw_materials.iter().enumerate() {
        let material_face_count = raw.face_count.max(0) as usize;
        for face in faces.iter_mut().skip(face_cursor).take(material_face_count) {
            face.material = source as i64;
        }
        face_cursor += material_face_count;
        materials.push(PmdMaterialRecord {
            source_index: source as u32,
            diffuse: raw.diffuse,
            specular: raw.specular,
            specular_power: raw.specular_power,
            ambient: raw.ambient,
            main_texture: raw.main_texture,
            sphere_texture: raw.sphere_texture,
            sphere_mode: raw.sphere_mode,
            shared_toon: raw.shared_toon,
            edge_flag: raw.edge_flag,
            membrane_flag: raw.membrane_flag,
            face_count: raw.face_count,
        });
    }
    if face_cursor != faces.len() {
        return Err(PmdError::fatal(PmdErrorCode::MalformedSegment, "material face ranges do not cover all faces").at_segment("material"));
    }

    let loss = build_loss(&diagnostics, &materials, &textures, bone_count);
    if mode == BuildMode::Strict && (!loss.fatal_entries.is_empty() || !loss.soft_entries.is_empty()) {
        return Err(PmdError::fatal(PmdErrorCode::StrictRejected, "strict mode rejects a document with missing or unsupported pieces"));
    }

    let mapping = SourceMapping {
        vertices: (0..vertices.len() as u32).collect(),
        materials: materials.iter().map(|m| m.source_index).collect(),
        faces: faces.iter().map(|f| f.source_index).collect(),
        textures: textures.iter().map(|t| t.source_index).collect(),
    };
    let complete = mode == BuildMode::Strict || loss.soft_entries.is_empty();

    Ok(PmdDocument {
        header: probe.header,
        vertices,
        faces,
        materials,
        textures,
        bones,
        mapping,
        losses: loss,
        complete,
    })
}

struct RawMaterial {
    diffuse: [f32; 4],
    specular: [f32; 3],
    specular_power: f32,
    ambient: [f32; 3],
    texture_path: String,
    sphere_path: String,
    sphere_mode: SphereMode,
    shared_toon: i64,
    edge_flag: bool,
    membrane_flag: bool,
    face_count: i32,
    main_texture: i64,
    sphere_texture: i64,
}

struct TextureSlot {
    stored_path: String,
    normalized_uri: String,
}

fn intern_texture(
    slots: &mut Vec<TextureSlot>,
    index: &mut BTreeMap<String, i64>,
    stored: &str,
) -> Result<i64, PmdError> {
    let trimmed = stored.trim();
    if trimmed.is_empty() {
        return Ok(-1);
    }
    let normalized = normalize_uri(trimmed).map_err(|error| error.at_segment("texture"))?;
    if let Some(existing) = index.get(&normalized) {
        return Ok(*existing);
    }
    let id = slots.len() as i64;
    slots.push(TextureSlot { stored_path: trimmed.to_string(), normalized_uri: normalized.clone() });
    index.insert(normalized, id);
    Ok(id)
}

fn resolve_slot(
    resolver: &dyn ResourceResolver,
    source: usize,
    slot: &TextureSlot,
    diagnostics: &mut Vec<PmdError>,
) -> Result<TextureRecord, PmdError> {
    let resolved = resolve_disambiguated(resolver, &slot.normalized_uri).map_err(|error| error.at_index(source as i64))?;
    let (format, resolved_flag, decode_state, pixels) = match resolved {
        Some(bytes) => {
            let detected = detect(bytes);
            let extension = slot.normalized_uri.rsplit('.').next().unwrap_or_default();
            let format = with_extension_hint(detected, extension);
            if format.is_decodable_by_shared_image() {
                match media_image::decode(bytes, DecodeLimits::unbounded()) {
                    Ok(image) => (format, true, TextureDecodeState::Decoded, Some(decoded_texture(image))),
                    Err(cause) => {
                        diagnostics.push(
                            PmdError::soft(PmdErrorCode::DecodeFailed, format!("texture pixels failed to decode: {cause}"))
                                .at_index(source as i64)
                                .with_uri(&slot.normalized_uri),
                        );
                        (format, true, TextureDecodeState::DecodeFailed, None)
                    }
                }
            } else {
                diagnostics.push(
                    PmdError::soft(
                        PmdErrorCode::UnsupportedFormat,
                        format!("texture container `{}` is not decoded by the shared image stage", format.as_str()),
                    )
                    .at_index(source as i64)
                    .with_uri(&slot.normalized_uri),
                );
                (format, true, TextureDecodeState::ResolvedUnsupported, None)
            }
        }
        None => {
            diagnostics.push(
                PmdError::soft(PmdErrorCode::ResourceUnavailable, "texture reference did not resolve")
                    .at_index(source as i64)
                    .with_uri(&slot.normalized_uri),
            );
            (ImageFormat::Unknown, false, TextureDecodeState::Unresolved, None)
        }
    };
    Ok(TextureRecord {
        source_index: source as u32,
        stored_path: slot.stored_path.clone(),
        normalized_uri: slot.normalized_uri.clone(),
        format,
        resolved: resolved_flag,
        decode_state,
        pixels,
    })
}

fn decoded_texture(image: DecodedImage) -> DecodedTexture {
    DecodedTexture {
        width: image.bitmap.width,
        height: image.bitmap.height,
        rgba: image.bitmap.rgba,
        orientation: image.orientation.to_exif(),
    }
}

fn build_loss(
    diagnostics: &[PmdError],
    materials: &[PmdMaterialRecord],
    textures: &[TextureRecord],
    bone_count: i16,
) -> LossReport {
    let mut soft_entries: Vec<LossEntry> = Vec::new();
    let mut fatal_entries: Vec<LossEntry> = Vec::new();
    let mut undecodable: Vec<String> = Vec::new();

    for diagnostic in diagnostics {
        let entry = LossEntry {
            code: diagnostic.code.as_str().to_string(),
            message: diagnostic.message.clone(),
            segment: diagnostic.segment.clone(),
            resource_uri: diagnostic.resource_uri.clone(),
            soft: diagnostic.disposition == ErrorDisposition::Soft,
        };
        if entry.soft {
            soft_entries.push(entry);
        } else {
            fatal_entries.push(entry);
        }
    }

    for material in materials {
        if material.sphere_texture != -1 {
            let uri = textures.get(material.sphere_texture as usize).map(|t| t.normalized_uri.clone());
            soft_entries.push(LossEntry {
                code: "pmd.material.sphere-retained".to_string(),
                message: "sphere map reference retained; sphere reflection shading is not evaluated in the static stage".to_string(),
                segment: Some("material".to_string()),
                resource_uri: uri,
                soft: true,
            });
        }
        if material.shared_toon >= 0 {
            soft_entries.push(LossEntry {
                code: "pmd.material.toon-shared-retained".to_string(),
                message: format!(
                    "shared toon table entry {} retained; the bundled built-in toon palette is not loaded in this stage",
                    material.shared_toon
                ),
                segment: Some("material".to_string()),
                resource_uri: None,
                soft: true,
            });
        }
    }

    for texture in textures {
        if texture.resolved && texture.decode_state == TextureDecodeState::ResolvedUnsupported {
            undecodable.push(format!("{}:{}", texture.normalized_uri, texture.format.as_str()));
        }
    }

    LossReport {
        soft_entries,
        fatal_entries,
        unevaluated: unevaluated_sections(bone_count),
        undecodable_formats: undecodable,
    }
}

/// Convenience resolver for the common in-memory byte map.
pub fn memory_resolver(map: BTreeMap<String, Vec<u8>>) -> Result<MemoryResolver, PmdError> {
    MemoryResolver::from_map(map).map_err(|error| PmdError::fatal(PmdErrorCode::Internal, error.to_string()))
}
