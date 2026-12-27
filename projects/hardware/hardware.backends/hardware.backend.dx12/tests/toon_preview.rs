#![cfg(windows)]

use hardware_backend_dx12::{Dx12Backend, PreviewBatch, PreviewRequest, PreviewVertex};

fn device() -> Option<Dx12Backend> {
    match Dx12Backend::new() {
        Ok(device) => Some(device),
        Err(error) if std::env::var_os("REQUIRE_HARDWARE_DX12").is_none() => {
            eprintln!("no hardware D3D12 for Toon test: {error}");
            None
        }
        Err(error) => panic!("hardware required: {error}"),
    }
}

fn triangle(depth: f32, uv: [f32; 2]) -> [PreviewVertex; 3] {
    [[-0.8, -0.75], [0.8, -0.75], [-0.8, 0.75]].map(|[x, y]| PreviewVertex {
        clip: [x, y, depth, 1.0], normal: [0.0, 0.0, 1.0], uv, world: [x,y,depth],
    })
}

fn batch(first: u32, base: [f32; 4], mode: u32) -> PreviewBatch {
    PreviewBatch {
        indices: first..first + 3, base, image: [0; 3], alpha_mode: mode, cutoff: 0.5,
        double_sided: true, mask: [0; 3], mask_channel: 0, patch_color: [0.0; 4],
        lobes: [0.5, 1.0, 0.25, 0.0], surface: [0.0; 4], roughness_image: [0; 4], normal_image: [0; 3], hair_image: [0; 3], role: 0, forward: [0.0,0.0,1.0], regions: Vec::new(),
    }
}

fn pixel(rgba: &[u16], x: usize, y: usize) -> [u16; 4] {
    rgba[(y * 64 + x) * 4..][..4].try_into().unwrap()
}

#[test]
fn textured_draw_partial_coverage_and_top_left_image_origin_on_hardware() {
    let Some(mut gpu) = device() else { return; };
    let verts = triangle(0.5, [0.5, 0.75]);
    let top_red_bottom_blue = [255, 0, 0, 255, 0, 0, 255, 255];
    let mut surface = batch(0, [1.0; 4], 0);
    surface.image = [0, 1, 2];
    let batches = [surface];
    let mut request = PreviewRequest {
        size: [64, 64], samples: 1, background: [0.0; 4], light: [0.0, 0.0, 1.0, 0.0], look: 0, diagnostic: 0, shadows: false, portrait: false,
        view: [0.0,0.0,1.0,0.0], studio: [0.0,0.0,1.0,0.0],
        toon: [1.0,1.0,1.0,0.0], accents: [3.0,1.0,1.0,1.0], post: [0.0; 2],
        vertices: &verts, indices: &[0, 1, 2], batches: &batches, atlas: &top_red_bottom_blue,
    };
    let single = gpu.render_toon_preview(&request).unwrap();
    request.samples = 4;
    let multi = gpu.render_toon_preview(&request).unwrap();
    assert_eq!(single.samples, 1);
    assert_eq!(multi.samples, 4);
    assert_eq!(pixel(&single.rgba, 10, 48), [65535, 0, 0, 65535]);
    assert_eq!(pixel(&multi.rgba, 10, 48), [65535, 0, 0, 65535]);
    assert!(single.rgba.chunks_exact(4).all(|p| p[3] == 0 || p[3] == 65535));
    let partial = multi.rgba.chunks_exact(4).filter(|p| p[3] > 0 && p[3] < 65535).count();
    assert!(partial > 32, "partial coverage pixels: {partial}");
    eprintln!("adapter={} partial_coverage={partial}", gpu.adapter_name());
}

#[test]
fn blends_sorted_layers_in_linear_space_and_reports_overflow() {
    let Some(mut gpu) = device() else { return; };
    let verts = [triangle(0.15, [0.0; 2]), triangle(0.30, [0.0; 2]), triangle(0.60, [0.0; 2]), triangle(0.80, [0.0; 2])].concat();
    let triangles = [
        batch(0, [1.0, 1.0, 1.0, 0.0], 2),  // zero alpha must not occlude
        batch(3, [1.0, 0.0, 0.0, 0.5], 2),
        batch(6, [0.0, 1.0, 0.0, 0.5], 2),
        batch(9, [0.0, 0.0, 1.0, 1.0], 0),
    ];
    let reverse = triangles.clone().into_iter().rev().collect::<Vec<_>>();
    let mut request = PreviewRequest {
        size: [64, 64], samples: 4, background: [0.0; 4], light: [0.0, 0.0, 1.0, 0.0],
        look: 0, diagnostic: 0, shadows: false, portrait: false, view: [0.0,0.0,1.0,0.0], studio: [0.0,0.0,1.0,0.0],
        toon: [1.0,1.0,1.0,0.0], accents: [3.0,1.0,1.0,1.0], post: [0.0; 2],
        vertices: &verts, indices: &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11], batches: &triangles, atlas: &[],
    };
    let normal = gpu.render_toon_preview(&request).unwrap();
    request.batches = &reverse;
    let reversed = gpu.render_toon_preview(&request).unwrap();
    assert_eq!(normal.rgba, reversed.rgba);
    let actual = pixel(&normal.rgba, 10, 48);
    for (got, expected) in actual.into_iter().zip([32768, 16384, 16384, 65535]) {
        assert!(got.abs_diff(expected) <= 2, "{actual:?}");
    }
    let mut verts = Vec::new();
    let mut batches = Vec::new();
    for layer in 0..9 {
        verts.extend(triangle(0.1 + 0.08 * layer as f32, [0.0; 2]));
        batches.push(batch(layer * 3, [0.2, 0.3, 0.4, 0.2], 2));
    }
    let indices: Vec<_> = (0..27).collect();
    request.vertices = &verts;
    request.indices = &indices;
    request.batches = &batches;
    let error = gpu.render_toon_preview(&request).err().expect("a ninth layer must be reported");
    assert!(error.to_string().contains("exceeds 8 layers"), "{error}");
}

