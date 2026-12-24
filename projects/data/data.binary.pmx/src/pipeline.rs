//! The staged import pipeline:
//!
//! 1. [`probe`] — signature, version and header recognition.
//! 2. [`build_manifest`] — dependency list and declared counts.
//! 3. [`resolve_plan`] — resolve resources against the resolver.
//! 4. [`build_loss`] — loss and unevaluated report.
//! 5. [`build_document`] — construct the neutral document, published only on
//!    full success.

use data_binary_core::BudgetTracker;
use media_image::DecodeLimits;

use crate::error::{PmxError, PmxErrorCode};
use crate::image_format::{ImageFormat, detect, with_extension_hint};
use crate::model::*;
use crate::reader::{Cancellation, NeverCancel, Reader};
use crate::resolve::{MemoryResolver, ResourceResolver, find_cycle, normalize_uri, resolve_disambiguated};
use crate::spec::{MAGIC, SphereMode, TextEncoding, ToonMode, VERSION_2_0, VERSION_2_1, valid_index_size};

/// Stage 1: recognize the signature and read the validated header and model
/// info. A wrong magic, an unknown version or an invalid index size fails here
/// before any scene work is done.
pub fn probe(bytes: &[u8]) -> Result<Probe, PmxError> {
    if bytes.len() < 4 {
        return Err(PmxError::fatal(PmxErrorCode::Truncated, "source is shorter than the PMX magic").at_offset(0));
    }
    let magic = &bytes[..4];
    if magic != MAGIC {
        return Err(PmxError::fatal(PmxErrorCode::MagicMismatch, "leading bytes are not `PMX `").at_offset(0));
    }

    let budget = BudgetTracker::default();
    let mut reader = Reader::new(bytes, TextEncoding::Utf8, budget, &NeverCancel);
    reader.skip(4)?; // magic
    let version = reader.f32()?;
    let version_partial = if (version - VERSION_2_0).abs() < f32::EPSILON {
        false
    } else if (version - VERSION_2_1).abs() < f32::EPSILON {
        true
    } else {
        return Err(PmxError::fatal(PmxErrorCode::UnsupportedVersion, format!("unsupported PMX version {version}")).at_offset(4));
    };


    let encoding_byte = reader.u8()?;
    let encoding = TextEncoding::from_byte(encoding_byte).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown text encoding byte").at_offset(reader.position() - 1)
    })?;
    let additional_uv_count = reader.u8()?;
    if additional_uv_count > 4 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "additional UV count must be 0..=4").at_offset(reader.position() - 1));
    }
    let vertex_index_size = reader.u8()?;
    let texture_index_size = reader.u8()?;
    let material_index_size = reader.u8()?;
    let bone_index_size = reader.u8()?;
    let morph_index_size = reader.u8()?;
    let rigid_body_index_size = reader.u8()?;
    for size in [
        vertex_index_size,
        texture_index_size,
        material_index_size,
        bone_index_size,
        morph_index_size,
        rigid_body_index_size,
    ] {
        if !valid_index_size(size) {
            return Err(PmxError::fatal(PmxErrorCode::IndexSizeInvalid, "index size must be 1, 2 or 4").at_offset(reader.position() - 1));
        }
    }

    // Rebuild the cursor with the real encoding before reading strings.
    let mut reader = Reader::new(bytes, encoding, BudgetTracker::default(), &NeverCancel);
    reader.skip(4)?; // magic
    reader.skip(4)?; // version
    reader.skip(8)?; // encoding + additional uv + six index sizes
    let info = ModelInfo {
        name_local: reader.string()?,
        name_universal: reader.string()?,
        comment_local: reader.string()?,
        comment_universal: reader.string()?,
    };

    let header = PmxHeader {
        version,
        version_partial,
        encoding,
        additional_uv_count,
        vertex_index_size,
        texture_index_size,
        material_index_size,
        bone_index_size,
        morph_index_size,
        rigid_body_index_size,
    };
    Ok(Probe { header, info })
}

