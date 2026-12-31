//! P1-B 自有可控三维色块、UI 面板、视口平移/缩放/窗口尺寸/DPI 与关闭重开合同测试。

use sparkle_harness::{
    BatchConverter, Dx12OffscreenRenderer, Dx12Scene3dRenderer, OffscreenFrame, OffscreenRenderer, Scene3dFrame,
    Scene3dRenderer, Scenario,
};
use sparkle_input::Input;
use sparkle_ra3::{
    PointerRoute, PrototypeCatalog, Ra3AdapterScenario, UiPanel, VisualBlock, VisualCamera, VisualDrawOrder, VisualPick, VisualViewport,
    build_runtime, build_visual_scene, pick_visual, state_of,
};
use sparkle_renderer::{DrawList, UiRenderBatch};
use sparkle_runtime::InputEventKind;
use sparkle_types::{Color, Vec2};
use sparkle_widget::{Insets, Layout, LayoutSpec, Size, Style, UiFrame, UiRuntime, WidgetBuilder, WidgetKind, widgets::panel as panel_widget};

const FRONT: [f32; 4] = [0.1, 0.9, 0.2, 1.0];
const BACK: [f32; 4] = [0.85, 0.1, 0.1, 1.0];
const PANEL: [f32; 4] = [0.1, 0.2, 1.0, 1.0];
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn blocks() -> Vec<VisualBlock> {
    vec![
        VisualBlock {
            object_id: 2,
            center_image: [160.0, 100.0],
            size_image: [120.0, 100.0],
            world_z: 70.0,
            color: BACK,
        },
        VisualBlock {
            object_id: 1,
            center_image: [170.0, 100.0],
            size_image: [80.0, 70.0],
            world_z: 20.0,
            color: FRONT,
        },
    ]
}

fn camera() -> VisualCamera {
    VisualCamera::new(0.0, 100.0).expect("camera")
}

fn base_viewport() -> VisualViewport {
    VisualViewport::new(320, 200, 1.0, 320.0, 200.0).expect("viewport")
}

fn panel_rect() -> UiPanel {
    // 逻辑矩形覆盖后景色块右缘 210..220、50..70 的一角，用于验证面板命中优先于世界像素。
    UiPanel::new(210.0, 15.0, 90.0, 55.0, PANEL).expect("panel")
}

fn render_visual(
    renderer: &mut Dx12Scene3dRenderer,
    viewport: &VisualViewport,
    c: &VisualCamera,
    order: VisualDrawOrder,
) -> Scene3dFrame {
    let scene = build_visual_scene(viewport, c, &blocks(), order).expect("valid visual scene");
    renderer.render(&scene).expect("GPU scene render")
}

fn render_panel(
    renderer: &mut Dx12OffscreenRenderer,
    converter: &mut BatchConverter,
    viewport: &VisualViewport,
    panel: &UiPanel,
) -> OffscreenFrame {
    let mut draw = DrawList::new(Color::rgba(0.0, 0.0, 0.0, 1.0));
    let mut batch = UiRenderBatch::new();
    panel.append_to_batch(viewport, &mut batch);
    let scene = converter
        .convert(viewport.window_width_px, viewport.window_height_px, &mut draw, &mut batch)
        .expect("convert UI batch");
    renderer.render(&scene).expect("GPU UI panel render")
}

fn scene_pixel(frame: &Scene3dFrame, x: u32, y: u32) -> [u8; 4] {
    let index = (y as usize * frame.width as usize + x as usize) * 4;
    [frame.color[index], frame.color[index + 1], frame.color[index + 2], frame.color[index + 3]]
}

fn scene_id(frame: &Scene3dFrame, x: u32, y: u32) -> u32 {
    frame.object_ids[y as usize * frame.width as usize + x as usize]
}

fn scene_depth(frame: &Scene3dFrame, x: u32, y: u32) -> f32 {
    frame.depth[y as usize * frame.width as usize + x as usize]
}

fn assert_near_color(actual: [u8; 4], expected: [f32; 4], context: &str) {
    for channel in 0..4 {
        let expected_byte = (expected[channel] * 255.0).round() as i32;
        let actual_byte = i32::from(actual[channel]);
        assert!(
            (actual_byte - expected_byte).abs() <= 3,
            "{context}: channel {channel} expected ~{expected_byte}, got {} ({actual:?})",
            actual[channel]
        );
    }
}

fn image_pixel(viewport: &VisualViewport, image_x: f32, image_y: f32) -> (f32, f32) {
    viewport.image_to_physical(image_x, image_y)
}

