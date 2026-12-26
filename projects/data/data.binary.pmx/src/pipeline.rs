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
use crate::morph::{MorphEntry, MorphRecord};
use crate::physics::{JointLimits, JointRecord, RigidBodyRecord, SoftBodyState, Spring};
use crate::resolve::{MemoryResolver, ResourceResolver, find_cycle, normalize_uri, resolve_disambiguated};
use crate::skeleton::{BoneRecord, BoneTail, IkLink, IkRecord, InheritRef};
use crate::spec::{
    BONE_FLAG0_INDEXED_TAIL, BONE_FLAG0_IS_IK, BONE_FLAG1_EXTERNAL_PARENT, BONE_FLAG1_FIXED_AXIS,
    BONE_FLAG1_INHERIT_ROTATION, BONE_FLAG1_INHERIT_TRANSLATION, BONE_FLAG1_LOCAL_COORD, FrameKind,
    JointType, MAGIC, MorphType, RigidFollowMode, RigidShape, SphereMode, TextEncoding, ToonMode,
    VERSION_2_0, VERSION_2_1, valid_index_size,
};
use crate::model::DisplayFrameRecord;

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


    let globals_count = reader.u8()?;
    if globals_count != 8 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "globals block count must be 8").at_offset(reader.position() - 1));
    }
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
    reader.skip(1)?; // globals block count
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
        globals_count,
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
    reader.skip(1)?; // globals block count
    reader.skip(8)?; // header globals: encoding, additional uv, six index sizes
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

    let face_count = read_triangle_count(&mut reader)?;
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
    for _ in 0..material_count {
        skip_material(&mut reader, &probe.header)?;
    }

    // Walk the retained source sections so the cursor advances over their bytes
    // without allocating scene records. The soft-body body (PMX 2.1) is not
    // decoded; only its count is read.
    let bone_count = reader.i32()?;
    if bone_count < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "negative bone count").at_offset(reader.position()));
    }
    for _ in 0..bone_count {
        skip_bone(&mut reader, &probe.header)?;
    }

    let morph_count = reader.i32()?;
    if morph_count < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "negative morph count").at_offset(reader.position()));
    }
    for _ in 0..morph_count {
        skip_morph(&mut reader, &probe.header)?;
    }

    let displayframe_count = reader.i32()?;
    if displayframe_count < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "negative display frame count").at_offset(reader.position()));
    }
    for _ in 0..displayframe_count {
        skip_displayframe(&mut reader, &probe.header)?;
    }

    let rigid_body_count = reader.i32()?;
    if rigid_body_count < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "negative rigid body count").at_offset(reader.position()));
    }
    for _ in 0..rigid_body_count {
        skip_rigid(&mut reader, &probe.header)?;
    }

    let joint_count = reader.i32()?;
    if joint_count < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "negative joint count").at_offset(reader.position()));
    }
    for _ in 0..joint_count {
        skip_joint(&mut reader, &probe.header)?;
    }

    let softbody_count = if probe.header.version >= VERSION_2_1 { reader.i32()? } else { 0 };

    let unevaluated = vec![
        UnevaluatedSection { name: "bone".into(), declared_count: bone_count as i64, reason: "skeleton records retained; rest basis, pose composition and IK solve are evaluated by the animation stage".into() },
        UnevaluatedSection { name: "morph".into(), declared_count: morph_count as i64, reason: "morph offsets retained; vertex blend is applied in the morph stage, bone/UV/material/flip/impulse kinds are retained as source data".into() },
        UnevaluatedSection { name: "rigid_body".into(), declared_count: rigid_body_count as i64, reason: "rigid bodies retained; physics simulation is not evaluated in this static stage".into() },
        UnevaluatedSection { name: "joint".into(), declared_count: joint_count as i64, reason: "joints retained; constraint simulation is not evaluated in this static stage".into() },
        UnevaluatedSection { name: "soft_body".into(), declared_count: softbody_count as i64, reason: "PMX 2.1 soft bodies are retained as source data and are not decoded or simulated here".into() },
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
            reader.skip(24)?; // SDEF R0 and R1
        }
    }
    reader.skip(4)?; // edge weight
    Ok(())
}

