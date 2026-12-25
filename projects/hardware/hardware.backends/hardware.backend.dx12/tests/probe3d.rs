//! G0 probe: the D3D12 3D path must really draw indexed, instanced geometry with
//! a depth buffer and an integer id target, and agree with an analytic ray.

use hardware_backend_dx12::{Dx12Backend, Probe3dRequest, Vertex3d};
use hardware_emitter::emit_probe3d_dxbc;

fn open() -> Option<Dx12Backend> {
    match Dx12Backend::new() {
        Ok(backend) => Some(backend),
        Err(err) => {
            eprintln!("skip dx12 3D probe (no hardware D3D12 device): {err}");
            None
        }
    }
}

const IDENTITY: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// Depth inversion: `(x, y, z, 1) -> (x, y, 1 - z, 1)`.
const FLIP_Z: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, -1.0, 0.0], [0.0, 0.0, 1.0, 1.0]];

fn pixel_at(color: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
    let i = (y * width + x) * 4;
    [color[i], color[i + 1], color[i + 2], color[i + 3]]
}

fn id_at(ids: &[u32], width: usize, x: usize, y: usize) -> u32 {
    ids[y * width + x]
}

#[test]
fn probe3d_shaders_are_structurally_valid_dxbc() {
    let shaders = emit_probe3d_dxbc().expect("probe3d DXBC emission");
    for bytes in [&shaders.vs, &shaders.ps] {
        assert_eq!(&bytes[0..4], b"DXBC");
        data_binary_dxbc::validate_dxbc_bytes(bytes).expect("structurally valid DXBC");
    }
    assert!(shaders.vs.windows(13).any(|window| window == b"SV_InstanceID"));
}

#[test]
fn probe3d_capability_report_lists_available_and_missing_paths() {
    let Some(backend) = open()
    else {
        return;
    };
    let report = backend.probe_3d_capabilities();
    let feature = |name: &str| report.iter().find(|row| row.feature == name).unwrap_or_else(|| panic!("missing capability row `{name}`"));
    for name in ["3d-vertices", "indexed-draw", "instanced-transforms", "depth-buffer", "integer-id-target", "offscreen-targets", "small-region-readback"] {
        let row = feature(name);
        assert!(row.available, "`{name}` must be wired: {row:?}");
        assert!(!row.call_point.is_empty() && !row.fallback.is_empty());
    }
    let present = feature("present");
    assert!(!present.available, "the headless path does not present; it must say so");
    assert!(present.fallback.contains("offscreen"));
    let timestamps = feature("gpu-timestamps");
    assert!(!timestamps.call_point.is_empty());
}

