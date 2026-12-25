//! Frame tokens, grid frames and analytic ray picking.
//!
//! A raster [`Render`](crate::Render) answers "which object id landed on that
//! pixel". Observation adds the two things a host needs on top of that: an
//! analytic, independent ray that reports where in the world a pixel looks and
//! what it hits, and a [`GridFrame`] that turns a hit point on a placed board
//! into a discrete cell coordinate. The analytic ray does not read the depth
//! buffer, so it doubles as the reference the rasteriser and a GPU probe are
//! checked against.

use geometry::{Affine3, Plane, Ray3, Vec3, add3, cross3, dot3, normalize3, scale3, sub3};
use media_mesh::MeshDocument;
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::{Framing, Projection};

/// What one frame pixel resolves to when a caller selects it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FrameToken {
    /// Nothing was hit.
    Miss,
    /// A placed object was hit, outside any bound grid.
    Object {
        /// Object id, the same value the object-id pass stores.
        object: u32,
    },
    /// A placed board was hit and the hit point falls in one of its cells.
    GridCell {
        /// Object id of the board instance.
        object: u32,
        /// Column along the board's first axis.
        column: u32,
        /// Row along the board's second axis.
        row: u32,
    },
}

/// One analytic ray hit on a placed object.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PickResult {
    /// Object id of the instance that was hit.
    pub object: u32,
    /// Material slot of the hit face.
    pub material: u16,
    /// Distance along the camera view axis, in millimetres.
    pub depth: f32,
    /// World-space hit point, in millimetres.
    pub point: Vec3,
    /// World-space face normal, already turned towards the camera.
    pub normal: Vec3,
    /// The frame token the hit resolves to.
    pub token: FrameToken,
}

/// A rectangular grid of cells anchored on a plane in world space.
///
/// The cells live in millimetres: `origin` is the corner of cell `(0, 0)`,
/// `axis_u` and `axis_v` are orthogonal unit directions along increasing
/// column and row, and each cell is `pitch_u` by `pitch_v` millimetres. A board
/// instance derives one from its placement; nothing here assumes voxels.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GridFrame {
    /// World position of the corner between cell `(0, 0)`'s low edges.
    pub origin: Vec3,
    /// Unit direction along increasing column.
    pub axis_u: Vec3,
    /// Unit direction along increasing row.
    pub axis_v: Vec3,
    /// Width of one cell along `axis_u`, in millimetres.
    pub pitch_u: f32,
    /// Height of one cell along `axis_v`, in millimetres.
    pub pitch_v: f32,
    /// Number of columns.
    pub columns: u32,
    /// Number of rows.
    pub rows: u32,
}

impl GridFrame {
    /// Builds a validated grid frame; the axes are normalized and the second
    /// axis is made exactly orthogonal to the first.
    pub fn from_corner(
        origin: Vec3,
        axis_u: Vec3,
        axis_v: Vec3,
        pitch_u: f32,
        pitch_v: f32,
        columns: u32,
        rows: u32,
    ) -> Result<Self, Error> {
        let finite = origin.iter().chain(axis_u.iter()).chain(axis_v.iter()).all(|value| value.is_finite());
        if !finite {
            return Err(Error::invalid_input("grid frame: origin and axes must be finite"));
        }
        if columns == 0 || rows == 0 {
            return Err(Error::invalid_input("grid frame: pitch and cell counts must be positive"));
        }
        if !(pitch_u.is_finite() && pitch_v.is_finite() && pitch_u > 0.0 && pitch_v > 0.0) {
            return Err(Error::invalid_input(format!("grid frame: pitches must be positive, got {pitch_u} by {pitch_v}")));
        }
        let u = normalize3(axis_u).ok_or_else(|| Error::invalid_input("grid frame: axis_u has no direction"))?;
        let v_raw = normalize3(axis_v).ok_or_else(|| Error::invalid_input("grid frame: axis_v has no direction"))?;
        if dot3(u, v_raw).abs() > 0.01 {
            return Err(Error::invalid_input("grid frame: axis_u and axis_v must be orthogonal"));
        }
        let v = normalize3(sub3(v_raw, scale3(u, dot3(v_raw, u))))
            .ok_or_else(|| Error::invalid_input("grid frame: axis_v has no direction"))?;
        Ok(Self { origin, axis_u: u, axis_v: v, pitch_u, pitch_v, columns, rows })
    }

    /// The plane the cells lie on.
    #[must_use]
    pub fn plane(&self) -> Plane {
        let normal = normalize3(cross3(self.axis_u, self.axis_v)).unwrap_or([0.0, 1.0, 0.0]);
        Plane { normal, offset: dot3(normal, self.origin) }
    }

