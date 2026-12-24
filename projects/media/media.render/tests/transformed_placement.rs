//! P0-B · 先变换后裁切：变换先于画幅裁切的回归与独立几何验收。
//!
//! 冻结负例来自 `规划设计/media.rs/作品/逆潮/bounds.mjs` 与 `bounds.json`：
//! 320×180 画幅、80×90 红块、第 12 帧中心 (160, 90)、旋转 8°。旧版先在画幅
//! 大小的缓冲里 `paint_item` 再 `composite_transformed`，先裁再移，导致：
//! 基位 y=1.125 剩 1812 红像素、基位 y=0.5 剩 7130、越界不旋转 7200。
//!
//! 本卡的验收独立于本光栅器自身输出：四个源角先解析变换成最终四边形，
//! 逐像素中心做四边形内外测试；边缘留 1 像素采样容差，内部不得缺块。

use std::path::PathBuf;

use media_render::render_frame_at;
use media_raster::transformed_quad;

const FRAME_W: u32 = 320;
const FRAME_H: u32 = 180;
const BOX_W: f32 = 80.0;
const BOX_H: f32 = 90.0;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join("media-p0b-transformed");
    std::fs::create_dir_all(&root).expect("scratch");
    root.join(name)
}

/// 一张 80×90 纯红不透明位图，等价于 bounds.mjs 里的 `dot.png` 填充块。
fn red_fixture() -> PathBuf {
    let path = scratch("red-80x90.png");
    let mut rgba = vec![0u8; (80 * 90 * 4) as usize];
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.copy_from_slice(&[255, 0, 0, 255]);
    }
    data_binary_png::write_png(&path, 80, 90, &rgba).expect("red fixture png");
    path
}

fn is_red(texel: &[u8]) -> bool {
    texel[0] > 200 && texel[1] < 60 && texel[2] < 60 && texel[3] > 200
}

fn red_mask(frame: &media_image::Frame) -> Vec<bool> {
    frame.pixels.chunks_exact(4).map(is_red).collect()
}

fn count_red(frame: &media_image::Frame) -> usize {
    red_mask(frame).iter().filter(|&&red| red).count()
}

/// 构造一个图像节点工程。`base_y` 是 authored 基位（可越界），`track_y` 是
/// 第 12 帧的最终纵向位置；`rotate` 为常量旋转角。
fn project_json(src: &str, base_x: f32, base_y: f32, track_x: Option<f32>, track_y: f32, rotate: f32, scale: f32) -> String {
    let mut anim = serde_json::json!({
        "y": {"keys": [{"at": 0, "value": base_y}, {"at": 12, "value": track_y}]},
        "rotate": {"keys": [{"at": 0, "value": rotate}]}
    });
    if let Some(x) = track_x {
        anim["x"] = serde_json::json!({"keys": [{"at": 0, "value": base_x}, {"at": 12, "value": x}]});
    }
    if (scale - 1.0).abs() > 0.001 {
        anim["scale"] = serde_json::json!({"keys": [{"at": 0, "value": scale}]});
    }
    serde_json::json!({
        "width": FRAME_W, "height": FRAME_H, "fps": 24, "duration_frames": 24,
        "scenes": [{
            "start": 0, "duration": 24,
            "background": {"kind": "solid", "color": "#000000"},
            "items": [{"kind": "image", "at": 0, "dur": 24,
                "src": src, "x": base_x, "y": base_y, "w": 0.25, "h": 0.5,
                "fit": "stretch", "opacity": 1, "fade_in": 0, "fade_out": 0, "required": true,
                "anim": anim
            }]
        }]
    })
    .to_string()
}

/// 凸四边形内外测试。`quad` 顺序为 TL, TR, BL, BR；`tol` 为容差（像素），
/// 正值放宽边缘，负值收紧（内部腐蚀）。
fn inside_quad(quad: &[[f32; 2]; 4], x: f32, y: f32, tol: f32) -> bool {
    let mut area = 0.0f32;
    for i in 0..4 {
        let [x1, y1] = quad[i];
        let [x2, y2] = quad[(i + 1) % 4];
        area += x1 * y2 - x2 * y1;
    }
    let clockwise = area < 0.0;
    let edges = [(0, 1), (3, 2), (2, 0), (1, 3)];
    for (a, b) in edges {
        let [ax, ay] = quad[a];
        let [bx, by] = quad[b];
        let edge_x = bx - ax;
        let edge_y = by - ay;
        let cross = edge_x * (y - ay) - edge_y * (x - ax);
        let inside = if clockwise { cross <= tol } else { cross >= -tol };
        if !inside {
            return false;
        }
    }
    true
}