fn open_reader<'a>(
    bytes: &'a [u8],
    header: &PmxHeader,
    budget: BudgetTracker,
    cancel: &'a dyn Cancellation,
) -> Result<Reader<'a>, PmxError> {
    let mut reader = Reader::new(bytes, header.encoding, budget, cancel);
    reader.skip(4)?; // magic
    reader.skip(4)?; // version
    reader.skip(8)?; // header flags
    // Skip the four model-info strings.
    for _ in 0..4 {
        let length = reader.i32()?;
        reader.skip(length as usize)?;
    }
    Ok(reader)
}

/// Stage 2: walk the fixed layout to collect texture URIs and declared counts,
/// without decoding vertex or material payloads.
pub fn build_manifest(
    bytes: &[u8],
    probe: &Probe,
    budget: BudgetTracker,
    cancel: &dyn Cancellation,
) -> Result<DependencyManifest, PmxError> {
    let mut reader = open_reader(bytes, &probe.header, budget, cancel)?;

    let vertex_count = reader.i32()?;
    if vertex_count < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "negative vertex count").at_offset(reader.position()));
    }
    // Skip the vertex segment to advance to the face table.
    for _ in 0..vertex_count {
        skip_vertex(&mut reader, &probe.header)?;
    }

    let face_count = reader.i32()?;
    if face_count < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "negative face count").at_offset(reader.position()));
    }
    for _ in 0..face_count {
        reader.index(probe.header.vertex_index_size, false)?;
        reader.index(probe.header.vertex_index_size, false)?;
        reader.index(probe.header.vertex_index_size, false)?;
    }

    let texture_count = reader.i32()?;
    if texture_count < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "negative texture count").at_offset(reader.position()));
    }
    let mut textures = Vec::with_capacity(texture_count as usize);
    for _ in 0..texture_count {
        let stored = reader.string()?;
        let normalized = normalize_uri(&stored).map_err(|error| error.at_segment("texture"))?;
        textures.push(normalized);
    }

    let material_count = reader.i32()?;
    if material_count < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "negative material count").at_offset(reader.position()));
    }

    // Sections this static stage does not evaluate.
    let bone_count = reader.i32()?;
    let morph_count = reader.i32()?;
    let rigid_body_count = reader.i32()?;
    let unevaluated = vec![
        UnevaluatedSection { name: "bone".into(), declared_count: bone_count as i64, reason: "skeleton hierarchy, axes and binding are evaluated in I2".into() },
        UnevaluatedSection { name: "morph".into(), declared_count: morph_count as i64, reason: "vertex, bone, UV and material morphs are evaluated in I2".into() },
        UnevaluatedSection { name: "rigid_body".into(), declared_count: rigid_body_count as i64, reason: "rigid bodies, joints and physics are evaluated in I3".into() },
    ];

    Ok(DependencyManifest {
        textures,
        vertex_count: vertex_count as i64,
        face_count: face_count as i64,
        material_count: material_count as i64,
        unevaluated,
    })
}

fn skip_vertex(reader: &mut Reader, header: &PmxHeader) -> Result<(), PmxError> {
    reader.skip(12)?; // position
    reader.skip(12)?; // normal
    reader.skip(8)?; // uv
    for _ in 0..header.additional_uv_count {
        reader.skip(16)?;
    }
    let deform_type_byte = reader.u8()?;
    let deform_type = crate::spec::DeformType::from_byte(deform_type_byte).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown deform type byte").at_offset(reader.position() - 1)
    })?;
    match deform_type {
        crate::spec::DeformType::Bdef1 => {
            reader.index(header.bone_index_size, true)?;
        }
        crate::spec::DeformType::Bdef2 => {
            reader.index(header.bone_index_size, true)?;
            reader.index(header.bone_index_size, true)?;
            reader.skip(4)?;
        }
        crate::spec::DeformType::Bdef4 | crate::spec::DeformType::Qdef => {
            for _ in 0..4 {
                reader.index(header.bone_index_size, true)?;
            }
            for _ in 0..4 {
                reader.skip(4)?;
            }
        }
        crate::spec::DeformType::Sdef => {
            reader.index(header.bone_index_size, true)?;
            reader.index(header.bone_index_size, true)?;
            reader.skip(4)?;
            reader.skip(12)?; // center
            reader.skip(12)?; // normal
        }
    }
    reader.skip(4)?; // edge weight
    Ok(())
}