fn assert_world_hit(
    frame: &Scene3dFrame,
    viewport: &VisualViewport,
    image_x: f32,
    image_y: f32,
    expected_color: [f32; 4],
    expected_id: u32,
    expected_depth: f32,
    context: &str,
) {
    let (px, py) = image_pixel(viewport, image_x, image_y);
    assert!(px >= 0.0 && py >= 0.0, "{context}: physical point ({px}, {py}) is outside frame");
    let x = px.floor() as u32;
    let y = py.floor() as u32;
    assert!(x < frame.width && y < frame.height, "{context}: pixel ({x}, {y}) outside {}x{}", frame.width, frame.height);
    assert_near_color(scene_pixel(frame, x, y), expected_color, &format!("{context} color"));
    assert_eq!(scene_id(frame, x, y), expected_id, "{context} object id");
    let depth = scene_depth(frame, x, y);
    assert!((depth - expected_depth).abs() < 2e-3, "{context}: depth expected {expected_depth}, got {depth}");
    let pick = pick_visual(frame, viewport, px + 0.5, py + 0.5);
    assert_eq!(
        pick,
        VisualPick::World { object_id: if expected_id == 0 { None } else { Some(expected_id) } },
        "{context} pick result"
    );
}

#[test]
fn controlled_color_blocks_match_gpu_depth_id_pick_and_swapped_submission_order() {
    let Ok(mut renderer) = Dx12Scene3dRenderer::new()
    else {
        panic!("DX12 scene renderer required for P1-B GPU readback evidence");
    };
    let viewport = base_viewport();

    let submitted = render_visual(&mut renderer, &viewport, &camera(), VisualDrawOrder::Submitted);
    assert_eq!((submitted.width, submitted.height), (320, 200));
    assert_eq!(submitted.instances, 2);
    // 重叠中心 (170,100)：前景绿色、对象 1、深度 0.2；后景只露出的 (110,100)：红色、对象 2、深度 0.7。
    assert_world_hit(&submitted, &viewport, 170.0, 100.0, FRONT, 1, 0.2, "front overlap");
    assert_world_hit(&submitted, &viewport, 110.0, 100.0, BACK, 2, 0.7, "back visible");
    // 空白点：无对象、深度为 1.0、清屏色。
    assert_world_hit(&submitted, &viewport, 300.0, 20.0, CLEAR, 0, 1.0, "blank");
    let depth_front = scene_depth(&submitted, 170, 100);
    let depth_back = scene_depth(&submitted, 110, 100);
    assert!(depth_front < depth_back, "front depth {depth_front} must be nearer than back depth {depth_back}");

    let reversed = render_visual(&mut renderer, &viewport, &camera(), VisualDrawOrder::Reversed);
    assert_eq!(submitted.color, reversed.color, "swapping draw order must not change color readback");
    assert_eq!(submitted.object_ids, reversed.object_ids, "swapping draw order must not change object ID readback");
    assert_eq!(submitted.depth, reversed.depth, "swapping draw order must not change depth readback");
    println!(
        "P1B-GPU-BLOCKS front@(170,100) color={:?} id={} depth={:.4} pick={:?}; back@(110,100) color={:?} id={} depth={:.4} pick={:?}; blank@(300,20) color={:?} id={} depth={:.4} pick={:?}; reversed_submitted_readback_equal=true; instances={} readback_seq={}",
        scene_pixel(&submitted, 170, 100),
        scene_id(&submitted, 170, 100),
        depth_front,
        pick_visual(&submitted, &viewport, 170.5, 100.5),
        scene_pixel(&submitted, 110, 100),
        scene_id(&submitted, 110, 100),
        depth_back,
        pick_visual(&submitted, &viewport, 110.5, 100.5),
        scene_pixel(&submitted, 300, 20),
        scene_id(&submitted, 300, 20),
        scene_depth(&submitted, 300, 20),
        pick_visual(&submitted, &viewport, 300.5, 20.5),
        submitted.instances,
        submitted.readback_seq,
    );
}

