//! Parameterised toy parts: a box, a solid cylinder and a ring (a cylinder with
//! a bore) built from numbers instead of authored vertices.
//!
//! Each shape is described by lengths in millimetres, is centred on the local
//! origin and has its axis along +Y. Faces are quads (caps of round parts are
//! single n-gon loops or one quad per segment on a ring), wound
//! counter-clockwise seen from outside, so [`Mesh::diagnose`] reports a closed
//! body for every shape.

use geometry::Vec3;
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::Mesh;

/// Largest round-part subdivision accepted, to keep one part small.
pub const MAX_SEGMENTS: u32 = 256;

/// A part defined by parameters rather than by authored vertices.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "shape", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ParametricShape {
    /// Axis-aligned box centred on the origin.
    Box {
        /// Full extents along X, Y and Z.
        size: Vec3,
    },
    /// Solid cylinder along +Y, centred on the origin.
    Cylinder {
        /// Radius in millimetres.
        radius: f32,
        /// Full height along +Y.
        height: f32,
        /// Number of side segments, 3 to [`MAX_SEGMENTS`].
        segments: u32,
    },
    /// Hollow cylinder along +Y, centred on the origin.
    Ring {
        /// Outer radius in millimetres; must be greater than `inner_radius`.
        outer_radius: f32,
        /// Inner (bore) radius in millimetres; must be positive.
        inner_radius: f32,
        /// Full height along +Y.
        height: f32,
        /// Number of side segments, 3 to [`MAX_SEGMENTS`].
        segments: u32,
    },
}

impl ParametricShape {
    /// Builds the part as a closed mesh in millimetres.
    ///
    /// # Errors
    /// `invalid_input` for a non-finite or non-positive length, a collapsed
    /// box, a ring whose bore is not smaller than its rim, or an out-of-range
    /// segment count.
    pub fn build(&self) -> Result<Mesh, Error> {
        match self {
            Self::Box { size } => build_box(*size),
            Self::Cylinder { radius, height, segments } => build_cylinder(*radius, *height, *segments),
            Self::Ring { outer_radius, inner_radius, height, segments } => {
                build_ring(*outer_radius, *inner_radius, *height, *segments)
            }
        }
    }
}

fn positive(value: f32, what: &str) -> Result<f32, Error> {
    if value.is_finite() && value > 0.0 {
        Ok(value)
    }
    else {
        Err(Error::invalid_input(format!("{what} must be a finite positive length, got {value}")))
    }
}

fn segments_for(segments: u32) -> Result<u32, Error> {
    if (3..=MAX_SEGMENTS).contains(&segments) {
        Ok(segments)
    }
    else {
        Err(Error::invalid_input(format!("segments must be between 3 and {MAX_SEGMENTS}, got {segments}")))
    }
}

fn build_box(size: Vec3) -> Result<Mesh, Error> {
    let [sx, sy, sz] = size;
    if !sx.is_finite() || !sy.is_finite() || !sz.is_finite() || sx <= 0.0 || sy <= 0.0 || sz <= 0.0 {
        return Err(Error::invalid_input(format!("box size must be three finite positive extents, got {size:?}")));
    }
    let (hx, hy, hz) = (sx * 0.5, sy * 0.5, sz * 0.5);
    let positions = [
        [-hx, -hy, -hz],
        [hx, -hy, -hz],
        [hx, hy, -hz],
        [-hx, hy, -hz],
        [-hx, -hy, hz],
        [hx, -hy, hz],
        [hx, hy, hz],
        [-hx, hy, hz],
    ];
    let quads: [[u32; 4]; 6] = [
        [4, 5, 6, 7], // +Z
        [1, 0, 3, 2], // -Z
        [5, 1, 2, 6], // +X
        [0, 4, 7, 3], // -X
        [3, 7, 6, 2], // +Y
        [0, 1, 5, 4], // -Y
    ];
    let faces: Vec<Vec<u32>> = quads.iter().map(|quad| quad.to_vec()).collect();
    Mesh::from_indexed(&positions, &faces)
}

fn build_cylinder(radius: f32, height: f32, segments: u32) -> Result<Mesh, Error> {
    let radius = positive(radius, "cylinder radius")?;
    let height = positive(height, "cylinder height")?;
    let count = segments_for(segments)?;
    let half = height * 0.5;
    let mut positions = Vec::with_capacity(count as usize * 2);
    for index in 0..count {
        let angle = std::f32::consts::TAU * index as f32 / count as f32;
        positions.push([radius * angle.cos(), -half, radius * angle.sin()]);
    }
    for index in 0..count {
        let angle = std::f32::consts::TAU * index as f32 / count as f32;
        positions.push([radius * angle.cos(), half, radius * angle.sin()]);
    }
    let mut faces = Vec::with_capacity(count as usize + 2);
    for index in 0..count {
        let next = (index + 1) % count;
        faces.push(vec![index, count + index, count + next, next]);
    }
    // Top cap faces +Y: the ring reversed; bottom cap faces -Y: forward order.
    faces.push((0..count).rev().map(|index| count + index).collect());
    faces.push((0..count).collect());
    Mesh::from_indexed(&positions, &faces)
}