// Both the surface section and each material store index counts, not triangles.
fn read_triangle_count(reader: &mut Reader) -> Result<i32, PmxError> {
    let indices = reader.i32()?;
    if indices < 0 || indices % 3 != 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "surface index count is not a non-negative multiple of three").at_offset(reader.position()));
    }
    Ok(indices / 3)
}

fn skip_material(reader: &mut Reader, header: &PmxHeader) -> Result<(), PmxError> {
    skip_string(reader)?;
    skip_string(reader)?;
    reader.skip(16)?; // diffuse
    reader.skip(12)?; // specular
    reader.skip(4)?; // specular power
    reader.skip(12)?; // ambient
    reader.skip(1)?; // drawing flags
    reader.skip(16)?; // edge color
    reader.skip(4)?; // edge size
    reader.index(header.texture_index_size, true)?; // main texture
    reader.index(header.texture_index_size, true)?; // sphere texture
    reader.skip(1)?; // sphere mode
    let toon_mode = reader.u8()?;
    if toon_mode == 1 {
        reader.skip(1)?; // shared toon table entry
    } else {
        reader.index(header.texture_index_size, true)?; // independent toon texture
    }
    skip_string(reader)?; // comment
    read_triangle_count(reader)?;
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
                    match media_image::decode(bytes, DecodeLimits::pixel_budget((budget.limits().max_decoded_bytes / 4) as usize)) {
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

    let face_count = read_triangle_count(&mut reader)?;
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
        let material_face_count = material.face_count as usize / 3;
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

    // Retained skeleton, morph, display frame, rigid body and joint sections.
    let bone_count = reader.i32()?;
    let mut bones = Vec::with_capacity(bone_count.max(0) as usize);
    for source in 0..bone_count {
        bones.push(read_bone(&mut reader, &plan.header, source as u32)?);
    }
    crate::skeleton::validate_skeleton(&bones)?;

    let morph_count = reader.i32()?;
    let mut morphs = Vec::with_capacity(morph_count.max(0) as usize);
    for source in 0..morph_count {
        morphs.push(read_morph(&mut reader, &plan.header, source as u32)?);
    }
    crate::morph::validate_group_graph(&morphs)?;

    let displayframe_count = reader.i32()?;
    let mut display_frames = Vec::with_capacity(displayframe_count.max(0) as usize);
    for source in 0..displayframe_count {
        display_frames.push(read_displayframe(&mut reader, &plan.header, source as u32, bones.len(), morphs.len())?);
    }

    let rigid_count = reader.i32()?;
    let mut rigid_bodies = Vec::with_capacity(rigid_count.max(0) as usize);
    for source in 0..rigid_count {
        rigid_bodies.push(read_rigid(&mut reader, &plan.header, source as u32)?);
    }

    let joint_count = reader.i32()?;
    let mut joints = Vec::with_capacity(joint_count.max(0) as usize);
    for source in 0..joint_count {
        joints.push(read_joint(&mut reader, &plan.header, source as u32)?);
    }
    crate::physics::validate_physics(&rigid_bodies, &joints, bones.len())?;

    // The PMX 2.1 soft-body body follows; it is not decoded here. Only its
    // count is consumed so the staged cursor stays consistent, and the section
    // is reported as retained-but-unevaluated rather than simulated.
    let softbody_count = if plan.header.version >= VERSION_2_1 { reader.i32()? } else { 0 };
    let soft_body_state = if softbody_count > 0 {
        SoftBodyState::RetainedUnevaluated
    } else {
        SoftBodyState::NotPresent
    };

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

    // SDEF and QDEF bindings are retained with their raw data; the static stage
    // never substitutes a linear blend for them.
    for vertex in &vertices {
        match vertex.deform.deform_type {
            crate::spec::DeformType::Sdef => retained_entries.push(LossEntry {
                code: "pmx.skinning.sdef-retained".to_string(),
                message: "SDEF spherical deformation retained as source data; no linear blend is substituted in this stage".to_string(),
                segment: Some("vertex".to_string()),
                resource_uri: None,
                soft: true,
            }),
            crate::spec::DeformType::Qdef => retained_entries.push(LossEntry {
                code: "pmx.skinning.qdef-retained".to_string(),
                message: "QDEF dual-quaternion deformation retained as source data; no linear blend is substituted in this stage".to_string(),
                segment: Some("vertex".to_string()),
                resource_uri: None,
                soft: true,
            }),
            _ => {}
        }
    }

    if softbody_count > 0 {
        retained_entries.push(LossEntry {
            code: "pmx.softbody.retained".to_string(),
            message: format!("{} PMX 2.1 soft body record(s) retained as source data; they are not decoded or simulated here", softbody_count),
            segment: Some("soft_body".to_string()),
            resource_uri: None,
            soft: true,
        });
    }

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
        bones,
        morphs,
        display_frames,
        rigid_bodies,
        joints,
        soft_body_count: softbody_count,
        soft_body_state,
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
    let mut deform = DeformRecord { deform_type, bones: Vec::new(), weights: Vec::new(), sdef_center: None, sdef_normal: None, sdef_r1: None };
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
            deform.sdef_r1 = Some(reader.vec3()?);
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
    let face_count = read_triangle_count(reader)? * 3;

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

fn skip_string(reader: &mut Reader) -> Result<(), PmxError> {
    let length = reader.i32()?;
    if length < 0 {
        return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "string length is negative").at_offset(reader.position()));
    }
    reader.skip(length as usize)
}

