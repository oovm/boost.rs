//! TR-9A：DX12 离屏纹理方向、UV 子区、透明边缘、旋转与字形标记的无窗口硬件合同。
//!
//! 约定：左上原点、顶边 `v0`、底边 `v1`，与 CPU 参考 `sparkle-renderer/src/offscreen2d.rs`
//! （`v = uv.y + (ly / dh) * uv.h`，`ly` 向下）一致。本文件是显式 `offscreen` 硬件专项：
//! 缺 DX12 适配器属于环境阻塞，直接 panic 判失败，不静默跳过。

#![cfg(feature = "dx12")]

use sparkle_harness::{
    Dx12OffscreenRenderer, OffscreenError, OffscreenFrame, OffscreenQuad, OffscreenRenderer, OffscreenScene, OffscreenTexture,
};

const ORIENTATION: &str = "orientation";
const SUBRECT: &str = "subrect";
const ROTATION: &str = "rotation";
const TRANSPARENCY: &str = "transparency";
const GLYPH: &str = "glyph";

type Texel = [u8; 4];

const RED: Texel = [255, 0, 0, 255];
const GREEN: Texel = [0, 255, 0, 255];
const BLUE: Texel = [0, 0, 255, 255];
const WHITE: Texel = [255, 255, 255, 255];
const YELLOW: Texel = [255, 255, 0, 255];
const CYAN: Texel = [0, 255, 255, 255];
const MAGENTA: Texel = [255, 0, 255, 255];
const BLACK: Texel = [0, 0, 0, 255];
const CLEAR: Texel = [0, 0, 0, 0];

#[derive(Debug)]
struct Violation {
    check: &'static str,
    detail: String,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.check, self.detail)
    }
}

fn texture(rows: &[Vec<Texel>]) -> OffscreenTexture {
    let height = rows.len() as u32;
    let width = rows.first().map(|row| row.len()).unwrap_or(0) as u32;
    assert!(width > 0 && height > 0, "texture needs positive dimensions");
    assert!(rows.iter().all(|row| row.len() as u32 == width), "texture rows must share one width");
    let rgba = rows.iter().flat_map(|row| row.iter().flat_map(|texel| texel.iter().copied())).collect();
    OffscreenTexture { width, height, rgba }
}

fn dx12() -> Dx12OffscreenRenderer {
    match Dx12OffscreenRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            panic!("environment blocked: TR-9A offscreen UV contract requires a DX12 adapter, none available ({reason})")
        }
        Err(error) => panic!("DX12 device initialization failed: {error}"),
    }
}

fn scene(width: u32, height: u32, clear: [f32; 4], quads: Vec<OffscreenQuad>) -> OffscreenScene {
    OffscreenScene::new(width, height, clear, quads).expect("valid offscreen scene")
}

fn render(renderer: &mut Dx12OffscreenRenderer, scene: &OffscreenScene) -> OffscreenFrame {
    renderer.render(scene).expect("DX12 offscreen render must succeed")
}

/// 通道判定沿用审计口径：目标 >230 要求实测 >230，目标 <25 要求实测 <25，其余允许 16 级容差。
fn expect(frame: &OffscreenFrame, check: &'static str, tag: &str, x: u32, y: u32, expected: Texel) -> Result<(), Violation> {
    let pixel = frame
        .pixel_at(x, y)
        .ok_or_else(|| Violation { check, detail: format!("{tag}: ({x},{y}) outside {}x{}", frame.width, frame.height) })?;
    let ok = expected.iter().zip(pixel.iter()).all(|(want, got)| {
        if *want >= 230 {
            *got >= 230
        } else if *want <= 25 {
            *got <= 25
        } else {
            (*got as i32 - *want as i32).abs() <= 16
        }
    });
    if ok {
        Ok(())
    } else {
        Err(Violation { check, detail: format!("{tag}: ({x},{y}) expected {expected:?} got {pixel:?}") })
    }
}

fn four_color() -> OffscreenTexture {
    texture(&[vec![RED, GREEN], vec![BLUE, WHITE]])
}

