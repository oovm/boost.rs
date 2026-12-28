//! 将零窗口 DX12 离屏渲染的读回帧写成 PNG，用于验收取证。
//!
//! 用法：`cargo run -p sparkle-harness --example offscreen_png -- <输出目录>`

use sparkle_harness::{Dx12OffscreenRenderer, OffscreenRenderer, OffscreenScene, OffscreenVertex};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::args()
        .nth(1)
        .ok_or("usage: offscreen_png <output-dir>")?;
    let mut renderer = Dx12OffscreenRenderer::new()?;
    let (w, h) = (1280u32, 720u32);
    let quad = |x0: f32, y0: f32, x1: f32, y1: f32, c: [f32; 4]| {
        vec![
            OffscreenVertex::new([x0, y0], c),
            OffscreenVertex::new([x1, y0], c),
            OffscreenVertex::new([x1, y1], c),
            OffscreenVertex::new([x0, y0], c),
            OffscreenVertex::new([x1, y1], c),
            OffscreenVertex::new([x0, y1], c),
        ]
    };
    let scene = OffscreenScene::new(
        w,
        h,
        quad(0.0, 0.0, 1280.0, 720.0, [0.08, 0.14, 0.24, 1.0])
            .into_iter()
            .chain(quad(80.0, 80.0, 600.0, 360.0, [0.15, 0.70, 0.45, 1.0]))
            .chain(quad(680.0, 120.0, 1200.0, 600.0, [0.90, 0.35, 0.25, 1.0]))
            .collect(),
    )?;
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
