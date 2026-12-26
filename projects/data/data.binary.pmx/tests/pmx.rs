//! Regression tests for the PMX static reader.
//!
//! Every PMX below is synthesized in memory as tiny numeric bytes. No reference
//! model, real texture or external process is read or required.

use std::collections::BTreeMap;

use data_binary_core::{Budget, BudgetTracker};
use data_binary_pmx::*;

// ---------- in-memory PMX writer ----------

#[derive(Clone, Copy)]
struct MatSpec {
    diffuse: [f32; 4],
    flags: u8,
    main_texture: i64,
    sphere_texture: i64,
    sphere_mode: u8,
    toon_mode: u8,
    toon_texture: i64,
    shared_toon: i64,
    face_count: i32,
}

struct PmxBuilder {
    version: f32,
    encoding: u8,
    add_uv: u8,
    vi: u8,
    ti: u8,
    bi: u8,
    names: [String; 4],
    vertices: Vec<VertexSpec>,
    faces: Vec<[u32; 3]>,
    textures: Vec<String>,
    materials: Vec<MatSpec>,
    bones: i32,
    morphs: i32,
    rigid: i32,
    deform_byte: u8,
}

#[derive(Clone)]
struct VertexSpec {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    add_uv: Vec<[f32; 4]>,
    bone: i64,
}

impl PmxBuilder {
    fn new() -> Self {
        Self {
            version: 2.0,
            encoding: 1,
            add_uv: 0,
            vi: 4,
            ti: 4,
            bi: 4,
            names: ["name".into(), "universal".into(), "comment-l".into(), "comment-u".into()],
            vertices: vec![
                VertexSpec { position: [0.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0], uv: [0.0, 0.0], add_uv: Vec::new(), bone: -1 },
                VertexSpec { position: [1.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0], uv: [1.0, 0.0], add_uv: Vec::new(), bone: -1 },
                VertexSpec { position: [0.0, 1.0, 0.0], normal: [0.0, 0.0, 1.0], uv: [0.0, 1.0], add_uv: Vec::new(), bone: -1 },
            ],
            faces: vec![[0, 1, 2]],
            textures: vec!["tex/a.png".into()],
            materials: vec![MatSpec {
                diffuse: [0.2, 0.3, 0.4, 1.0],
                flags: 0,
                main_texture: 0,
                sphere_texture: -1,
                sphere_mode: 0,
                toon_mode: 0,
                toon_texture: -1,
                shared_toon: -1,
                face_count: 1,
            }],
            bones: 0,
            morphs: 0,
            rigid: 0,
            deform_byte: 0,
        }
    }

    fn encode(self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"PMX ");
        buf.extend_from_slice(&self.version.to_le_bytes());
        buf.push(8); // globals block count
        buf.push(self.encoding);
        buf.push(self.add_uv);
        buf.extend_from_slice(&[self.vi, self.ti, self.ti, self.bi, self.ti, self.ti]);
        for name in &self.names {
            put_string(&mut buf, self.encoding, name);
        }

