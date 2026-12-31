//! 公共天空图集夹具：独立方向场、六个面中心、十二条棱、八个角点、
//! yaw/pitch/宽高比变化，以及硬边相邻图块过滤不得串色的反例。
#![cfg(feature = "dx12")]

use sparkle_harness::{
    Dx12Scene3dRenderer, OffscreenError, Scene3d, Scene3dBlend, Scene3dGeometry, Scene3dInstance, Scene3dMaterial, Scene3dRenderer,
    Scene3dSky, Scene3dTexture, Scene3dView,
};

type Vec3 = [f32; 3];
type Mat4 = [[f32; 4]; 4];

const TILE: u32 = 32;

fn sub(a: Vec3, b: Vec3) -> Vec3 { [a[0] - b[0], a[1] - b[1], a[2] - b[2]] }
fn dot(a: Vec3, b: Vec3) -> f32 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn normalize(v: Vec3) -> Vec3 {
    let l = dot(v, v).sqrt();
    [v[0] / l, v[1] / l, v[2] / l]
}

fn mul(a: Mat4, b: Mat4) -> Mat4 {
    let mut out = [[0.0f32; 4]; 4];
    for r in 0..4 {
        for c in 0..4 {
            out[r][c] = (0..4).map(|k| a[r][k] * b[k][c]).sum();
        }
    }
    out
}

fn invert(m: Mat4) -> Mat4 {
    let mut a = [[0.0f64; 8]; 4];
    for r in 0..4 {
        for c in 0..4 {
            a[r][c] = f64::from(m[r][c]);
        }
        a[r][4 + r] = 1.0;
    }
    for c in 0..4 {
        let mut pivot = c;
        for r in c + 1..4 {
            if a[r][c].abs() > a[pivot][c].abs() {
                pivot = r;
            }
        }
        assert!(a[pivot][c].abs() > 1e-12, "singular view-projection");
        a.swap(c, pivot);
        let divisor = a[c][c];
        for value in &mut a[c] {
            *value /= divisor;
        }
        for r in 0..4 {
            if r == c {
                continue;
            }
            let factor = a[r][c];
            for k in 0..8 {
                a[r][k] -= factor * a[c][k];
            }
        }
    }
    let mut out = [[0.0f32; 4]; 4];
    for r in 0..4 {
        for c in 0..4 {
            out[r][c] = a[r][4 + c] as f32;
        }
    }
    out
}

fn transform(m: Mat4, v: [f32; 4]) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    for c in 0..4 {
        out[c] = (0..4).map(|k| v[k] * m[k][c]).sum();
    }
    out
}

/// 行向量约定的透视投影：相机看 +Z，裁剪 Z ∈ [0,1]。
fn projection(fov_y: f32, aspect: f32) -> Mat4 {
    let f = 1.0 / (fov_y * 0.5).tan();
    let (near, far) = (0.1f32, 100.0f32);
    let a = far / (far - near);
    let b = -far * near / (far - near);
    [
        [f / aspect, 0.0, 0.0, 0.0],
        [0.0, f, 0.0, 0.0],
        [0.0, 0.0, a, 1.0],
        [0.0, 0.0, b, 0.0],
    ]
}

