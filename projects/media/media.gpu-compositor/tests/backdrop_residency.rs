//! P0-D regression: the resident backdrop is registered in the prepare graph
//! before `prepare` allocates its buffer, and the host-frame bytes are written
//! only after that allocation.
//!
//! Pre-fix, the backdrop-on-src path (vignette) and `composite_quad` wrote the
//! BACKDROP buffer (resource 20) before `prepare`, so the first pass failed
//! with `resource 20 not allocated` at the upload stage.

#![cfg(all(feature = "dx12", target_os = "windows"))]

use media_gpu_compositor::{GpuCompositor, QuadFit, QuadPlacement};
use media_image::{Bitmap, Frame};

/// Open a hardware D3D12 compositor; return `None` on a software-only host so
/// the test skips rather than dispatching on a WARP adapter.
fn acquire() -> Option<GpuCompositor> {
    match GpuCompositor::new() {
        Ok(gpu) => Some(gpu),
        Err(error) => {
            let probe = media_gpu_compositor::probe_gpu();
            eprintln!("SKIP backdrop residency: {error} (probe: {})", probe.message);
            None
        }
    }
}

/// A deterministic 64×64 frame with structure in all channels.
fn sample_frame(w: u32, h: u32) -> Frame {
    let mut frame = Frame::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let p = ((y * w + x) as usize) * 4;
            frame.pixels[p] = ((x * 7 + y * 13) % 256) as u8;
            frame.pixels[p + 1] = ((x * 29 + y * 3) % 256) as u8;
            frame.pixels[p + 2] = ((x + y * 61) % 256) as u8;
            frame.pixels[p + 3] = 255;
        }
    }
    frame
}

#[test]
fn vignette_uploads_backdrop_on_the_first_pass() {
    let Some(mut gpu) = acquire() else { return };
    let mut frame = sample_frame(64, 64);
    gpu.vignette(&mut frame, 0.6)
        .expect("vignette first pass must upload the backdrop after prepare allocates it");
}

#[test]
fn composite_quad_uploads_backdrop_on_the_first_pass() {
    let Some(mut gpu) = acquire() else { return };
    let mut dst = sample_frame(64, 64);
    let rgba = vec![255u8; 8 * 8 * 4];
    let bitmap = Bitmap::new(8, 8, rgba);
    let placement = QuadPlacement {
        box_x: 0.1,
        box_y: 0.1,
        box_w: 0.5,
        box_h: 0.5,
        anchor: [0.5, 0.5],
        position: [0.5, 0.5],
        scale: 1.0,
        rotate_deg: 0.0,
        crop: None,
        fit: QuadFit::Stretch,
        alpha: 1.0,
        radius: 0.0,
    };
    gpu.composite_quad(&mut dst, &bitmap, &placement)
        .expect("composite_quad first pass must upload the backdrop after prepare allocates it");
}