    /// Centre of cell `(column, row)` in world millimetres.
    #[must_use]
    pub fn cell_center(&self, column: u32, row: u32) -> Vec3 {
        add3(self.origin, add3(scale3(self.axis_u, (column as f32 + 0.5) * self.pitch_u), scale3(self.axis_v, (row as f32 + 0.5) * self.pitch_v)))
    }

    /// The cell containing `point`, when the point lies on the board rectangle.
    ///
    /// The point is projected onto the grid plane, so a hit slightly above the
    /// plane (a bead top) still names the cell below it.
    #[must_use]
    pub fn cell_of_point(&self, point: Vec3) -> Option<(u32, u32)> {
        let offset = sub3(point, self.origin);
        let u = dot3(offset, self.axis_u) / self.pitch_u;
        let v = dot3(offset, self.axis_v) / self.pitch_v;
        if !(u.is_finite() && v.is_finite()) || u < 0.0 || v < 0.0 {
            return None;
        }
        let (column, row) = (u.floor(), v.floor());
        if column >= self.columns as f32 || row >= self.rows as f32 {
            return None;
        }
        Some((column as u32, row as u32))
    }

    /// Where a ray meets the grid plane, if it does in front of the ray origin.
    #[must_use]
    pub fn plane_hit(&self, ray: &Ray3) -> Option<(f32, Vec3)> {
        let plane = self.plane();
        let t = ray.intersect_plane(&plane)?;
        (t.is_finite() && t >= 0.0).then(|| (t, ray.at(t)))
    }

    /// Unsigned distance from `point` to the grid plane, in millimetres.
    #[must_use]
    pub fn plane_distance(&self, point: Vec3) -> f32 {
        self.plane().signed_distance(point).abs()
    }
}