/// Stage 3: resolve every texture URI against the resolver and detect formats.
pub fn resolve_plan(
    probe: &Probe,
    manifest: &DependencyManifest,
    resolver: &dyn ResourceResolver,
    mut budget: BudgetTracker,
    cancel: &dyn Cancellation,
) -> Result<ImportPlan, PmxError> {
    let mut resources = Vec::with_capacity(manifest.textures.len());
    let mut diagnostics: Vec<PmxError> = Vec::new();

    for (index, uri) in manifest.textures.iter().enumerate() {
        budget.reserve_container_member().map_err(|_| PmxError::fatal(PmxErrorCode::BudgetExceeded, "container member budget exhausted"))?;
        if cancel.is_cancelled() {
            return Err(PmxError::fatal(PmxErrorCode::Cancelled, "import cancelled by host").at_index(index as i64));
        }
        let resolved = resolve_disambiguated(resolver, uri).map_err(|error| error.at_index(index as i64))?;
        let (format, resolved_flag, decodable, decode_state, pixels) = match resolved {
            Some(bytes) => {
                let detected = detect(bytes);
                let extension = uri.rsplit('.').next().unwrap_or_default();
                let format = with_extension_hint(detected, extension);
                if format.is_decodable_by_shared_image() {
                    match media_image::decode(bytes, DecodeLimits::unbounded()) {
                        Ok(image) => {
                            budget.reserve_decoded_bytes(image.bitmap.rgba.len() as u64)
                                .map_err(|_| PmxError::fatal(PmxErrorCode::BudgetExceeded, "decoded texture pixel budget exhausted"))?;
                            budget.settle_decoded_bytes(image.bitmap.rgba.len() as u64)
                                .map_err(|_| PmxError::fatal(PmxErrorCode::BudgetExceeded, "decoded texture pixel budget exhausted"))?;
                            let pixels = Some(DecodedTexture {
                                width: image.bitmap.width,
                                height: image.bitmap.height,
                                rgba: image.bitmap.rgba,
                                orientation: image.orientation.to_exif(),
                            });
                            (format, true, true, TextureDecodeState::Decoded, pixels)
                        }
                        Err(cause) => {
                            diagnostics.push(
                                PmxError::soft(PmxErrorCode::DecodeFailed, format!("texture pixels failed to decode: {cause}"))
                                    .at_index(index as i64)
                                    .with_uri(uri),
                            );
                            (format, true, true, TextureDecodeState::DecodeFailed, None)
                        }
                    }
                } else {
                    diagnostics.push(
                        PmxError::soft(
                            PmxErrorCode::UnsupportedFormat,
                            format!("texture container `{}` is not decoded by the shared image stage", format.as_str()),
                        )
                        .at_index(index as i64)
                        .with_uri(uri),
                    );
                    (format, true, false, TextureDecodeState::ResolvedUnsupported, None)
                }
            }
            None => {
                diagnostics.push(
                    PmxError::soft(PmxErrorCode::ResourceUnavailable, "texture reference did not resolve")
                        .at_index(index as i64)
                        .with_uri(uri),
                );
                (ImageFormat::Unknown, false, false, TextureDecodeState::Unresolved, None)
            }
        };
        resources.push(ResolvedResource { uri: uri.clone(), format, resolved: resolved_flag, decodable, decode_state, pixels });
    }

    // The PMX static graph has no texture-to-texture edges; the cycle guard is
    // exercised over an empty edge list here and over morph/bone graphs in I2.
    let nodes: Vec<String> = manifest.textures.clone();
    let edges: Vec<(usize, usize)> = Vec::new();
    find_cycle(&nodes, &edges).map_err(|cycle| {
        PmxError::fatal(PmxErrorCode::ReferenceCycle, format!("reference cycle at {cycle:?}"))
    })?;

    Ok(ImportPlan {
        header: probe.header.clone(),
        info: probe.info.clone(),
        manifest: manifest.clone(),
        resources,
        diagnostics,
    })
}

