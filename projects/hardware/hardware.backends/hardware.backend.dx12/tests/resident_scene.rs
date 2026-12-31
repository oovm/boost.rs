//! G1 acceptance: geometry, materials, instances and targets stay resident on
//! the device; batches follow groups rather than cell counts; edits upload only
//! their dirty slices; two views share geometry; readback is off the hot path.

use hardware_backend_dx12::{SceneBlendMode, 
    Dx12Backend, ResidentInstance, ResidentSceneDesc, ResidentViewDesc, SceneGeometry, SceneMaterial, SceneTexture, ViewVisibility,
    scene_software_steps,
};
use hardware_emitter::emit_scene_dxbc;

fn open() -> Option<Dx12Backend> {
    match Dx12Backend::new() {
        Ok(backend) => Some(backend),
        Err(err) => {
            eprintln!("skip resident scene test (no hardware D3D12 device): {err}");
            None
        }
    }
}

const IDENTITY: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// Unit quad in the XY plane at z = 0, facing the camera, counter-clockwise.
fn quad_geometry(id: u64) -> SceneGeometry {
    SceneGeometry {
        id,
        positions: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, 1.0, 0.0]],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        colors: Vec::new(),
        lightmap_uvs: Vec::new(),
        indices: vec![0, 1, 2, 3, 4, 5],
    }
}

