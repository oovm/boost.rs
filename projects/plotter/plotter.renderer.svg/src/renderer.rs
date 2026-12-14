//! SVG 渲染器实现。
//!
//! 标记装配（数值、转义、颜色、图元、文档外壳）委托给 `plotter-renderer` 的
//! `svg` 写出内核；本模块只保留绘图场景的领域策略：Y 轴翻转、三维投影与深度排序。

use plotter_renderer::{
    Capability, Drawable, FrameReport, PreparedScene, RenderTarget, Renderer, RendererCapabilities,
    svg::{SvgDocument, SvgDocumentOptions, SvgElement, css_rgba, points_attr},
    walk_drawables,
};
use plotter_types::plot::{Diagnostic, DiagnosticCode, Result};
use plotter_view::{Mesh3Node, Point2, PolylineNode, Scene, try_project_to_screen};

/// SVG 渲染器。
#[derive(Debug, Default, Clone, Copy)]
pub struct SvgRenderer;

impl SvgRenderer {
    /// 构造。
    pub const fn new() -> Self {
        Self
    }
}

impl Renderer for SvgRenderer {
    fn capabilities(&self) -> RendererCapabilities {
        RendererCapabilities { raster_2d: Capability::Unsupported, svg: Capability::Available, gpu: Capability::Unsupported }
    }

    fn prepare(&mut self, scene: &Scene) -> Result<PreparedScene> {
        Ok(PreparedScene::from_scene(scene))
    }

    fn render(&mut self, prepared: &PreparedScene, target: &mut RenderTarget) -> Result<FrameReport> {
        let RenderTarget::Svg(document) = target
        else {
            return Err(Diagnostic::error(DiagnosticCode::UnsupportedTarget, "SvgRenderer 需要 Svg 目标"));
        };

        let scene = &prepared.scene;
        let width = scene.viewport.width.max(1.0);
        let height = scene.viewport.height.max(1.0);
        let mut writer = SvgDocument::begin(
            width,
            height,
            &SvgDocumentOptions { xml_declaration: true, class: None, background: Some("white".to_string()) },
        );
        let mut primitive_count = 0_u32;

        walk_drawables(scene, |drawable| {
            match drawable {
                Drawable::Polyline(polyline) => {
                    primitive_count += 1;
                    writer.element(0, &polyline_element(polyline, height));
                }
                Drawable::Points(points) => {
                    primitive_count += points.positions.len() as u32;
                    let fill = css_rgba(points.fill);
                    for position in &points.positions {
                        let (x, y) = flip_y(*position, height);
                        writer.element(0, &circle_element(x, y, f64::from(points.size), &fill));
                    }
                }
                Drawable::Mesh(mesh) => {
                    primitive_count += 1;
                    let fill = css_rgba(mesh.fill);
                    for tri in mesh.indices.as_chunks::<3>().0 {
                        let points = [mesh.positions[tri[0] as usize], mesh.positions[tri[1] as usize], mesh.positions[tri[2] as usize]];
                        writer.element(0, &polygon_element(&points, height, &fill));
                    }
                }
                Drawable::Mesh3(mesh) => {
                    let triangles = project_mesh3(scene, mesh);
                    if !triangles.is_empty() {
                        primitive_count += 1;
                        let fill = css_rgba(mesh.fill);
                        for triangle in triangles {
                            writer.element(0, &polygon_element(&triangle, height, &fill));
                        }
                    }
                }
                Drawable::Points3(points) => {
                    let fill = css_rgba(points.fill);
                    for position in &points.positions {
                        let Some(p) = try_project_to_screen(&scene.camera, scene.viewport, *position)
                        else {
                            continue;
                        };
                        let (x, y) = flip_y(Point2::new(p.x, p.y), height);
                        writer.element(0, &circle_element(x, y, f64::from(points.size), &fill));
                        primitive_count += 1;
                    }
                }
                Drawable::Text(text) => {
                    primitive_count += 1;
                    let (x, y) = flip_y(text.position, height);
                    let mut element = SvgElement::new("text");
                    element.number("x", x);
                    element.number("y", y);
                    element.number("font-size", f64::from(text.size));
                    element.string("fill", &css_rgba(text.color));
                    element.string("font-family", "monospace");
                    element.string("text-anchor", text_anchor(text.anchor));
                    writer.text_element(0, &element, &text.content);
                }
                Drawable::Axis(axis) => {
                    primitive_count += 1 + axis.tick_count.max(2);
                    let stroke = css_rgba(axis.stroke);
                    let origin = axis.origin;
                    let end = if axis.horizontal {
                        Point2::new(origin.x + axis.length, origin.y)
                    }
                    else {
                        Point2::new(origin.x, origin.y + axis.length)
                    };
                    writer.element(0, &line_element(flip_y(origin, height), flip_y(end, height), &stroke));

                    let ticks = axis.tick_count.max(2);
                    for i in 0..ticks {
                        let t = f64::from(i) / f64::from(ticks - 1);
                        let (start, end) = if axis.horizontal {
                            let x = origin.x + axis.length * t;
                            (Point2::new(x, origin.y), Point2::new(x, origin.y - 6.0))
                        }
                        else {
                            let y = origin.y + axis.length * t;
                            (Point2::new(origin.x, y), Point2::new(origin.x - 6.0, y))
                        };
                        writer.element(0, &line_element(flip_y(start, height), flip_y(end, height), &stroke));
                    }
                }
            }
            Ok(())
        })?;

        *document = writer.finish();
        Ok(FrameReport { primitive_count })
    }
}