#[test]
fn probe3d_two_crossing_triangles_depth_id_and_submission_order() {
    let Some(mut backend) = open()
    else {
        return;
    };
    let width = 64u32;
    let height = 64u32;
    // One triangle whose clip-space depth tilts along x: z = 0.5 + 0.3 x
    // (0.2 on the left edge, 0.8 on the right edge). Instancing draws it twice:
    // slot 0 upright, slot 1 depth-inverted `(x, y, z) -> (x, y, 1 - z)` so its depth
    // is 0.5 - 0.3 x. The two copies therefore cross: the upright one is nearer
    // for x < 0 and the mirrored one is nearer for x > 0. All geometry is shared,
    // so the visible id is decided by the depth buffer, not by which slot was
    // submitted first.
    let color = [0.8f32, 0.4, 0.2, 1.0];
    let vertices = [
        Vertex3d { position: [-1.0, -1.0, 0.2], color },
        Vertex3d { position: [1.0, -1.0, 0.8], color },
        Vertex3d { position: [0.0, 1.0, 0.5], color },
    ];
    let indices = [0u32, 1, 2];
    let draw = |backend: &mut Dx12Backend, instances: &[[[f32; 4]; 4]]| {
        backend.probe_3d(&Probe3dRequest { width, height, view_projection: IDENTITY, vertices: &vertices, indices: &indices, instances }).expect("probe_3d draw")
    };

    let upright_first = draw(&mut backend, &[IDENTITY, FLIP_Z]);
    assert_eq!(upright_first.draw_calls, 1);
    assert_eq!(upright_first.instances, 2);
    assert_eq!(upright_first.triangles, 1);
    assert_eq!(upright_first.ids.len(), (width * height) as usize);
    if let Some(micros) = upright_first.gpu_draw_micros {
        assert!(micros.is_finite() && micros >= 0.0);
    }
    // Analytic ray check for every pixel centre against the triangle
    // |x| <= 1, -1 <= y <= 1 - 2|x|; front surface id follows from the crossing.
    for y in 0..height as usize {
        let ny = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
        for x in 0..width as usize {
            let nx = 2.0 * (x as f32 + 0.5) / width as f32 - 1.0;
            let inside = ny >= -1.0 && ny <= 1.0 - 2.0 * nx.abs();
            let expected_id = if !inside {
                0
            } else if nx < 0.0 {
                1
            } else {
                2
            };
            let got = id_at(&upright_first.ids, width as usize, x, y);
            assert_eq!(got, expected_id, "pixel ({x},{y}) clip ({nx:.4},{ny:.4})");
            let pixel = pixel_at(&upright_first.color, width as usize, x, y);
            let expected_alpha = if inside { 255 } else { 0 };
            assert_eq!(pixel, [if inside { (0.8f32 * 255.0).round() as u8 } else { 0 }, if inside { (0.4f32 * 255.0).round() as u8 } else { 0 }, if inside { (0.2f32 * 255.0).round() as u8 } else { 0 }, expected_alpha], "colour at ({x},{y})");
        }
    }

    // Reverse the instance slots: submission order flips, the nearer surface
    // (same geometry, same place) still wins, so every pixel's id flips while
    // the covered silhouette and colour are unchanged.
    let mirrored_first = draw(&mut backend, &[FLIP_Z, IDENTITY]);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let first = id_at(&upright_first.ids, width as usize, x, y);
            let second = id_at(&mirrored_first.ids, width as usize, x, y);
            let expected_second = match first {
                0 => 0,
                1 => 2,
                2 => 1,
                other => panic!("unexpected id {other}"),
            };
            assert_eq!(second, expected_second, "pixel ({x},{y}) after slot reversal");
            assert_eq!(pixel_at(&mirrored_first.color, width as usize, x, y), pixel_at(&upright_first.color, width as usize, x, y));
        }
    }

    // Region readback equals the matching crop of the full colour target.
    let (rx, ry, rw, rh) = upright_first.region;
    assert_eq!(upright_first.region_color.len(), (rw * rh * 4) as usize);
    for y in 0..rh as usize {
        for x in 0..rw as usize {
            let full = pixel_at(&upright_first.color, width as usize, rx as usize + x, ry as usize + y);
            let crop = pixel_at(&upright_first.region_color, rw as usize, x, y);
            assert_eq!(crop, full, "region pixel ({x},{y})");
        }
    }
}

/// A ring column mesh (outer radius 2, inner radius 1, height 4, 12 segments),
/// axis along local Y, same topology as `media.mesh::ParametricShape::Ring`.
fn ring_column() -> (Vec<Vertex3d>, Vec<u32>) {
    let (outer, inner, half, segments) = (2.0f32, 1.0f32, 2.0f32, 12u32);
    let color = [0.8f32, 0.6, 0.2, 1.0];
    let mut positions = Vec::new();
    for (radius, y) in [(outer, -half), (outer, half), (inner, -half), (inner, half)] {
        for index in 0..segments {
            let angle = std::f32::consts::TAU * index as f32 / segments as f32;
            positions.push(Vertex3d { position: [radius * angle.cos(), y, radius * angle.sin()], color });
        }
    }
    let block = segments as usize;
    let (ob, ot, ib, it) = (0usize, block, block * 2, block * 3);
    let mut indices = Vec::new();
    for index in 0..block {
        let next = (index + 1) % block;
        for quad in [
            [ob + index, ot + index, ot + next, ob + next],
            [ib + index, ib + next, it + next, it + index],
            [ot + index, it + index, it + next, ot + next],
            [ob + index, ob + next, ib + next, ib + index],
        ] {
            indices.extend_from_slice(&[quad[0] as u32, quad[1] as u32, quad[2] as u32, quad[0] as u32, quad[2] as u32, quad[3] as u32]);
        }
    }
    (positions, indices)
}

/// Rotation taking local +Y to world +Z (`(x, y, z) -> (x, z, -y)` is a -90 degree turn about X).
fn axis_y_to_z(translation: [f32; 3]) -> [[f32; 4]; 4] {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0, 0.0],
        [translation[0], translation[1], translation[2], 1.0],
    ]
}