fn check_four_quadrants(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, ORIENTATION, "2x2 TL", 10, 10, RED)?;
    expect(frame, ORIENTATION, "2x2 TR", 30, 10, GREEN)?;
    expect(frame, ORIENTATION, "2x2 BL", 10, 30, BLUE)?;
    expect(frame, ORIENTATION, "2x2 BR", 30, 30, WHITE)
}

fn check_non_square(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, ORIENTATION, "4x2 top-left", 10, 10, RED)?;
    expect(frame, ORIENTATION, "4x2 top col1", 30, 10, GREEN)?;
    expect(frame, ORIENTATION, "4x2 top col2", 50, 10, YELLOW)?;
    expect(frame, ORIENTATION, "4x2 top-right", 70, 10, CYAN)?;
    expect(frame, ORIENTATION, "4x2 bottom-left", 10, 30, BLUE)?;
    expect(frame, ORIENTATION, "4x2 bottom col1", 30, 30, MAGENTA)?;
    expect(frame, ORIENTATION, "4x2 bottom col2", 50, 30, WHITE)?;
    expect(frame, ORIENTATION, "4x2 bottom-right", 70, 30, BLACK)
}

/// 4x2 纹理：`uv[0,0,1,0.5]` 只取顶行 RED→GREEN→YELLOW→CYAN；V 对调会取到底行。
fn check_subrect_top_row(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, SUBRECT, "uv[0,0,1,0.5] col0", 10, 10, RED)?;
    expect(frame, SUBRECT, "uv[0,0,1,0.5] col1", 30, 10, GREEN)?;
    expect(frame, SUBRECT, "uv[0,0,1,0.5] col2", 50, 10, YELLOW)?;
    expect(frame, SUBRECT, "uv[0,0,1,0.5] col3", 70, 10, CYAN)
}

/// `uv[0.25,0,0.75,1]` 取中间两列整高：上半 GREEN/YELLOW，下半 MAGENTA/WHITE；V 对调则上下互换。
fn check_subrect_offset_columns(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, SUBRECT, "uv[0.25,0,0.75,1] top-left", 10, 5, GREEN)?;
    expect(frame, SUBRECT, "uv[0.25,0,0.75,1] top-right", 30, 5, YELLOW)?;
    expect(frame, SUBRECT, "uv[0.25,0,0.75,1] bottom-left", 10, 15, MAGENTA)?;
    expect(frame, SUBRECT, "uv[0.25,0,0.75,1] bottom-right", 30, 15, WHITE)
}

fn check_subrect_bottom_row(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, SUBRECT, "uv[0,0.5,1,1] col0", 10, 10, BLUE)?;
    expect(frame, SUBRECT, "uv[0,0.5,1,1] col1", 30, 10, MAGENTA)?;
    expect(frame, SUBRECT, "uv[0,0.5,1,1] col2", 50, 10, WHITE)?;
    expect(frame, SUBRECT, "uv[0,0.5,1,1] col3", 70, 10, BLACK)
}

fn check_subrect_bottom_right_quarter(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, SUBRECT, "uv[0.5,0.5,1,1] left", 10, 10, WHITE)?;
    expect(frame, SUBRECT, "uv[0.5,0.5,1,1] right", 30, 10, BLACK)
}

/// 90° 逆时针绕中心：TL→左下、TR→左上、BR→右上、BL→右下。
fn check_rotation_90(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, ROTATION, "90deg screen TL", 15, 15, GREEN)?;
    expect(frame, ROTATION, "90deg screen TR", 25, 15, WHITE)?;
    expect(frame, ROTATION, "90deg screen BL", 15, 25, RED)?;
    expect(frame, ROTATION, "90deg screen BR", 25, 25, BLUE)
}

fn check_rotation_180(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, ROTATION, "180deg TL", 15, 15, WHITE)?;
    expect(frame, ROTATION, "180deg TR", 25, 15, BLUE)?;
    expect(frame, ROTATION, "180deg BL", 15, 25, GREEN)?;
    expect(frame, ROTATION, "180deg BR", 25, 25, RED)
}

