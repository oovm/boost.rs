//! RA3 GPU 代理布局的深度与对象 ID 读回合同测试。

use sparkle_harness::Dx12Offscreen3dRenderer;
use sparkle_ra3::{MapExtent, Ra3Scene, SceneAxes, SceneObject, build_gpu_proxy_scene, proxy_depth};

fn scene_with(objects: Vec<SceneObject>) -> Ra3Scene {
    Ra3Scene {
        map: MapExtent {
            width: 64,
            height: 64,
            border_width: 0,
            cell_world_size: 1.0,
            axes: SceneAxes {
                grid_x: "递增".to_string(),
                grid_y: "递增".to_string(),
                image_x: "递增".to_string(),
                image_y: "递减".to_string(),
                vertical_rule: "imageY=height-gridY".to_string(),
            },
        },
        objects,
    }
}

#[test]
fn gpu_proxy_layout_follows_coordinate_contract_one_instance_per_object() {
    let scene = scene_with(vec![
        SceneObject { type_name: "A".to_string(), world_x: 10.5, world_y: 50.5 },
        SceneObject { type_name: "B".to_string(), world_x: 32.0, world_y: 32.0 },
    ]);
    let proxy = build_gpu_proxy_scene(&scene).expect("proxy scene");
    assert_eq!(proxy.width, 64);
    assert_eq!(proxy.height, 64);
    assert_eq!(proxy.vertices.len(), 4);
    assert_eq!(proxy.indices.len(), 6);
    assert_eq!(proxy.instances.len(), scene.objects.len());
    // 第一对象：世界 (10.5,50.5) -> 图像 (10.5,13.5) -> NDC 左上附近。
    let first = proxy.instances[0];
    let image_x = 10.5f32;
    let image_y = 13.5f32;
    let expected_x = 2.0 * image_x / 64.0 - 1.0;
    let expected_y = 1.0 - 2.0 * image_y / 64.0;
    assert!((first[3][0] - expected_x).abs() < 1e-6);
    assert!((first[3][1] - expected_y).abs() < 1e-6);
    assert!((first[3][2] - proxy_depth(0)).abs() < f32::EPSILON);
    // 第二个实例下标 1 的稳定代理深度比第一个更近（值更小）。
    assert!(proxy_depth(1) < proxy_depth(0));
}

#[test]
fn gpu_proxy_empty_layout_is_rejected_before_device_use() {
    assert!(proxy_depth(0).is_finite() && proxy_depth(0) > 0.0 && proxy_depth(0) < 1.0);
    let empty = scene_with(Vec::new());
    // 空对象没有任何实例，必须在构造阶段拒绝，避免提交伪几何或空绘制。
    let error = build_gpu_proxy_scene(&empty).expect_err("空布局不能构造 GPU 场景");
    assert!(error.to_string().contains("at least one instance"));
}

#[test]
fn gpu_proxy_depth_and_id_pick_beats_cpu_tie_for_overlapping_objects() {
    let Ok(mut renderer) = Dx12Offscreen3dRenderer::new()
    else {
        eprintln!("跳过：没有可用 DX12 适配器");
        return;
    };
    let scene = scene_with(vec![
        SceneObject { type_name: "FarOrNear".to_string(), world_x: 32.0, world_y: 32.0 },
        SceneObject { type_name: "NearerProxy".to_string(), world_x: 32.0, world_y: 32.0 },
    ]);
    let proxy = build_gpu_proxy_scene(&scene).expect("proxy scene");
    let frame = renderer.render(&proxy).expect("GPU proxy render");
    let (opaque, identified) = frame.coverage_counts();
    assert!(opaque > 0, "代理面片必须覆盖至少一个像素");
    assert_eq!(opaque, identified, "颜色覆盖与 ID 覆盖必须逐像素一致");
    assert_eq!(frame.instances, 2);
    assert_eq!(frame.draw_calls, 1);
    assert_eq!(frame.triangles, 2, "代理面片由两个三角形组成");
    // 两个对象位置相同：CPU 等距拾取按较低索引选 0；GPU 深度更近的是索引 1，ID 读回必须选 1。
    assert_eq!(scene.pick_at_image(32.5, 32.5), Some(0));
    assert_eq!(frame.pick_instance(32, 32), Some(1));
    assert_eq!(frame.object_id(32, 32), Some(2));
    assert_eq!(frame.pixel(32, 32).map(|pixel| pixel[3]), Some(255));
    assert_eq!(frame.pick_instance(0, 0), None);
    assert_eq!(frame.object_id(0, 0), Some(0));
}

#[test]
fn gpu_proxy_single_object_picks_only_at_its_coordinate_image_pixel() {
    let Ok(mut renderer) = Dx12Offscreen3dRenderer::new()
    else {
        eprintln!("跳过：没有可用 DX12 适配器");
        return;
    };
    let scene = scene_with(vec![SceneObject { type_name: "Isolated".to_string(), world_x: 10.5, world_y: 50.5 }]);
    let proxy = build_gpu_proxy_scene(&scene).expect("proxy scene");
    let frame = renderer.render(&proxy).expect("GPU proxy render");
    // 图像 (10.5,13.5) 精确落在像素 (10,13) 的中心。
    assert_eq!(frame.pick_instance(10, 13), Some(0));
    assert_eq!(frame.object_id(10, 13), Some(1));
    assert_eq!(frame.pick_instance(0, 0), None);
    let (opaque, identified) = frame.coverage_counts();
    assert!(opaque >= 4, "至少覆盖对象周围若干像素，实际 {opaque}");
    assert_eq!(opaque, identified);
}