// ---------- retained skeleton section ----------

fn read_bone(reader: &mut Reader, header: &PmxHeader, source: u32) -> Result<BoneRecord, PmxError> {
    let name_local = reader.string()?;
    let name_universal = reader.string()?;
    let position = reader.vec3()?;
    let parent = reader.index(header.bone_index_size, true)?;
    let layer = reader.i32()?;
    let flag0 = reader.u8()?;
    let flag1 = reader.u8()?;
    let flags = [flag0, flag1];

    let tail = if (flag0 & BONE_FLAG0_INDEXED_TAIL) != 0 {
        BoneTail::Indexed(reader.index(header.bone_index_size, true)?)
    } else {
        BoneTail::Offset(reader.vec3()?)
    };

    let inherit = if (flag1 & BONE_FLAG1_INHERIT_ROTATION) != 0 || (flag1 & BONE_FLAG1_INHERIT_TRANSLATION) != 0 {
        Some(InheritRef { parent: reader.index(header.bone_index_size, true)?, factor: reader.f32()? })
    } else {
        None
    };

    let fixed_axis = if (flag1 & BONE_FLAG1_FIXED_AXIS) != 0 { Some(reader.vec3()?) } else { None };
    let local_coord = if (flag1 & BONE_FLAG1_LOCAL_COORD) != 0 {
        Some((reader.vec3()?, reader.vec3()?))
    } else {
        None
    };
    let external_parent = if (flag1 & BONE_FLAG1_EXTERNAL_PARENT) != 0 {
        Some(i64::from(reader.i32()?))
    } else {
        None
    };

    let ik = if (flag0 & BONE_FLAG0_IS_IK) != 0 {
        let target = reader.index(header.bone_index_size, true)?;
        let iterations = reader.i32()?;
        let angle_limit = reader.f32()?;
        let link_count = reader.i32()?;
        let mut links = Vec::with_capacity(link_count.max(0) as usize);
        for _ in 0..link_count {
            let bone = reader.index(header.bone_index_size, true)?;
            let has_limit = reader.u8()? != 0;
            let (limit_min, limit_max) = if has_limit {
                (reader.vec3()?, reader.vec3()?)
            } else {
                ([0.0f32; 3], [0.0f32; 3])
            };
            links.push(IkLink { bone, has_limit, limit_min, limit_max });
        }
        Some(IkRecord { target, iterations, angle_limit, links })
    } else {
        None
    };

    Ok(BoneRecord {
        source_index: source,
        name_local,
        name_universal,
        position,
        parent,
        layer,
        flags,
        tail,
        inherit,
        fixed_axis,
        local_coord,
        external_parent,
        ik,
    })
}