/// Convenience resolver for the common in-memory byte map.
pub fn memory_resolver(map: std::collections::BTreeMap<String, Vec<u8>>) -> Result<MemoryResolver, PmxError> {
    MemoryResolver::from_map(map)
}

/// Stage 4: turn plan diagnostics into the loss report.
pub fn build_loss(plan: &ImportPlan) -> LossReport {
    let mut soft_entries = Vec::new();
    let mut fatal_entries = Vec::new();
    let mut undecodable: Vec<String> = Vec::new();

    for diagnostic in &plan.diagnostics {
        let entry = LossEntry {
            code: diagnostic.code.as_str().to_string(),
            message: diagnostic.message.clone(),
            segment: diagnostic.segment.clone(),
            resource_uri: diagnostic.resource_uri.clone(),
            soft: diagnostic.disposition == crate::error::ErrorDisposition::Soft,
        };
        if entry.soft {
            soft_entries.push(entry);
        } else {
            fatal_entries.push(entry);
        }
    }
    for resource in &plan.resources {
        if resource.resolved && !resource.decodable {
            undecodable.push(format!("{}:{}", resource.uri, resource.format.as_str()));
        }
    }

    LossReport { soft_entries, fatal_entries, unevaluated: plan.manifest.unevaluated.clone(), undecodable_formats: undecodable }
}