fn build_ring(outer_radius: f32, inner_radius: f32, height: f32, segments: u32) -> Result<Mesh, Error> {
    let outer = positive(outer_radius, "ring outer radius")?;
    let inner = positive(inner_radius, "ring inner radius")?;
    if inner >= outer {
        return Err(Error::invalid_input(format!(
            "ring inner radius {inner} must be smaller than outer radius {outer}"
        )));
    }
    let height = positive(height, "ring height")?;
    let count = segments_for(segments)?;
    let half = height * 0.5;
    // Vertex blocks: outer bottom, outer top, inner bottom, inner top.
    let block = count as usize;
    let mut positions = Vec::with_capacity(block * 4);
    for (radius, y) in [(outer, -half), (outer, half), (inner, -half), (inner, half)] {
        for index in 0..count {
            let angle = std::f32::consts::TAU * index as f32 / count as f32;
            positions.push([radius * angle.cos(), y, radius * angle.sin()]);
        }
    }
    let outer_bottom = 0usize;
    let outer_top = block;
    let inner_bottom = block * 2;
    let inner_top = block * 3;
    let v = |index: usize| index as u32;
    let mut faces = Vec::with_capacity(block * 4);
    for index in 0..block {
        let next = (index + 1) % block;
        // Outer wall faces away from the axis; inner wall faces toward it.
        faces.push(vec![v(outer_bottom + index), v(outer_top + index), v(outer_top + next), v(outer_bottom + next)]);
        faces.push(vec![v(inner_bottom + index), v(inner_bottom + next), v(inner_top + next), v(inner_top + index)]);
        // Top annulus faces +Y, bottom annulus faces -Y.
        faces.push(vec![v(outer_top + index), v(inner_top + index), v(inner_top + next), v(outer_top + next)]);
        faces.push(vec![v(outer_bottom + index), v(outer_bottom + next), v(inner_bottom + next), v(inner_bottom + index)]);
    }
    Mesh::from_indexed(&positions, &faces)
}

#[cfg(test)]
mod tests {
    use super::*;
    use geometry::Aabb3;

    fn bounds(mesh: &Mesh) -> Aabb3 {
        let points: Vec<Vec3> = mesh.vertices.iter().filter(|vertex| vertex.alive).map(|vertex| vertex.position).collect();
        Aabb3::from_points(&points)
    }

    #[test]
    fn a_box_has_six_quads_and_its_exact_extents() {
        let mesh = ParametricShape::Box { size: [10.0, 20.0, 30.0] }.build().unwrap();
        assert_eq!(mesh.vertices.len(), 8);
        assert_eq!(mesh.faces.len(), 6);
        let bounds = bounds(&mesh);
        assert_eq!((bounds.min, bounds.max), ([-5.0, -10.0, -15.0], [5.0, 10.0, 15.0]));
        assert!(mesh.faces.iter().all(|face| face.vertices.len() == 4));
        let report = mesh.diagnose(1e-4);
        assert!(report.is_closed_body(), "{report:?}");
    }

    #[test]
    fn a_cylinder_is_a_closed_body_of_the_asked_size() {
        let mesh = ParametricShape::Cylinder { radius: 5.0, height: 12.0, segments: 16 }.build().unwrap();
        assert_eq!(mesh.vertices.len(), 32);
        assert_eq!(mesh.faces.len(), 18, "16 side quads + 2 caps");
        let bounds = bounds(&mesh);
        assert!((bounds.min[1] + 6.0).abs() < 1e-5 && (bounds.max[1] - 6.0).abs() < 1e-5);
        assert!((bounds.max[0] - 5.0).abs() < 1e-4);
        assert!(mesh.diagnose(1e-4).is_closed_body());
    }

    #[test]
    fn a_ring_is_closed_with_a_real_bore() {
        let mesh = ParametricShape::Ring { outer_radius: 8.0, inner_radius: 3.0, height: 4.0, segments: 12 }.build().unwrap();
        assert_eq!(mesh.vertices.len(), 48);
        assert_eq!(mesh.faces.len(), 48, "12 segments x (outer wall, inner wall, top, bottom)");
        let bounds = bounds(&mesh);
        assert!((bounds.min[1] + 2.0).abs() < 1e-5 && (bounds.max[1] - 2.0).abs() < 1e-5);
        // The bore vertices stay at radius 3: no vertex is closer to the axis.
        let closest = mesh
            .vertices
            .iter()
            .filter(|vertex| vertex.alive)
            .map(|vertex| (vertex.position[0].powi(2) + vertex.position[2].powi(2)).sqrt())
            .fold(f32::INFINITY, f32::min);
        assert!((closest - 3.0).abs() < 1e-4, "closest radius = {closest}");
        let report = mesh.diagnose(1e-4);
        assert!(report.is_closed_body(), "{report:?}");
    }

    #[test]
    fn bad_parameters_are_refused_without_a_mesh() {
        for (shape, needle) in [
            (ParametricShape::Box { size: [10.0, 0.0, 10.0] }, "box size"),
            (ParametricShape::Box { size: [f32::NAN, 1.0, 1.0] }, "box size"),
            (ParametricShape::Cylinder { radius: -1.0, height: 5.0, segments: 8 }, "radius"),
            (ParametricShape::Cylinder { radius: 2.0, height: 5.0, segments: 2 }, "segments"),
            (ParametricShape::Ring { outer_radius: 4.0, inner_radius: 4.0, height: 2.0, segments: 8 }, "smaller"),
            (ParametricShape::Ring { outer_radius: 4.0, inner_radius: 1.0, height: 2.0, segments: 999 }, "segments"),
        ] {
            let error = shape.build().unwrap_err();
            assert_eq!(error.code(), "invalid_input");
            assert!(error.message.contains(needle), "`{}` missing `{needle}`", error.message);
        }
    }
}