#[test]
fn shadow_visibility_uses_world_space_and_cutout_coverage_on_hardware() {
    let Some(mut gpu) = device() else { return; };
    let receiver = triangle(0.5,[0.25,0.5]);
    let blocker = triangle(1.0,[0.25,0.5]).map(|mut v| {
        v.clip[0] += 3.0; // Outside the camera, but still between receiver and key.
        v
    });
    let vertices = [receiver,blocker].concat();
    let mut cutout = batch(3,[1.0; 4],1);
    cutout.image = [0,1,1];
    let batches = [batch(0,[1.0; 4],0),cutout];
    let mut request = PreviewRequest {
        size: [64,64], samples: 4, background: [0.0; 4],
        light: [0.0,0.0,1.0,0.3], look: 3, diagnostic: 9, shadows: true, portrait: false,
        view: [0.0,0.0,1.0,0.0], studio: [0.0,0.0,1.0,0.0],
        toon: [1.0,1.0,1.0,0.0], accents: [3.0,1.0,1.0,1.0], post: [0.0; 2],
        vertices: &vertices, indices: &[0,1,2,3,4,5], batches: &batches, atlas: &[255;4],
    };
    assert_eq!(pixel(&gpu.render_toon_preview(&request).unwrap().rgba,10,48), [0,0,0,0x3c00]);
    request.atlas = &[255,255,255,0];
    assert_eq!(pixel(&gpu.render_toon_preview(&request).unwrap().rgba,10,48), [0x3c00;4]);
    request.atlas = &[255;4];
    request.shadows = false;
    assert_eq!(pixel(&gpu.render_toon_preview(&request).unwrap().rgba,10,48), [0x3c00;4]);
}

#[test]
fn portrait_consumes_linear_normal_and_hair_direction_maps_on_hardware() {
    let Some(mut gpu) = device() else { return; };
    let verts = triangle(0.5,[0.0;2]).map(|mut v| {
        v.uv = [(v.world[0]+1.0)*0.5,(v.world[1]+1.0)*0.5];
        v
    });
    let mut surface = batch(0,[0.4,0.35,0.30,1.0],0);
    surface.normal_image = [0,1,1];
    let normal_batch = [surface.clone()];
    let mut request = PreviewRequest {
        size: [64,64], samples: 4, background: [0.0;4],
        light: [0.6,0.0,0.8,0.4], look: 2, diagnostic: 3, shadows: false, portrait: true,
        view: [0.0,0.0,1.0,0.0], studio: [0.0,0.0,2.2,0.0],
        toon: [1.0,1.0,1.0,0.0], accents: [3.0,1.0,1.0,1.0], post: [0.0;2],
        vertices: &verts, indices: &[0,1,2], batches: &normal_batch, atlas: &[255,128,255,255],
    };
    let tilted = pixel(&gpu.render_toon_preview(&request).unwrap().rgba,10,48);
    assert!(tilted[0] > 0x3a00 && tilted[1].abs_diff(0x3800) < 16 && tilted[3] == 0x3c00,"{tilted:?}");
    surface.normal_image = [0;3];
    surface.hair_image = [0,1,1];
    surface.role = 2;
    let hair_batch = [surface];
    request.batches = &hair_batch;
    request.diagnostic = 6;
    // Rotating a rough strand ninety degrees lowers response for the same
    // oblique half vector whose projection points along the U axis.
    request.atlas = &[255,128,0,255];
    let along = pixel(&gpu.render_toon_preview(&request).unwrap().rgba,10,48);
    request.atlas = &[128,255,0,255];
    let across = pixel(&gpu.render_toon_preview(&request).unwrap().rgba,10,48);
    assert!(along[0] > across[0],"{along:?} {across:?}");
    assert_eq!(along[3],across[3]);
}

