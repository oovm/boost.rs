//! RA3 GPU 代理布局的真实高度深度、朝向与对象 ID 读回合同测试。

use sparkle_harness::Dx12Offscreen3dRenderer;
use sparkle_ra3::{
    MapExtent, PROXY_FAR_DEPTH, PROXY_HALF_EXTENT, PROXY_NEAR_DEPTH, Ra3Scene, SceneAxes, SceneGameplay, SceneObject, build_gpu_proxy_scene,
    proxy_depth, world_z_range,
};

fn object(type_name: &str, world_x: f32, world_y: f32, world_z: f32, angle: f32) -> SceneObject {
    SceneObject { type_name: type_name.to_string(), world_x, world_y, world_z, angle, gameplay: SceneGameplay::default() }
}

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
        terrain: None,
        objects,
    }
}

#[test]
fn gpu_proxy_uses_object_height_for_depth_and_angle_for_rotation() {
    let scene = scene_with(vec![object("A", 10.5, 50.5, 5.0, 0.0), object("B", 32.0, 32.0, 25.0, std::f32::consts::FRAC_PI_4)]);
    assert_eq!(world_z_range(&scene), (5.0, 25.0));
    let proxy = build_gpu_proxy_scene(&scene).expect("proxy scene");
    assert_eq!(proxy.width, 64);
    assert_eq!(proxy.height, 64);
    assert_eq!(proxy.vertices.len(), 4);
    assert_eq!(proxy.indices.len(), 6);
    assert_eq!(proxy.instances.len(), scene.objects.len());
    let scale_x = PROXY_HALF_EXTENT * 2.0 / 64.0;
    let scale_y = PROXY_HALF_EXTENT * 2.0 / 64.0;
    // 第一对象：世界 (10.5,50.5) -> 图像 (10.5,13.5)；z=5 为最低高度，深度取远端值，朝向 0 不旋转。
    let first = proxy.instances[0];
    let image_x = 10.5f32;
    let image_y = 13.5f32;
    let expected_x = 2.0 * image_x / 64.0 - 1.0;
    let expected_y = 1.0 - 2.0 * image_y / 64.0;
    assert!((first[3][0] - expected_x).abs() < 1e-6);
    assert!((first[3][1] - expected_y).abs() < 1e-6);
    assert!((first[3][2] - PROXY_FAR_DEPTH).abs() < 1e-6);
    assert!((first[0][0] - scale_x).abs() < 1e-6 && first[0][1].abs() < 1e-6);
    assert!(first[1][0].abs() < 1e-6 && (first[1][1] - scale_y).abs() < 1e-6);
    // 第二对象：z=25 为最高高度，深度取近端值且比第一对象更近；45° 朝向进入旋转矩阵。
    let second = proxy.instances[1];
    assert!((second[3][2] - PROXY_NEAR_DEPTH).abs() < 1e-6);
    assert!(second[3][2] < first[3][2]);
    let (sin, cos) = (std::f32::consts::FRAC_PI_4.sin(), std::f32::consts::FRAC_PI_4.cos());
    assert!((second[0][0] - scale_x * cos).abs() < 1e-6);
    assert!((second[0][1] - scale_y * sin).abs() < 1e-6);
    assert!((second[1][0] + scale_x * sin).abs() < 1e-6);
    assert!((second[1][1] - scale_y * cos).abs() < 1e-6);
    // 线性映射、夹紧与退化高度。
    assert!((proxy_depth(15.0, 5.0, 25.0) - 0.5).abs() < 1e-6);
    assert!((proxy_depth(-100.0, 5.0, 25.0) - PROXY_FAR_DEPTH).abs() < 1e-6);
    assert!((proxy_depth(100.0, 5.0, 25.0) - PROXY_NEAR_DEPTH).abs() < 1e-6);
    assert!((proxy_depth(7.0, 7.0, 7.0) - 0.5).abs() < 1e-6);
}

#[test]
fn gpu_proxy_empty_or_non_finite_layout_is_rejected_before_device_use() {
    assert!(proxy_depth(0.0, 0.0, 70.0).is_finite() && proxy_depth(0.0, 0.0, 70.0) > 0.0 && proxy_depth(0.0, 0.0, 70.0) < 1.0);
    let empty = scene_with(Vec::new());
    assert_eq!(world_z_range(&empty), (0.0, 0.0));
    // 空对象没有任何实例，必须在构造阶段拒绝，避免提交伪几何或空绘制。
    let error = build_gpu_proxy_scene(&empty).expect_err("空布局不能构造 GPU 场景");
    assert!(error.to_string().contains("at least one instance"));
    let mut non_finite = scene_with(vec![object("Broken", 32.0, 32.0, 0.0, 0.0)]);
    non_finite.objects[0].world_z = f32::NAN;
    let error = build_gpu_proxy_scene(&non_finite).expect_err("非有限高度不能构造 GPU 场景");
    assert!(error.to_string().contains("非有限"));
}

#[test]
fn gpu_proxy_depth_and_id_pick_uses_real_height_for_overlapping_objects() {
    let Ok(mut renderer) = Dx12Offscreen3dRenderer::new()
    else {
        eprintln!("跳过：没有可用 DX12 适配器");
        return;
    };
    let scene = scene_with(vec![object("LowObject", 32.0, 32.0, 0.0, 0.0), object("HighObject", 32.0, 32.0, 70.0, 0.0)]);
    let proxy = build_gpu_proxy_scene(&scene).expect("proxy scene");
    let frame = renderer.render(&proxy).expect("GPU proxy render");
    let (opaque, identified) = frame.coverage_counts();
    assert!(opaque > 0, "代理面片必须覆盖至少一个像素");
    assert_eq!(opaque, identified, "颜色覆盖与 ID 覆盖必须逐像素一致");
    assert_eq!(frame.instances, 2);
    assert_eq!(frame.draw_calls, 1);
    assert_eq!(frame.triangles, 2, "代理面片由两个三角形组成");
    // 两个对象平面位置相同：CPU 等距拾取按较低索引选 0；GPU 必须按真实高度让索引 1（z=70）胜出。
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
    let scene = scene_with(vec![object("Isolated", 10.5, 50.5, 0.0, 0.0)]);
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
