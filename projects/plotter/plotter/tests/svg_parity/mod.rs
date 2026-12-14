//! 交叉验收:同一组二维图元经两条入口导出应得到等价结果。
//!
//! 对齐策略(整改任务第 4 条):
//! - 坐标系:绘图后端对 Y 轴做翻转(屏幕 y = height - 场景 y),因此 view 侧
//!   预先按翻转后的坐标布点,两侧输出落在同一屏幕坐标系;
//! - 背景:绘图后端携带整幅白色背景 rect,文档场景画布透明,比较图元时排除
//!   该背景元素;
//! - 颜色与精度:两条入口共享 `plotter-renderer` 的 `svg` 写出内核,颜色 CSS、
//!   数值格式化、XML 转义同源,不再有各自的策略分叉。

use plotter::{
    scene::{Color, DisplayScene, MarkerShape, NodeKind, Point, SceneNode, ShapeStyle, Size, TextAnchor, TextStyle},
    types::plot::Rgba,
    view::{Point2, PointsNode, PolylineNode, Scene, SceneArena, SceneNodeKind, TextAnchor as ViewTextAnchor, TextNode, Viewport},
};

const HEIGHT: f64 = 100.0;

/// 文档场景入口:圆 marker、文本、直线。
fn display_scene_svg() -> String {
    let mut scene = DisplayScene::new(Size::new(100.0, HEIGHT));
    scene.push(SceneNode::new(NodeKind::Line {
        from: Point::new(0.0, 10.0),
        to: Point::new(50.0, 60.0),
        style: ShapeStyle::stroked(Color::BLACK, 1.5),
    }));
    scene.push(SceneNode::new(NodeKind::Marker {
        at: Point::new(60.0, 30.0),
        shape: MarkerShape::Circle,
        size: 8.0,
        style: ShapeStyle::filled(Color::BLACK),
    }));
    scene.push(SceneNode::new(NodeKind::Text {
        position: Point::new(10.0, 90.0),
        text: "A & B".to_string(),
        style: TextStyle {
            fill: Some(Color::BLACK),
            opacity: 1.0,
            font_family: Some("monospace".to_string()),
            font_size: 12.0,
            font_weight: None,
            text_anchor: TextAnchor::Middle,
        },
    }));
    scene.to_svg().expect("scene serializes")
}

/// 绘图场景入口:同一组图元,view 坐标按 Y 翻转预置。
fn view_scene_svg() -> String {
    let mut arena = SceneArena::new();
    let line = arena.insert(SceneNodeKind::Polyline(PolylineNode {
        points: vec![Point2::new(0.0, HEIGHT - 10.0), Point2::new(50.0, HEIGHT - 60.0)],
        stroke: Rgba::BLACK,
        linewidth: 1.5,
    }));
    let circle =
        arena.insert(SceneNodeKind::Points(PointsNode { positions: vec![Point2::new(60.0, HEIGHT - 30.0)], size: 4.0, fill: Rgba::BLACK }));
    let text = arena.insert(SceneNodeKind::Text(TextNode {
        position: Point2::new(10.0, HEIGHT - 90.0),
        content: "A & B".to_string(),
        size: 12.0,
        color: Rgba::BLACK,
        anchor: ViewTextAnchor::Middle,
    }));
    let root = arena.insert(SceneNodeKind::Group { children: vec![line, circle, text] });
    let scene = Scene::from_arena(root, arena, Viewport::new(100.0, HEIGHT));
    plotter::renderer::svg::render_svg(&scene).expect("view scene renders")
}

/// 取出 `<tag ...>` 片段的属性值。
fn attr(fragment: &str, name: &str) -> String {
    let key = format!("{name}=\"");
    let start = fragment.find(&key).unwrap_or_else(|| panic!("attribute {name} missing in {fragment}")) + key.len();
    let end = fragment[start..].find('"').expect("closing quote") + start;
    fragment[start..end].to_string()
}

/// 从文档中截取 `<tag` 起始的完整元素片段。
fn element(svg: &str, tag: &str) -> String {
    let start = svg.find(&format!("<{tag}")).unwrap_or_else(|| panic!("<{tag}> missing in {svg}"));
    let rest = &svg[start..];
    let end = if let Some(close) = rest.find("/>") {
        start + close + 2
    }
    else {
        let open_end = rest.find('>').expect("open tag end");
        let content_end = rest[open_end..].find(&format!("</{tag}>")).expect("close tag") + open_end + tag.len() + 3;
        start + content_end
    };
    svg[start..end].to_string()
}

#[test]
fn both_entries_share_the_viewbox_and_the_kernel_number_format() {
    let display = display_scene_svg();
    let view = view_scene_svg();
    assert!(display.contains("viewBox=\"0 0 100 100\""), "{display}");
    assert!(view.contains("viewBox=\"0 0 100 100\""), "{view}");
}

#[test]
fn circle_elements_are_byte_identical() {
    let display = element(&display_scene_svg(), "circle");
    let view = element(&view_scene_svg(), "circle");
    assert_eq!(display, view, "the same circle must serialize identically through both entries");
    assert_eq!(view, "<circle cx=\"60\" cy=\"30\" r=\"4\" fill=\"#000000\"/>");
}

#[test]
fn text_elements_carry_the_same_attributes_and_escaped_content() {
    let display = element(&display_scene_svg(), "text");
    let view = element(&view_scene_svg(), "text");
    for name in ["x", "y", "font-size", "font-family", "text-anchor", "fill"] {
        assert_eq!(attr(&display, name), attr(&view, name), "text attribute {name} diverges: {display} vs {view}");
    }
    assert!(display.contains(">A &amp; B<"), "{display}");
    assert!(view.contains(">A &amp; B<"), "{view}");
}

#[test]
fn line_and_polyline_describe_the_same_segment_with_the_same_paint() {
    let line = element(&display_scene_svg(), "line");
    let polyline = element(&view_scene_svg(), "polyline");
    assert_eq!(attr(&line, "stroke"), attr(&polyline, "stroke"));
    assert_eq!(attr(&line, "stroke-width"), attr(&polyline, "stroke-width"));
    assert_eq!(format!("{},{} {},{}", attr(&line, "x1"), attr(&line, "y1"), attr(&line, "x2"), attr(&line, "y2")), attr(&polyline, "points"));
}

#[test]
fn both_entries_stay_deterministic() {
    assert_eq!(display_scene_svg(), display_scene_svg());
    assert_eq!(view_scene_svg(), view_scene_svg());
}
