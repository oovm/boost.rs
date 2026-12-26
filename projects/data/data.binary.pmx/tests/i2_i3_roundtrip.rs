//! Byte-level round-trip fixtures for 46-I2/I3: a self-encoded minimal PMX is
//! decoded through the staged pipeline, and retained bone / morph / display
//! frame / rigid body / joint records are checked against hand-computed truth.
//!
//! Every number is a tiny synthetic value; no reference model, real texture or
//! external process is read. Bad layouts fail with a deterministic error code
//! and publish no document.

use data_binary_pmx::*;
use std::collections::BTreeMap;

// ---------- minimal PMX byte writer ----------

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }
    fn u8(&mut self, value: u8) {
        self.buf.push(value);
    }
    fn i32(&mut self, value: i32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }
    fn f32(&mut self, value: f32) {
        self.buf.extend_from_slice(&value.to_le_bytes());
    }
    fn i32_idx(&mut self, value: i64) {
        self.i32(value as i32);
    }
    fn u32_idx(&mut self, value: i64) {
        self.buf.extend_from_slice(&(value as u32).to_le_bytes());
    }
    fn vec3(&mut self, v: [f32; 3]) {
        for c in v {
            self.f32(c);
        }
    }
    fn vec4(&mut self, v: [f32; 4]) {
        for c in v {
            self.f32(c);
        }
    }
    fn string(&mut self, text: &str) {
        self.i32(text.len() as i32);
        self.buf.extend_from_slice(text.as_bytes());
    }
    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// Encode the minimal accepted model: one degenerate face, one material, then
/// the retained skeleton / morph / frame / rigid / joint sections.
fn encode_minimal_pmx() -> Vec<u8> {
    let mut w = Writer::new();
    // Header
    w.buf.extend_from_slice(b"PMX ");
    w.f32(2.0); // version
    w.u8(8); // globals block count
    w.u8(1); // encoding UTF-8
    w.u8(0); // additional UV
    // globals: vertex, texture, material, bone, morph, rigid index sizes (all 4)
    for _ in 0..6 {
        w.u8(4);
    }
    for _ in 0..4 {
        w.string(""); // model name / comment, local + universal
    }

    // One BDEF1 vertex
    w.i32(1);
    w.vec3([0.0, 0.0, 0.0]); // position
    w.vec3([0.0, 0.0, 1.0]); // normal
    w.f32(0.0); // uv x
    w.f32(0.0); // uv y
    w.u8(0); // deform type BDEF1
    w.i32_idx(0); // bone 0
    w.f32(0.5); // edge weight

    // One degenerate face
    w.i32(3);
    for _ in 0..3 {
        w.u32_idx(0);
    }

    // No textures
    w.i32(0);

    // One material covering the single face
    w.i32(1);
    w.string("");
    w.string("");
    w.vec4([0.2; 4]); // diffuse
    w.vec3([0.1; 3]); // specular
    w.f32(1.0); // specular power
    w.vec3([0.05; 3]); // ambient
    w.u8(0); // flags
    w.vec4([0.0, 0.0, 0.0, 1.0]); // edge color
    w.f32(0.02); // edge size
    w.i32_idx(-1); // main texture
    w.i32_idx(-1); // sphere texture
    w.u8(0); // sphere mode
    w.u8(0); // toon mode independent
    w.i32_idx(-1); // toon texture
    w.string(""); // comment
    w.i32(3); // index count

    // Two bones: root at [0,0,0], child at [0,10,0]
    w.i32(2);
    // Bone 0: root, offset tail
    w.string("センター");
    w.string("center");
    w.vec3([0.0, 0.0, 0.0]);
    w.i32_idx(-1); // parent
    w.i32(0); // layer
    w.u8(0); // flag 0
    w.u8(0); // flag 1
    w.vec3([0.0, 0.0, 10.0]); // offset tail
    // Bone 1: child inheriting bone 0
    w.string("上半身");
    w.string("upper");
    w.vec3([0.0, 10.0, 0.0]);
    w.i32_idx(0); // parent
    w.i32(0); // layer
    w.u8(0);
    w.u8(0);
    w.vec3([0.0, 0.0, 10.0]); // offset tail

    // One vertex morph with a hand-computed offset
    w.i32(1);
    w.string("表情");
    w.string("face");
    w.u8(1); // panel
    w.u8(1); // morph type Vertex
    w.i32(1); // one entry
    w.u32_idx(0); // vertex 0
    w.vec3([1.0, -2.0, 3.0]); // offset

    // One display frame referencing bone 0
    w.i32(1);
    w.string("枠");
    w.string("frame");
    w.u8(0); // special
    w.i32(1); // one entry
    w.u8(0); // frame kind Bone
    w.i32_idx(0);

    // One rigid body, physics follow
    w.i32(1);
    w.string("剛体");
    w.string("rigid");
    w.i32_idx(-1); // bone
    w.u8(1); // group
    w.buf.extend_from_slice(&0xffffu16.to_le_bytes()); // collision mask
    w.u8(1); // shape Box
    w.vec3([10.0, 10.0, 10.0]); // size
    w.vec3([0.0, 0.0, 0.0]); // position
    w.vec3([0.0, 0.0, 0.0]); // rotation
    w.f32(1.0); // mass
    w.f32(0.0); // move attenuation
    w.f32(0.0); // rotation damping
    w.f32(0.0); // repulsion
    w.f32(0.0); // friction
    w.u8(1); // follow Physics

    // One spring 6DOF joint between rigid 0 and itself
    w.i32(1);
    w.string("関節");
    w.string("joint");
    w.u8(0); // type Spring 6DOF
    w.i32_idx(0); // rigid A
    w.i32_idx(0); // rigid B
    w.vec3([0.0; 3]); // position
    w.vec3([0.0; 3]); // rotation
    w.vec3([-10.0; 3]); // translate low
    w.vec3([10.0; 3]); // translate high
    w.vec3([-0.5; 3]); // rotate low
    w.vec3([0.5; 3]); // rotate high
    w.vec3([0.0; 3]); // spring translate
    w.vec3([0.0; 3]); // spring rotate

    // No soft bodies
    w.i32(0);

    w.into_bytes()
}

