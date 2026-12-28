//! RA3 布局的 GPU 深度与对象 ID 代理场景。
//!
//! 每个只读地图对象按其统一坐标合同的图像位置生成一个小型屏幕对齐代理面片，
//! 经 Sparkle 通用三维离屏合同写入颜色、深度和 `R32_UINT` 对象 ID 三个目标。
//! 面片深度是稳定的布局代理深度，不代表原版模型高度或完整三维渲染。

use sparkle_harness::{HarnessError, Offscreen3dScene, OffscreenVertex3d};

use crate::Ra3Scene;

/// 本代理布局输出标识。
pub const GPU_PROXY_SCHEMA: &str = "ra3.gpu-depth-proxy/v1";
/// 代理面片在图像上的半边长（图像像素）。
pub const PROXY_HALF_EXTENT: f32 = 1.25;
/// 代理面片颜色（直通 RGBA）；颜色只用于显示覆盖，对象身份以 ID 目标为准。
pub const PROXY_COLOR: [f32; 4] = [0.85, 0.36, 0.12, 1.0];

/// 稳定布局代理深度（NDC 深度，越小越近）。
///
/// 该值仅用于让重叠代理产生可重复的 GPU 深度竞争，不是游戏对象高度。
pub fn proxy_depth(instance_index: u32) -> f32 {
    let phase = ((u64::from(instance_index) * 37 + 17) % 101) as f32 / 100.0;
    0.75 - 0.5 * phase
}

/// 把 RA3 只读布局构造成 GPU 三维代理场景；实例下标与对象下标一一对应。
pub fn build_gpu_proxy_scene(scene: &Ra3Scene) -> Result<Offscreen3dScene, HarnessError> {
    let width = scene.map.width;
    let height = scene.map.height;
    if width == 0 || height == 0 {
        return Err(HarnessError::Scenario("地图尺寸必须大于零".to_string()));
    }
    let vertices = vec![
        OffscreenVertex3d::new([-1.0, -1.0, 0.0], PROXY_COLOR),
        OffscreenVertex3d::new([1.0, -1.0, 0.0], PROXY_COLOR),
        OffscreenVertex3d::new([1.0, 1.0, 0.0], PROXY_COLOR),
        OffscreenVertex3d::new([-1.0, 1.0, 0.0], PROXY_COLOR),
    ];
    let indices = vec![0, 1, 2, 0, 2, 3];
    let half_width = PROXY_HALF_EXTENT * 2.0 / width as f32;
    let half_height = PROXY_HALF_EXTENT * 2.0 / height as f32;
    let mut instances = Vec::with_capacity(scene.objects.len());
    for (index, object) in scene.objects.iter().enumerate() {
        let (image_x, image_y) = scene.world_to_image(object.world_x, object.world_y);
        let ndc_x = 2.0 * image_x / width as f32 - 1.0;
        let ndc_y = 1.0 - 2.0 * image_y / height as f32;
        let depth = proxy_depth(index as u32);
        instances.push([
            [half_width, 0.0, 0.0, 0.0],
            [0.0, half_height, 0.0, 0.0],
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