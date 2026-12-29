//! 通用 3D 深度与对象 ID 离屏合同的合成夹具测试。

use sparkle_harness::{Offscreen3dScene, OffscreenVertex3d};

fn identity() -> [[f32; 4]; 4] {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]
}

fn translated_z(z: f32) -> [[f32; 4]; 4] {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, z, 1.0]]
}

fn clip_triangle() -> Vec<OffscreenVertex3d> {
    let color = [0.9, 0.3, 0.1, 1.0];
    vec![
        OffscreenVertex3d::new([-0.5, -0.5, 0.0], color),
        OffscreenVertex3d::new([0.5, -0.5, 0.0], color),
        OffscreenVertex3d::new([0.0, 0.5, 0.0], color),
    ]
}

#[test]
fn offscreen3d_scene_validation_rejects_bad_inputs() {
    let vertices = clip_triangle();
    let ok = Offscreen3dScene::new(16, 16, identity(), vertices.clone(), vec![0, 1, 2], vec![identity()]);
    assert!(ok.is_ok());

    assert!(matches!(Offscreen3dScene::new(0, 16, identity(), vertices.clone(), vec![0, 1, 2], vec![identity()]), Err(_)));
    assert!(matches!(Offscreen3dScene::new(16, 16, identity(), vec![], vec![0, 1, 2], vec![identity()]), Err(_)));
    assert!(matches!(Offscreen3dScene::new(16, 16, identity(), vertices.clone(), vec![0, 1], vec![identity()]), Err(_)));
    assert!(matches!(Offscreen3dScene::new(16, 16, identity(), vertices.clone(), vec![0, 1, 3], vec![identity()]), Err(_)));
    assert!(matches!(Offscreen3dScene::new(16, 16, identity(), vertices.clone(), vec![0, 1, 2], vec![]), Err(_)));

    let mut bad_color = vertices.clone();
    bad_color[0].color = [1.2, 0.0, 0.0, 1.0];
    assert!(matches!(Offscreen3dScene::new(16, 16, identity(), bad_color, vec![0, 1, 2], vec![identity()]), Err(_)));

    let mut bad_vertex = vertices.clone();
    bad_vertex[1].position[2] = f32::NAN;
    assert!(matches!(Offscreen3dScene::new(16, 16, identity(), bad_vertex, vec![0, 1, 2], vec![identity()]), Err(_)));

    let mut bad_matrix = identity();
    bad_matrix[0][0] = f32::INFINITY;
    assert!(matches!(Offscreen3dScene::new(16, 16, identity(), vertices.clone(), vec![0, 1, 2], vec![bad_matrix]), Err(_)));

    let scene = ok.expect("valid scene");
    assert_eq!(scene.expected_color_bytes().expect("colour bytes"), 16 * 16 * 4);
    assert_eq!(scene.expected_id_count().expect("id count"), 16 * 16);
}