fn empty_resolver() -> MemoryResolver {
    MemoryResolver::from_map(BTreeMap::new()).expect("resolver builds")
}

#[test]
fn decoded_bones_keep_parent_position_and_order() {
    let bytes = encode_minimal_pmx();
    let doc = import_pmx(&bytes, &empty_resolver(), BuildMode::SoftPreview).expect("minimal PMX imports");

    assert_eq!(doc.bones.len(), 2);
    let root = &doc.bones[0];
    let child = &doc.bones[1];
    assert_eq!(root.name_local, "センター");
    assert_eq!(root.parent, -1, "root has no parent");
    assert_eq!(root.position, [0.0, 0.0, 0.0]);
    assert_eq!(child.parent, 0, "child references root");
    assert_eq!(child.position, [0.0, 10.0, 0.0]);
    assert_eq!(doc.mapping.vertices, vec![0u32]);
}

#[test]
fn decoded_morph_keeps_vertex_offset_and_kind() {
    let bytes = encode_minimal_pmx();
    let doc = import_pmx(&bytes, &empty_resolver(), BuildMode::SoftPreview).expect("imports");

    assert_eq!(doc.morphs.len(), 1);
    let morph = &doc.morphs[0];
    assert_eq!(morph.kind, MorphType::Vertex);
    match morph.entries.first().expect("one vertex entry") {
        MorphEntry::Vertex { vertex, offset } => {
            assert_eq!(*vertex, 0);
            assert_eq!(*offset, [1.0, -2.0, 3.0]);
        }
        other => panic!("expected a vertex entry, got {other:?}"),
    }
}