        // Vertices
        buf.extend_from_slice(&(self.vertices.len() as i32).to_le_bytes());
        for vertex in &self.vertices {
            for component in vertex.position {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            for component in vertex.normal {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            for component in vertex.uv {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            for channel in &vertex.add_uv {
                for component in *channel {
                    buf.extend_from_slice(&component.to_le_bytes());
                }
            }
            buf.push(self.deform_byte); // deform type
            put_index(&mut buf, self.bi, true, vertex.bone);
            buf.extend_from_slice(&0.5f32.to_le_bytes()); // edge weight
        }

        // Faces
        buf.extend_from_slice(&(self.faces.len() as i32 * 3).to_le_bytes());
        for face in &self.faces {
            for &corner in face {
                put_index(&mut buf, self.vi, false, corner as i64);
            }
        }

        // Textures
        buf.extend_from_slice(&(self.textures.len() as i32).to_le_bytes());
        for texture in &self.textures {
            put_string(&mut buf, self.encoding, texture);
        }

        // Materials (PMX 2.0 record order):
        // names, diffuse, specular + power, ambient, flags, edge color/size,
        // main texture, sphere texture, sphere mode, toon mode, toon value,
        // comment, face count.
        buf.extend_from_slice(&(self.materials.len() as i32).to_le_bytes());
        for material in &self.materials {
            put_string(&mut buf, self.encoding, "mat-l");
            put_string(&mut buf, self.encoding, "mat-u");
            for component in material.diffuse {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            for component in [0.1f32, 0.1, 0.1] {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            buf.extend_from_slice(&1.0f32.to_le_bytes()); // specular power
            for component in [0.05f32, 0.05, 0.05] {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            buf.push(material.flags); // drawing flags
            for component in [0.0f32, 0.0, 0.0, 1.0] {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            buf.extend_from_slice(&0.02f32.to_le_bytes()); // edge size
            put_index(&mut buf, self.ti, true, material.main_texture);
            put_index(&mut buf, self.ti, true, material.sphere_texture);
            buf.push(material.sphere_mode);
            buf.push(material.toon_mode);
            if material.toon_mode == 1 {
                buf.push(material.shared_toon as u8);
            } else {
                put_index(&mut buf, self.ti, true, material.toon_texture);
            }
            put_string(&mut buf, self.encoding, "mat-comment");
            buf.extend_from_slice(&(material.face_count * 3).to_le_bytes());
        }

        // Retained section counts in PMX source order: bones, morphs, display
        // frames, rigid bodies, joints, soft bodies (2.1). Fixtures carry zero
        // records for the frame/joint/softbody sections.
        buf.extend_from_slice(&self.bones.to_le_bytes());
        buf.extend_from_slice(&self.morphs.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes()); // display frames
        buf.extend_from_slice(&self.rigid.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes()); // joints
        buf.extend_from_slice(&0i32.to_le_bytes()); // soft bodies

        buf
    }
}

fn put_string(buf: &mut Vec<u8>, encoding: u8, text: &str) {
    let bytes: Vec<u8> = if encoding == 1 {
        text.as_bytes().to_vec()
    } else {
        let mut units = Vec::new();
        for code in text.encode_utf16() {
            units.extend_from_slice(&code.to_le_bytes());
        }
        units
    };
    buf.extend_from_slice(&(bytes.len() as i32).to_le_bytes());
    buf.extend_from_slice(&bytes);
}

fn put_index(buf: &mut Vec<u8>, size: u8, signed: bool, value: i64) {
    match (size, signed) {
        (1, false) => buf.push(value as u8),
        (1, true) => buf.push(value as i8 as u8),
        (2, false) => buf.extend_from_slice(&(value as u16).to_le_bytes()),
        (2, true) => buf.extend_from_slice(&(value as i16).to_le_bytes()),
        (4, false) => buf.extend_from_slice(&(value as u32).to_le_bytes()),
        (4, true) => buf.extend_from_slice(&(value as i32).to_le_bytes()),
        // The probe rejects an invalid size before the index bytes matter;
        // write four placeholder bytes so the malformed header can be built.
        _ => buf.extend_from_slice(&[0u8; 4]),
    }
}

fn png_stub() -> Vec<u8> {
    data_binary_png::encode_png(1, 1, &[10, 20, 30, 255]).expect("tiny 1x1 PNG")
}

/// A PNG-signature blob whose payload is truncated, so the shared decoder
/// fails instead of producing pixels.
fn bad_png() -> Vec<u8> {
    let mut bytes = png_stub();
    bytes.truncate(12);
    bytes.extend_from_slice(&[0x00; 12]);
    bytes
}

fn resolver_with(textures: Vec<(&str, Vec<u8>)>) -> MemoryResolver {
    let mut map = BTreeMap::new();
    for (path, bytes) in textures {
        map.insert(path.to_string(), bytes);
    }
    MemoryResolver::from_map(map).expect("resolver builds")
}

// ---------- tests ----------

#[test]
fn happy_path_imports_one_vertex_one_face_one_material() {
    let bytes = PmxBuilder::new().encode();
    let resolver = resolver_with(vec![("tex/a.png", png_stub())]);
    let doc = import_pmx(&bytes, &resolver, BuildMode::SoftPreview).expect("imports");

    assert_eq!(doc.vertices.len(), 3);
    assert_eq!(doc.faces.len(), 1);
    assert_eq!(doc.materials.len(), 1);
    assert_eq!(doc.textures.len(), 1);
    assert_eq!(doc.mapping.vertices, vec![0u32, 1, 2]);
    assert_eq!(doc.mapping.materials, vec![0u32]);
    assert_eq!(doc.mapping.faces, vec![0u32]);
    assert_eq!(doc.mapping.textures, vec![0u32]);
    assert!((doc.materials[0].diffuse[0] - 0.2).abs() < 1e-6);
    assert!(doc.complete);
    assert_eq!(doc.header.version, 2.0);
}

#[test]
fn material_flag_double_side_is_retained_from_the_byte() {
    let mut builder = PmxBuilder::new();
    builder.materials = vec![MatSpec {
        diffuse: [0.2; 4],
        flags: MATERIAL_FLAG_DOUBLE_SIDE,
        main_texture: 0,
        sphere_texture: -1,
        sphere_mode: 0,
        toon_mode: 0,
        toon_texture: -1,
        shared_toon: -1,
        face_count: 1,
    }];
    let bytes = builder.encode();
    let doc = import_pmx(&bytes, &resolver_with(vec![("tex/a.png", png_stub())]), BuildMode::SoftPreview).expect("imports");
    let material = &doc.materials[0];
    assert!(material.double_sided);
    assert_eq!(material.flags, MATERIAL_FLAG_DOUBLE_SIDE);
    assert_eq!(material.main_texture, 0);
    assert_eq!(material.sphere_texture, -1);
    assert_eq!(material.comment, "mat-comment");
}

#[test]
fn utf16le_names_decode() {
    let mut builder = PmxBuilder::new();
    builder.encoding = 0;
    builder.names[0] = "キャラクター".into();
    let bytes = builder.encode();
    let probe = probe(&bytes).expect("probe");
    assert_eq!(probe.info.name_local, "キャラクター");
    assert_eq!(probe.header.encoding, TextEncoding::Utf16Le);
}

#[test]
fn index_sizes_one_two_four_all_resolve() {
    for size in [1u8, 2, 4] {
        let mut builder = PmxBuilder::new();
        builder.vi = size;
        builder.ti = size;
        builder.bi = size;
        let bytes = builder.encode();
        let resolver = resolver_with(vec![("tex/a.png", png_stub())]);
        let doc = import_pmx(&bytes, &resolver, BuildMode::SoftPreview).expect("size {size} imports");
        assert_eq!(doc.faces[0].corners, [0, 1, 2]);
    }
}

#[test]
fn additional_uv_channels_are_preserved() {
    let mut builder = PmxBuilder::new();
    builder.add_uv = 1;
    builder.vertices = vec![VertexSpec {
        position: [1.0, 2.0, 3.0],
        normal: [0.0, 1.0, 0.0],
        uv: [0.25, 0.75],
        add_uv: vec![[1.0, 2.0, 3.0, 4.0]],
        bone: -1,
    }];
    builder.faces = vec![[0, 0, 0]];
    let bytes = builder.encode();
    let resolver = resolver_with(vec![("tex/a.png", png_stub())]);
    let doc = import_pmx(&bytes, &resolver, BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc.vertices[0].additional_uv, vec![[1.0, 2.0, 3.0, 4.0]]);
}

#[test]
fn wrong_magic_is_refused() {
    let error = probe(b"NOTPMX bytes").expect_err("foreign magic");
    assert_eq!(error.code, PmxErrorCode::MagicMismatch);
}

#[test]
fn unsupported_version_is_refused() {
    let mut builder = PmxBuilder::new();
    builder.version = 1.0;
    let error = probe(&builder.encode()).expect_err("version 1");
    assert_eq!(error.code, PmxErrorCode::UnsupportedVersion);
}

#[test]
fn version_2_1_is_recognized_as_partial() {
    let mut builder = PmxBuilder::new();
    builder.version = 2.1;
    let probe = probe(&builder.encode()).expect("2.1 probes");
    assert!(probe.header.version_partial);
}

#[test]
fn truncated_inputs_fail_without_publishing() {
    let full = PmxBuilder::new().encode();
    // The header alone is incomplete and must not yield a document.
    assert!(import_pmx(&full[..4], &resolver_with(vec![]), BuildMode::SoftPreview).is_err());
    // A prefix cut inside the body fails before anything is published.
    let mid = full.len() / 2;
    assert!(import_pmx(&full[..mid], &resolver_with(vec![]), BuildMode::SoftPreview).is_err(), "mid truncation must fail");
    // The complete body parses in soft preview.
    assert!(import_pmx(&full, &resolver_with(vec![]), BuildMode::SoftPreview).is_ok());
}

#[test]
fn face_index_out_of_range_is_rejected() {
    let mut builder = PmxBuilder::new();
    builder.faces = vec![[5, 0, 0]];
    let error = import_pmx(&builder.encode(), &resolver_with(vec![]), BuildMode::SoftPreview)
        .expect_err("vertex index out of range");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
    assert_eq!(error.segment.as_deref(), Some("face"));
}

#[test]
fn material_texture_index_out_of_range_is_rejected() {
    let mut builder = PmxBuilder::new();
    builder.materials = vec![MatSpec {
        diffuse: [0.2; 4],
        flags: 0,
        main_texture: 5,
        sphere_texture: -1,
        sphere_mode: 0,
        toon_mode: 0,
        toon_texture: -1,
        shared_toon: -1,
        face_count: 1,
    }];
    let error = import_pmx(&builder.encode(), &resolver_with(vec![]), BuildMode::SoftPreview)
        .expect_err("texture index out of range");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
    assert_eq!(error.segment.as_deref(), Some("material"));
}

#[test]
fn budget_exceeded_is_a_fatal_zero_write() {
    let bytes = PmxBuilder::new().encode();
    let probe = probe(&bytes).expect("probe");
    let tight = BudgetTracker::new(Budget { max_read_bytes: 0, ..Budget::default() });
    let result = build_manifest(&bytes, &probe, tight, &NeverCancel);
    let error = result.expect_err("budget");
    assert_eq!(error.code, PmxErrorCode::BudgetExceeded);
}

#[test]
fn cycle_detection_flags_a_loop_but_accepts_acyclic_graph() {
    let nodes = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let edges = vec![(0usize, 1), (1, 2), (2, 0)];
    assert!(find_cycle(&nodes, &edges).is_err());
    let acyclic = vec![(0usize, 1), (1, 2)];
    assert!(find_cycle(&nodes, &acyclic).is_ok());
}

#[test]
fn cancelled_import_returns_before_publishing() {
    let bytes = PmxBuilder::new().encode();
    let probe = probe(&bytes).expect("probe");
    let manifest = build_manifest(&bytes, &probe, BudgetTracker::default(), &NeverCancel).expect("manifest");
    let cancelled = FnCancel(|| true);
    let result = resolve_plan(&probe, &manifest, &resolver_with(vec![]), BudgetTracker::default(), &cancelled);
    let error = result.expect_err("cancelled");
    assert_eq!(error.code, PmxErrorCode::Cancelled);
}

#[test]
fn ambiguous_basename_is_not_guessed() {
    let resolver = resolver_with(vec![("dir1/a.png", png_stub()), ("dir2/a.png", png_stub())]);
    let resolved = resolve_disambiguated(&resolver, "a.png");
    let error = resolved.expect_err("ambiguous");
    assert_eq!(error.code, PmxErrorCode::AmbiguousResource);
}

#[test]
fn full_path_resolves_among_same_basename_entries_and_keeps_unicode() {
    let resolver = resolver_with(vec![
        ("dir1/a.png", vec![1u8; 4]),
        ("dir2/a.png", vec![2u8; 4]),
        ("テクスチャ/森.png", png_stub()),
    ]);
    let hit = resolve_disambiguated(&resolver, "dir2/a.png").expect("ok").expect("present");
    assert_eq!(hit.to_vec(), vec![2u8; 4]);
    let normalized = normalize_uri("dir2\\a.png").expect("backslash normalizes");
    assert_eq!(normalized, "dir2/a.png");
    let unicode = normalize_uri("テクスチャ/森.png").expect("unicode preserved");
    assert_eq!(unicode, "テクスチャ/森.png");
}

#[test]
fn content_signatures_are_recognized() {
    assert_eq!(detect(&png_stub()), ImageFormat::Png);
    assert_eq!(detect(&[0xFF, 0xD8, 0xFF, 0x00]), ImageFormat::Jpeg);
    assert_eq!(detect(b"BM"), ImageFormat::Bmp);
    assert_eq!(detect(&[0x00, 0x01, 0x02]), ImageFormat::Unknown);
    assert_eq!(with_extension_hint(ImageFormat::Unknown, "tga"), ImageFormat::Tga);
}

#[test]
fn unresolved_but_known_container_is_reported_as_unsupported_format() {
    let mut builder = PmxBuilder::new();
    builder.textures = vec!["tex/bmp.bmp".into()];
    let bytes = builder.encode();
    let resolver = resolver_with(vec![("tex/bmp.bmp", b"BMpayload".to_vec())]);
    let doc = import_pmx(&bytes, &resolver, BuildMode::SoftPreview).expect("imports");
    let entry = doc.losses.soft_entries.iter().find(|item| item.code == "pmx.resource.unsupported-format");
    assert!(entry.is_some(), "resolved BMP must be reported as unsupported format");
    assert!(doc.losses.undecodable_formats.iter().any(|item| item.contains("bmp")));
    assert!(!doc.complete);
}

#[test]
fn coincident_vertices_are_not_welded() {
    let mut builder = PmxBuilder::new();
    builder.vertices = vec![
        VertexSpec { position: [1.0, 1.0, 1.0], normal: [0.0, 0.0, 1.0], uv: [0.0, 0.0], add_uv: vec![], bone: -1 },
        VertexSpec { position: [1.0, 1.0, 1.0], normal: [0.0, 0.0, 1.0], uv: [1.0, 1.0], add_uv: vec![], bone: -1 },
    ];
    builder.faces = vec![[0, 1, 0]];
    let bytes = builder.encode();
    let doc = import_pmx(&bytes, &resolver_with(vec![]), BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc.vertices.len(), 2, "coincident points stay separate");
    assert_ne!(doc.vertices[0].uv, doc.vertices[1].uv);
}

#[test]
fn degenerate_face_is_reported_but_retained() {
    let mut builder = PmxBuilder::new();
    builder.faces = vec![[0, 0, 0]];
    let bytes = builder.encode();
    let doc = import_pmx(&bytes, &resolver_with(vec![]), BuildMode::SoftPreview).expect("imports");
    assert!(doc.faces[0].degenerate);
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "pmx.face.degenerate"));
}

#[test]
fn strict_mode_rejects_missing_texture_but_soft_preview_keeps_it() {
    let bytes = PmxBuilder::new().encode();
    let strict = import_pmx(&bytes, &resolver_with(vec![]), BuildMode::Strict);
    assert!(strict.is_err());
    assert_eq!(strict.expect_err("strict").code, PmxErrorCode::StrictRejected);

    let preview = import_pmx(&bytes, &resolver_with(vec![]), BuildMode::SoftPreview).expect("soft preview");
    assert!(!preview.complete);
    assert!(preview.losses.soft_entries.iter().any(|entry| entry.code == "pmx.resource.unavailable"));
}

#[test]
fn staged_pipeline_exposes_each_stage_and_mapping() {
    let bytes = PmxBuilder::new().encode();
    let resolver = resolver_with(vec![("tex/a.png", png_stub())]);

    let probe = probe(&bytes).expect("stage 1");
    let manifest = build_manifest(&bytes, &probe, BudgetTracker::default(), &NeverCancel).expect("stage 2");
    assert_eq!(manifest.textures, vec!["tex/a.png".to_string()]);
    assert_eq!(manifest.vertex_count, 3);

    let plan = resolve_plan(&probe, &manifest, &resolver, BudgetTracker::default(), &NeverCancel).expect("stage 3");
    assert!(plan.resources[0].resolved);
    assert_eq!(plan.resources[0].format, ImageFormat::Png);

    let loss = build_loss(&plan);
    assert!(loss.soft_entries.is_empty());

    let document = build_document(&bytes, &plan, BuildMode::SoftPreview, BudgetTracker::default(), &NeverCancel).expect("stage 5");
    assert_eq!(document.mapping.faces, vec![0u32]);
    assert_eq!(document.mapping.textures, vec![0u32]);
}

#[test]
fn invalid_index_size_is_rejected() {
    let mut builder = PmxBuilder::new();
    builder.vi = 3;
    let error = probe(&builder.encode()).expect_err("bad index size");
    assert_eq!(error.code, PmxErrorCode::IndexSizeInvalid);
}

#[test]
fn unknown_deform_type_is_rejected_as_malformed() {
    let mut builder = PmxBuilder::new();
    builder.deform_byte = 9;
    let error = import_pmx(&builder.encode(), &resolver_with(vec![]), BuildMode::SoftPreview).expect_err("bad deform");
    assert_eq!(error.code, PmxErrorCode::MalformedSegment);
}

// ---------- I4-COMPANION: texture decoding, sphere and toon retention ----------

#[test]
fn decoded_png_pixels_round_trip_to_rgba8() {
    let bytes = PmxBuilder::new().encode();
    let resolver = resolver_with(vec![("tex/a.png", png_stub())]);
    let doc = import_pmx(&bytes, &resolver, BuildMode::SoftPreview).expect("imports");
    let texture = &doc.textures[0];
    assert_eq!(texture.decode_state, TextureDecodeState::Decoded);
    let pixels = texture.pixels.as_ref().expect("decoded pixels are present");
    assert_eq!((pixels.width, pixels.height), (1, 1));
    assert_eq!(pixels.rgba, vec![10u8, 20, 30, 255]);
    assert!(doc.complete);
}

#[test]
fn bad_png_bytes_are_retained_as_decode_failure_not_fake_success() {
    let bytes = PmxBuilder::new().encode();
    let resolver = resolver_with(vec![("tex/a.png", bad_png())]);
    let doc = import_pmx(&bytes, &resolver, BuildMode::SoftPreview).expect("soft preview keeps the reference");
    let texture = &doc.textures[0];
    assert!(texture.resolved);
    assert_eq!(texture.decode_state, TextureDecodeState::DecodeFailed);
    assert!(texture.pixels.is_none());
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "pmx.resource.decode-failed"));
}

#[test]
fn sphere_map_reference_is_retained_and_listed_as_unevaluated() {
    let mut builder = PmxBuilder::new();
    builder.textures = vec!["tex/a.png".into(), "tex/env.sph".into()];
    builder.materials = vec![MatSpec {
        diffuse: [0.2; 4],
        flags: 0,
        main_texture: 0,
        sphere_texture: 1,
        sphere_mode: 2,
        toon_mode: 0,
        toon_texture: -1,
        shared_toon: -1,
        face_count: 1,
    }];
    let bytes = builder.encode();
    let resolver = resolver_with(vec![("tex/a.png", png_stub()), ("tex/env.sph", b"sph-payload".to_vec())]);
    let doc = import_pmx(&bytes, &resolver, BuildMode::SoftPreview).expect("imports");
    let material = &doc.materials[0];
    assert_eq!(material.sphere_texture, 1);
    assert_eq!(material.sphere_mode, SphereMode::Additive);
    assert_eq!(doc.textures[1].format, ImageFormat::SphereSph);
    assert_eq!(doc.textures[1].decode_state, TextureDecodeState::ResolvedUnsupported);
    assert!(doc.losses.soft_entries.iter().any(|entry| {
        entry.code == "pmx.material.sphere-retained" && entry.resource_uri.as_deref() == Some("tex/env.sph")
    }));
}

#[test]
fn independent_toon_texture_is_retained_and_listed_as_unevaluated() {
    let mut builder = PmxBuilder::new();
    builder.textures = vec!["tex/a.png".into(), "tex/toon.bmp".into()];
    builder.materials = vec![MatSpec {
        diffuse: [0.2; 4],
        flags: 0,
        main_texture: 0,
        sphere_texture: -1,
        sphere_mode: 0,
        toon_mode: 0,
        toon_texture: 1,
        shared_toon: -1,
        face_count: 1,
    }];
    let bytes = builder.encode();
    let resolver = resolver_with(vec![("tex/a.png", png_stub()), ("tex/toon.bmp", b"BMtoon".to_vec())]);
    let doc = import_pmx(&bytes, &resolver, BuildMode::SoftPreview).expect("imports");
    let material = &doc.materials[0];
    assert_eq!(material.toon_mode, ToonMode::Independent);
    assert_eq!(material.toon_texture, 1);
    assert!(doc.losses.soft_entries.iter().any(|entry| {
        entry.code == "pmx.material.toon-independent-retained" && entry.resource_uri.as_deref() == Some("tex/toon.bmp")
    }));
}

#[test]
fn shared_toon_index_is_retained_and_listed_as_unevaluated() {
    let mut builder = PmxBuilder::new();
    builder.materials = vec![MatSpec {
        diffuse: [0.2; 4],
        flags: 0,
        main_texture: 0,
        sphere_texture: -1,
        sphere_mode: 0,
        toon_mode: 1,
        toon_texture: -1,
        shared_toon: 3,
        face_count: 1,
    }];
    let bytes = builder.encode();
    let resolver = resolver_with(vec![("tex/a.png", png_stub())]);
    let doc = import_pmx(&bytes, &resolver, BuildMode::SoftPreview).expect("imports");
    let material = &doc.materials[0];
    assert_eq!(material.toon_mode, ToonMode::Shared);
    assert_eq!(material.shared_toon, 3);
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "pmx.material.toon-shared-retained"));
}