#[test]
fn probe3d_repeated_ring_columns_match_the_analytic_ray() {
    let Some(mut backend) = open()
    else {
        return;
    };
    let width = 96u32;
    let height = 48u32;
    let (vertices, indices) = ring_column();
    // Orthographic camera looking down -Z: world x in [-8, 8], y in [-4, 4], z in [0, 8].
    let view_projection = [
        [1.0 / 8.0, 0.0, 0.0, 0.0],
        [0.0, 1.0 / 4.0, 0.0, 0.0],
        [0.0, 0.0, 1.0 / 8.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    // Three columns at x = -4, 0, 4, each with its bore along world Z, shifted to z in [0, 4].
    let centers = [-4.0f32, 0.0, 4.0];
    let instances: Vec<[[f32; 4]; 4]> = centers.iter().map(|x| axis_y_to_z([*x, 0.0, 2.0])).collect();
    let frame = backend
        .probe_3d(&Probe3dRequest { width, height, view_projection, vertices: &vertices, indices: &indices, instances: &instances })
        .expect("ring column draw");
    assert_eq!(frame.instances, 3);
    assert_eq!(frame.triangles, (indices.len() / 3) as u32);

    // Analytic ray: a pixel centre maps to clip (nx, ny); ortho world = clip * half extents.
    let world_of = |x: usize, y: usize| -> [f32; 2] {
        let nx = 2.0 * (x as f32 + 0.5) / width as f32 - 1.0;
        let ny = 1.0 - 2.0 * (y as f32 + 0.5) / height as f32;
        [nx * 8.0, ny * 4.0]
    };
    let mut hits = [0usize; 3];
    let mut bore_hits = 0usize;
    for y in 0..height as usize {
        for x in 0..width as usize {
            let [wx, wy] = world_of(x, y);
            // The mesh is a faceted 12-segment ring, so the analytic boundary is the
            // polygon apothem scaled by 1 / cos(angle inside the facet), not a circle.
            let step = std::f32::consts::TAU / 12.0;
            let polygon_radius = |radius: f32, dx: f32, dy: f32| -> f32 {
                let angle = dy.atan2(dx);
                let inside_facet = (angle.rem_euclid(step) - step * 0.5).abs();
                radius * (step * 0.5).cos() / inside_facet.cos()
            };
            let mut expected_id = 0u32;
            let mut nearest_z = f32::INFINITY;
            for (column, center) in centers.iter().enumerate() {
                let dx = wx - center;
                let (dynamic_outer, dynamic_inner) = (polygon_radius(2.0, dx, wy), polygon_radius(1.0, dx, wy));
                let radius = (dx * dx + wy * wy).sqrt();
                if radius > dynamic_inner && radius <= dynamic_outer {
                    // Front annulus face of that column sits at world z = 4 -> depth clip z = 0.5.
                    let z = 0.5f32;
                    if z < nearest_z {
                        nearest_z = z;
                        expected_id = column as u32 + 1;
                    }
                }
            }
            let got = id_at(&frame.ids, width as usize, x, y);
            assert_eq!(got, expected_id, "pixel ({x},{y}) world ({wx:.3},{wy:.3})");
            if expected_id > 0 {
                hits[expected_id as usize - 1] += 1;
                let color = pixel_at(&frame.color, width as usize, x, y);
                assert_eq!(color[3], 255, "annulus pixel must be opaque at ({x},{y})");
            }
            else if centers.iter().any(|center| ((wx - center).powi(2) + wy.powi(2)).sqrt() < 0.9) {
                // Deep inside a bore: the cleared background shows through, no false hit.
                let color = pixel_at(&frame.color, width as usize, x, y);
                assert_eq!(color[3], 0, "bore pixel ({x},{y}) must stay clear");
                bore_hits += 1;
            }
        }
    }
    for (column, count) in hits.iter().enumerate() {
        assert!(*count > 40, "column {column} must cover a visible annulus, got {count} pixels");
    }
    assert!(bore_hits > 20, "bores must stay open, got {bore_hits} pixels");
}

#[test]
fn probe3d_rejects_empty_and_out_of_range_input() {
    let Some(mut backend) = open()
    else {
        return;
    };
    let vertex = Vertex3d { position: [0.0, 0.0, 0.5], color: [1.0, 1.0, 1.0, 1.0] };
    let empty = backend.probe_3d(&Probe3dRequest {
        width: 8,
        height: 8,
        view_projection: IDENTITY,
        vertices: &[],
        indices: &[0, 1, 2],
        instances: &[IDENTITY],
    });
    assert!(empty.is_err(), "empty vertex buffer must be refused");
    let bad_index = backend.probe_3d(&Probe3dRequest {
        width: 8,
        height: 8,
        view_projection: IDENTITY,
        vertices: &[vertex],
        indices: &[0, 1, 2],
        instances: &[IDENTITY],
    });
    let message = bad_index.expect_err("out-of-range index must be refused").to_string();
    assert!(message.contains("outside"), "unexpected error: {message}");
}