#[test]
fn decoded_display_frame_references_a_bone() {
    let bytes = encode_minimal_pmx();
    let doc = import_pmx(&bytes, &empty_resolver(), BuildMode::SoftPreview).expect("imports");

    assert_eq!(doc.display_frames.len(), 1);
    let frame = &doc.display_frames[0];
    assert_eq!(frame.entries.len(), 1);
    assert_eq!(frame.entries[0].kind, FrameKind::Bone);
    assert_eq!(frame.entries[0].index, 0);
}

#[test]
fn decoded_rigid_body_and_joint_keep_their_values() {
    let bytes = encode_minimal_pmx();
    let doc = import_pmx(&bytes, &empty_resolver(), BuildMode::SoftPreview).expect("imports");

    assert_eq!(doc.rigid_bodies.len(), 1);
    let rigid = &doc.rigid_bodies[0];
    assert_eq!(rigid.mass, 1.0);
    assert_eq!(rigid.follow, RigidFollowMode::Physics);
    assert_eq!(rigid.shape, RigidShape::Box);
    assert_eq!(rigid.bone, -1);

    assert_eq!(doc.joints.len(), 1);
    let joint = &doc.joints[0];
    assert_eq!(joint.rigid_a, 0);
    assert_eq!(joint.rigid_b, 0);
    assert_eq!(joint.joint_type, JointType::SpringSixDof);
    assert_eq!(joint.limits.translate_high, [10.0; 3]);
}

#[test]
fn morph_offset_scales_zero_half_one_on_decoded_rest_point() {
    let bytes = encode_minimal_pmx();
    let doc = import_pmx(&bytes, &empty_resolver(), BuildMode::SoftPreview).expect("imports");
    let morph = &doc.morphs[0];
    let rest = vec![Some([2.0, 2.0, 2.0])];

    let at_zero = morph.evaluate_vertices(0.0, &rest).expect("zero");
    assert_eq!(at_zero[0].1, [2.0, 2.0, 2.0]);
    let at_half = morph.evaluate_vertices(0.5, &rest).expect("half");
    assert_eq!(at_half[0].1, [2.5, 1.0, 3.5]);
    let at_one = morph.evaluate_vertices(1.0, &rest).expect("one");
    assert_eq!(at_one[0].1, [3.0, 0.0, 5.0]);
}

#[test]
fn bone_parent_out_of_range_is_rejected_with_zero_write() {
    let bones = vec![
        data_binary_pmx::BoneRecord {
            source_index: 0,
            name_local: String::new(),
            name_universal: String::new(),
            position: [0.0; 3],
            parent: 5,
            layer: 0,
            flags: [0, 0],
            tail: BoneTail::Offset([0.0; 3]),
            inherit: None,
            fixed_axis: None,
            local_coord: None,
            external_parent: None,
            ik: None,
        },
    ];
    let error = validate_skeleton(&bones).expect_err("missing parent rejected");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
}

#[test]
fn soft_body_count_is_retained_unevaluated_not_marked_dynamic() {
    let mut bytes = encode_minimal_pmx();
    bytes[4..8].copy_from_slice(&2.1f32.to_le_bytes());
    // The minimal fixture ends with the soft-body count i32; set it to 1.
    // The body itself is not decoded or simulated, so no further body bytes are
    // required for this retained-but-unevaluated stage.
    let last = bytes.len() - 4;
    bytes[last..].copy_from_slice(&1i32.to_le_bytes());
    let doc = import_pmx(&bytes, &empty_resolver(), BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc.soft_body_count, 1);
    assert_eq!(doc.soft_body_state, SoftBodyState::RetainedUnevaluated);
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "pmx.softbody.retained"));

    let none = encode_minimal_pmx();
    let doc0 = import_pmx(&none, &empty_resolver(), BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc0.soft_body_count, 0);
    assert_eq!(doc0.soft_body_state, SoftBodyState::NotPresent);
}