/// 由相机朝向构造行向量视图投影矩阵。
fn view_projection(forward: Vec3, width: u32, height: u32) -> Mat4 {
    let f = normalize(forward);
    let hint = if dot([0.0, 1.0, 0.0], f).abs() > 0.95 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
    let right = normalize(cross(hint, f));
    let up = cross(f, right);
    let view: Mat4 = [
        [right[0], up[0], f[0], 0.0],
        [right[1], up[1], f[1], 0.0],
        [right[2], up[2], f[2], 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    mul(view, projection(60f32.to_radians(), width as f32 / height as f32))
}

fn ray_direction(inverse_vp: Mat4, ndc: [f32; 2]) -> Vec3 {
    let near = transform(inverse_vp, [ndc[0], ndc[1], 0.0, 1.0]);
    let far = transform(inverse_vp, [ndc[0], ndc[1], 1.0, 1.0]);
    let a = [near[0] / near[3], near[1] / near[3], near[2] / near[3]];
    let b = [far[0] / far[3], far[1] / far[3], far[2] / far[3]];
    normalize(sub(b, a))
}

/// 从图集面内归一化坐标反算世界方向，与 shader 的 GoldSrc 六面坐标约定独立互验。
fn direction_from_face(face: u32, u: f32, v: f32) -> Vec3 {
    let raw_u = 2.0 * u - 1.0;
    let raw_v = 2.0 * v - 1.0;
    normalize(match face {
        0 => [1.0, -raw_v, -raw_u],
        1 => [-1.0, -raw_v, raw_u],
        2 => [raw_u, 1.0, raw_v],
        3 => [raw_u, -1.0, -raw_v],
        4 => [raw_u, -raw_v, 1.0],
        5 => [-raw_u, -raw_v, -1.0],
        _ => unreachable!(),
    })
}

fn direction_color(d: Vec3) -> [f32; 3] {
    [
        (0.5 + 0.42 * d[0] + 0.05 * d[0] * d[1]).clamp(0.0, 1.0),
        (0.5 + 0.42 * d[1] + 0.05 * d[1] * d[2]).clamp(0.0, 1.0),
        (0.5 + 0.42 * d[2] + 0.05 * d[2] * d[0]).clamp(0.0, 1.0),
    ]
}

fn continuous_atlas() -> Scene3dTexture {
    let width = TILE * 6;
    let mut rgba = Vec::with_capacity((width * TILE * 4) as usize);
    for y in 0..TILE {
        for atlas_x in 0..width {
            let face = atlas_x / TILE;
            let x = atlas_x % TILE;
            let u = (x as f32 + 0.5) / TILE as f32;
            let v = 1.0 - (y as f32 + 0.5) / TILE as f32;
            let c = direction_color(direction_from_face(face, u, v));
            rgba.extend_from_slice(&[
                (c[0] * 255.0).round() as u8,
                (c[1] * 255.0).round() as u8,
                (c[2] * 255.0).round() as u8,
                255,
            ]);
        }
    }
    Scene3dTexture { width, height: TILE, rgba }
}

const FACE_COLORS: [[f32; 3]; 6] = [
    [0.90, 0.10, 0.10],
    [0.10, 0.90, 0.10],
    [0.10, 0.10, 0.90],
    [0.90, 0.90, 0.10],
    [0.10, 0.90, 0.90],
    [0.90, 0.10, 0.90],
];

fn solid_atlas() -> Scene3dTexture {
    let width = TILE * 6;
    let mut rgba = Vec::with_capacity((width * TILE * 4) as usize);
    for _y in 0..TILE {
        for atlas_x in 0..width {
            let face = (atlas_x / TILE) as usize;
            let c = FACE_COLORS[face];
            rgba.extend_from_slice(&[
                (c[0] * 255.0).round() as u8,
                (c[1] * 255.0).round() as u8,
                (c[2] * 255.0).round() as u8,
                255,
            ]);
        }
    }
    Scene3dTexture { width, height: TILE, rgba }
}

fn render_sky(renderer: &mut Dx12Scene3dRenderer, atlas: Scene3dTexture, forward: Vec3, width: u32, height: u32) -> (Vec<u8>, Mat4) {
    let vp = view_projection(forward, width, height);
    let view = Scene3dView { width, height, clear_color: [0.0, 0.0, 0.0, 1.0], view_projection: vp };
    let geometry = Scene3dGeometry {
        id: 1,
        positions: vec![[9999.0, -10.0, 10.0], [10010.0, -10.0, 10.0], [10000.0, -9.0, 10.0]],
        uvs: Vec::new(),
        colors: Vec::new(),
        lightmap_uvs: Vec::new(),
        indices: vec![0, 1, 2],
    };
    let material = Scene3dMaterial {
        id: 1,
        rgba: [1.0, 0.0, 1.0, 1.0],
        texture: None,
        lightmap: None,
        alpha_cutoff: None,
        blend: Scene3dBlend::Alpha,
    };
    let instance = Scene3dInstance {
        object_id: 1,
        geometry: 1,
        material: 1,
        transform: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]],
        visible: true,
    };
    let sky = Scene3dSky {
        positive_x: [1.0, 0.0, 0.0, 1.0],
        negative_x: [0.0, 1.0, 0.0, 1.0],
        positive_y: [0.0, 0.0, 1.0, 1.0],
        negative_y: [1.0, 1.0, 0.0, 1.0],
        positive_z: [0.0, 1.0, 1.0, 1.0],
        negative_z: [1.0, 0.0, 1.0, 1.0],
        atlas: Some(atlas),
    };
    let scene = Scene3d::new(view, vec![geometry], vec![material], vec![instance]).expect("sky fixture scene").with_sky(sky).expect("sky atlas");
    let frame = renderer.render(&scene).expect("render sky fixture");
    assert_eq!(frame.object_ids.iter().filter(|id| **id != 0).count(), 0, "fixture geometry must stay behind camera");
    (frame.color, vp)
}

fn pixel(color: &[u8], width: u32, x: u32, y: u32) -> [f32; 3] {
    let i = ((y * width + x) * 4) as usize;
    [color[i] as f32 / 255.0, color[i + 1] as f32 / 255.0, color[i + 2] as f32 / 255.0]
}

fn max_diff(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).abs()).fold(0.0, f32::max)
}