fn skip_bone(reader: &mut Reader, header: &PmxHeader) -> Result<(), PmxError> {
    skip_string(reader)?;
    skip_string(reader)?;
    reader.skip(12)?; // position
    reader.index(header.bone_index_size, true)?; // parent
    reader.skip(4)?; // layer
    let flag0 = reader.u8()?;
    let flag1 = reader.u8()?;
    if (flag0 & BONE_FLAG0_INDEXED_TAIL) != 0 {
        reader.index(header.bone_index_size, true)?;
    } else {
        reader.skip(12)?;
    }
    if (flag1 & BONE_FLAG1_INHERIT_ROTATION) != 0 || (flag1 & BONE_FLAG1_INHERIT_TRANSLATION) != 0 {
        reader.index(header.bone_index_size, true)?;
        reader.skip(4)?; // factor
    }
    if (flag1 & BONE_FLAG1_FIXED_AXIS) != 0 {
        reader.skip(12)?;
    }
    if (flag1 & BONE_FLAG1_LOCAL_COORD) != 0 {
        reader.skip(12)?;
        reader.skip(12)?;
    }
    if (flag1 & BONE_FLAG1_EXTERNAL_PARENT) != 0 {
        reader.skip(4)?;
    }
    if (flag0 & BONE_FLAG0_IS_IK) != 0 {
        reader.index(header.bone_index_size, true)?; // target
        reader.skip(4)?; // iterations
        reader.skip(4)?; // angle limit
        let link_count = reader.i32()?;
        for _ in 0..link_count {
            reader.index(header.bone_index_size, true)?;
            let has_limit = reader.u8()? != 0;
            if has_limit {
                reader.skip(12)?;
                reader.skip(12)?;
            }
        }
    }
    Ok(())
}

// ---------- retained morph section ----------

fn read_morph(reader: &mut Reader, header: &PmxHeader, source: u32) -> Result<MorphRecord, PmxError> {
    let name_local = reader.string()?;
    let name_universal = reader.string()?;
    let panel = reader.u8()?;
    let kind_byte = reader.u8()?;
    let kind = MorphType::from_byte(kind_byte).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown morph type byte").at_segment("morph").at_index(source as i64)
    })?;
    let offset_count = reader.i32()?;
    let mut entries = Vec::with_capacity(offset_count.max(0) as usize);
    for _ in 0..offset_count {
        let entry = match kind {
            MorphType::Group | MorphType::Flip => MorphEntry::Group {
                child: reader.index(header.morph_index_size, true)?,
                influence: reader.f32()?,
            },
            MorphType::Vertex => MorphEntry::Vertex {
                vertex: reader.index(header.vertex_index_size, false)?,
                offset: reader.vec3()?,
            },
            MorphType::Bone => MorphEntry::Bone {
                bone: reader.index(header.bone_index_size, true)?,
                translation: reader.vec3()?,
                rotation: reader.vec4()?,
            },
            MorphType::Uv0 | MorphType::Uv1 | MorphType::Uv2 | MorphType::Uv3 | MorphType::Uv4 => MorphEntry::Uv {
                vertex: reader.index(header.vertex_index_size, false)?,
                data: reader.vec4()?,
            },
            MorphType::Material => {
                let material = reader.index(header.material_index_size, true)?;
                let mix = reader.u8()?;
                let diffuse = reader.vec4()?;
                let specular = reader.vec3()?;
                let specularity = reader.f32()?;
                let ambient = reader.vec3()?;
                let edge_color = reader.vec4()?;
                let edge_size = reader.f32()?;
                let texture_tint = reader.vec4()?;
                let env_tint = reader.vec4()?;
                let toon_tint = reader.vec4()?;
                MorphEntry::Material(crate::morph::MaterialMorphEntry {
                    material,
                    mix,
                    diffuse,
                    specular,
                    specularity,
                    ambient,
                    edge_color,
                    edge_size,
                    texture_tint,
                    env_tint,
                    toon_tint,
                })
            }
            MorphType::Impulse => MorphEntry::Impulse {
                rigid: reader.index(header.rigid_body_index_size, true)?,
                local: f32::from(reader.u8()?),
                velocity: reader.vec3()?,
                torque: reader.vec3()?,
            },
        };
        entries.push(entry);
    }
    Ok(MorphRecord { source_index: source, name_local, name_universal, panel, kind, entries })
}

