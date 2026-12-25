use geometry::Rgba;
use media_gpu_port::{GpuImage, VoxelGpuPort, capabilities};
use media_voxel::{Shading, VoxelGrid, preview};

fn cube_preview() -> media_voxel::VoxelPreview {
    let mut grid = VoxelGrid::new();
    for x in 0..2 {
        for y in 0..2 {
            for z in 0..2 {
                grid.set([x, y, z], Rgba([220, 40, 40, 255]));
            }
        }
    }
    preview(&grid, 48, 48, Rgba([16, 24, 32, 255]), Shading::default())
}

#[test]
fn capability_report_never_claims_unimplemented_features() {
    let caps = capabilities();
    assert!(caps.vertex_buffers && caps.offscreen_targets && caps.readback);
    assert!(!caps.indexed_draw && !caps.instancing && !caps.depth_target);
    assert!(!caps.integer_ids && !caps.device_loss_recovery);
}

#[test]
fn real_d3d12_vertex_offscreen_readback_or_explicit_unavailable() {
    let plan = cube_preview();
    match VoxelGpuPort::open() {
        Ok(mut port) => {
            let image: GpuImage = port.render_preview(&plan).expect("real D3D12 readback");
            eprintln!("GPU_EVIDENCE=ok backend={} size={}x{} bytes={}", image.backend, image.width, image.height, image.rgba.len());
            assert_eq!((image.width, image.height), (48, 48));
            assert_eq!(image.rgba.len(), 48 * 48 * 4);
            assert_eq!(image.backend, "d3d12");
            let colored = (0..48)
                .flat_map(|y| (0..48).map(move |x| (x, y)))
                .filter_map(|(x, y)| image.pixel(x, y))
                .any(|pixel| pixel[0] > 150 && pixel[1] < 120 && pixel[2] < 120 && pixel[3] > 0);
            assert!(colored, "真实 GPU 读回必须包含红色体素像素");
            assert_ne!(image.pixel(47, 47).expect("corner"), [0, 0, 0, 0], "背景三角形必须被绘制");
        }
        Err(error) => {
            let message = error.to_string();
            eprintln!("GPU_EVIDENCE=unavailable {message}");
            assert!(message.starts_with("gpu unavailable:"), "GPU 不可用必须显式报错，不能静默 CPU 冒充: {message}");
        }
    }
}

#[test]
fn unimplemented_gpu_features_fail_explicitly() {
    if let Ok(mut port) = VoxelGpuPort::open() {
        assert_eq!(port.render_indexed().unwrap_err().to_string(), "gpu feature unsupported: indexed_draw");
        assert_eq!(port.render_instanced().unwrap_err().to_string(), "gpu feature unsupported: instancing");
        assert_eq!(port.render_depth().unwrap_err().to_string(), "gpu feature unsupported: depth_target");
        assert_eq!(port.render_integer_ids().unwrap_err().to_string(), "gpu feature unsupported: integer_ids");
        assert_eq!(port.recover_device_loss().unwrap_err().to_string(), "gpu feature unsupported: device_loss_recovery");
    }
}