/// 冻结负例：同一最终姿态下，越界基位不得丢像素；无旋转的居中块满幅 7200。
#[test]
fn frozen_bounds_cases_keep_offframe_source_pixels() {
    let src = red_fixture().to_string_lossy().replace('\\', "/");

    // edge：authored y=1.125（越界），第 12 帧回到中心，旋转 8°。
    let edge = render_frame_at(&project_json(&src, 0.5, 1.125, None, 0.5, 8.0, 1.0), 12).expect("edge frame");
    // central：authored y=0.5，同一最终姿态，旋转 8°。
    let central = render_frame_at(&project_json(&src, 0.5, 0.5, None, 0.5, 8.0, 1.0), 12).expect("central frame");
    // plain：越界基位但不旋转，第 12 帧回到居中。
    let plain = render_frame_at(&project_json(&src, 0.5, 1.125, None, 0.5, 0.0, 1.0), 12).expect("plain frame");

    let edge_count = count_red(&edge);
    let central_count = count_red(&central);
    let plain_count = count_red(&plain);

    // 旧版读数：edge 1812、central 7130、plain 7200。先记录前后对照。
    eprintln!("P0-B red pixels: edge={edge_count} (old 1812), central={central_count} (old 7130), plain={plain_count} (old 7200)");

    // 无旋转的居中 80×90 块必须正好 7200 像素。
    assert_eq!(plain_count, 7200, "axis-aligned centered block must cover 80×90");

    // 等价基位：同帧同最终位置的 edge 与 central 逐像素一致。
    assert_eq!(edge.pixels, central.pixels, "off-frame base must keep the same pixels as the centered base");

    // 旋转后少量角像素落在画幅外，红像素数不得超过整块。
    assert!(central_count <= 7200, "rotated block cannot gain pixels");
    // 内部主体保留：旋转 8° 只切掉四角，主体红像素应远高于旧版 1812。
    assert!(central_count > 6000, "rotated interior kept, got {central_count}");
}

/// 独立几何标准：解析四角变换，逐像素中心做四边形内外测试；内部不得缺块，
/// 红像素不得溢出到四边形 1 像素带之外。
#[test]
fn transformed_quad_covers_the_independent_expected_region() {
    let src = red_fixture().to_string_lossy().replace('\\', "/");
    let frame = render_frame_at(&project_json(&src, 0.5, 0.5, None, 0.5, 8.0, 1.0), 12).expect("frame");
    let mask = red_mask(&frame);

    let box_x = FRAME_W as f32 / 2.0 - BOX_W / 2.0;
    let box_y = FRAME_H as f32 / 2.0 - BOX_H / 2.0;
    let quad = transformed_quad(
        box_x,
        box_y,
        BOX_W,
        BOX_H,
        [0.5, 0.5],
        1.0,
        8.0,
        [0.5, 0.5],
        FRAME_W as f32,
        FRAME_H as f32,
    );

    let mut expected_inside = 0usize;
    let mut missing_interior = 0usize;
    let mut overflow = 0usize;
    for y in 0..FRAME_H {
        for x in 0..FRAME_W {
            let inside = inside_quad(&quad, x as f32 + 0.5, y as f32 + 0.5, 0.5);
            let eroded = inside_quad(&quad, x as f32 + 0.5, y as f32 + 0.5, -1.0);
            let red = mask[(y * FRAME_W + x) as usize];
            if inside {
                expected_inside += 1;
            }
            if eroded && !red {
                missing_interior += 1;
            }
            if red && !inside_quad(&quad, x as f32 + 0.5, y as f32 + 0.5, 1.0) {
                overflow += 1;
            }
        }
    }
    eprintln!("P0-B quad: expected_inside={expected_inside}, missing_interior={missing_interior}, overflow={overflow}");
    assert_eq!(missing_interior, 0, "eroded quad interior must have no missing block");
    assert_eq!(overflow, 0, "no red pixel outside the 1px quad band");
}