fn skip_morph(reader: &mut Reader, header: &PmxHeader) -> Result<(), PmxError> {
    skip_string(reader)?;
    skip_string(reader)?;
    let panel = reader.u8()?;
    let kind_byte = reader.u8()?;
    let _ = panel;
    let kind = MorphType::from_byte(kind_byte).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown morph type byte").at_segment("morph")
    })?;
    let offset_count = reader.i32()?;
    for _ in 0..offset_count {
        match kind {
            MorphType::Group | MorphType::Flip => {
                reader.index(header.morph_index_size, true)?;
                reader.skip(4)?;
            }
            MorphType::Vertex => {
                reader.index(header.vertex_index_size, false)?;
                reader.skip(12)?;
            }
            MorphType::Bone => {
                reader.index(header.bone_index_size, true)?;
                reader.skip(12)?;
                reader.skip(16)?;
            }
            MorphType::Uv0 | MorphType::Uv1 | MorphType::Uv2 | MorphType::Uv3 | MorphType::Uv4 => {
                reader.index(header.vertex_index_size, false)?;
                reader.skip(16)?;
            }
            MorphType::Material => {
                reader.index(header.material_index_size, true)?;
                reader.skip(1)?; // mix
                reader.skip(16)?; // diffuse
                reader.skip(12)?; // specular
                reader.skip(4)?; // specularity
                reader.skip(12)?; // ambient
                reader.skip(16)?; // edge color
                reader.skip(4)?; // edge size
                reader.skip(16)?; // texture tint
                reader.skip(16)?; // env tint
                reader.skip(16)?; // toon tint
            }
            MorphType::Impulse => {
                reader.index(header.rigid_body_index_size, true)?;
                reader.skip(1)?; // local
                reader.skip(12)?; // velocity
                reader.skip(12)?; // torque
            }
        }
    }
    Ok(())
}

// ---------- retained display frame section ----------

fn read_displayframe(
    reader: &mut Reader,
    header: &PmxHeader,
    source: u32,
    bone_count: usize,
    morph_count: usize,
) -> Result<DisplayFrameRecord, PmxError> {
    let name_local = reader.string()?;
    let name_universal = reader.string()?;
    let special = reader.u8()?;
    let frame_count = reader.i32()?;
    let mut entries = Vec::with_capacity(frame_count.max(0) as usize);
    for _ in 0..frame_count {
        let kind_byte = reader.u8()?;
        let kind = FrameKind::from_byte(kind_byte).ok_or_else(|| {
            PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown display frame type byte")
                .at_segment("display_frame")
                .at_index(source as i64)
        })?;
        let index = match kind {
            FrameKind::Bone => reader.index(header.bone_index_size, true)?,
            FrameKind::Morph => reader.index(header.morph_index_size, true)?,
        };
        let in_range = match kind {
            FrameKind::Bone => index >= 0 && (index as usize) < bone_count,
            FrameKind::Morph => index >= 0 && (index as usize) < morph_count,
        };
        if !in_range {
            return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "display frame entry references a record outside its table")
                .at_segment("display_frame")
                .at_index(source as i64)
                .with_context("index", index.to_string()));
        }
        entries.push(crate::model::FrameEntry { kind, index });
    }
    Ok(DisplayFrameRecord { source_index: source, name_local, name_universal, special, entries })
}

fn skip_displayframe(reader: &mut Reader, header: &PmxHeader) -> Result<(), PmxError> {
    skip_string(reader)?;
    skip_string(reader)?;
    reader.skip(1)?; // special
    let frame_count = reader.i32()?;
    for _ in 0..frame_count {
        let kind_byte = reader.u8()?;
        let kind = FrameKind::from_byte(kind_byte).ok_or_else(|| {
            PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown display frame type byte").at_segment("display_frame")
        })?;
        match kind {
            FrameKind::Bone => reader.index(header.bone_index_size, true)?,
            FrameKind::Morph => reader.index(header.morph_index_size, true)?,
        };
    }
    Ok(())
}

// ---------- retained rigid body section ----------

fn read_rigid(reader: &mut Reader, header: &PmxHeader, source: u32) -> Result<RigidBodyRecord, PmxError> {
    let name_local = reader.string()?;
    let name_universal = reader.string()?;
    let bone = reader.index(header.bone_index_size, true)?;
    let collision_group = reader.u8()?;
    let collision_mask = reader.u16()?;
    let shape_byte = reader.u8()?;
    let shape = RigidShape::from_byte(shape_byte).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown rigid body shape byte").at_segment("rigid_body").at_index(source as i64)
    })?;
    let size = reader.vec3()?;
    let position = reader.vec3()?;
    let rotation = reader.vec3()?;
    let mass = reader.f32()?;
    let move_attenuation = reader.f32()?;
    let rotation_damping = reader.f32()?;
    let repulsion = reader.f32()?;
    let friction = reader.f32()?;
    let follow_byte = reader.u8()?;
    let follow = RigidFollowMode::from_byte(follow_byte).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown rigid body follow mode byte").at_segment("rigid_body").at_index(source as i64)
    })?;
    Ok(RigidBodyRecord {
        source_index: source,
        name_local,
        name_universal,
        bone,
        collision_group,
        collision_mask,
        shape,
        size,
        position,
        rotation,
        mass,
        move_attenuation,
        rotation_damping,
        repulsion,
        friction,
        follow,
    })
}