/// Stage 5: decode the full neutral document.
///
/// The document is assembled in private locals and is published only after
/// every bound, index and budget check has passed. Any failure returns an
/// error and publishes no partial document.
pub fn build_document(
    bytes: &[u8],
    plan: &ImportPlan,
    mode: BuildMode,
    budget: BudgetTracker,
    cancel: &dyn Cancellation,
) -> Result<ImportedDocument, PmxError> {
    let loss = build_loss(plan);
    if mode == BuildMode::Strict && (!loss.fatal_entries.is_empty() || !loss.soft_entries.is_empty()) {
        return Err(PmxError::fatal(PmxErrorCode::StrictRejected, "strict mode rejects a document with missing or unsupported pieces"));
    }

    let mut reader = open_reader(bytes, &plan.header, budget, cancel)?;

    let vertex_count = reader.i32()?;
    let mut vertices = Vec::with_capacity(vertex_count as usize);
    for source in 0..vertex_count {
        let vertex = read_vertex(&mut reader, &plan.header, source as u32)?;
        vertices.push(vertex);
    }

    let face_count = reader.i32()?;
    let mut faces = Vec::with_capacity(face_count as usize);
    let mut degenerate_entries: Vec<LossEntry> = Vec::new();
    for source in 0..face_count {
        let corners = [
            reader.index(plan.header.vertex_index_size, false)? as u32,
            reader.index(plan.header.vertex_index_size, false)? as u32,
            reader.index(plan.header.vertex_index_size, false)? as u32,
        ];
        for &corner in &corners {
            if corner as i64 >= vertex_count as i64 {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "face corner vertex index exceeds the vertex table")
                    .at_segment("face")
                    .at_index(source as i64)
                    .with_context("vertex", corner.to_string()));
            }
        }
        let degenerate = corners[0] == corners[1] || corners[1] == corners[2] || corners[0] == corners[2];
        if degenerate {
            degenerate_entries.push(LossEntry {
                code: "pmx.face.degenerate".to_string(),
                message: "triangle repeats a corner; it is retained but reported as degenerate".to_string(),
                segment: Some("face".to_string()),
                resource_uri: None,
                soft: true,
            });
        }
        faces.push(FaceRecord { source_index: source as u32, corners, material: -1, degenerate });
    }

    let texture_count = reader.i32()?;
    let mut textures = Vec::with_capacity(texture_count as usize);
    for source in 0..texture_count {
        let stored = reader.string()?;
        let normalized = normalize_uri(&stored).map_err(|error| error.at_segment("texture"))?;
        let resource = plan.resources.get(source as usize);
        textures.push(TextureRecord {
            source_index: source as u32,
            stored_path: stored,
            normalized_uri: normalized,
            format: resource.map_or(ImageFormat::Unknown, |r| r.format),
            resolved: resource.is_some_and(|r| r.resolved),
            decode_state: resource.map_or(TextureDecodeState::Unresolved, |r| r.decode_state),
            pixels: resource.and_then(|r| r.pixels.clone()),
        });
    }

    let material_count = reader.i32()?;
    let mut materials = Vec::with_capacity(material_count as usize);
    let mut face_cursor: usize = 0;
    for source in 0..material_count {
        let material = read_material(&mut reader, &plan.header, source as u32, texture_count)?;
        let material_face_count = material.face_count.max(0) as usize;
        for face in faces.iter_mut().skip(face_cursor).take(material_face_count) {
            face.material = source as i64;
        }
        face_cursor += material_face_count;
        materials.push(material);
    }

    // Validate that face ranges cover every face.
    if face_cursor != faces.len() {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "material face ranges do not cover all faces").at_segment("material"));
    }

    // Retained sphere/toon references: the static stage keeps the source value
    // but does not evaluate the shading channel; every reference is recorded as
    // a soft loss instead of being silently dropped or hard-wired to a default.
    let mut retained_entries: Vec<LossEntry> = Vec::new();
    for material in &materials {
        if material.sphere_texture != -1 {
            let uri = textures.get(material.sphere_texture as usize).map(|t| t.normalized_uri.clone());
            retained_entries.push(LossEntry {
                code: "pmx.material.sphere-retained".to_string(),
                message: "sphere map reference retained; sphere reflection shading is not evaluated in the static stage".to_string(),
                segment: Some("material".to_string()),
                resource_uri: uri,
                soft: true,
            });
        }
        match material.toon_mode {
            ToonMode::Independent if material.toon_texture != -1 => {
                let uri = textures.get(material.toon_texture as usize).map(|t| t.normalized_uri.clone());
                retained_entries.push(LossEntry {
                    code: "pmx.material.toon-independent-retained".to_string(),
                    message: "independent toon texture reference retained; toon shading is not evaluated in the static stage".to_string(),
                    segment: Some("material".to_string()),
                    resource_uri: uri,
                    soft: true,
                });
            }
            ToonMode::Shared => {
                retained_entries.push(LossEntry {
                    code: "pmx.material.toon-shared-retained".to_string(),
                    message: format!(
                        "shared toon table entry {} retained; the bundled built-in toon palette is not loaded in this stage",
                        material.shared_toon
                    ),
                    segment: Some("material".to_string()),
                    resource_uri: None,
                    soft: true,
                });
            }
            ToonMode::Independent => {}
        }
    }

    let mapping = SourceMapping {
        vertices: (0..vertices.len() as u32).collect(),
        materials: materials.iter().map(|m| m.source_index).collect(),
        faces: faces.iter().map(|f| f.source_index).collect(),
        textures: textures.iter().map(|t| t.source_index).collect(),
    };

    let mut loss = loss;
    loss.soft_entries.extend(degenerate_entries);
    loss.soft_entries.extend(retained_entries);
    let complete = mode == BuildMode::Strict || loss.soft_entries.is_empty();
    let document = ImportedDocument {
        header: plan.header.clone(),
        info: plan.info.clone(),
        vertices,
        faces,
        materials,
        textures,
        mapping,
        losses: loss,
        complete,
    };
    Ok(document)
}

