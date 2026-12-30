//! 将零窗口离屏渲染的读回帧写成 PNG，用于验收取证。
//!
//! 场景使用 Sparkle 原生的四边形绘制列表语义，由 DX12 `ResidentScene`
//! 负责几何/材质实例、深度排序和颜色读回。
//!
//! 用法：`cargo run -p sparkle-harness --example offscreen_png -- <输出目录>`

use sparkle_harness::{Dx12OffscreenRenderer, OffscreenQuad, OffscreenRenderer, OffscreenScene};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::args()
        .nth(1)
        .ok_or("usage: offscreen_png <output-dir>")?;
    let mut renderer = Dx12OffscreenRenderer::new()?;
    let (w, h) = (1280u32, 720u32);
    let quads = vec![
        OffscreenQuad::new([80.0, 80.0], [600.0, 360.0], [0.15, 0.70, 0.45, 1.0]),
        OffscreenQuad::new([680.0, 120.0], [1200.0, 600.0], [0.90, 0.35, 0.25, 1.0]),
    ];
    let scene = OffscreenScene::new(w, h, [0.08, 0.14, 0.24, 1.0], quads)?;
    let frame = renderer.render(&scene)?;
    let path = std::path::Path::new(&dir).join("sparkle-offscreen-1280x720.png");
    frame.write_png(&path)?;
    println!(
        "{{\"schema\":\"sparkle.harness.offscreen/v1\",\"backend\":\"hardware-backend-dx12\",\"device\":\"{}\",\"submit_seq\":{},\"readback_seq\":{},\"width\":{},\"height\":{},\"bytes\":{},\"visible_pixels\":{},\"opaque_black_pixels\":{},\"digest\":\"{:016x}\",\"png\":\"{}\"}}",
        frame.device.replace('\\', "\\\\").replace('"', "\\\""),
        frame.submit_seq,
        frame.readback_seq,
        frame.width,
        frame.height,
        frame.pixels.len(),
        frame.visible_pixel_count(),
        frame.opaque_black_pixel_count(),
        frame.digest(),
        path.display()
    );
    Ok(())
}