fn skip_rigid(reader: &mut Reader, header: &PmxHeader) -> Result<(), PmxError> {
    skip_string(reader)?;
    skip_string(reader)?;
    reader.index(header.bone_index_size, true)?; // bone
    reader.skip(1)?; // group
    reader.skip(2)?; // mask
    reader.skip(1)?; // shape
    reader.skip(12)?; // size
    reader.skip(12)?; // position
    reader.skip(12)?; // rotation
    reader.skip(4)?; // mass
    reader.skip(4)?; // move attenuation
    reader.skip(4)?; // rotation damping
    reader.skip(4)?; // repulsion
    reader.skip(4)?; // friction
    reader.skip(1)?; // follow mode
    Ok(())
}

// ---------- retained joint section ----------

fn read_joint(reader: &mut Reader, header: &PmxHeader, source: u32) -> Result<JointRecord, PmxError> {
    let name_local = reader.string()?;
    let name_universal = reader.string()?;
    let joint_type_byte = reader.u8()?;
    let joint_type = JointType::from_byte(joint_type_byte).ok_or_else(|| {
        PmxError::fatal(PmxErrorCode::MalformedSegment, "unknown joint type byte").at_segment("joint").at_index(source as i64)
    })?;
    let rigid_a = reader.index(header.rigid_body_index_size, true)?;
    let rigid_b = reader.index(header.rigid_body_index_size, true)?;
    let position = reader.vec3()?;
    let rotation = reader.vec3()?;
    let translate_low = reader.vec3()?;
    let translate_high = reader.vec3()?;
    let rotate_low = reader.vec3()?;
    let rotate_high = reader.vec3()?;
    let spring_translate = reader.vec3()?;
    let spring_rotate = reader.vec3()?;
    Ok(JointRecord {
        source_index: source,
        name_local,
        name_universal,
        joint_type,
        rigid_a,
        rigid_b,
        position,
        rotation,
        limits: JointLimits { translate_low, translate_high, rotate_low, rotate_high },
        spring: Spring { translate: spring_translate, rotate: spring_rotate },
    })
}

fn skip_joint(reader: &mut Reader, header: &PmxHeader) -> Result<(), PmxError> {
    skip_string(reader)?;
    skip_string(reader)?;
    reader.skip(1)?; // type
    reader.index(header.rigid_body_index_size, true)?;
    reader.index(header.rigid_body_index_size, true)?;
    reader.skip(12)?; // position
    reader.skip(12)?; // rotation
    reader.skip(12)?; // translate low
    reader.skip(12)?; // translate high
    reader.skip(12)?; // rotate low
    reader.skip(12)?; // rotate high
    reader.skip(12)?; // spring translate
    reader.skip(12)?; // spring rotate
    Ok(())
}

/// Convenience one-shot: run all five stages over in-memory bytes.
///
/// The staged functions remain available individually; this entry ties them
/// together with a default budget and no cancellation. The document is
/// published only if every stage succeeds.
pub fn import_pmx(bytes: &[u8], resolver: &dyn ResourceResolver, mode: BuildMode) -> Result<ImportedDocument, PmxError> {
    let probe = probe(bytes)?;
    // Bound the complete texture set separately from the binary record stream.
    let budget = BudgetTracker::new(data_binary_core::Budget {
        max_decoded_bytes: 512 * 1024 * 1024,
        ..Default::default()
    });
    let manifest = build_manifest(bytes, &probe, budget, &NeverCancel)?;
    let plan = resolve_plan(&probe, &manifest, resolver, budget, &NeverCancel)?;
    build_document(bytes, &plan, mode, budget, &NeverCancel)
}