/// 四边进出：从上/下/左/右越界入场，最终姿态与居中参考一致。
#[test]
fn entries_from_four_edges_land_on_the_reference_pose() {
    let src = red_fixture().to_string_lossy().replace('\\', "/");
    let reference = render_frame_at(&project_json(&src, 0.5, 0.5, None, 0.5, 8.0, 1.0), 12).expect("reference");
    let reference_mask = red_mask(&reference);

    let cases = [
        ("top", 0.5, 1.125, None, 0.5),
        ("bottom", 0.5, -0.125, None, 0.5),
        ("left", -0.5, 0.5, Some(0.5), 0.5),
        ("right", 1.5, 0.5, Some(0.5), 0.5),
    ];
    for (name, bx, by, tx, ty) in cases {
        let frame = render_frame_at(&project_json(&src, bx, by, tx, ty, 8.0, 1.0), 12).expect(name);
        let mask = red_mask(&frame);
        let diff = reference_mask.iter().zip(&mask).filter(|(a, b)| a != b).count();
        assert_eq!(diff, 0, "{name} entry lands on a different pose than the reference");
    }
}

/// 超画幅 + 旋转缩放组合：放大块超出画幅，内部仍被覆盖，不 panic、不丢主体。
#[test]
fn oversized_scaled_and_rotated_block_keeps_its_interior() {
    let src = red_fixture().to_string_lossy().replace('\\', "/");
    let scale = 1.5f32;
    let frame = render_frame_at(&project_json(&src, 0.5, 0.5, None, 0.5, 20.0, scale), 12).expect("frame");
    let mask = red_mask(&frame);

    let box_w = BOX_W * scale;
    let box_h = BOX_H * scale;
    let box_x = FRAME_W as f32 / 2.0 - box_w / 2.0;
    let box_y = FRAME_H as f32 / 2.0 - box_h / 2.0;
    let quad = transformed_quad(box_x, box_y, box_w, box_h, [0.5, 0.5], scale, 20.0, [0.5, 0.5], FRAME_W as f32, FRAME_H as f32);

    let mut missing = 0usize;
    for y in 0..FRAME_H {
        for x in 0..FRAME_W {
            let eroded = inside_quad(&quad, x as f32 + 0.5, y as f32 + 0.5, -1.0);
            if eroded && !mask[(y * FRAME_W + x) as usize] {
                missing += 1;
            }
        }
    }
    eprintln!("P0-B oversized: missing_interior={missing}");
    assert_eq!(missing, 0, "oversized rotated/scaled interior must have no missing block");
}

/// 遮罩：图像内容经圆形 matte 裁剪，红像素只落在遮罩内。
#[test]
fn matte_keeps_the_red_content_inside_the_mask() {
    let src = red_fixture().to_string_lossy().replace('\\', "/");
    let json = serde_json::json!({
        "width": FRAME_W, "height": FRAME_H, "fps": 24, "duration_frames": 24,
        "scenes": [{
            "start": 0, "duration": 24,
            "background": {"kind": "solid", "color": "#000000"},
            "items": [{"kind": "matte", "at": 0, "dur": 24,
                "items": [{"kind": "image", "at": 0, "dur": 24,
                    "src": src, "x": 0.5, "y": 0.5, "w": 0.6, "h": 0.6,
                    "fit": "stretch", "opacity": 1, "fade_in": 0, "fade_out": 0, "required": true,
                    "anim": {"rotate": {"keys": [{"at": 0, "value": 12.0}]}}
                }],
                "matte": {"kind": "shape", "shape": "circle", "at": 0, "dur": 24,
                    "x": 0.5, "y": 0.5, "w": 0.6, "h": 0.6, "color": "#ffffff"}
            }]
        }]
    })
    .to_string();
    let frame = render_frame_at(&json, 12).expect("matte frame");
    let mask = red_mask(&frame);

    // 遮罩圆：中心 (160,90)，半径 0.3·320=96 与 0.3·180=54 取椭圆。
    let mut outside = 0usize;
    let mut red = 0usize;
    for y in 0..FRAME_H {
        for x in 0..FRAME_W {
            if !mask[(y * FRAME_W + x) as usize] {
                continue;
            }
            red += 1;
            let dx = (x as f32 + 0.5 - 160.0) / 96.0;
            let dy = (y as f32 + 0.5 - 90.0) / 54.0;
            if dx * dx + dy * dy > 1.2 * 1.2 {
                outside += 1;
            }
        }
    }
    eprintln!("P0-B matte: red={red}, outside_mask={outside}");
    assert!(red > 1000, "masked content is visible");
    assert_eq!(outside, 0, "no red pixel outside the ellipse mask");
}