#[cfg(feature = "dx12")]
#[test]
fn offscreen3d_depth_buffer_decides_visible_instance_independent_of_submission_order() {
    let Ok(mut renderer) = sparkle_harness::Dx12Offscreen3dRenderer::new()
    else {
        eprintln!("跳过：没有可用 DX12 适配器");
        return;
    };
    assert!(!renderer.device_identity().is_empty());

    let vertices = clip_triangle();
    let indices = vec![0, 1, 2];
    // 近实例 z=0.2，远实例 z=0.8；同一三角形在屏幕完全重叠。
    let near_first = Offscreen3dScene::new(64, 64, identity(), vertices.clone(), indices.clone(), vec![translated_z(0.2), translated_z(0.8)])
        .expect("near-first scene");
    let far_first =
        Offscreen3dScene::new(64, 64, identity(), vertices, indices, vec![translated_z(0.8), translated_z(0.2)]).expect("far-first scene");

    let first = renderer.render(&near_first).expect("near-first GPU render");
    let second = renderer.render(&far_first).expect("far-first GPU render");
    assert_eq!(first.width, 64);
    assert_eq!(first.height, 64);
    assert_eq!(first.draw_calls, 1);
    assert_eq!(first.instances, 2);
    assert_eq!(first.triangles, 1);
    assert_eq!(first.color.len(), 64 * 64 * 4);
    assert_eq!(first.object_ids.len(), 64 * 64);
    assert_eq!(first.depth.len(), 64 * 64, "depth target must be read back");

    let (opaque_a, ids_a) = first.coverage_counts();
    let (opaque_b, ids_b) = second.coverage_counts();
    assert!(opaque_a > 100, "三角形应覆盖足够像素，实际 {opaque_a}");
    assert_eq!(opaque_a, ids_a, "颜色覆盖与 ID 覆盖应一致");
    assert_eq!((opaque_a, ids_a), (opaque_b, ids_b), "交换实例顺序不应改变覆盖轮廓");

    // 三角形中心 px(32,24) 在两种提交顺序下都应命中近实例，而不是后提交的实例。
    let center_first = first.object_id(32, 24).expect("centre id");
    let center_second = second.object_id(32, 24).expect("centre id");
    assert_eq!(center_first, 1, "近实例先提交时中心应保留近实例 id=1");
    assert_eq!(center_second, 2, "近实例后提交时中心仍应由近实例胜出 id=2");
    assert_eq!(first.pick_instance(32, 24), Some(0));
    assert_eq!(second.pick_instance(32, 24), Some(1));
    assert_eq!(first.pixel(32, 24).expect("centre pixel")[3], 255);
    assert_eq!(second.pixel(32, 24).expect("centre pixel")[3], 255);
    let depth_first = first.depth_at(32, 24).expect("centre depth");
    let depth_second = second.depth_at(32, 24).expect("centre depth");
    assert!((depth_first - 0.2).abs() < 1e-4, "near depth expected ~0.2, got {depth_first}");
    assert!((depth_second - 0.2).abs() < 1e-4, "far-first order must still keep near depth, got {depth_second}");
    assert_eq!(first.depth_at(0, 0), Some(1.0), "cleared corner depth must be far plane");
    assert_eq!(second.depth_at(0, 0), Some(1.0), "cleared corner depth must be far plane");

    // 角落没有任何几何，必须是清屏透明与 id=0。
    assert_eq!(first.object_id(0, 0), Some(0));
    assert_eq!(first.pick_instance(0, 0), None);
    assert_eq!(first.pixel(0, 0), Some([0, 0, 0, 0]));
    assert_eq!(second.object_id(0, 0), Some(0));

    // 与近实例相同像素上抬高超出的远实例不应越权；逐像素检查近实例覆盖完全相等。
    let mut mismatched = 0usize;
    for y in 0..64 {
        for x in 0..64 {
            let a = first.object_id(x, y).expect("id");
            let b = second.object_id(x, y).expect("id");
            let expected_swapped = match a {
                0 => 0,
                1 => 2,
                2 => 1,
                other => panic!("unexpected instance id {other}"),
            };
            if b != expected_swapped || (a != 0 && b == 0) {
                mismatched += 1;
            }
        }
    }
    assert_eq!(mismatched, 0);
}

#[cfg(feature = "dx12")]
#[test]
fn offscreen3d_projection_uses_row_vector_translation_columns() {
    let Ok(mut renderer) = sparkle_harness::Dx12Offscreen3dRenderer::new() else {
        eprintln!("跳过：没有可用 DX12 适配器");
        return;
    };
    // Row-vector projection: x' = 0.5*x + 0.25*w. The shader dots with one
    // register per output component, so the upload must contain matrix columns.
    let mut projection = identity();
    projection[0][0] = 0.5;
    projection[3][0] = 0.25;
    let scene = Offscreen3dScene::new(64, 64, projection, clip_triangle(), vec![0, 1, 2], vec![identity()])
        .expect("asymmetric projection scene");
    let frame = renderer.render(&scene).expect("asymmetric projection GPU render");
    assert_eq!(frame.object_id(40, 32), Some(1), "centre of shifted triangle must be visible");
    assert_eq!(frame.object_id(40, 36), Some(1), "right side of shifted triangle must be visible");
    assert_eq!(frame.object_id(26, 32), Some(0), "old row-major upload shifted the triangle left");
    assert_eq!(frame.object_id(40, 46), Some(1), "bottom centre of shifted triangle must be visible");
}