/// 偏心枢轴（min 左上角）、顺时针 90°：纹理 TL→(20,0)、TR→(20,20)、BR→(0,20)、BL→(0,0)。
fn check_rotation_off_center(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, ROTATION, "off-centre TL", 5, 5, BLUE)?;
    expect(frame, ROTATION, "off-centre TR", 15, 5, RED)?;
    expect(frame, ROTATION, "off-centre BL", 5, 15, WHITE)?;
    expect(frame, ROTATION, "off-centre BR", 15, 15, GREEN)
}

/// 绕过阈值的微角（0.01 rad）后，中心列四条水平带仍按自上而下 RED→GREEN→BLUE→WHITE 排列。
fn check_rotation_micro(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, ROTATION, "micro band 0", 20, 5, RED)?;
    expect(frame, ROTATION, "micro band 1", 20, 15, GREEN)?;
    expect(frame, ROTATION, "micro band 2", 20, 25, BLUE)?;
    expect(frame, ROTATION, "micro band 3", 20, 35, WHITE)
}

fn check_transparent_top(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, TRANSPARENCY, "transparent top half", 10, 10, CLEAR)?;
    expect(frame, TRANSPARENCY, "opaque bottom half", 10, 30, RED)
}

/// 3x3 “T” 标记：顶行三格不透明，中列贯穿到底，左下与右下透明。
fn glyph_marker() -> OffscreenTexture {
    texture(&[
        vec![WHITE, WHITE, WHITE],
        vec![CLEAR, WHITE, CLEAR],
        vec![CLEAR, WHITE, CLEAR],
    ])
}

fn check_glyph_marker(frame: &OffscreenFrame) -> Result<(), Violation> {
    expect(frame, GLYPH, "glyph top-left", 5, 5, WHITE)?;
    expect(frame, GLYPH, "glyph top-centre", 15, 5, WHITE)?;
    expect(frame, GLYPH, "glyph top-right", 25, 5, WHITE)?;
    expect(frame, GLYPH, "glyph mid-left", 5, 15, CLEAR)?;
    expect(frame, GLYPH, "glyph stem", 15, 15, WHITE)?;
    expect(frame, GLYPH, "glyph bottom-left", 5, 25, CLEAR)?;
    expect(frame, GLYPH, "glyph bottom-stem", 15, 25, WHITE)?;
    expect(frame, GLYPH, "glyph bottom-right", 25, 25, CLEAR)
}

fn flip_rows(frame: &OffscreenFrame) -> OffscreenFrame {
    let stride = frame.width as usize * 4;
    let mut pixels = vec![0u8; frame.pixels.len()];
    for y in 0..frame.height as usize {
        let source = &frame.pixels[y * stride..(y + 1) * stride];
        let target = frame.height as usize - 1 - y;
        pixels[target * stride..(target + 1) * stride].copy_from_slice(source);
    }
    OffscreenFrame::new(frame.width, frame.height, pixels).expect("flipped frame")
}

fn render_four_color(renderer: &mut Dx12OffscreenRenderer) -> OffscreenFrame {
    let quad = OffscreenQuad::textured([0.0, 0.0], [40.0, 40.0], [1.0; 4], four_color());
    render(renderer, &scene(40, 40, [0.0; 4], vec![quad]))
}

#[test]
fn offscreen_texture_quadrants_follow_top_left_origin() {
    let mut renderer = dx12();
    let frame = render_four_color(&mut renderer);
    if let Err(violation) = check_four_quadrants(&frame) {
        panic!("top-left origin contract failed on {}: {violation}", frame.device);
    }
}

#[test]
fn offscreen_non_square_texture_rows_stay_top_down() {
    let mut renderer = dx12();
    let tex = texture(&[vec![RED, GREEN, YELLOW, CYAN], vec![BLUE, MAGENTA, WHITE, BLACK]]);
    let quad = OffscreenQuad::textured([0.0, 0.0], [80.0, 40.0], [1.0; 4], tex);
    let frame = render(&mut renderer, &scene(80, 40, [0.0; 4], vec![quad]));
    if let Err(violation) = check_non_square(&frame) {
        panic!("non-square texture contract failed: {violation}");
    }
}