fn read_vertex(reader: &mut Reader, header: &PmxHeader, source: u32) -> Result<VertexRecord, PmxError> {
    let position = reader.vec3()?;
    let normal = reader.vec3()?;
    let uv = {
        let x = reader.f32()?;
        let y = reader.f32()?;
        [x, y]
    };
    let mut additional_uv = Vec::with_capacity(header.additional_uv_count as usize);
    for _ in 0..header.additional_uv_count {
        additional_uv.push(reader.vec4()?);
    }
    let deform_byte = reader.u8()?;
    let deform_type = crate::spec::DeformType::from_byte(deform_byte).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown deform type byte").at_segment("vertex").at_index(source as i64)
    })?;
    let mut deform = DeformRecord { deform_type, bones: Vec::new(), weights: Vec::new(), sdef_center: None, sdef_normal: None };
    match deform_type {
        crate::spec::DeformType::Bdef1 => {
            deform.bones.push(reader.index(header.bone_index_size, true)?);
        }
        crate::spec::DeformType::Bdef2 => {
            deform.bones.push(reader.index(header.bone_index_size, true)?);
            deform.bones.push(reader.index(header.bone_index_size, true)?);
            deform.weights.push(reader.f32()?);
        }
        crate::spec::DeformType::Bdef4 | crate::spec::DeformType::Qdef => {
            for _ in 0..4 {
                deform.bones.push(reader.index(header.bone_index_size, true)?);
            }
            for _ in 0..4 {
                deform.weights.push(reader.f32()?);
            }
        }
        crate::spec::DeformType::Sdef => {
            deform.bones.push(reader.index(header.bone_index_size, true)?);
            deform.bones.push(reader.index(header.bone_index_size, true)?);
            deform.weights.push(reader.f32()?);
            deform.sdef_center = Some(reader.vec3()?);
            deform.sdef_normal = Some(reader.vec3()?);
        }
    }
    let edge_weight = reader.f32()?;
    Ok(VertexRecord { source_index: source, position, normal, uv, additional_uv, deform, edge_weight })
}

fn read_material(
    reader: &mut Reader,
    header: &PmxHeader,
    source: u32,
    texture_count: i32,
) -> Result<MaterialRecord, PmxError> {
    let name_local = reader.string()?;
    let name_universal = reader.string()?;
    let diffuse = reader.vec4()?;
    let specular = reader.vec3()?;
    let specular_power = reader.f32()?;
    let ambient = reader.vec3()?;
    let flags = reader.u8()?;
    let edge_color = reader.vec4()?;
    let edge_size = reader.f32()?;
    let main_texture = reader.index(header.texture_index_size, true)?;
    let sphere_texture = reader.index(header.texture_index_size, true)?;
    let sphere_mode = SphereMode::from_byte(reader.u8()?).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown sphere mode byte").at_segment("material").at_index(source as i64)
    })?;
    let toon_mode = ToonMode::from_byte(reader.u8()?).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown toon mode byte").at_segment("material").at_index(source as i64)
    })?;
    let (toon_texture, shared_toon) = match toon_mode {
        ToonMode::Independent => (reader.index(header.texture_index_size, true)?, -1),
        ToonMode::Shared => (-1, reader.u8()? as i64),
    };
    let comment = reader.string()?;
    let face_count = reader.i32()?;

    for index in [main_texture, sphere_texture, toon_texture] {
        if index != -1 && index >= texture_count as i64 {
            return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "material texture index exceeds the texture table")
                .at_segment("material")
                .at_index(source as i64)
                .with_context("texture", index.to_string()));
        }
    }
    if toon_mode == ToonMode::Shared && !(0..=9).contains(&shared_toon) {
        return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "shared toon index is outside the built-in 0..=9 table")
            .at_segment("material")
            .at_index(source as i64)
            .with_context("shared_toon", shared_toon.to_string()));
    }

    Ok(MaterialRecord {
        source_index: source,
        name_local,
        name_universal,
        diffuse,
        specular,
        specular_power,
        ambient,
        flags,
        double_sided: (flags & MATERIAL_FLAG_DOUBLE_SIDE) != 0,
        edge_color,
        edge_size,
        main_texture,
        sphere_texture,
        sphere_mode,
        toon_mode,
        toon_texture,
        shared_toon,
        comment,
        face_count,
    })
}

/// Convenience one-shot: run all five stages over in-memory bytes.
///
/// The staged functions remain available individually; this entry ties them
/// together with a default budget and no cancellation. The document is
/// published only if every stage succeeds.
pub fn import_pmx(bytes: &[u8], resolver: &dyn ResourceResolver, mode: BuildMode) -> Result<ImportedDocument, PmxError> {
    let probe = probe(bytes)?;
    let budget = BudgetTracker::default();
    let manifest = build_manifest(bytes, &probe, budget, &NeverCancel)?;
    let plan = resolve_plan(&probe, &manifest, resolver, budget, &NeverCancel)?;
    build_document(bytes, &plan, mode, budget, &NeverCancel)
}