/// `(x, y, z, 1) -> (s*x + tx, s*y + ty, z + tz, 1)`.
fn transform(scale: f32, tx: f32, ty: f32, tz: f32) -> [[f32; 4]; 4] {
    [[scale, 0.0, 0.0, 0.0], [0.0, scale, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [tx, ty, tz, 1.0]]
}

fn view(id: &str, width: u32, height: u32, view_projection: [[f32; 4]; 4]) -> ResidentViewDesc {
    ResidentViewDesc { id: id.into(), width, height, view_projection }
}

fn pixel(pixels: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
    let i = (y * width + x) * 4;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

#[test]
fn resident_scene_shader_is_valid_dxbc_and_carries_object_and_colour() {
    let shaders = emit_scene_dxbc().expect("scene DXBC emission");
    for bytes in [&shaders.vs, &shaders.ps] {
        assert_eq!(&bytes[0..4], b"DXBC");
        data_binary_dxbc::validate_dxbc_bytes(bytes).expect("structurally valid DXBC");
    }
    assert!(shaders.vs.windows(6).any(|window| window == b"OBJECT"));
    assert!(shaders.vs.windows(5).any(|window| window == b"COLOR"));
    assert!(!shaders.vs.windows(13).any(|window| window == b"SV_InstanceID"), "the scene VS reads explicit OBJECT ids, not instance indices");
}

#[test]
fn invalid_scene_inputs_are_refused() {
    let Some(backend) = open()
    else {
        return;
    };
    let bad_geometry = ResidentSceneDesc {
        geometries: vec![SceneGeometry { id: 1, positions: vec![[0.0; 3]], uvs: vec![], colors: vec![], lightmap_uvs: vec![], indices: vec![0, 1, 2] }],
        materials: vec![SceneMaterial { id: 1, rgba: [1.0; 4], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha }],
        shadow_size: 64,
    };
    assert!(backend.resident_scene(&bad_geometry).is_err(), "out-of-range index must be refused");
    let bad_triangles = ResidentSceneDesc {
        geometries: vec![SceneGeometry { id: 1, positions: vec![[0.0; 3]], uvs: vec![], colors: vec![], lightmap_uvs: vec![], indices: vec![0, 0] }],
        materials: vec![SceneMaterial { id: 1, rgba: [1.0; 4], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha }],
        shadow_size: 64,
    };
    assert!(backend.resident_scene(&bad_triangles).is_err(), "non-triangle indices must be refused");

    let mut scene = backend
        .resident_scene(&ResidentSceneDesc {
            geometries: vec![quad_geometry(1)],
            materials: vec![SceneMaterial { id: 1, rgba: [1.0; 4], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha }],
            shadow_size: 64,
        })
        .expect("scene");
    let instance = |object| ResidentInstance { object, geometry: 1, material: 1, transform: IDENTITY };
    assert!(scene.add_instance(&instance(0)).is_err(), "object id 0 is reserved");
    assert!(scene.add_instance(&ResidentInstance { object: 2, geometry: 99, material: 1, transform: IDENTITY }).is_err());
    assert!(scene.add_instance(&ResidentInstance { object: 2, geometry: 1, material: 99, transform: IDENTITY }).is_err());
    scene.add_instance(&instance(2)).expect("valid instance");
    assert!(scene.add_instance(&instance(2)).is_err(), "duplicate object id");
    assert!(scene.define_view(&view("zero", 0, 10, IDENTITY)).is_err());
    assert!(scene.render("missing").is_err());
    scene.define_view(&view("main", 32, 32, IDENTITY)).expect("view");
    assert!(scene.set_visibility("main", &[ViewVisibility { object: 77, lod: 0 }]).is_err());
    scene.set_visibility("main", &[ViewVisibility { object: 2, lod: 0 }]).expect("visibility");
    scene.render("main").expect("render");
    assert!(scene.read_ids_region("main", (30, 30, 4, 4)).is_err(), "out-of-bounds region");
    assert!(scene.read_ids_region("main", (0, 0, 0, 1)).is_err(), "empty region");
    assert!(scene.update_instance(99, IDENTITY).is_err());
    assert!(scene.remove_instance(99).is_err());
}

#[test]
fn batches_follow_groups_not_cell_counts_and_hot_frames_upload_nothing() {
    let Some(backend) = open()
    else {
        return;
    };
    let mut results = Vec::new();
    for cells in [32u32, 128] {
        let desc = ResidentSceneDesc {
            geometries: vec![quad_geometry(1)],
            materials: vec![SceneMaterial { id: 1, rgba: [1.0, 0.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha }],
            shadow_size: 256,
        };
        let mut scene = backend.resident_scene(&desc).expect("scene");
        for cell in 0..cells * cells {
            scene
                .add_instance(&ResidentInstance {
                    object: cell + 1,
                    geometry: 1,
                    material: 1,
                    transform: transform(0.002, (cell % cells) as f32 * 0.004 - 1.0, (cell / cells) as f32 * 0.004 - 1.0, 0.5),
                })
                .expect("instance");
        }
        scene.define_view(&view("main", 64, 64, IDENTITY)).expect("view");
        let visible: Vec<ViewVisibility> = (1..=cells * cells).map(|object| ViewVisibility { object, lod: 0 }).collect();
        scene.set_visibility("main", &visible).expect("visibility");
        let first = scene.render("main").expect("first frame");
        let hot = scene.render("main").expect("hot frame");
        let stats = scene.stats();
        results.push((cells, first, hot, stats));
    }
    for (cells, first, hot, stats) in &results {
        assert_eq!(first.draw_calls, 1, "{cells}² cells at one geometry/material/lod must be one instanced draw");
        assert_eq!(first.batches, 1);
        assert_eq!(first.instances, cells * cells);
        assert_eq!(first.triangles, cells * cells * 2);
        assert_eq!(first.geometry_uploads, 1);
        assert_eq!(first.uploaded_instances, cells * cells, "first frame uploads every instance once");
        assert_eq!(hot.uploaded_bytes, 0, "a hot frame with no changes uploads nothing");
        assert_eq!(hot.uploaded_batches, 0);
        assert_eq!(hot.draw_calls, 1);
        assert_eq!(stats.instance_upload_batches, 1, "only the first frame wrote instance bytes");
        assert_eq!(stats.instance_upload_bytes, u64::from(first.uploaded_bytes));
    }
    assert_eq!(results[0].1.draw_calls, results[1].1.draw_calls, "32² and 128² draw the same number of batches");
    assert_eq!(results[1].1.instances, results[0].1.instances * 16);
}

#[test]
fn batch_groups_split_by_material_and_lod_and_single_edits_upload_one_slice() {
    let Some(backend) = open()
    else {
        return;
    };
    let desc = ResidentSceneDesc {
        geometries: vec![quad_geometry(1)],
        materials: vec![
            SceneMaterial { id: 1, rgba: [1.0, 0.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha },
            SceneMaterial { id: 2, rgba: [0.0, 1.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha },
        ],
        shadow_size: 256,
    };
    let mut scene = backend.resident_scene(&desc).expect("scene");
    for object in 1..=8u32 {
        let material = if object % 2 == 0 { 2 } else { 1 };
        scene
            .add_instance(&ResidentInstance { object, geometry: 1, material, transform: transform(0.1, (object as f32 - 4.5) * 0.2, 0.0, 0.5) })
            .expect("instance");
    }
    scene.define_view(&view("main", 64, 64, IDENTITY)).expect("view");
    let visible: Vec<ViewVisibility> = (1..=8u32).map(|object| ViewVisibility { object, lod: u32::from(object > 4) }).collect();
    scene.set_visibility("main", &visible).expect("visibility");
    let first = scene.render("main").expect("first");
    assert_eq!(first.batches, 4, "two materials times two LODs");
    assert_eq!(first.draw_calls, 4);
    assert_eq!(first.instances, 8);

    let hot = scene.render("main").expect("hot");
    assert_eq!(hot.uploaded_bytes, 0);

    // Move one cell: only its slot is rewritten, in its own batch.
    scene.update_instance(5, transform(0.1, 0.3, 0.2, 0.5)).expect("edit");
    let after_edit = scene.render("main").expect("edit frame");
    assert_eq!(after_edit.draw_calls, 4, "an edit must not rebuild the batch plan");
    assert_eq!(after_edit.uploaded_batches, 1);
    assert_eq!(after_edit.uploaded_instances, 1);
    assert_eq!(after_edit.uploaded_bytes, 84);
    assert_eq!(after_edit.geometry_uploads, first.geometry_uploads, "geometry is never re-uploaded for an edit");
    assert_eq!(after_edit.batches, 4);
}

#[test]
fn material_colour_depth_and_object_ids_reach_the_targets() {
    let Some(backend) = open()
    else {
        return;
    };
    let desc = ResidentSceneDesc {
        geometries: vec![quad_geometry(1)],
        materials: vec![
            SceneMaterial { id: 1, rgba: [0.0, 1.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha },
            SceneMaterial { id: 2, rgba: [1.0, 0.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha },
        ],
        shadow_size: 256,
    };
    let mut scene = backend.resident_scene(&desc).expect("scene");
    // Back: full quad green, z = 0.6. Front: half-size quad red, z = 0.3.
    scene.add_instance(&ResidentInstance { object: 7, geometry: 1, material: 1, transform: transform(1.0, 0.0, 0.0, 0.6) }).expect("back");
    scene.add_instance(&ResidentInstance { object: 9, geometry: 1, material: 2, transform: transform(0.5, 0.0, 0.0, 0.2) }).expect("front");
    scene.define_view(&view("main", 64, 64, IDENTITY)).expect("view");
    scene.set_visibility("main", &[ViewVisibility { object: 7, lod: 0 }, ViewVisibility { object: 9, lod: 0 }]).expect("visibility");
    let frame = scene.render("main").expect("render");
    assert_eq!(frame.batches, 2, "different materials batch separately");
    assert_eq!(frame.instances, 2);
    assert!(frame.shadow_cleared);
    assert_eq!(scene.stats().full_readbacks, 0, "rendering must not read pixels back");

    let (width, height, color) = scene.read_color("main").expect("read colour");
    assert_eq!((width, height), (64, 64));
    // The depth test picks object 9 (object 7 was drawn first and is farther).
    assert_eq!(pixel(&color, 64, 32, 32), [255, 0, 0, 255], "front red quad at the centre");
    assert_eq!(pixel(&color, 64, 2, 2), [0, 255, 0, 255], "back green quad at the corner");

    // Picking reads only a small region of the id target.
    assert_eq!(scene.read_ids_region("main", (32, 32, 1, 1)).expect("centre id"), vec![9]);
    assert_eq!(scene.read_ids_region("main", (2, 2, 1, 1)).expect("corner id"), vec![7]);
    assert_eq!(scene.read_ids_region("main", (0, 0, 2, 2)).expect("corner ids"), vec![7, 7, 7, 7]);
    let stats = scene.stats();
    assert_eq!(stats.region_readbacks, 3);
    assert_eq!(stats.full_readbacks, 1, "only the explicit full read counted");

    let region_color = scene.read_color_region("main", (32, 32, 2, 2)).expect("region colour");
    assert_eq!(region_color, vec![255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255]);
    assert_eq!(scene.stats().full_readbacks, 1);
}

#[test]
fn object_ids_above_f24_survive_the_uint_pipeline_bit_exactly() {
    let Some(backend) = open()
    else {
        return;
    };
    // 反例：旧 scene.hlsl 在 VS→PS 间用 float 传对象编号，2²⁴ 与 2²⁴+1 会被舍入成同一个值，
    // u32::MAX 也会失真。这里让四个高位编号同屏，并覆盖遮挡、透明混合与空背景。
    let desc = ResidentSceneDesc {
        geometries: vec![quad_geometry(1)],
        materials: vec![
            SceneMaterial { id: 1, rgba: [0.0, 1.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha },
            SceneMaterial { id: 2, rgba: [1.0, 0.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha },
            SceneMaterial { id: 3, rgba: [1.0, 1.0, 1.0, 0.5], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha },
        ],
        shadow_size: 256,
    };
    const F24: u32 = 1 << 24;
    const F24_PLUS_ONE: u32 = (1 << 24) + 1;
    const REGISTRY_ID: u32 = 930_168_949;
    const MAX_ID: u32 = u32::MAX;
    let mut scene = backend.resident_scene(&desc).expect("scene");
    // 左后绿面被左前红面局部遮挡；中右是半透明面；最右是不透明最大编号面。
    scene.add_instance(&ResidentInstance { object: F24, geometry: 1, material: 1, transform: transform(0.22, -0.75, 0.0, 0.6) }).expect("back");
    scene.add_instance(&ResidentInstance { object: F24_PLUS_ONE, geometry: 1, material: 2, transform: transform(0.10, -0.65, 0.0, 0.2) }).expect("front");
    scene.add_instance(&ResidentInstance { object: REGISTRY_ID, geometry: 1, material: 3, transform: transform(0.20, -0.15, 0.0, 0.5) }).expect("translucent");
    scene.add_instance(&ResidentInstance { object: MAX_ID, geometry: 1, material: 1, transform: transform(0.25, 0.60, 0.0, 0.5) }).expect("max");
    scene.define_view(&view("main", 128, 64, IDENTITY)).expect("view");
    scene
        .set_visibility(
            "main",
            &[
                ViewVisibility { object: F24, lod: 0 },
                ViewVisibility { object: F24_PLUS_ONE, lod: 0 },
                ViewVisibility { object: REGISTRY_ID, lod: 0 },
                ViewVisibility { object: MAX_ID, lod: 0 },
            ],
        )
        .expect("visibility");
    scene.render("main").expect("render");

    let ids = scene.read_ids_region("main", (0, 0, 128, 64)).expect("read all ids");
    assert_eq!(ids.len(), 128 * 64);
    let at = |x: usize, y: usize| ids[y * 128 + x];
    assert_eq!(at(3, 32), F24, "exposed back quad keeps its exact id");
    assert_eq!(at(22, 32), F24_PLUS_ONE, "front quad must not collapse onto 2^24");
    assert_eq!(at(54, 32), REGISTRY_ID, "translucent quad keeps the registry id bit-exactly");
    assert_eq!(at(102, 32), MAX_ID, "u32::MAX survives without truncation");
    assert_eq!(at(124, 32), 0, "empty background stays zero");
    assert_eq!(at(0, 0), 0, "empty corner stays zero");
    let allowed = [0, F24, F24_PLUS_ONE, REGISTRY_ID, MAX_ID];
    let stray: Vec<(usize, u32)> = ids
        .iter()
        .enumerate()
        .filter(|(_, id)| !allowed.contains(id))
        .map(|(index, id)| (index, *id))
        .take(8)
        .collect();
    assert!(stray.is_empty(), "no rounded or partial object ids may appear: {stray:?}");

    let (width, height, color) = scene.read_color("main").expect("read colour");
    assert_eq!((width, height), (128, 64));
    assert_eq!(pixel(&color, 128, 3, 32), [0, 255, 0, 255], "back green visible left of the front quad");
    assert_eq!(pixel(&color, 128, 22, 32), [255, 0, 0, 255], "front red occludes the back quad");
}

#[test]
fn two_views_share_geometry_and_rotating_the_closeup_leaves_the_main_view_alone() {
    let Some(backend) = open()
    else {
        return;
    };
    let desc = ResidentSceneDesc {
        geometries: vec![quad_geometry(1)],
        materials: vec![SceneMaterial { id: 1, rgba: [0.0, 0.0, 1.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha }],
        shadow_size: 256,
    };
    let mut scene = backend.resident_scene(&desc).expect("scene");
    for object in 1..=4u32 {
        let x = -0.6 + (object as f32 - 1.0) * 0.4;
        scene.add_instance(&ResidentInstance { object, geometry: 1, material: 1, transform: transform(0.15, x, 0.0, 0.5) }).expect("instance");
    }
    scene.define_view(&view("main", 64, 64, IDENTITY)).expect("main view");
    scene.set_visibility("main", &(1..=4u32).map(|object| ViewVisibility { object, lod: 0 }).collect::<Vec<_>>()).expect("main visibility");
    let main_frame = scene.render("main").expect("main frame");
    assert_eq!(main_frame.draw_calls, 1);
    assert_eq!(main_frame.instances, 4);
    assert_eq!(main_frame.geometry_uploads, 1);
    let main_before = scene.read_color("main").expect("main pixels");
    let main_id_before = scene.read_ids_region("main", (38, 32, 1, 1)).expect("main id");
    assert_eq!(main_id_before[0], 3, "the third quad sits right of centre");

    // A close-up view rotates toward the left-most board and lists only one object.
    let mut zoom = IDENTITY;
    zoom[0][0] = 3.0;
    zoom[1][1] = 3.0;
    zoom[3][0] = 1.8;
    scene.define_view(&view("closeup", 32, 32, zoom)).expect("closeup view");
    scene.set_visibility("closeup", &[ViewVisibility { object: 1, lod: 2 }]).expect("closeup visibility");
    let closeup_frame = scene.render("closeup").expect("closeup frame");
    assert_eq!(closeup_frame.draw_calls, 1);
    assert_eq!(closeup_frame.instances, 1);
    assert_eq!(closeup_frame.geometry_uploads, 1, "the closeup reuses the resident geometry");
    assert_eq!(closeup_frame.uploaded_instances, 1, "only the closeup's own batch buffer is written");
    assert_eq!(closeup_frame.uploaded_bytes, 84);
    assert_eq!(scene.stats().frames, 2, "rotating the closeup did not submit the main view again");
    assert_eq!(scene.stats().draw_calls, 2);

    // The main view's targets and geometry are untouched.
    assert_eq!(scene.read_ids_region("main", (38, 32, 1, 1)).expect("main id again"), main_id_before);
    let main_after = scene.read_color("main").expect("main pixels again");
    assert_eq!(main_after, main_before, "main view pixels are unchanged by the closeup");
}

#[test]
fn device_loss_rebuilds_from_cpu_descriptions_and_matches_the_previous_frame() {
    let Some(backend) = open()
    else {
        return;
    };
    let desc = ResidentSceneDesc {
        geometries: vec![quad_geometry(1)],
        materials: vec![SceneMaterial { id: 1, rgba: [0.2, 0.4, 0.6, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha }],
        shadow_size: 128,
    };
    let mut scene = backend.resident_scene(&desc).expect("scene");
    scene.add_instance(&ResidentInstance { object: 3, geometry: 1, material: 1, transform: transform(0.5, 0.0, 0.0, 0.4) }).expect("instance");
    scene.define_view(&view("main", 32, 32, IDENTITY)).expect("view");
    scene.set_visibility("main", &[ViewVisibility { object: 3, lod: 0 }]).expect("visibility");
    scene.render("main").expect("before loss");
    let before = scene.read_color("main").expect("colour before loss");
    let ids_before = scene.read_ids_region("main", (16, 16, 1, 1)).expect("ids before loss");
    assert!(scene.shadow_resident());

    scene.simulate_device_loss();
    assert!(!scene.shadow_resident(), "GPU-owned resources are gone after loss");
    let rebuilt = scene.render("main").expect("frame after loss");
    assert_eq!(rebuilt.geometry_uploads, 2, "geometry was uploaded again on rebuild");
    assert_eq!(rebuilt.draw_calls, 1);
    assert_eq!(scene.stats().device_rebuilds, 1);
    assert!(scene.shadow_resident());
    assert_eq!(scene.read_color("main").expect("colour after rebuild"), before);
    assert_eq!(scene.read_ids_region("main", (16, 16, 1, 1)).expect("ids after rebuild"), ids_before);
    let hot = scene.render("main").expect("hot frame after rebuild");
    assert_eq!(hot.uploaded_bytes, 0, "rebuild uploads once, then hot frames are quiet again");
}

#[test]
fn software_steps_name_owner_and_reason() {
    let steps = scene_software_steps();
    let names: Vec<&str> = steps.iter().map(|step| step.step).collect();
    for required in ["visibility-and-lod", "batch-plan-diff", "picking", "presentation", "shadows", "device-loss"] {
        assert!(names.contains(&required), "missing software step `{required}`");
    }
    for step in &steps {
        assert!(!step.owner.is_empty(), "step `{}` must name its owner", step.step);
        assert!(!step.reason.is_empty(), "step `{}` must give a reason", step.step);
    }
}
#[test]
fn textured_material_samples_rgba_and_alpha_cutoff_discards_fragments() {
    let Some(backend) = open()
    else {
        return;
    };
    // 4x4 RGBA8: top two rows opaque, left half red and right half green;
    // bottom two rows are fully transparent so the 0.5 cut-off discards them.
    let mut rgba = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4 {
        for x in 0..4 {
            if y < 2 {
                rgba.extend_from_slice(if x < 2 { &[255, 0, 0, 255] } else { &[0, 255, 0, 255] });
            }
            else {
                rgba.extend_from_slice(&[0, 0, 255, 0]);
            }
        }
    }
    let desc = ResidentSceneDesc {
        geometries: vec![quad_geometry(1)],
        materials: vec![SceneMaterial {
            id: 1,
            rgba: [1.0, 1.0, 1.0, 1.0],
            texture: Some(SceneTexture { width: 4, height: 4, rgba }),
            lightmap: None,
            alpha_cutoff: Some(0.5), blend: SceneBlendMode::Alpha,
        }],
        shadow_size: 64,
    };
    let mut scene = backend.resident_scene(&desc).expect("textured scene");
    scene.add_instance(&ResidentInstance { object: 5, geometry: 1, material: 1, transform: IDENTITY }).expect("instance");
    scene.define_view(&view("main", 32, 32, IDENTITY)).expect("view");
    scene.set_visibility("main", &[ViewVisibility { object: 5, lod: 0 }]).expect("visibility");
    scene.render("main").expect("render");
    let (width, height, color) = scene.read_color("main").expect("read colour");
    assert_eq!((width, height), (32, 32));
    // Clip y = -1 maps to the bottom of the viewport, so uv v = 0 lands on the
    // lower rows: opaque red/green at the bottom, discarded transparent top.
    assert_eq!(pixel(&color, 32, 4, 27), [255, 0, 0, 255], "lower-left texel is red");
    assert_eq!(pixel(&color, 32, 27, 27), [0, 255, 0, 255], "lower-right texel is green");
    assert_eq!(pixel(&color, 32, 4, 4), [0, 0, 0, 0], "cut-off discards transparent upper half");
    let ids = scene.read_ids_region("main", (4, 27, 1, 1)).expect("lower id");
    assert_eq!(ids, vec![5]);
    let dropped = scene.read_ids_region("main", (4, 4, 1, 1)).expect("upper id");
    assert_eq!(dropped, vec![0], "discarded fragment leaves the clear object id");

    // Invalid texture descriptions are refused before reaching the GPU.
    let empty = ResidentSceneDesc {
        geometries: vec![quad_geometry(1)],
        materials: vec![SceneMaterial {
            id: 1,
            rgba: [1.0; 4],
            texture: Some(SceneTexture { width: 2, height: 2, rgba: vec![0; 8] }),
            lightmap: None,
            alpha_cutoff: None, blend: SceneBlendMode::Alpha,
        }],
        shadow_size: 64,
    };
    assert!(backend.resident_scene(&empty).is_err(), "mismatched texture byte count must be refused");
    let zero = ResidentSceneDesc {
        geometries: vec![quad_geometry(1)],
        materials: vec![SceneMaterial {
            id: 1,
            rgba: [1.0; 4],
            texture: Some(SceneTexture { width: 0, height: 2, rgba: vec![] }),
            lightmap: None,
            alpha_cutoff: None, blend: SceneBlendMode::Alpha,
        }],
        shadow_size: 64,
    };
    assert!(backend.resident_scene(&zero).is_err(), "zero-sized texture must be refused");
}

#[cfg(windows)]
unsafe extern "system" fn swapchain_test_wndproc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(windows)]
#[test]
fn resident_scene_presents_twice_through_native_flip_swapchain() {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::GetLastError;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, RegisterClassW, CW_USEDEFAULT, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    let Some(backend) = open() else {
        return;
    };
    let desc = ResidentSceneDesc {
        geometries: vec![quad_geometry(1)],
        materials: vec![SceneMaterial { id: 1, rgba: [1.0, 0.0, 0.0, 1.0], texture: None, lightmap: None, alpha_cutoff: None, blend: SceneBlendMode::Alpha }],
        shadow_size: 64,
    };
    let mut scene = backend.resident_scene(&desc).expect("scene");
    scene.add_instance(&ResidentInstance { object: 1, geometry: 1, material: 1, transform: IDENTITY }).expect("instance");
    scene.define_view(&view("main", 64, 64, IDENTITY)).expect("view");
    scene.set_visibility("main", &[ViewVisibility { object: 1, lod: 0 }]).expect("visibility");
    assert!(
        backend.create_swapchain(std::ptr::null_mut::<core::ffi::c_void>() as isize, 0, 0).is_err(),
        "zero swapchain must be refused"
    );

    unsafe {
        let instance = GetModuleHandleW(None).expect("module handle");
        let class_name = w!("sparkle_dx12_swapchain_test");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(swapchain_test_wndproc),
            hInstance: instance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let title = w!("sparkle dx12 swapchain test");
        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            64,
            64,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .expect("hidden test window");
        let _ = GetLastError();
        let mut swapchain = backend.create_swapchain(hwnd.0 as isize, 64, 64).expect("swapchain");
        scene.render("main").expect("first render");
        scene.present("main", &mut swapchain).expect("first present");
        // Present flips the back-buffer index; a second frame proves the colour
        // target returns to RENDER_TARGET and the new back buffer is usable.
        scene.render("main").expect("second render");
        scene.present("main", &mut swapchain).expect("second present");
        let (width, height, color) = scene.read_color("main").expect("read after present");
        assert_eq!((width, height), (64, 64));
        assert_eq!(pixel(&color, 64, 32, 32), [255, 0, 0, 255]);
        assert!(scene.define_view(&view("small", 32, 32, IDENTITY)).is_ok());
        scene.render("small").expect("small render");
        assert!(scene.present("small", &mut swapchain).is_err(), "size mismatch must be rejected");
        DestroyWindow(hwnd).expect("destroy hidden window");
    }
}