#[test]
fn sky_atlas_faces_edges_corners_and_filtering_match_public_contract() {
    let mut renderer = match Dx12Scene3dRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            eprintln!("skip sky fixture: no DX12 adapter ({reason})");
            return;
        }
        Err(error) => panic!("unexpected DX12 renderer init error: {error}"),
    };
    let (w, h) = (101u32, 57u32);
    let (cx, cy) = (w / 2, h / 2);

    // 1) 六个面中心与连续方向场：验证面序、轴向和纹理原点。
    for face in 0..6u32 {
        let forward = direction_from_face(face, 0.5, 0.5);
        let (frame, _) = render_sky(&mut renderer, continuous_atlas(), forward, w, h);
        let expected = direction_color(forward);
        let actual = pixel(&frame, w, cx, cy);
        assert!(max_diff(actual, expected) <= 0.045, "face {face} center: actual {actual:?} expected {expected:?}");
    }

    // 2) 十二条棱与八个角点：连续函数在共享方向必须成立且八角色值互不相同。
    let mut edge_count = 0usize;
    for (a, b) in [(0usize, 1usize), (0, 2), (1, 2)] {
        for sa in [-1.0f32, 1.0] {
            for sb in [-1.0f32, 1.0] {
                let mut d = [0.0f32; 3];
                d[a] = sa;
                d[b] = sb;
                let d = normalize(d);
                let (frame, _) = render_sky(&mut renderer, continuous_atlas(), d, w, h);
                let actual = pixel(&frame, w, cx, cy);
                let expected = direction_color(d);
                assert!(max_diff(actual, expected) <= 0.05, "edge {d:?}: actual {actual:?} expected {expected:?}");
                edge_count += 1;
            }
        }
    }
    assert_eq!(edge_count, 12, "覆盖立方体十二条棱的中点方向");
    let mut corner_colors = Vec::new();
    for sx in [-1.0f32, 1.0] {
        for sy in [-1.0f32, 1.0] {
            for sz in [-1.0f32, 1.0] {
                let d = normalize([sx, sy, sz]);
                let (frame, _) = render_sky(&mut renderer, continuous_atlas(), d, w, h);
                let actual = pixel(&frame, w, cx, cy);
                let expected = direction_color(d);
                assert!(max_diff(actual, expected) <= 0.05, "corner {d:?}: actual {actual:?} expected {expected:?}");
                corner_colors.push(actual);
            }
        }
    }
    for i in 0..corner_colors.len() {
        for j in i + 1..corner_colors.len() {
            assert!(max_diff(corner_colors[i], corner_colors[j]) > 0.08, "eight corner markers must be distinct");
        }
    }

    // 3) yaw/pitch 变化与宽高比：屏幕任意采样点的方向都由逆视图投影反算并独立对色。
    let poses = [(0.3f32, 0.2f32), (-1.1, 0.45), (2.4, -0.6), (0.7, 1.1), (-2.0, -0.3), (3.0, 0.7)];
    let sizes = [(160u32, 90u32), (120, 90), (90, 90)];
    let samples = [(0.17f32, 0.23f32), (0.5, 0.5), (0.83, 0.77), (0.27, 0.82), (0.76, 0.19)];
    for (yaw, pitch) in poses {
        let forward = [pitch.cos() * yaw.sin(), pitch.sin(), pitch.cos() * yaw.cos()];
        for (width, height) in sizes {
            let (frame, vp) = render_sky(&mut renderer, continuous_atlas(), forward, width, height);
            let inv = invert(vp);
            for (fx, fy) in samples {
                let x = ((fx * width as f32) as u32).min(width - 1);
                let y = ((fy * height as f32) as u32).min(height - 1);
                let ndc = [((x as f32 + 0.5) / width as f32) * 2.0 - 1.0, 1.0 - ((y as f32 + 0.5) / height as f32) * 2.0];
                let expected = direction_color(ray_direction(inv, ndc));
                let actual = pixel(&frame, width, x, y);
                assert!(max_diff(actual, expected) <= 0.055, "pose yaw={yaw} pitch={pitch} {width}x{height} at ({x},{y}): actual {actual:?} expected {expected:?}");
            }
        }
    }

    // 4) 过滤不跨图块：六面分别为不同纯色；面内水平边界处不得出现两图块 50/50 混色。
    let mut boundary_directions = Vec::new();
    for face in 0..6u32 {
        for u in [0.0f32, 1.0] {
            for v in [0.25f32, 0.75] {
                boundary_directions.push(direction_from_face(face, u.clamp(0.0001, 0.9999), v));
            }
        }
    }
    for d in boundary_directions {
        let (frame, _) = render_sky(&mut renderer, solid_atlas(), d, w, h);
        let actual = pixel(&frame, w, cx, cy);
        let nearest = FACE_COLORS.iter().map(|c| max_diff(actual, *c)).fold(f32::MAX, f32::min);
        assert!(nearest <= 0.035, "filtering bled across atlas tile at direction {d:?}: produced {actual:?}, nearest pure face diff {nearest}");
    }
}