#[test]
fn shared_toon_out_of_range_is_rejected() {
    let mut builder = PmxBuilder::new();
    builder.materials = vec![MatSpec {
        diffuse: [0.2; 4],
        flags: 0,
        main_texture: 0,
        sphere_texture: -1,
        sphere_mode: 0,
        toon_mode: 1,
        toon_texture: -1,
        shared_toon: 12,
        face_count: 1,
    }];
    let error = import_pmx(&builder.encode(), &resolver_with(vec![]), BuildMode::SoftPreview)
        .expect_err("shared toon index out of range");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
    assert_eq!(error.segment.as_deref(), Some("material"));
}

#[test]
fn independent_toon_texture_out_of_range_is_rejected() {
    let mut builder = PmxBuilder::new();
    builder.materials = vec![MatSpec {
        diffuse: [0.2; 4],
        flags: 0,
        main_texture: 0,
        sphere_texture: -1,
        sphere_mode: 0,
        toon_mode: 0,
        toon_texture: 7,
        shared_toon: -1,
        face_count: 1,
    }];
    let error = import_pmx(&builder.encode(), &resolver_with(vec![]), BuildMode::SoftPreview)
        .expect_err("toon texture index out of range");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
    assert_eq!(error.segment.as_deref(), Some("material"));
}