/// Same Newell normal the rasteriser uses, so culling decisions agree.
fn newell(points: &[Vec3]) -> Vec3 {
    let mut normal = [0.0f32; 3];
    for index in 0..points.len() {
        let a = points[index];
        let b = points[(index + 1) % points.len()];
        normal[0] += (a[1] - b[1]) * (a[2] + b[2]);
        normal[1] += (a[2] - b[2]) * (a[0] + b[0]);
        normal[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    normalize3(normal).unwrap_or([0.0, 0.0, 1.0])
}

/// Möller–Trumbore: the ray parameter of a hit triangle, if any.
fn ray_triangle(ray: &Ray3, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
    let edge1 = sub3(b, a);
    let edge2 = sub3(c, a);
    let pvec = cross3(ray.direction, edge2);
    let determinant = dot3(edge1, pvec);
    if determinant.abs() < 1e-9 {
        return None;
    }
    let inverse = 1.0 / determinant;
    let tvec = sub3(ray.origin, a);
    let u = dot3(tvec, pvec) * inverse;
    if !(-1e-5..=1.000_01).contains(&u) {
        return None;
    }
    let qvec = cross3(tvec, edge1);
    let v = dot3(ray.direction, qvec) * inverse;
    if v < -1e-5 || u + v > 1.000_01 {
        return None;
    }
    let t = dot3(edge2, qvec) * inverse;
    (t > 0.0).then_some(t)
}

/// Analytic reference pick: the nearest visible face a screen point looks at.
///
/// The ray comes from [`Framing::ray`]; visible objects are visited in document
/// order, back faces are skipped unless their material is double-sided (the
/// same rule the rasteriser applies), and only faces whose depth along the view
/// axis sits inside the camera clip range qualify. `boards` maps an object id
/// to the grid frame placed on it; a hit on such an object resolves to
/// [`FrameToken::GridCell`] when the hit point falls inside the grid rectangle.
pub fn pick_document(
    document: &MeshDocument,
    framing: &Framing,
    screen: [f32; 2],
    boards: &[(u32, GridFrame)],
) -> Result<Option<PickResult>, Error> {
    let ray = framing.ray(screen);
    let (near, far) = framing.clip_range();
    let inverse = framing.view().inverse().unwrap_or(Affine3::IDENTITY);
    let forward = normalize3(inverse.apply_vector([0.0, 0.0, -1.0])).unwrap_or([0.0, 0.0, -1.0]);
    let eye = match framing.projection() {
        Projection::Perspective { .. } => Some(inverse.apply_point([0.0, 0.0, 0.0])),
        Projection::Orthographic { .. } => None,
    };
    let mut best: Option<PickResult> = None;
    for object in document.objects() {
        if !object.visible {
            continue;
        }
        let Some(mesh) = document.evaluated_mesh(object.definition)? else {
            continue;
        };
        for face in mesh.faces() {
            let mut points: Vec<Vec3> = Vec::with_capacity(face.vertices.len());
            for id in &face.vertices {
                if let Some(vertex) = mesh.vertices().find(|vertex| vertex.id == *id) {
                    points.push(object.transform.apply_point(vertex.position));
                }
            }
            if points.len() < 3 {
                continue;
            }
            let raw = newell(&points);
            let centroid = points.iter().fold([0.0f32; 3], |sum, point| [sum[0] + point[0], sum[1] + point[1], sum[2] + point[2]]);
            let centroid = scale3(centroid, 1.0 / points.len() as f32);
            let toward = match eye {
                Some(eye) => normalize3(sub3(eye, centroid)).unwrap_or(forward),
                None => forward,
            };
            let flip = dot3(raw, toward) < 0.0;
            let double_sided = document.materials().get(face.material as usize).is_some_and(|slot| slot.double_sided);
            if flip && !double_sided {
                continue;
            }
            let normal = if flip { scale3(raw, -1.0) } else { raw };
            for corner in 1..points.len() - 1 {
                let (a, b, c) = (points[0], points[corner], points[corner + 1]);
                let Some(t) = ray_triangle(&ray, a, b, c) else {
                    continue;
                };
                let point = ray.at(t);
                let depth = -framing.camera_point(point)[2];
                if !(depth >= near && depth <= far) {
                    continue;
                }
                if best.as_ref().is_none_or(|current| depth < current.depth) {
                    let token = boards
                        .iter()
                        .find(|(id, _)| *id == object.id.0)
                        .and_then(|(id, grid)| grid.cell_of_point(point).map(|(column, row)| FrameToken::GridCell { object: *id, column, row }))
                        .unwrap_or(FrameToken::Object { object: object.id.0 });
                    best = Some(PickResult { object: object.id.0, material: face.material, depth, point, normal, token });
                }
            }
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Camera, NO_OBJECT, render_document};
    use media_mesh::ParametricShape;

    fn slope(camera: &Camera, width: u32, height: u32, direction: Vec3) -> f32 {
        let framing = camera.framing(width, height).expect("framing");
        let base = framing.project(camera.target);
        let tip = framing.project(add3(camera.target, direction));
        (tip.screen[1] - base.screen[1]) / (tip.screen[0] - base.screen[0])
    }

    /// Camera over `look` built from azimuth (about +Y) and elevation above
    /// the ground plane, matching §1.1's reading of the two ground axes.
    fn camera_at(azimuth_degrees: f32, elevation_degrees: f32, vertical_size: f32, look: Vec3) -> Camera {
        let azimuth = azimuth_degrees.to_radians();
        let elevation = elevation_degrees.to_radians();
        let offset = [azimuth.sin() * elevation.cos() * 1000.0, elevation.sin() * 1000.0, azimuth.cos() * elevation.cos() * 1000.0];
        Camera::orthographic(add3(look, offset), look, [0.0, 1.0, 0.0], vertical_size).expect("camera")
    }

    #[test]
    fn orthographic_band_maps_a_parallel_segment_to_its_expected_pixels() {
        let camera = Camera::orthographic([0.0, 0.0, 5000.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 2000.0).expect("camera");
        let framing = camera.framing(1000, 1000).expect("framing");
        let left = framing.project([-50.0, 0.0, 0.0]);
        let right = framing.project([50.0, 0.0, 0.0]);
        let pixels = right.screen[0] - left.screen[0];
        assert!((pixels - 50.0).abs() < 1e-3, "100 mm at 2000 mm over 1000 px should be 50 px, got {pixels}");
        assert!((left.screen[0] - 475.0).abs() < 1e-3 && (left.screen[1] - 500.0).abs() < 1e-3);
    }

    #[test]
    fn two_cameras_reproduce_the_reference_ground_slopes() {
        // §1.1: sin(elevation) = sqrt|m1 m2| and tan(azimuth) = sqrt|m1/m2|.
        for (first, second) in [(-0.234f32, 1.614f32), (-0.172f32, 0.447f32)] {
            let elevation = (first.abs() * second.abs()).sqrt().asin().to_degrees();
            // tan(azimuth) = sqrt(|m1 / m2|); the negative sign puts the long
            // edge's pixels to the right as it descends.
            let azimuth = -((first.abs() / second.abs()).sqrt()).atan().to_degrees();
            let camera = camera_at(azimuth, elevation, 2000.0, [0.0, 0.0, 0.0]);
            let along_x = slope(&camera, 1000, 500, [100.0, 0.0, 0.0]);
            let along_z = slope(&camera, 1000, 500, [0.0, 0.0, 100.0]);
            assert!((along_x - first).abs() <= 0.01, "expected slope {first}, got {along_x} (azimuth {azimuth}, elevation {elevation})");
            assert!((along_z - second).abs() <= 0.01, "expected slope {second}, got {along_z}");
        }
    }

    #[test]
    fn analytic_pick_agrees_with_raster_depth_and_object_id() {
        let mut document = MeshDocument::new();
        let slab = ParametricShape::Box { size: [200.0, 10.0, 200.0] }.build().expect("box");
        let definition = document.add_definition("slab", slab).expect("definition");
        document.add_object("near", definition, Affine3::translate([0.0, 0.0, 100.0])).expect("near");
        document.add_object("far", definition, Affine3::translate([30.0, 0.0, -100.0])).expect("far");
        let camera = Camera::perspective([300.0, 400.0, 800.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 40.0).expect("camera");
        let (width, height) = (160u32, 120u32);
        let render = render_document(&document, &camera, width, height).expect("render");
        let framing = camera.framing(width, height).expect("framing");
        let raster_at = |x: usize, y: usize| render.object_ids[y * width as usize + x];
        let mut agreed = 0usize;
        let mut edge_differences = 0usize;
        for y in 0..height as usize {
            for x in 0..width as usize {
                let analytic = pick_document(&document, &framing, Framing::pixel_center(x as u32, y as u32), &[]).expect("pick");
                let raster = raster_at(x, y);
                let analytic_id = analytic.map_or(NO_OBJECT, |hit| hit.object);
                if analytic_id != raster {
                    let near_edge = (x.saturating_sub(1)..=(x + 1).min(width as usize - 1))
                        .flat_map(|nx| (y.saturating_sub(1)..=(y + 1).min(height as usize - 1)).map(move |ny| (nx, ny)))
                        .any(|(nx, ny)| raster_at(nx, ny) != raster);
                    assert!(near_edge, "non-edge disagreement at ({x},{y}): analytic {analytic_id} raster {raster}");
                    edge_differences += 1;
                    continue;
                }
                if let Some(hit) = analytic {
                    let raster_depth = render.depth_mm[y * width as usize + x];
                    assert!((hit.depth - raster_depth).abs() < 0.5, "depth at ({x},{y}): analytic {} raster {raster_depth}", hit.depth);
                    agreed += 1;
                }
            }
        }
        assert!(agreed > 500, "expected many agreed pixels, compared {agreed}");
        assert!(edge_differences < (width * height) as usize / 10);
    }

    #[test]
    fn grid_frame_resolves_cells_and_plane_hits() {
        let grid = GridFrame::from_corner([-100.0, 0.0, -100.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], 100.0, 100.0, 2, 2).expect("grid");
        assert_eq!(grid.cell_of_point([-60.0, 0.0, -60.0]), Some((0, 0)));
        assert_eq!(grid.cell_of_point([60.0, 0.0, 60.0]), Some((1, 1)));
        assert_eq!(grid.cell_of_point([150.0, 0.0, 0.0]), None);
        assert_eq!(grid.cell_of_point([-60.0, 0.0, -60.0]), Some((0, 0)));
        assert!(grid.plane_distance([0.0, 5.0, 0.0]) - 5.0 < 1e-4);
        assert!(media_mesh_distance(grid.cell_center(1, 0), [50.0, 0.0, -50.0]) < 1e-4);
        let ray = Ray3::new([50.0, 500.0, -50.0], [0.0, -1.0, 0.0]).expect("ray");
        let (distance, point) = grid.plane_hit(&ray).expect("hit");
        assert!((distance - 500.0).abs() < 1e-3);
        assert!(media_mesh_distance(point, [50.0, 0.0, -50.0]) < 1e-3);
        assert!(GridFrame::from_corner([0.0; 3], [1.0, 0.0, 0.0], [1.0, 0.0, 0.0], 1.0, 1.0, 2, 2).is_err());
        assert!(GridFrame::from_corner([0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], 0.0, 1.0, 2, 2).is_err());
    }

    fn media_mesh_distance(a: Vec3, b: Vec3) -> f32 {
        let delta = sub3(a, b);
        dot3(delta, delta).sqrt()
    }
}