#[test]
fn offscreen_uv_subrect_is_anchored_at_top_left() {
    let mut renderer = dx12();
    let tex = texture(&[vec![RED, GREEN, YELLOW, CYAN], vec![BLUE, MAGENTA, WHITE, BLACK]]);

    let quad = |w: f32, h: f32, uv: [f32; 4]| OffscreenQuad::textured([0.0, 0.0], [w, h], [1.0; 4], tex.clone()).with_uv(uv);

    let top_row = render(&mut renderer, &scene(80, 20, [0.0; 4], vec![quad(80.0, 20.0, [0.0, 0.0, 1.0, 0.5])]));
    check_subrect_top_row(&top_row).unwrap_or_else(|violation| panic!("sub-rect top row failed: {violation}"));

    let offset = render(&mut renderer, &scene(40, 20, [0.0; 4], vec![quad(40.0, 20.0, [0.25, 0.0, 0.75, 1.0])]));
    check_subrect_offset_columns(&offset).unwrap_or_else(|violation| panic!("sub-rect offset columns failed: {violation}"));

    let bottom_right = render(&mut renderer, &scene(40, 20, [0.0; 4], vec![quad(40.0, 20.0, [0.5, 0.5, 1.0, 1.0])]));
    check_subrect_bottom_right_quarter(&bottom_right)
        .unwrap_or_else(|violation| panic!("sub-rect BR quarter failed: {violation}"));

    let bottom_row = render(&mut renderer, &scene(80, 20, [0.0; 4], vec![quad(80.0, 20.0, [0.0, 0.5, 1.0, 1.0])]));
    check_subrect_bottom_row(&bottom_row).unwrap_or_else(|violation| panic!("sub-rect bottom row failed: {violation}"));
}

#[test]
fn offscreen_rotation_keeps_texture_corner_mapping() {
    let mut renderer = dx12();
    let quad = |rotation: f32, pivot: [f32; 2]| {
        OffscreenQuad::textured([10.0, 10.0], [30.0, 30.0], [1.0; 4], four_color()).with_rotation(rotation, pivot)
    };

    let rotated90 = render(&mut renderer, &scene(40, 40, [0.0; 4], vec![quad(std::f32::consts::FRAC_PI_2, [10.0, 10.0])]));
    check_rotation_90(&rotated90).unwrap_or_else(|violation| panic!("90deg rotation failed: {violation}"));

    let rotated180 = render(&mut renderer, &scene(40, 40, [0.0; 4], vec![quad(std::f32::consts::PI, [10.0, 10.0])]));
    check_rotation_180(&rotated180).unwrap_or_else(|violation| panic!("180deg rotation failed: {violation}"));

    let off_center = OffscreenQuad::textured([20.0, 0.0], [40.0, 20.0], [1.0; 4], four_color())
        .with_rotation(-std::f32::consts::FRAC_PI_2, [0.0, 0.0]);
    let off_center = render(&mut renderer, &scene(60, 60, [0.0; 4], vec![off_center]));
    check_rotation_off_center(&off_center).unwrap_or_else(|violation| panic!("off-centre rotation failed: {violation}"));
}

#[test]
fn offscreen_rotation_above_threshold_keeps_horizontal_bands() {
    let mut renderer = dx12();
    let bands = texture(&[vec![RED], vec![GREEN], vec![BLUE], vec![WHITE]]);
    let quad = OffscreenQuad::textured([0.0, 0.0], [40.0, 40.0], [1.0; 4], bands).with_rotation(0.01, [20.0, 20.0]);
    let frame = render(&mut renderer, &scene(40, 40, [0.0; 4], vec![quad]));
    if let Err(violation) = check_rotation_micro(&frame) {
        panic!("micro rotation contract failed: {violation}");
    }
}

#[test]
fn offscreen_transparent_edge_follows_top_down_rows() {
    let mut renderer = dx12();
    let edge = texture(&[vec![CLEAR], vec![RED]]);
    let quad = OffscreenQuad::textured([0.0, 0.0], [20.0, 40.0], [1.0; 4], edge);
    let frame = render(&mut renderer, &scene(20, 40, [0.0; 4], vec![quad]));
    if let Err(violation) = check_transparent_top(&frame) {
        panic!("transparent edge contract failed: {violation}");
    }
}