#[test]
fn viewport_pan_zoom_window_dpi_and_ui_panel_share_pixels_and_hit_results() {
    let Ok(mut scene_renderer) = Dx12Scene3dRenderer::new()
    else {
        panic!("DX12 scene renderer required for P1-B viewport evidence");
    };
    let Ok(mut ui_renderer) = Dx12OffscreenRenderer::new()
    else {
        panic!("DX12 2D renderer required for P1-B UI evidence");
    };
    let mut converter = BatchConverter::new();
    let c = camera();
    let panel = panel_rect();

    // 基准视口与 UI 面板：独立读取三维色块与 UI 面板 GPU 像素，并验证面板命中预览。
    let mut base = base_viewport();
    base.set_ui_panel(Some(panel.clone()));
    let base_frame = render_visual(&mut scene_renderer, &base, &c, VisualDrawOrder::Submitted);
    assert_world_hit(&base_frame, &base, 300.0, 20.0, CLEAR, 0, 1.0, "base blank outside panel");
    assert_world_hit(&base_frame, &base, 110.0, 100.0, BACK, 2, 0.7, "base back outside panel");
    let ui_frame = render_panel(&mut ui_renderer, &mut converter, &base, &panel);
    assert_eq!((ui_frame.width, ui_frame.height), (320, 200));
    let panel_center = base.physical_to_logical(255.5, 42.5);
    assert_eq!(base.pointer_route(255.5, 42.5), PointerRoute::Ui);
    assert_eq!(base.pointer_route(100.0, 100.0), PointerRoute::World { image_x: 100.0, image_y: 100.0 });
    assert!(panel.contains_logical(panel_center.0, panel_center.1));
    assert_near_color(ui_frame.pixel_at(255, 42).expect("panel pixel"), PANEL, "base UI panel pixel");
    assert_near_color(ui_frame.pixel_at(100, 100).expect("outside panel pixel"), CLEAR, "base UI outside pixel");
    // 面板压在后景色块上：GPU 场景颜色仍是红色，但指针拾取必须先返回 UI，不能穿透到对象 2。
    let (overlap_px, overlap_py) = base.image_to_physical(215.0, 60.0);
    assert_eq!(scene_id(&base_frame, overlap_px.floor() as u32, overlap_py.floor() as u32), 2);
    assert_eq!(pick_visual(&base_frame, &base, overlap_px + 0.5, overlap_py + 0.5), VisualPick::Ui);
    assert_near_color(ui_frame.pixel_at(215, 60).expect("panel overlap pixel"), PANEL, "base UI overlap pixel");
    println!(
        "P1B-VIEWPORT base window=320x200 dpi=1.0 panel_logical=210,15,90x55 panel_px(255,42)={:?} outside_panel_px(100,100)={:?} overlap_scene_id={} overlap_pick={:?} overlap_ui_px={:?}",
        ui_frame.pixel_at(255, 42).expect("panel pixel"),
        ui_frame.pixel_at(100, 100).expect("outside pixel"),
        scene_id(&base_frame, overlap_px.floor() as u32, overlap_py.floor() as u32),
        pick_visual(&base_frame, &base, overlap_px + 0.5, overlap_py + 0.5),
        ui_frame.pixel_at(215, 60).expect("panel overlap pixel"),
    );

    // 平移 + 缩放：图像 (170,100) 与 (110,100) 的新物理像素、ID、深度和命中一致。
    let mut moved = base_viewport();
    moved.set_pan(20.0, -10.0).expect("pan");
    moved.set_zoom(1.25).expect("zoom");
    let moved_frame = render_visual(&mut scene_renderer, &moved, &c, VisualDrawOrder::Submitted);
    assert_world_hit(&moved_frame, &moved, 170.0, 100.0, FRONT, 1, 0.2, "panned zoomed front");
    assert_world_hit(&moved_frame, &moved, 110.0, 100.0, BACK, 2, 0.7, "panned zoomed back");
    assert_world_hit(&moved_frame, &moved, 20.0, 180.0, CLEAR, 0, 1.0, "panned zoomed blank");
    let old_center = base.image_to_physical(170.0, 100.0);
    let new_center = moved.image_to_physical(170.0, 100.0);
    assert_ne!(old_center, new_center, "pan/zoom must move the projected screen point");
    println!(
        "P1B-VIEWPORT pan=20,-10 zoom=1.25 image(170,100) physical {old_center:?}->{new_center:?} front_px={:?} id={} depth={:.4} back_px={:?} id={} depth={:.4}",
        moved.image_to_physical(170.0, 100.0),
        scene_id(&moved_frame, new_center.0.floor() as u32, new_center.1.floor() as u32),
        scene_depth(&moved_frame, new_center.0.floor() as u32, new_center.1.floor() as u32),
        moved.image_to_physical(110.0, 100.0),
        scene_id(&moved_frame, moved.image_to_physical(110.0, 100.0).0.floor() as u32, moved.image_to_physical(110.0, 100.0).1.floor() as u32),
        scene_depth(&moved_frame, moved.image_to_physical(110.0, 100.0).0.floor() as u32, moved.image_to_physical(110.0, 100.0).1.floor() as u32),
    );

    // 窗口尺寸 480x300、DPI 1.5：逻辑尺寸仍为 320x200，但物理像素与 UI 面板矩形按 1.5 倍放置。
    let mut hidpi = base_viewport();
    hidpi.set_window(480, 300, 1.5).expect("hidpi window");
    hidpi.set_ui_panel(Some(panel.clone()));
    assert_eq!((hidpi.logical_width(), hidpi.logical_height()), (320.0, 200.0));
    let hidpi_frame = render_visual(&mut scene_renderer, &hidpi, &c, VisualDrawOrder::Submitted);
    assert_eq!((hidpi_frame.width, hidpi_frame.height), (480, 300));
    let (front_px, front_py) = hidpi.image_to_physical(170.0, 100.0);
    assert!((front_px - 255.0).abs() < 1e-3 && (front_py - 150.0).abs() < 1e-3);
    assert_world_hit(&hidpi_frame, &hidpi, 170.0, 100.0, FRONT, 1, 0.2, "dpi 1.5 front");
    assert_world_hit(&hidpi_frame, &hidpi, 110.0, 100.0, BACK, 2, 0.7, "dpi 1.5 back");
    assert_world_hit(&hidpi_frame, &hidpi, 300.0, 20.0, CLEAR, 0, 1.0, "dpi 1.5 blank");
    let hidpi_ui = render_panel(&mut ui_renderer, &mut converter, &hidpi, &panel);
    assert_eq!((hidpi_ui.width, hidpi_ui.height), (480, 300));
    assert_near_color(hidpi_ui.pixel_at(382, 63).expect("hidpi panel pixel"), PANEL, "dpi 1.5 UI panel pixel");
    assert_near_color(hidpi_ui.pixel_at(100, 100).expect("hidpi outside pixel"), CLEAR, "dpi 1.5 UI outside pixel");
    assert_eq!(hidpi.pointer_route(382.0, 63.0), PointerRoute::Ui);
    assert_eq!(pick_visual(&hidpi_frame, &hidpi, 382.0, 63.0), VisualPick::Ui);
    assert!(matches!(hidpi.pointer_route(314.0, 63.0), PointerRoute::World { .. }));
    // 面板物理左边界 315；左侧 1 像素为世界坐标。
    assert!(matches!(pick_visual(&hidpi_frame, &hidpi, 314.0, 63.0), VisualPick::World { .. }));
    println!(
        "P1B-VIEWPORT dpi=1.5 window=480x300 logical=320x200 front_px={:?} color={:?} id={} depth={:.4} pick={:?}; ui_panel_px(382,63)={:?} ui_outside_px(100,100)={:?}; hit_panel={:?} hit_left_of_panel={:?}",
        (front_px, front_py),
        scene_pixel(&hidpi_frame, front_px.floor() as u32, front_py.floor() as u32),
        scene_id(&hidpi_frame, front_px.floor() as u32, front_py.floor() as u32),
        scene_depth(&hidpi_frame, front_px.floor() as u32, front_py.floor() as u32),
        pick_visual(&hidpi_frame, &hidpi, front_px + 0.5, front_py + 0.5),
        hidpi_ui.pixel_at(382, 63).expect("hidpi panel pixel"),
        hidpi_ui.pixel_at(100, 100).expect("hidpi outside pixel"),
        hidpi.pointer_route(382.0, 63.0),
        hidpi.pointer_route(314.0, 63.0),
    );

    // DPI 2.0：逻辑尺寸仍为 320x200，同一图像坐标与 UI 面板的物理像素整体放大两倍。
    let mut dpi2 = base_viewport();
    dpi2.set_window(640, 400, 2.0).expect("dpi 2.0 window");
    dpi2.set_ui_panel(Some(panel.clone()));
    assert_eq!((dpi2.logical_width(), dpi2.logical_height()), (320.0, 200.0));
    let dpi2_frame = render_visual(&mut scene_renderer, &dpi2, &c, VisualDrawOrder::Submitted);
    assert_eq!((dpi2_frame.width, dpi2_frame.height), (640, 400));
    let (dpi2_front_x, dpi2_front_y) = dpi2.image_to_physical(170.0, 100.0);
    assert!((dpi2_front_x - 340.0).abs() < 1e-3 && (dpi2_front_y - 200.0).abs() < 1e-3);
    assert_world_hit(&dpi2_frame, &dpi2, 170.0, 100.0, FRONT, 1, 0.2, "dpi 2.0 front");
    assert_world_hit(&dpi2_frame, &dpi2, 110.0, 100.0, BACK, 2, 0.7, "dpi 2.0 back");
    assert_world_hit(&dpi2_frame, &dpi2, 300.0, 20.0, CLEAR, 0, 1.0, "dpi 2.0 blank");
    let dpi2_ui = render_panel(&mut ui_renderer, &mut converter, &dpi2, &panel);
    assert_eq!((dpi2_ui.width, dpi2_ui.height), (640, 400));
    // 逻辑面板 (210,15,90x55) -> 物理 (420,30,180x110)；中心 (510,85) 为面板色，外侧 (100,100) 为清屏色。
    assert_near_color(dpi2_ui.pixel_at(510, 85).expect("dpi2 panel pixel"), PANEL, "dpi 2.0 UI panel pixel");
    assert_near_color(dpi2_ui.pixel_at(100, 100).expect("dpi2 outside pixel"), CLEAR, "dpi 2.0 UI outside pixel");
    assert_eq!(dpi2.pointer_route(510.0, 85.0), PointerRoute::Ui);
    assert_eq!(pick_visual(&dpi2_frame, &dpi2, 510.0, 85.0), VisualPick::Ui);
    assert!(matches!(dpi2.pointer_route(419.0, 85.0), PointerRoute::World { .. }));
    assert!(matches!(pick_visual(&dpi2_frame, &dpi2, 419.0, 85.0), VisualPick::World { .. }));
    println!(
        "P1B-VIEWPORT dpi=2.0 window=640x400 logical=320x200 front_px={:?} color={:?} id={} depth={:.4} pick={:?}; ui_panel_px(510,85)={:?} ui_outside_px(100,100)={:?}; hit_panel={:?} hit_left_of_panel={:?}",
        (dpi2_front_x, dpi2_front_y),
        scene_pixel(&dpi2_frame, 340, 200),
        scene_id(&dpi2_frame, 340, 200),
        scene_depth(&dpi2_frame, 340, 200),
        pick_visual(&dpi2_frame, &dpi2, 340.5, 200.5),
        dpi2_ui.pixel_at(510, 85).expect("dpi2 panel pixel"),
        dpi2_ui.pixel_at(100, 100).expect("dpi2 outside pixel"),
        dpi2.pointer_route(510.0, 85.0),
        dpi2.pointer_route(419.0, 85.0),
    );

    // 窗口尺寸 640x400、DPI 1.0：逻辑中心变为 (320,200)，同一图像坐标整体右/下移动。
    let mut resized = base_viewport();
    resized.set_window(640, 400, 1.0).expect("resized window");
    resized.set_ui_panel(Some(panel.clone()));
    assert_eq!((resized.logical_width(), resized.logical_height()), (640.0, 400.0));
    let resized_frame = render_visual(&mut scene_renderer, &resized, &c, VisualDrawOrder::Submitted);
    assert_eq!((resized_frame.width, resized_frame.height), (640, 400));
    let (moved_x, moved_y) = resized.image_to_physical(170.0, 100.0);
    assert!((moved_x - 330.0).abs() < 1e-3 && (moved_y - 200.0).abs() < 1e-3);
    println!(
        "P1B-VIEWPORT resized window=640x400 dpi=1.0 logical=640x400 image(170,100) physical=({moved_x},{moved_y}) color={:?} id={} depth={:.4} pick={:?}",
        scene_pixel(&resized_frame, moved_x.floor() as u32, moved_y.floor() as u32),
        scene_id(&resized_frame, moved_x.floor() as u32, moved_y.floor() as u32),
        scene_depth(&resized_frame, moved_x.floor() as u32, moved_y.floor() as u32),
        pick_visual(&resized_frame, &resized, moved_x + 0.5, moved_y + 0.5),
    );
    assert_world_hit(&resized_frame, &resized, 170.0, 100.0, FRONT, 1, 0.2, "resized front");
    assert_world_hit(&resized_frame, &resized, 110.0, 100.0, BACK, 2, 0.7, "resized back");
    assert_world_hit(&resized_frame, &resized, 300.0, 20.0, CLEAR, 0, 1.0, "resized blank");
    let resized_ui = render_panel(&mut ui_renderer, &mut converter, &resized, &panel);
    assert_eq!((resized_ui.width, resized_ui.height), (640, 400));
    assert_near_color(resized_ui.pixel_at(255, 42).expect("resized panel pixel"), PANEL, "resized UI panel pixel");
    assert_eq!(resized.pointer_route(255.0, 42.0), PointerRoute::Ui);

    // 关闭三维与二维离屏渲染器后重新打开：新设备读回序号从 1 开始，像素/ID/深度与关闭前一致。
    let last_scene_seq = resized_frame.readback_seq;
    let last_ui_seq = resized_ui.readback_seq;
    assert!(last_scene_seq >= 2 && last_ui_seq >= 2, "renderers must have advanced before close/reopen");
    let saved_scene = resized_frame.clone();
    let saved_ui = resized_ui.clone();
    drop(scene_renderer);
    drop(ui_renderer);

    let Ok(mut reopened_scene) = Dx12Scene3dRenderer::new()
    else {
        panic!("DX12 scene renderer required after reopen");
    };
    let Ok(mut reopened_ui) = Dx12OffscreenRenderer::new()
    else {
        panic!("DX12 2D renderer required after reopen");
    };
    let mut reopened_converter = BatchConverter::new();
    let reopened_frame = render_visual(&mut reopened_scene, &resized, &c, VisualDrawOrder::Submitted);
    assert_eq!(reopened_frame.readback_seq, 1, "reopened scene renderer must start fresh readback sequence");
    assert_eq!(reopened_frame.color, saved_scene.color, "reopened scene color differs");
    assert_eq!(reopened_frame.object_ids, saved_scene.object_ids, "reopened scene object IDs differ");
    assert_eq!(reopened_frame.depth, saved_scene.depth, "reopened scene depth differs");
    let reopened_ui_frame = render_panel(&mut reopened_ui, &mut reopened_converter, &resized, &panel);
    assert_eq!(reopened_ui_frame.readback_seq, 1, "reopened UI renderer must start fresh readback sequence");
    assert_eq!(reopened_ui_frame.pixels, saved_ui.pixels, "reopened UI pixels differ");
    println!(
        "P1B-REOPEN closed_scene_seq={last_scene_seq} closed_ui_seq={last_ui_seq} reopened_scene_seq={} reopened_ui_seq={} scene_equal=true ui_equal=true",
        reopened_frame.readback_seq,
        reopened_ui_frame.readback_seq,
    );
}

