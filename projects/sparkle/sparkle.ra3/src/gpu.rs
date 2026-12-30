//! RA3 对象的 GPU 深度与对象 ID 代理场景。
//!
//! 每个只读地图对象按其统一坐标合同的图像位置生成一个小型代理面片，经 Sparkle 通用
//! 三维离屏合同写入颜色、深度和 `R32_UINT` 对象 ID 三个目标。面片朝向取对象真实
//! `angle`，深度由对象真实 `worldZ` 在场景高度范围内线性映射（高度越高越近）；面片形状、
//! 尺寸与颜色仍是布局代理，不代表原版模型几何或原版相机渲染。

use sparkle_harness::{HarnessError, Offscreen3dScene, OffscreenVertex3d};

use crate::Ra3Scene;

/// 本代理布局输出标识；v2 起深度与朝向分别来自真实 `worldZ` 与 `angle`。
pub const GPU_PROXY_SCHEMA: &str = "ra3.gpu-depth-proxy/v2";
/// 代理面片在图像上的半边长（图像像素）。
pub const PROXY_HALF_EXTENT: f32 = 1.25;
/// 代理面片颜色（直通 RGBA）；颜色只用于显示覆盖，对象身份以 ID 目标为准。
pub const PROXY_COLOR: [f32; 4] = [0.85, 0.36, 0.12, 1.0];
/// 最高对象映射到的近端 NDC 深度。
pub const PROXY_NEAR_DEPTH: f32 = 0.1;
/// 最低对象映射到的远端 NDC 深度。
pub const PROXY_FAR_DEPTH: f32 = 0.9;

/// 由对象真实高度计算 NDC 深度（越小越近）。
///
/// `world_z` 在场景 `[min_world_z, max_world_z]` 内线性映射到 `[0.9, 0.1]`；高度越高峰值
/// 越小、越靠近视点。全部对象同高时返回 `0.5`，同高对象由提交顺序稳定决定由哪一个先写深度。
pub fn proxy_depth(world_z: f32, min_world_z: f32, max_world_z: f32) -> f32 {
    if !world_z.is_finite() || !min_world_z.is_finite() || !max_world_z.is_finite() {
        return 0.5;
    }
    let span = max_world_z - min_world_z;
    if !(span > 0.0) {
        return 0.5;
    }
    let t = ((world_z - min_world_z) / span).clamp(0.0, 1.0);
    PROXY_FAR_DEPTH - (PROXY_FAR_DEPTH - PROXY_NEAR_DEPTH) * t
}

/// 场景对象的真实世界高度范围；空场景或没有有限高度时返回 `(0, 0)`。
pub fn world_z_range(scene: &Ra3Scene) -> (f32, f32) {
    let mut min_z = f32::INFINITY;
    let mut max_z = f32::NEG_INFINITY;
    for object in &scene.objects {
        if object.world_z.is_finite() {
            min_z = min_z.min(object.world_z);
            max_z = max_z.max(object.world_z);
        }
    }
    if min_z.is_finite() && max_z.is_finite() {
        (min_z, max_z)
    }
    else {
        (0.0, 0.0)
    }
}

/// 把 RA3 只读布局构造成 GPU 三维代理场景；实例下标与对象下标一一对应。
pub fn build_gpu_proxy_scene(scene: &Ra3Scene) -> Result<Offscreen3dScene, HarnessError> {
    let width = scene.map.width;
    let height = scene.map.height;
    if width == 0 || height == 0 {
        return Err(HarnessError::Scenario("地图尺寸必须大于零".to_string()));
    }
    for (index, object) in scene.objects.iter().enumerate() {
        if ![object.world_x, object.world_y, object.world_z, object.angle].iter().all(|value| value.is_finite()) {
            return Err(HarnessError::Scenario(format!("objects[{index}] 含非有限坐标、高度或朝向")));
        }
    }
    let vertices = vec![
        OffscreenVertex3d::new([-1.0, -1.0, 0.0], PROXY_COLOR),
        OffscreenVertex3d::new([1.0, -1.0, 0.0], PROXY_COLOR),
        OffscreenVertex3d::new([1.0, 1.0, 0.0], PROXY_COLOR),
        OffscreenVertex3d::new([-1.0, 1.0, 0.0], PROXY_COLOR),
    ];
    let indices = vec![0, 1, 2, 0, 2, 3];
    let scale_x = PROXY_HALF_EXTENT * 2.0 / width as f32;
    let scale_y = PROXY_HALF_EXTENT * 2.0 / height as f32;
    let (min_z, max_z) = world_z_range(scene);
    let mut instances = Vec::with_capacity(scene.objects.len());
    for object in &scene.objects {
        let (image_x, image_y) = scene.world_to_image(object.world_x, object.world_y);
        let ndc_x = 2.0 * image_x / width as f32 - 1.0;
        let ndc_y = 1.0 - 2.0 * image_y / height as f32;
        let depth = proxy_depth(object.world_z, min_z, max_z);
        let (sin, cos) = (object.angle.sin(), object.angle.cos());
        // 局部 [-1,1]² 先按世界 XY 平面角度绕视轴旋转，再按图像宽高转 NDC；
        // 世界 Y 向上对应 NDC Y 向上，所以旋转后的 Y 项不反号。
        instances.push([
            [scale_x * cos, scale_y * sin, 0.0, 0.0],
            [-scale_x * sin, scale_y * cos, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [ndc_x, ndc_y, depth, 1.0],
        ]);
    }
    let identity = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    Offscreen3dScene::new(width, height, identity, vertices, indices, instances)
        .map_err(|error| HarnessError::Scenario(error.to_string()))
}