#[test]
fn offscreen_glyph_marker_keeps_vertical_orientation() {
    let mut renderer = dx12();
    let quad = OffscreenQuad::textured([0.0, 0.0], [30.0, 30.0], [1.0; 4], glyph_marker());
    let frame = render(&mut renderer, &scene(30, 30, [0.0; 4], vec![quad]));
    if let Err(violation) = check_glyph_marker(&frame) {
        panic!("glyph marker contract failed: {violation}");
    }
}

#[test]
fn negative_controls_trigger_the_matching_assertion() {
    let mut renderer = dx12();

    // 1) 对调 V：把正确帧整帧上下翻转后，方向、子区、字形判定都必须报错。
    let correct = render_four_color(&mut renderer);
    check_four_quadrants(&correct).expect("positive control must pass before negatives");
    let flipped = flip_rows(&correct);
    let orientation = check_four_quadrants(&flipped).expect_err("V-swapped frame must fail orientation assertion");
    assert_eq!(orientation.check, ORIENTATION, "{orientation}");

    let glyph = render(&mut renderer, &scene(30, 30, [0.0; 4], vec![OffscreenQuad::textured([0.0, 0.0], [30.0, 30.0], [1.0; 4], glyph_marker())]));
    check_glyph_marker(&glyph).expect("positive glyph control must pass");
    let glyph_flipped = check_glyph_marker(&flip_rows(&glyph)).expect_err("V-swapped glyph must fail glyph assertion");
    assert_eq!(glyph_flipped.check, GLYPH, "{glyph_flipped}");

    // 2) 错子图与 V 对调：子区判定对两者都必须报错。
    let wide = texture(&[vec![RED, GREEN, YELLOW, CYAN], vec![BLUE, MAGENTA, WHITE, BLACK]]);
    let offset = render(&mut renderer, &scene(40, 20, [0.0; 4], vec![OffscreenQuad::textured([0.0, 0.0], [40.0, 20.0], [1.0; 4], wide.clone()).with_uv([0.25, 0.0, 0.75, 1.0])]));
    check_subrect_offset_columns(&offset).expect("positive sub-rect control must pass");
    let subrect = check_subrect_offset_columns(&flip_rows(&offset)).expect_err("V-swapped sub-rect must fail sub-rect assertion");
    assert_eq!(subrect.check, SUBRECT, "{subrect}");
    let full_uv = render(&mut renderer, &scene(40, 20, [0.0; 4], vec![OffscreenQuad::textured([0.0, 0.0], [40.0, 20.0], [1.0; 4], wide)]));
    let wrong_subrect = check_subrect_offset_columns(&full_uv).expect_err("full UV must fail offset sub-rect assertion");
    assert_eq!(wrong_subrect.check, SUBRECT, "{wrong_subrect}");

    // 3) 漏纹理：纯色四边形落入带纹理期望的判定器时必须报错。
    let solid = render(&mut renderer, &scene(40, 40, [0.0; 4], vec![OffscreenQuad::new([0.0, 0.0], [40.0, 40.0], [0.5, 0.5, 0.5, 1.0])]));
    let missing_texture = check_four_quadrants(&solid).expect_err("texture-less quad must fail texture sample assertion");
    assert_eq!(missing_texture.check, ORIENTATION, "{missing_texture}");

    // 4) 漏字形：整块空白（全透明）落入字形判定器时必须报错。
    let blank = render(&mut renderer, &scene(30, 30, [0.0; 4], vec![OffscreenQuad::new([0.0, 0.0], [30.0, 30.0], [0.0; 4])]));
    let missing_glyph = check_glyph_marker(&blank).expect_err("blank frame must fail glyph assertion");
    assert_eq!(missing_glyph.check, GLYPH, "{missing_glyph}");

    // 5) 透明边缘：上下翻转后透明判定必须报错。
    let edge = render(&mut renderer, &scene(20, 40, [0.0; 4], vec![OffscreenQuad::textured([0.0, 0.0], [20.0, 40.0], [1.0; 4], texture(&[vec![CLEAR], vec![RED]]))]));
    check_transparent_top(&edge).expect("positive transparent control must pass");
    let transparency = check_transparent_top(&flip_rows(&edge)).expect_err("V-swapped transparency must fail");
    assert_eq!(transparency.check, TRANSPARENCY, "{transparency}");
}
