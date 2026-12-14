//! SVG 渲染器实现。
//!
//! Drawable 先经 Y 轴翻转与三维投影降到共享的抽象二维图元词汇
//! (`plotter-types` 的 `Shape2d` / `Paint2d`)，再由 `plotter-renderer` 的
//! `svg` 写出内核序列化为标记；本模块不拼装任何 SVG 语法，只保留绘图场景
//! 的领域策略：坐标翻转、投影与深度排序。

use plotter_renderer::{
    Capability, Drawable, FrameReport, PreparedScene, RenderTarget, Renderer, RendererCapabilities,
    svg::{PaintMode, SvgDocument, SvgDocumentOptions, write_shape},
    walk_drawables,
};
use plotter_types::{
    FontSpec, Paint2d, Point, Shape2d, TextAnchor, Transform,
    plot::{Diagnostic, DiagnosticCode, Result},
};
use plotter_view::{Mesh3Node, Point2, Scene, try_project_to_screen};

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
                    let shape = Shape2d::Polyline { points: flip_all(&polyline.points, height), closed: false };
                    let paint = Paint2d {
                        fill: None,
                        stroke: Some(polyline.stroke.into()),
                        stroke_width: f64::from(polyline.linewidth),
                        dash: None,
                        opacity: 1.0,
                    };
                    write_shape(&mut writer, 0, &shape, &[], Transform::IDENTITY, Some(&paint), PaintMode::Inline);
                }
                Drawable::Points(points) => {
                    primitive_count += points.positions.len() as u32;
                    let paint = Paint2d::filled(points.fill.into());
                    for position in &points.positions {
                        let shape = Shape2d::Circle { center: flip(*position, height), radius: f64::from(points.size) };
                        write_shape(&mut writer, 0, &shape, &[], Transform::IDENTITY, Some(&paint), PaintMode::Inline);
                    }
                }
                Drawable::Mesh(mesh) => {
                    primitive_count += 1;
                    let paint = Paint2d::filled(mesh.fill.into());
                    for tri in mesh.indices.as_chunks::<3>().0 {
                        let points = flip_all(
                            &[mesh.positions[tri[0] as usize], mesh.positions[tri[1] as usize], mesh.positions[tri[2] as usize]],
                            height,
                        );
                        write_shape(
                            &mut writer,
                            0,
                            &Shape2d::Polyline { points, closed: true },
                            &[],
                            Transform::IDENTITY,
                            Some(&paint),
                            PaintMode::Inline,
                        );
                    }
                }
                Drawable::Mesh3(mesh) => {
                    let triangles = project_mesh3(scene, mesh);
                    if !triangles.is_empty() {
                        primitive_count += 1;
                        let paint = Paint2d::filled(mesh.fill.into());
                        for points in triangles {
                            write_shape(
                                &mut writer,
                                0,
                                &Shape2d::Polyline { points: flip_all(&points, height), closed: true },
                                &[],
                                Transform::IDENTITY,
                                Some(&paint),
                                PaintMode::Inline,
                            );
                        }
                    }
                }
                Drawable::Points3(points) => {
                    let paint = Paint2d::filled(points.fill.into());
                    for position in &points.positions {
                        let Some(p) = try_project_to_screen(&scene.camera, scene.viewport, *position)
                        else {
                            continue;
                        };
                        let shape = Shape2d::Circle { center: flip(Point2::new(p.x, p.y), height), radius: f64::from(points.size) };
                        write_shape(&mut writer, 0, &shape, &[], Transform::IDENTITY, Some(&paint), PaintMode::Inline);
                        primitive_count += 1;
                    }
                }
                Drawable::Text(text) => {
                    primitive_count += 1;
                    let shape = Shape2d::Text {
                        position: flip(text.position, height),
                        content: text.content.clone(),
                        font: FontSpec {
                            family: Some("monospace".to_string()),
                            size: f64::from(text.size),
                            weight: None,
                            anchor: match text.anchor {
                                plotter_view::TextAnchor::Start => TextAnchor::Start,
                                plotter_view::TextAnchor::Middle => TextAnchor::Middle,
                                plotter_view::TextAnchor::End => TextAnchor::End,
                            },
                        },
                    };
                    let paint = Paint2d { fill: Some(text.color.into()), stroke: None, stroke_width: 1.0, dash: None, opacity: 1.0 };
                    write_shape(&mut writer, 0, &shape, &[], Transform::IDENTITY, Some(&paint), PaintMode::Inline);
                }
                Drawable::Axis(axis) => {
                    primitive_count += 1 + axis.tick_count.max(2);
                    let paint = Paint2d { fill: None, stroke: Some(axis.stroke.into()), stroke_width: 1.0, dash: None, opacity: 1.0 };
                    let origin = axis.origin;
                    let end = if axis.horizontal {
                        Point2::new(origin.x + axis.length, origin.y)
                    }
                    else {
                        Point2::new(origin.x, origin.y + axis.length)
                    };
                    write_shape(
                        &mut writer,
                        0,
                        &Shape2d::Line { from: flip(origin, height), to: flip(end, height) },
                        &[],
                        Transform::IDENTITY,
                        Some(&paint),
                        PaintMode::Inline,
                    );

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
                        write_shape(
                            &mut writer,
                            0,
                            &Shape2d::Line { from: flip(start, height), to: flip(end, height) },
                            &[],
                            Transform::IDENTITY,
                            Some(&paint),
                            PaintMode::Inline,
                        );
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

fn flip(point: Point2, height: f64) -> Point {
    Point::new(point.x, height - point.y)
}

fn flip_all(points: &[Point2], height: f64) -> Vec<Point> {
    points.iter().map(|point| flip(*point, height)).collect()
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