/// 便捷：Scene → SVG 文档字符串。
pub fn render_svg(scene: &Scene) -> Result<String> {
    let mut renderer = SvgRenderer::new();
    let prepared = renderer.prepare(scene)?;
    let mut target = RenderTarget::Svg(String::new());
    renderer.render(&prepared, &mut target)?;
    match target {
        RenderTarget::Svg(document) => Ok(document),
        RenderTarget::Rgba8(_) => unreachable!("svg renderer only writes svg"),
    }
}

fn flip_y(point: Point2, height: f64) -> (f64, f64) {
    (point.x, height - point.y)
}

fn polyline_element(polyline: &PolylineNode, height: f64) -> SvgElement {
    let mut element = SvgElement::new("polyline");
    element.string("fill", "none");
    element.string("stroke", &css_rgba(polyline.stroke));
    element.number("stroke-width", f64::from(polyline.linewidth));
    element.string("points", &points_attr(polyline.points.iter().map(|point| flip_y(*point, height))));
    element
}

fn circle_element(cx: f64, cy: f64, r: f64, fill: &str) -> SvgElement {
    let mut element = SvgElement::new("circle");
    element.number("cx", cx);
    element.number("cy", cy);
    element.number("r", r);
    element.string("fill", fill);
    element
}

fn polygon_element(points: &[Point2; 3], height: f64, fill: &str) -> SvgElement {
    let mut element = SvgElement::new("polygon");
    element.string("fill", fill);
    element.string("points", &points_attr(points.iter().map(|point| flip_y(*point, height))));
    element
}

fn line_element((x0, y0): (f64, f64), (x1, y1): (f64, f64), stroke: &str) -> SvgElement {
    let mut element = SvgElement::new("line");
    element.number("x1", x0);
    element.number("y1", y0);
    element.number("x2", x1);
    element.number("y2", y1);
    element.string("stroke", stroke);
    element.number("stroke-width", 1.0);
    element
}

fn text_anchor(anchor: plotter_view::TextAnchor) -> &'static str {
    match anchor {
        plotter_view::TextAnchor::Start => "start",
        plotter_view::TextAnchor::Middle => "middle",
        plotter_view::TextAnchor::End => "end",
    }
}

/// 三维网格：透视投影 + 深度排序，返回屏幕坐标下的三角形。
fn project_mesh3(scene: &Scene, mesh: &Mesh3Node) -> Vec<[Point2; 3]> {
    let mut tris = Vec::new();
    for tri in mesh.indices.as_chunks::<3>().0 {
        let Some(pa) = try_project_to_screen(&scene.camera, scene.viewport, mesh.positions[tri[0] as usize])
        else {
            continue;
        };
        let Some(pb) = try_project_to_screen(&scene.camera, scene.viewport, mesh.positions[tri[1] as usize])
        else {
            continue;
        };
        let Some(pc) = try_project_to_screen(&scene.camera, scene.viewport, mesh.positions[tri[2] as usize])
        else {
            continue;
        };
        let depth = (pa.depth + pb.depth + pc.depth) / 3.0;
        tris.push((depth, [Point2::new(pa.x, pa.y), Point2::new(pb.x, pb.y), Point2::new(pc.x, pc.y)]));
    }
    tris.sort_by(|a, b| b.0.total_cmp(&a.0));
    tris.into_iter().map(|(_, points)| points).collect()
}