/// 嵌套变换：Layer 内图像带自身旋转，最终覆盖与平铺等价姿态一致。
#[test]
fn nested_layer_transform_matches_the_flat_pose() {
    let src = red_fixture().to_string_lossy().replace('\\', "/");
    let flat = render_frame_at(&project_json(&src, 0.5, 0.5, None, 0.5, 8.0, 1.0), 12).expect("flat");

    let json = serde_json::json!({
        "width": FRAME_W, "height": FRAME_H, "fps": 24, "duration_frames": 24,
        "scenes": [{
            "start": 0, "duration": 24,
            "background": {"kind": "solid", "color": "#000000"},
            "items": [{"kind": "layer", "at": 0, "dur": 24, "zoom_from": 0.0, "zoom_to": 1.0, "edge": 0.0,
                "items": [{"kind": "image", "at": 0, "dur": 24,
                    "src": src, "x": 0.5, "y": 0.5, "w": 0.25, "h": 0.5,
                    "fit": "stretch", "opacity": 1, "fade_in": 0, "fade_out": 0, "required": true,
                    "anim": {"rotate": {"keys": [{"at": 0, "value": 8.0}]}}
                }]
            }]
        }]
    })
    .to_string();
    let nested = render_frame_at(&json, 12).expect("nested");
    let flat_mask = red_mask(&flat);
    let nested_mask = red_mask(&nested);
    let diff = flat_mask.iter().zip(&nested_mask).filter(|(a, b)| a != b).count();
    assert_eq!(diff, 0, "nested layer transform differs from the flat pose");
}

/// 导出路径：同一工程分别走 CPU 与 GPU 后端编码出片。GPU 不可用时如实记录
/// 原因并跳过 GPU 断言，不把缺适配器当作通过。
#[test]
fn export_runs_cpu_and_gpu_backends() {
    let src = red_fixture().to_string_lossy().replace('\\', "/");
    let json = project_json(&src, 0.5, 0.5, None, 0.5, 8.0, 1.0);

    let cpu_out = scratch("export-cpu.mp4");
    let cpu_stats = media_render::render_project_with(
        &json,
        &cpu_out,
        &media_render::RenderOptions { compositor: Some("cpu"), ..Default::default() },
        &mut |_, _| {},
    )
    .expect("cpu export");
    let cpu_bytes = std::fs::metadata(&cpu_out).expect("cpu file").len();
    eprintln!("P0-B export cpu: compositor={}, bytes={cpu_bytes}", cpu_stats.compositor);
    assert!(cpu_bytes > 0, "cpu export writes a file");

    let gpu_out = scratch("export-gpu.mp4");
    match media_render::render_project_with(
        &json,
        &gpu_out,
        &media_render::RenderOptions { compositor: Some("gpu"), ..Default::default() },
        &mut |_, _| {},
    ) {
        Ok(gpu_stats) => {
            let gpu_bytes = std::fs::metadata(&gpu_out).expect("gpu file").len();
            eprintln!("P0-B export gpu: compositor={}, bytes={gpu_bytes}", gpu_stats.compositor);
            assert!(gpu_bytes > 0, "gpu export writes a file");
            assert!(gpu_stats.compositor.starts_with("gpu"), "gpu run reports the gpu backend");
        }
        Err(error) => {
            eprintln!("P0-B export gpu skipped (unavailable): {error}");
        }
    }
}