#[test]
fn widget_panel_layout_matches_viewport_rect_and_blocks_world_input() {
    let viewport = base_viewport();
    let panel = panel_rect();
    let mut ui = UiRuntime::new();
    let root_id = ui
        .mount_scene(
            WidgetBuilder::new(WidgetKind::Root)
                .key("ra3-p1b-root")
                .layout(LayoutSpec { kind: Layout::Absolute, width: Size::Fill, height: Size::Fill, ..LayoutSpec::default() })
                .child(
                    panel_widget()
                        .key("ra3-p1b-panel")
                        .layout(LayoutSpec::absolute_bounds(panel.left, panel.top, panel.width, panel.height))
                        .style(Style { background: Some(Color::rgba(PANEL[0], PANEL[1], PANEL[2], PANEL[3])), border_width: Some(0.0), ..Style::default() }),
                ),
        )
        .expect("mount widget panel");
    let panel_id = ui.tree.child_by_key(root_id, "ra3-p1b-panel").expect("panel child");
    let logical_w = viewport.logical_width();
    let logical_h = viewport.logical_height();

    let mut input = Input::default();
    input.begin_frame();
    input.on_cursor(panel.left + panel.width * 0.5, panel.top + panel.height * 0.5);
    let frame = UiFrame {
        dt: 1.0 / 60.0,
        screen_size: Vec2::new(logical_w, logical_h),
        dpi_scale: viewport.dpi_scale,
        ui_scale: 1.0,
        safe_area: Insets::default(),
        input: &input,
    };
    ui.begin_frame(&frame);
    ui.layout(&frame);
    let rect = ui.tree.node(panel_id).expect("panel node").computed.rect;
    assert!(
        (rect.x - panel.left).abs() < 0.01 && (rect.y - panel.top).abs() < 0.01,
        "widget computed rect {rect:?} must match panel left/top {} / {} (root={:?})",
        panel.left,
        panel.top,
        ui.tree.node(root_id).map(|node| node.computed.rect)
    );
    assert!(
        (rect.w - panel.width).abs() < 0.01 && (rect.h - panel.height).abs() < 0.01,
        "widget computed rect {rect:?} must match panel size {} x {}",
        panel.width,
        panel.height
    );
    ui.dispatch_input(&frame);
    assert!(ui.state.input_blocked, "widget panel hit must block world input");

    let mut batch = UiRenderBatch::new();
    ui.paint_into(&mut batch);
    let center_x = rect.x + rect.w * 0.5;
    let center_y = rect.y + rect.h * 0.5;
    assert!(
        batch.quads.iter().any(|quad| {
            center_x >= quad.rect.x
                && center_x < quad.rect.x + quad.rect.w
                && center_y >= quad.rect.y
                && center_y < quad.rect.y + quad.rect.h
        }),
        "widget paint batch must include the panel background at its layout rect"
    );

    input.begin_frame();
    input.on_cursor(10.0, 10.0);
    let frame = UiFrame {
        dt: 1.0 / 60.0,
        screen_size: Vec2::new(logical_w, logical_h),
        dpi_scale: viewport.dpi_scale,
        ui_scale: 1.0,
        safe_area: Insets::default(),
        input: &input,
    };
    ui.begin_frame(&frame);
    ui.layout(&frame);
    ui.dispatch_input(&frame);
    assert!(
        !ui.state.input_blocked,
        "pointer outside the panel must not block world input (hovered={:?}, root kind={:?}, root layer={:?}, panel rect={:?})",
        ui.state.hovered.map(|id| (id, ui.tree.node(id).map(|node| (node.kind, node.layer, node.computed.rect)))),
        ui.tree.node(root_id).map(|node| node.kind),
        ui.tree.node(root_id).map(|node| node.layer),
        ui.tree.node(panel_id).map(|node| node.computed.rect),
    );
    println!(
        "P1B-WIDGET rect={rect:?} center_hit_blocked=true outside_hit_blocked=false paint_quads={}",
        batch.quads.len(),
    );
}