#[test]
fn appearance_gpu_preserves_hdr_and_tracks_the_view_and_light() {
    let Some(mut gpu) = device() else { return; };
    let verts = triangle(0.5, [0.0; 2]);
    let mut surface = batch(0, [0.3,0.2,0.1,1.0], 0);
    surface.lobes = [0.50, 1.0, 0.24, 0.32];
    let batches = [surface];
    let mut req = PreviewRequest {
        size: [64,64], samples: 4, background: [0.0; 4],
        light: [0.0,0.0,1.0,0.2], view: [0.0,0.0,1.0,0.0],
        studio: [0.0,0.0,4.0,0.0], toon: [0.9,0.9,1.0,0.02], accents: [3.0,1.0,1.0,1.0],
        look: 1, diagnostic: 0, shadows: false, portrait: false, vertices: &verts, indices: &[0,1,2], batches: &batches, atlas: &[], post: [0.0; 2],
    };
    let mut same_setup = Vec::new();
    for kind in 1..=3 {
        req.look = kind;
        let frame = gpu.render_toon_preview(&req).unwrap();
        assert!(frame.hdr && frame.samples == 4);
        same_setup.push(frame.rgba);
    }
    // At head-on incidence the two physical looks share the same response.
    // A tilted light must distinguish their respective diffuse models.
    assert_ne!(same_setup[0], same_setup[1]);
    let peak = pixel(&same_setup[1], 10, 48);
    assert!(peak[0] > 0x3c00, "linear head-on HDR peak: {peak:?}");
    // At N=V=L, Smith G is exactly 1 and Fresnel is exactly F0. Check
    // absolute output against the normal-incidence closed form, not a second render.
    let half = |bits: u16| (1.0 + f64::from(bits & 1023)/1024.0) * 2f64.powi(i32::from((bits >> 10) & 31)-15);
    let pi = std::f64::consts::PI;
    let specular = 0.04 * (0.68 / 0.50f64.powi(4) + 0.32 / 0.24f64.powi(4)) / (4.0*pi);
    let expected = 4.0*(specular+0.3*0.96/pi) + 0.3*0.96*0.2*0.67;
    assert!((half(peak[0])-expected).abs() < 0.003, "{peak:?} expected red {expected}");
    req.look = 2;
    req.view = [0.6,0.0,0.8,0.0];
    let moved_view = gpu.render_toon_preview(&req).unwrap();
    assert!(pixel(&moved_view.rgba, 10,48)[0] < peak[0]);
    req.view = [0.0,0.0,1.0,0.0];
    req.light = [0.6,0.0,0.8,0.2];
    let tilted_layered = gpu.render_toon_preview(&req).unwrap();
    req.look = 3;
    let tilted_continuous = gpu.render_toon_preview(&req).unwrap();
    assert_ne!(tilted_layered.rgba, tilted_continuous.rgba);
    assert!(pixel(&tilted_layered.rgba, 10,48)[0] < peak[0]);
    req.look = 2;
    req.light = [0.0,0.0,1.0,0.2];
    req.studio = [0.3,0.4,4.0,0.0];
    let broad_light = gpu.render_toon_preview(&req).unwrap();
    assert!(pixel(&broad_light.rgba, 10,48)[0] < peak[0]);
    let mut broad_only = batches.clone();
    broad_only[0].lobes[3] = 0.0;
    req.batches = &broad_only;
    req.studio = [0.0,0.0,4.0,0.0];
    let broad = gpu.render_toon_preview(&req).unwrap();
    let mut narrow_only = batches.clone();
    narrow_only[0].lobes[3] = 1.0;
    req.batches = &narrow_only;
    let narrow = gpu.render_toon_preview(&req).unwrap();
    assert!(pixel(&broad.rgba, 10,48)[0] < peak[0] && pixel(&narrow.rgba, 10,48)[0] > peak[0]);
    req.post = [0.15,0.0];
    let bloom = gpu.render_toon_preview(&req).unwrap();
    assert!(pixel(&bloom.rgba, 10,48)[0] > pixel(&narrow.rgba, 10,48)[0]);
    assert!(bloom.rgba.chunks_exact(4).zip(narrow.rgba.chunks_exact(4)).all(|(a,b)| a[3] == b[3]));
    req.look = 1;
    req.post = [0.0,1.1];
    let outline = gpu.render_toon_preview(&req).unwrap();
    assert_ne!(outline.rgba, same_setup[0]);
    assert!(outline.rgba.chunks_exact(4).zip(same_setup[0].chunks_exact(4)).all(|(a,b)| a[3] == b[3]));
    eprintln!("{}: HDR, three looks, lobe endpoints, view, light and angular area respond", gpu.adapter_name());
}
