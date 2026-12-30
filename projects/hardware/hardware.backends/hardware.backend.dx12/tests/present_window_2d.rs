//! Headless-safe smoke test for the DX12 2D window presenter.
//!
//! The window is created hidden so the test never steals focus or shows UI on
//! the desktop; it still exercises the real win32 window, DXGI flip-model swap
//! chain, FXC shader compilation, pipeline state and `Present`.

use hardware_backend_dx12::present::{
    Batch2d, PresentConfig2d, PresentFrame2d, PresentVertex2d, TextureUpload2d, Window2d,
};

fn vertex(x: f32, y: f32, u: f32, v: f32, color: [f32; 4]) -> PresentVertex2d {
    PresentVertex2d { position: [x, y], uv: [u, v], color }
}

#[test]
fn hidden_window_presents_solid_and_textured_frame() {
    let mut window = Window2d::new(&PresentConfig2d {
        title: "sparkle-dx12-present-smoke".into(),
        width: 96,
        height: 64,
        visible: false,
    })
    .expect("hidden DX12 window must open");
    let (w, h) = window.size();
    assert_eq!((w, h), (96, 64));

    let quad = [
        vertex(8.0, 8.0, 0.0, 0.0, [1.0, 0.0, 0.0, 1.0]),
        vertex(40.0, 8.0, 1.0, 0.0, [1.0, 0.0, 0.0, 1.0]),
        vertex(40.0, 40.0, 1.0, 1.0, [1.0, 0.0, 0.0, 1.0]),
        vertex(8.0, 8.0, 0.0, 0.0, [1.0, 0.0, 0.0, 1.0]),
        vertex(40.0, 40.0, 1.0, 1.0, [1.0, 0.0, 0.0, 1.0]),
        vertex(8.0, 40.0, 0.0, 1.0, [1.0, 0.0, 0.0, 1.0]),
    ];
    let texture = vec![
        255, 255, 255, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255,
    ];
    let textured = [
        vertex(48.0, 8.0, 0.0, 0.0, [1.0, 1.0, 1.0, 1.0]),
        vertex(88.0, 8.0, 1.0, 0.0, [1.0, 1.0, 1.0, 1.0]),
        vertex(88.0, 48.0, 1.0, 1.0, [1.0, 1.0, 1.0, 1.0]),
        vertex(48.0, 8.0, 0.0, 0.0, [1.0, 1.0, 1.0, 1.0]),
        vertex(88.0, 48.0, 1.0, 1.0, [1.0, 1.0, 1.0, 1.0]),
        vertex(48.0, 48.0, 0.0, 1.0, [1.0, 1.0, 1.0, 1.0]),
    ];

    window.pump_messages();
    let frame = PresentFrame2d {
        clear: [0.05, 0.06, 0.10, 1.0],
        textures: vec![TextureUpload2d { id: 7, width: 2, height: 2, rgba: texture.clone() }],
        released_textures: Vec::new(),
        batches: vec![
            Batch2d { texture: None, vertices: &quad },
            Batch2d { texture: Some(7), vertices: &textured },
        ],
    };
    window.present(&frame).expect("present solid and textured batches");
    window.present(&frame).expect("present second frame");
    let release = PresentFrame2d {
        clear: [0.05, 0.06, 0.10, 1.0],
        textures: Vec::new(),
        released_textures: vec![7],
        batches: vec![Batch2d { texture: None, vertices: &quad }],
    };
    window.present(&release).expect("release uploaded texture");
    let reused = PresentFrame2d {
        clear: [0.05, 0.06, 0.10, 1.0],
        textures: vec![TextureUpload2d { id: 8, width: 2, height: 2, rgba: texture }],
        released_textures: Vec::new(),
        batches: vec![Batch2d { texture: Some(8), vertices: &textured }],
    };
    window.present(&reused).expect("reuse descriptor for new texture after release");
    assert!(window.pump_messages(), "hidden window stays open until closed");
}