#[test]
fn ra3_runtime_ui_panel_blocks_selection_and_move_under_dpi_zoom() {
    let scene_json = r#"{
      "schema": "ra3.sparkle-scene/v4",
      "map": {
        "width": 4, "height": 4, "borderWidth": 1, "cellWorldSize": 10,
        "axes": {"gridX": "x", "gridY": "y", "imageX": "x", "imageY": "y", "verticalRule": "imageY=(gridHeight-gridY)*scale"}
      },
      "terrain": {"encoding": "hex-rows-lsb", "width": 4, "height": 4, "rowStride": 1, "impassability": "00000000", "trueCount": 0},
      "objects": [
        {"typeName": "TestTank", "worldX": 10, "worldY": 20, "worldZ": 12.5, "angle": 0.5, "gameplay": {"owner": "Allied01", "team": "teamAllied01", "uniqueId": "TestTank 1", "initialHealth": 120, "enabled": true, "powered": true, "targetable": true, "sleeping": false, "recruitableAI": true, "indestructible": false, "unsellable": false, "basePriority": 40, "basePhase": 1}}
      ]
    }"#;
    let scene = sparkle_ra3::Ra3Scene::from_json(scene_json).expect("scene");
    let catalog = PrototypeCatalog::from_json(include_str!("fixtures/test-catalog.json")).expect("catalog");
    let mut runtime = build_runtime(&scene, &catalog, 60, 8).expect("runtime");
    let panel = UiPanel::new(220.0, 120.0, 80.0, 60.0, PANEL).expect("panel");
    let mut viewport = VisualViewport::new(600, 600, 1.5, 4.0, 4.0).expect("viewport");
    viewport.set_zoom(50.0).expect("zoom");
    viewport.set_ui_panel(Some(panel));
    runtime.world_mut().resources.insert(viewport);
    let dt = 16_666_667;

    // 图像 (3,1) -> 逻辑 (250,150) -> 物理 (375,225)，落在面板 (220..300,120..180) 内。
    runtime.push_input_at_step(1, InputEventKind::PointerMove { x: 375.0, y: 225.0 }).expect("step1");
    runtime.push_input_at_step(2, InputEventKind::PointerButton { button: 0, pressed: true }).expect("step2");
    runtime.push_input_at_step(3, InputEventKind::PointerButton { button: 0, pressed: false }).expect("step3");
    for expected_step in 1..=3 {
        runtime.frame(dt).expect("frame");
        assert_eq!(state_of(runtime.world()).step, expected_step);
    }
    let blocked = state_of(runtime.world());
    assert!(blocked.pointer_over_ui, "physical pointer inside DPI-scaled panel must route to UI");
    assert_eq!(blocked.selected_index, -1, "click over panel must not select tank");
    assert_eq!(blocked.last_command, "ui_consumed");
    assert_eq!((blocked.cursor_x, blocked.cursor_y), (0.0, 0.0), "pointer over panel must not move world cursor");

    // 移除面板后同一物理点命中世界 (3,1) 并选中坦克。
    runtime.world_mut().resources.get_mut::<VisualViewport>().expect("viewport").set_ui_panel(None);
    runtime.push_input_at_step(4, InputEventKind::PointerMove { x: 375.0, y: 225.0 }).expect("step4");
    runtime.push_input_at_step(5, InputEventKind::PointerButton { button: 0, pressed: true }).expect("step5");
    runtime.push_input_at_step(6, InputEventKind::PointerButton { button: 0, pressed: false }).expect("step6");
    for expected_step in 4..=6 {
        runtime.frame(dt).expect("frame");
        assert_eq!(state_of(runtime.world()).step, expected_step);
    }
    let selected = state_of(runtime.world());
    assert!(!selected.pointer_over_ui);
    assert_eq!((selected.cursor_x, selected.cursor_y), (3.0, 1.0));
    assert_eq!(selected.selected_index, 0);
    assert_eq!(selected.selected_type, "TestTank");
    let order_before_panel_move = selected.selected_order.clone();
    assert_eq!(selected.last_command, "select_owned");

    // 面板再次出现并覆盖右键目标：右键按下不得下发移动命令，已有选择保持不变。
    let panel = UiPanel::new(220.0, 120.0, 80.0, 60.0, PANEL).expect("panel");
    runtime.world_mut().resources.get_mut::<VisualViewport>().expect("viewport").set_ui_panel(Some(panel));
    runtime.push_input_at_step(7, InputEventKind::PointerMove { x: 375.0, y: 225.0 }).expect("step7");
    runtime.push_input_at_step(8, InputEventKind::PointerButton { button: 2, pressed: true }).expect("step8");
    runtime.push_input_at_step(9, InputEventKind::PointerButton { button: 2, pressed: false }).expect("step9");
    for expected_step in 7..=9 {
        runtime.frame(dt).expect("frame");
        assert_eq!(state_of(runtime.world()).step, expected_step);
    }
    let blocked_order = state_of(runtime.world());
    assert!(blocked_order.pointer_over_ui);
    assert_eq!(blocked_order.last_command, "ui_consumed");
    assert_eq!(blocked_order.selected_index, 0, "right-click over UI must preserve selection");
    assert_eq!(blocked_order.selected_order, order_before_panel_move, "right-click over UI must not issue a move order");
    assert_eq!((blocked_order.cursor_x, blocked_order.cursor_y), (3.0, 1.0));

    // 面板移除后，在图像 (1,1) 对应的物理点 (225,225) 右键可正常下达移动命令。
    runtime.world_mut().resources.get_mut::<VisualViewport>().expect("viewport").set_ui_panel(None);
    runtime.push_input_at_step(10, InputEventKind::PointerMove { x: 225.0, y: 225.0 }).expect("step10");
    runtime.push_input_at_step(11, InputEventKind::PointerButton { button: 2, pressed: true }).expect("step11");
    runtime.push_input_at_step(12, InputEventKind::PointerButton { button: 2, pressed: false }).expect("step12");
    for expected_step in 10..=12 {
        runtime.frame(dt).expect("frame");
        assert_eq!(state_of(runtime.world()).step, expected_step);
    }
    let moved = state_of(runtime.world());
    assert_eq!(moved.last_command, "move_accepted");
    assert_eq!(moved.selected_order, "move");
    println!(
        "P1B-RA3-UI dpi=1.5 zoom=50 panel_over_tank_px(375,225) blocked_pointer_over_ui={} blocked_last_command={} blocked_selected_index={} blocked_cursor_x={:?} -> panel_removed_selected_index={} selected_type={} last_command={} -> panel_reblocked_last_command={} preserved_selection={} preserved_order={} -> panel_removed_move_command={} order={}",
        blocked.pointer_over_ui,
        blocked.last_command,
        blocked.selected_index,
        blocked.cursor_x,
        selected.selected_index,
        selected.selected_type,
        selected.last_command,
        blocked_order.last_command,
        blocked_order.selected_index,
        blocked_order.selected_order == order_before_panel_move,
        moved.last_command,
        moved.selected_order,
    );

    // 同一场景也通过公开 Scenario 入口保持可构建，证明默认视口不破坏旧场景。
    let default_case = Ra3AdapterScenario::simulation("p1b-default-viewport", scene, 1).with_catalog(catalog);
    let mut default_runtime = default_case.build().expect("default runtime");
    default_runtime.frame(16_666_667).expect("default viewport frame");
    assert_eq!(state_of(default_runtime.world()).step, 1);
}
