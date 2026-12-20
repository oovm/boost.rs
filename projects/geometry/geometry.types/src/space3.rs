//! Three-dimensional vectors, rotations, affine transforms, bounds and probes.
//!
//! The authoring basis is frozen here, once, so every consumer reads the same
//! numbers: one unit is one millimetre, Y is up, +Z points at the viewer, and
//! the basis is right-handed. Local space is the only stored space; a world
//! position is always derived through an [`Affine3`].
//!
//! Rotations are quaternions applied by [`Affine3::from_quat`]. A quaternion
//! and the matrix built from it must move every point to the same place, so
//! both paths share [`Quat::rotate`] and [`Mat3::apply`] and the tests compare
//! them.

use data_model::{FromData, ToData};

/// One unit is one millimetre; this is the factor to metres.
pub const MILLIMETRES_PER_METRE: f32 = 1000.0;

/// The right axis of the right-handed authoring basis.
pub const AXIS_RIGHT: Vec3 = [1.0, 0.0, 0.0];
/// The up axis; this is the axis gravity reads and the one a viewer expects.
pub const AXIS_UP: Vec3 = [0.0, 1.0, 0.0];
/// The forward axis, pointing toward the viewer in a default view.
pub const AXIS_FORWARD: Vec3 = [0.0, 0.0, 1.0];

/// A three-dimensional vector in authoring units (millimetres).
pub type Vec3 = [f32; 3];

/// Component-wise sum.
#[must_use]
pub fn add3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

/// Component-wise difference.
#[must_use]
pub fn sub3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Uniform scale.
#[must_use]
pub fn scale3(a: Vec3, factor: f32) -> Vec3 {
    [a[0] * factor, a[1] * factor, a[2] * factor]
}

/// Component-wise product.
#[must_use]
pub fn mul3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}

/// Dot product.
#[must_use]
pub fn dot3(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Right-handed cross product.
#[must_use]
pub fn cross3(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Euclidean length.
#[must_use]
pub fn length3(a: Vec3) -> f32 {
    dot3(a, a).sqrt()
}

/// Distance between two points.
#[must_use]
pub fn distance3(a: Vec3, b: Vec3) -> f32 {
    length3(sub3(a, b))
}

/// Unit vector, or `None` for a zero-length input.
#[must_use]
pub fn normalize3(a: Vec3) -> Option<Vec3> {
    let length = length3(a);
    (length > 1e-20).then(|| scale3(a, 1.0 / length))
}

/// Linear interpolation; `t` is not clamped.
#[must_use]
pub fn lerp3(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    add3(a, scale3(sub3(b, a), t))
}

/// Component-wise minimum.
#[must_use]
pub fn min3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])]
}

/// Component-wise maximum.
#[must_use]
pub fn max3(a: Vec3, b: Vec3) -> Vec3 {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])]
}

/// A 3x3 matrix stored as three column vectors.
///
/// `x`, `y` and `z` are the images of the basis vectors, so applying the matrix
/// is `x * v[0] + y * v[1] + z * v[2]`. This is the linear part of an
/// [`Affine3`] and the transform a normal uses when the basis is not
/// orthogonal.
#[derive(Clone, Copy, Debug, PartialEq, data_model::ToData, data_model::FromData)]
pub struct Mat3 {
    pub x: Vec3,
    pub y: Vec3,
    pub z: Vec3,
}

impl Default for Mat3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat3 {
    pub const IDENTITY: Self = Self { x: AXIS_RIGHT, y: AXIS_UP, z: AXIS_FORWARD };

    /// Builds a matrix from three columns.
    #[must_use]
    pub const fn from_columns(x: Vec3, y: Vec3, z: Vec3) -> Self {
        Self { x, y, z }
    }

    /// Applies the linear part to a vector.
    #[must_use]
    pub fn apply(&self, v: Vec3) -> Vec3 {
        [
            self.x[0] * v[0] + self.y[0] * v[1] + self.z[0] * v[2],
            self.x[1] * v[0] + self.y[1] * v[1] + self.z[1] * v[2],
            self.x[2] * v[0] + self.y[2] * v[1] + self.z[2] * v[2],
        ]
    }

    /// Applies `rhs` first, then `self`.
    #[must_use]
    pub fn then(&self, rhs: &Self) -> Self {
        Self { x: self.apply(rhs.x), y: self.apply(rhs.y), z: self.apply(rhs.z) }
    }

    /// Determinant.
    #[must_use]
    pub fn determinant(&self) -> f32 {
        dot3(self.x, cross3(self.y, self.z))
    }

    /// Inverse, or `None` when the matrix is singular.
    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        let determinant = self.determinant();
        if determinant.abs() < 1e-12 {
            return None;
        }
        let inverse = 1.0 / determinant;
        // The cross products are the **rows** of the inverse; this struct stores
        // columns, so they are transposed back into place. Storing them directly
        // would return a rotation unchanged instead of its transpose.
        let x = scale3(cross3(self.y, self.z), inverse);
        let y = scale3(cross3(self.z, self.x), inverse);
        let z = scale3(cross3(self.x, self.y), inverse);
        Some(Self::from_columns([x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]))
    }

    /// The matrix a normal uses: the inverse transpose, so a non-uniform scale
    /// does not tilt a surface the way scaling the normal directly would.
    #[must_use]
    pub fn normal_matrix(&self) -> Option<Self> {
        self.inverse().map(|inverse| {
            Self::from_columns(
                [inverse.x[0], inverse.y[0], inverse.z[0]],
                [inverse.x[1], inverse.y[1], inverse.z[1]],
                [inverse.x[2], inverse.y[2], inverse.z[2]],
            )
        })
    }
}

/// A unit quaternion rotating about an axis through the local origin.
///
/// Multiplication is `self * rhs`: `rhs` applies first. The identity is the
/// neutral element and `w` is the scalar part.
#[derive(Clone, Copy, Debug, PartialEq, data_model::ToData, data_model::FromData)]
pub struct Quat {
    pub w: f32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    pub const IDENTITY: Self = Self { w: 1.0, x: 0.0, y: 0.0, z: 0.0 };

    /// Rotation of `degrees` about `axis` (right-handed, Y-up basis).
    ///
    /// A zero-length axis has no rotation to express and returns `None` instead
    /// of silently rotating about an arbitrary axis.
    #[must_use]
    pub fn from_axis_angle(axis: Vec3, degrees: f32) -> Option<Self> {
        let axis = normalize3(axis)?;
        let half = degrees.to_radians() * 0.5;
        let (sin, cos) = half.sin_cos();
        Some(Self { w: cos, x: axis[0] * sin, y: axis[1] * sin, z: axis[2] * sin })
    }

    /// Rotation from XYZ Euler angles in degrees, applied X, then Y, then Z.
    ///
    /// The order is fixed and documented because a different order is a
    /// different rotation; callers that need another order compose
    /// [`Quat::from_axis_angle`] results explicitly.
    #[must_use]
    pub fn from_euler_xyz(degrees: Vec3) -> Self {
        let x = Self::from_axis_angle(AXIS_RIGHT, degrees[0]).unwrap_or(Self::IDENTITY);
        let y = Self::from_axis_angle(AXIS_UP, degrees[1]).unwrap_or(Self::IDENTITY);
        let z = Self::from_axis_angle(AXIS_FORWARD, degrees[2]).unwrap_or(Self::IDENTITY);
        z.mul(&y).mul(&x)
    }

    /// Norm; a unit quaternion returns 1.
    #[must_use]
    pub fn length(self) -> f32 {
        (self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }

    /// Normalized copy, or `None` for a zero quaternion.
    #[must_use]
    pub fn normalize(self) -> Option<Self> {
        let length = self.length();
        (length > 1e-20).then(|| Self { w: self.w / length, x: self.x / length, y: self.y / length, z: self.z / length })
    }

    /// Hamilton product: `rhs` applies first, then `self`.
    #[must_use]
    pub fn mul(self, rhs: &Self) -> Self {
        Self {
            w: self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
            x: self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            y: self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            z: self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
        }
    }

    /// Rotates a vector. A non-unit quaternion is normalized first so a scaled
    /// copy cannot silently scale the geometry.
    #[must_use]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let Some(q) = self.normalize()
        else {
            return v;
        };
        // `v' = v + 2w(q×v) + 2q×(q×v)` avoids building a matrix per point.
        let qv = [q.x, q.y, q.z];
        let t = scale3(cross3(qv, v), 2.0);
        add3(v, add3(scale3(t, q.w), cross3(qv, t)))
    }

    /// The same rotation as a matrix; `rotate` and `Mat3::apply` agree.
    #[must_use]
    pub fn to_mat3(self) -> Mat3 {
        let q = self.normalize().unwrap_or(Self::IDENTITY);
        let (w, x, y, z) = (q.w, q.x, q.y, q.z);
        Mat3::from_columns(
            [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + w * z), 2.0 * (x * z - w * y)],
            [2.0 * (x * y - w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + w * x)],
            [2.0 * (x * z + w * y), 2.0 * (y * z - w * x), 1.0 - 2.0 * (x * x + y * y)],
        )
    }

    /// The rotation a basis carries, or `None` when the basis is not one.
    ///
    /// A rotation has three unit, mutually perpendicular columns and a positive
    /// determinant; anything else (a scale, a shear, a mirror) is refused instead
    /// of being rounded into the nearest rotation. Interchange formats that only
    /// store TRS need this to move a matrix into a quaternion, and refusing is
    /// what keeps a scaled transform from silently becoming a rotation.
    #[must_use]
    pub fn from_basis(basis: &Mat3) -> Option<Self> {
        let (x, y, z) = (basis.x, basis.y, basis.z);
        let unit = |column: Vec3| (length3(column) - 1.0).abs() <= 1e-4;
        if !unit(x) || !unit(y) || !unit(z) || dot3(x, y).abs() > 1e-4 || dot3(x, z).abs() > 1e-4 || dot3(y, z).abs() > 1e-4 {
            return None;
        }
        if basis.determinant() <= 0.0 {
            return None;
        }
        // Columns are stored as vectors, so `m_ij` is component `i` of column `j`.
        let (m00, m01, m02) = (x[0], y[0], z[0]);
        let (m10, m11, m12) = (x[1], y[1], z[1]);
        let (m20, m21, m22) = (x[2], y[2], z[2]);
        let trace = m00 + m11 + m22;
        let quat = if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            Self { w: 0.25 * s, x: (m21 - m12) / s, y: (m02 - m20) / s, z: (m10 - m01) / s }
        }
        else if m00 > m11 && m00 > m22 {
            let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
            Self { w: (m21 - m12) / s, x: 0.25 * s, y: (m01 + m10) / s, z: (m02 + m20) / s }
        }
        else if m11 > m22 {
            let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
            Self { w: (m02 - m20) / s, x: (m01 + m10) / s, y: 0.25 * s, z: (m12 + m21) / s }
        }
        else {
            let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
            Self { w: (m10 - m01) / s, x: (m02 + m20) / s, y: (m12 + m21) / s, z: 0.25 * s }
        };
        quat.normalize()
    }

    /// Shortest-arc spherical interpolation; `t` is clamped to `0..=1`.
    #[must_use]
    pub fn slerp(a: Self, b: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mut cos = a.w * b.w + a.x * b.x + a.y * b.y + a.z * b.z;
        let mut end = b;
        if cos < 0.0 {
            // The antipodal quaternion is the same rotation; take the short arc.
            cos = -cos;
            end = Self { w: -b.w, x: -b.x, y: -b.y, z: -b.z };
        }
        if cos > 0.9995 {
            let raw = Self { w: a.w + (end.w - a.w) * t, x: a.x + (end.x - a.x) * t, y: a.y + (end.y - a.y) * t, z: a.z + (end.z - a.z) * t };
            return raw.normalize().unwrap_or(Self::IDENTITY);
        }
        let theta = cos.clamp(-1.0, 1.0).acos();
        let sin = theta.sin();
        let left = ((1.0 - t) * theta).sin() / sin;
        let right = (t * theta).sin() / sin;
        Self { w: a.w * left + end.w * right, x: a.x * left + end.x * right, y: a.y * left + end.y * right, z: a.z * left + end.z * right }
    }
}

/// An affine transform: a linear part and a translation.
///
/// This is the only way to derive a world position. Objects store their local
/// coordinates plus this transform, so re-pivoting or re-parenting never
/// rewrites vertex data.
#[derive(Clone, Copy, Debug, PartialEq, data_model::ToData, data_model::FromData)]
pub struct Affine3 {
    pub m: Mat3,
    pub t: Vec3,
}

impl Default for Affine3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine3 {
    pub const IDENTITY: Self = Self { m: Mat3::IDENTITY, t: [0.0, 0.0, 0.0] };

    /// Pure translation.
    #[must_use]
    pub const fn translate(offset: Vec3) -> Self {
        Self { m: Mat3::IDENTITY, t: offset }
    }

    /// Independent per-axis scale.
    #[must_use]
    pub const fn scale(factors: Vec3) -> Self {
        Self { m: Mat3::from_columns([factors[0], 0.0, 0.0], [0.0, factors[1], 0.0], [0.0, 0.0, factors[2]]), t: [0.0, 0.0, 0.0] }
    }

    /// Rotation about an axis through the local origin.
    #[must_use]
    pub fn from_quat(rotation: Quat) -> Self {
        Self { m: rotation.to_mat3(), t: [0.0, 0.0, 0.0] }
    }

    /// Applies `rhs` first, then `self`.
    #[must_use]
    pub fn then(&self, rhs: &Self) -> Self {
        Self { m: self.m.then(&rhs.m), t: add3(self.m.apply(rhs.t), self.t) }
    }

    /// Rotates or scales about `pivot` instead of the origin.
    #[must_use]
    pub fn around_pivot(pivot: Vec3, inner: &Self) -> Self {
        Self::translate(pivot).then(inner).then(&Self::translate(scale3(pivot, -1.0)))
    }

    /// Maps a point, including the translation.
    #[must_use]
    pub fn apply_point(&self, point: Vec3) -> Vec3 {
        add3(self.m.apply(point), self.t)
    }

    /// Maps a direction; the translation does not apply.
    #[must_use]
    pub fn apply_vector(&self, vector: Vec3) -> Vec3 {
        self.m.apply(vector)
    }

    /// Inverse, or `None` when the linear part is singular.
    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        let m = self.m.inverse()?;
        Some(Self { m, t: scale3(m.apply(self.t), -1.0) })
    }

    /// The translation and basis a caller can print or compare.
    #[must_use]
    pub fn basis(&self) -> [Vec3; 3] {
        [self.m.x, self.m.y, self.m.z]
    }
}

/// An axis-aligned bounding box in local or world space.
///
/// An empty box has `min > max` on every axis; [`Aabb3::empty`] produces it and
/// [`Aabb3::is_empty`] detects it. This is a conservative bound, never an
/// oriented box: transforming a box by a rotation returns the box around the
/// rotated corners, which is larger than the rotated volume itself.
#[derive(Clone, Copy, Debug, PartialEq, data_model::ToData, data_model::FromData)]
pub struct Aabb3 {
    pub min: Vec3,
    pub max: Vec3,
}

impl Default for Aabb3 {
    fn default() -> Self {
        Self::empty()
    }
}

impl Aabb3 {
    /// A box that contains nothing.
    #[must_use]
    pub const fn empty() -> Self {
        Self { min: [f32::INFINITY; 3], max: [f32::NEG_INFINITY; 3] }
    }

    /// The tight box around the given points; zero points give an empty box.
    #[must_use]
    pub fn from_points(points: &[Vec3]) -> Self {
        points.iter().fold(Self::empty(), |box3, point| box3.expand(*point))
    }

    /// The box around `center` with the given full `size`.
    #[must_use]
    pub fn from_center_size(center: Vec3, size: Vec3) -> Self {
        let half = scale3(size, 0.5);
        Self { min: sub3(center, half), max: add3(center, half) }
    }

    /// Grows the box to include `point`.
    #[must_use]
    pub fn expand(self, point: Vec3) -> Self {
        Self { min: min3(self.min, point), max: max3(self.max, point) }
    }

    /// The smallest box containing both inputs.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self { min: min3(self.min, other.min), max: max3(self.max, other.max) }
    }

    /// Grows every side by `margin`; a negative margin shrinks, never past empty.
    #[must_use]
    pub fn expand_by(self, margin: f32) -> Self {
        if self.is_empty() {
            return self;
        }
        let min = add3(self.min, [margin; 3]);
        let max = sub3(self.max, [margin; 3]);
        if min[0] > max[0] || min[1] > max[1] || min[2] > max[2] { Self::empty() } else { Self { min, max } }
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.min[0] > self.max[0] || self.min[1] > self.max[1] || self.min[2] > self.max[2]
    }

    #[must_use]
    pub fn center(self) -> Vec3 {
        if self.is_empty() {
            return [0.0; 3];
        }
        scale3(add3(self.min, self.max), 0.5)
    }

    #[must_use]
    pub fn size(self) -> Vec3 {
        if self.is_empty() {
            return [0.0; 3];
        }
        sub3(self.max, self.min)
    }

    /// Inclusive containment; a point on the face counts as inside.
    #[must_use]
    pub fn contains(self, point: Vec3) -> bool {
        !self.is_empty()
            && point[0] >= self.min[0]
            && point[0] <= self.max[0]
            && point[1] >= self.min[1]
            && point[1] <= self.max[1]
            && point[2] >= self.min[2]
            && point[2] <= self.max[2]
    }

    /// Inclusive overlap; touching faces count as an intersection.
    #[must_use]
    pub fn intersects(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.min[0] <= other.max[0]
            && other.min[0] <= self.max[0]
            && self.min[1] <= other.max[1]
            && other.min[1] <= self.max[1]
            && self.min[2] <= other.max[2]
            && other.min[2] <= self.max[2]
    }

    /// The eight corners in a fixed order: bits 0/1/2 select max on X/Y/Z.
    #[must_use]
    pub fn corners(self) -> [Vec3; 8] {
        let mut out = [[0.0; 3]; 8];
        for (index, corner) in out.iter_mut().enumerate() {
            *corner = [
                if index & 1 == 0 { self.min[0] } else { self.max[0] },
                if index & 2 == 0 { self.min[1] } else { self.max[1] },
                if index & 4 == 0 { self.min[2] } else { self.max[2] },
            ];
        }
        out
    }

    /// The box around the transformed corners.
    #[must_use]
    pub fn transformed(self, transform: &Affine3) -> Self {
        if self.is_empty() {
            return self;
        }
        Self::from_points(&self.corners().map(|corner| transform.apply_point(corner)))
    }
}

/// A half-space: points where `dot(normal, p) == offset` lie on the plane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plane {
    pub normal: Vec3,
    pub offset: f32,
}

impl Plane {
    /// The plane through `point` with a normalized `normal`, or `None` when the
    /// normal has no direction.
    #[must_use]
    pub fn from_point_normal(point: Vec3, normal: Vec3) -> Option<Self> {
        let normal = normalize3(normal)?;
        Some(Self { normal, offset: dot3(normal, point) })
    }

    /// Positive on the normal side.
    #[must_use]
    pub fn signed_distance(&self, point: Vec3) -> f32 {
        dot3(self.normal, point) - self.offset
    }

    /// The closest point on the plane.
    #[must_use]
    pub fn project_point(&self, point: Vec3) -> Vec3 {
        add3(point, scale3(self.normal, -self.signed_distance(point)))
    }
}

/// A ray with a normalized direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray3 {
    pub origin: Vec3,
    pub direction: Vec3,
}

impl Ray3 {
    /// A ray through `origin` along `direction`; `None` for a zero direction.
    #[must_use]
    pub fn new(origin: Vec3, direction: Vec3) -> Option<Self> {
        normalize3(direction).map(|direction| Self { origin, direction })
    }

    /// The point at parameter `t`.
    #[must_use]
    pub fn at(&self, t: f32) -> Vec3 {
        add3(self.origin, scale3(self.direction, t))
    }

    /// The entry and exit parameters where the ray meets the box.
    ///
    /// A ray that starts inside returns `(0, exit)`. A direction component of
    /// zero is handled by the slab test rather than by a division, so a ray
    /// exactly parallel to a face neither misses nor produces infinities.
    #[must_use]
    pub fn intersect_aabb(&self, box3: &Aabb3) -> Option<(f32, f32)> {
        if box3.is_empty() {
            return None;
        }
        let mut near = f32::NEG_INFINITY;
        let mut far = f32::INFINITY;
        for axis in 0..3 {
            let origin = self.origin[axis];
            let direction = self.direction[axis];
            if direction.abs() < 1e-12 {
                if origin < box3.min[axis] || origin > box3.max[axis] {
                    return None;
                }
                continue;
            }
            let inverse = 1.0 / direction;
            let mut t0 = (box3.min[axis] - origin) * inverse;
            let mut t1 = (box3.max[axis] - origin) * inverse;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            near = near.max(t0);
            far = far.min(t1);
            if near > far {
                return None;
            }
        }
        (far >= 0.0).then_some((near.max(0.0), far))
    }

    /// The parameter where the ray crosses the plane.
    ///
    /// A parallel ray returns `None`; a plane behind the origin returns a
    /// negative parameter, which the caller decides whether to accept.
    #[must_use]
    pub fn intersect_plane(&self, plane: &Plane) -> Option<f32> {
        let denominator = dot3(plane.normal, self.direction);
        if denominator.abs() < 1e-12 {
            return None;
        }
        Some((plane.offset - dot3(plane.normal, self.origin)) / denominator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        distance3(a, b) < 1e-4
    }

    #[test]
    fn a_right_handed_quarter_turn_about_up_sends_right_to_back() {
        let turn = Quat::from_axis_angle(AXIS_UP, 90.0).unwrap();
        // Right-handed about +Y: +X turns to -Z, and +Z turns to +X.
        assert!(close(turn.rotate(AXIS_RIGHT), [0.0, 0.0, -1.0]), "{:?}", turn.rotate(AXIS_RIGHT));
        assert!(close(turn.rotate(AXIS_FORWARD), [1.0, 0.0, 0.0]), "{:?}", turn.rotate(AXIS_FORWARD));
        assert!(close(turn.rotate(AXIS_UP), AXIS_UP), "the rotation axis is fixed");
    }

    #[test]
    fn scale_then_translate_moves_a_hand_computed_point() {
        // 2x, then +（1, 2, 3): (1,1,1) -> (3, 4, 5).
        let transform = Affine3::translate([1.0, 2.0, 3.0]).then(&Affine3::scale([2.0, 2.0, 2.0]));
        assert!(close(transform.apply_point([1.0, 1.0, 1.0]), [3.0, 4.0, 5.0]));
        assert!(close(transform.apply_point([0.0, 0.0, 0.0]), [1.0, 2.0, 3.0]), "the origin follows translation only");
        let inverse = transform.inverse().unwrap();
        assert!(close(inverse.apply_point([3.0, 4.0, 5.0]), [1.0, 1.0, 1.0]), "the inverse returns the point");
    }

    #[test]
    fn a_rotated_basis_inverts_to_its_transpose() {
        let rotation = Quat::from_axis_angle(AXIS_UP, 90.0).expect("a rotation").to_mat3();
        let inverse = rotation.inverse().expect("a rotation is invertible");
        assert!(
            close(inverse.x, [rotation.x[0], rotation.y[0], rotation.z[0]]),
            "the inverse is the transpose, not the rotation itself: {inverse:?}"
        );
        let mapped = rotation.apply([1.0, 2.0, 3.0]);
        assert!(close(inverse.apply(mapped), [1.0, 2.0, 3.0]), "a rotation composed with its inverse is the identity");
    }

    #[test]
    fn a_pivot_rotation_leaves_the_pivot_where_it_was() {
        // 180 degrees about Y around (10, 0, 0): (12,0,0) -> (8,0,0).
        let turn = Affine3::from_quat(Quat::from_axis_angle(AXIS_UP, 180.0).unwrap());
        let around = Affine3::around_pivot([10.0, 0.0, 0.0], &turn);
        assert!(close(around.apply_point([10.0, 0.0, 0.0]), [10.0, 0.0, 0.0]));
        assert!(close(around.apply_point([12.0, 0.0, 0.0]), [8.0, 0.0, 0.0]));
        assert!(close(around.apply_point([10.0, 3.0, 0.0]), [10.0, 3.0, 0.0]), "the pivot axis stays put");
    }

    #[test]
    fn the_quaternion_and_its_matrix_agree_on_every_corner() {
        let rotation = Quat::from_euler_xyz([23.0, -47.0, 91.0]);
        let matrix = rotation.to_mat3();
        for corner in Aabb3::from_center_size([1.0, -2.0, 0.5], [3.0, 4.0, 5.0]).corners() {
            assert!(close(rotation.rotate(corner), matrix.apply(corner)), "{corner:?}");
            assert!(close(Affine3::from_quat(rotation).apply_point(corner), matrix.apply(corner)));
        }
    }

    #[test]
    fn euler_xyz_applies_x_then_y_then_z() {
        let rotation = Quat::from_euler_xyz([0.0, 90.0, 0.0]);
        assert!(close(rotation.rotate(AXIS_RIGHT), [0.0, 0.0, -1.0]));
        let composed = Quat::from_axis_angle(AXIS_FORWARD, 90.0).unwrap().mul(&Quat::from_axis_angle(AXIS_UP, 90.0).unwrap());
        assert!(close(Quat::from_euler_xyz([0.0, 90.0, 0.0]).rotate(AXIS_RIGHT), composed.rotate(AXIS_RIGHT)));
    }

    #[test]
    fn a_basis_round_trips_through_its_quaternion_and_refuses_scales() {
        for degrees in [[23.0, -47.0, 91.0], [0.0, 180.0, 0.0], [-170.0, 12.0, 35.0]] {
            let rotation = Quat::from_euler_xyz(degrees);
            let back = Quat::from_basis(&rotation.to_mat3()).expect("a rotation basis");
            // The antipodal quaternion is the same rotation, so compare the turns.
            assert!(close(back.rotate(AXIS_RIGHT), rotation.rotate(AXIS_RIGHT)), "{degrees:?}");
            assert!(close(back.rotate(AXIS_UP), rotation.rotate(AXIS_UP)), "{degrees:?}");
        }
        // A scale, a shear and a mirror are not rotations and say so.
        assert!(Quat::from_basis(&Mat3::from_columns([2.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])).is_none(), "a scale");
        assert!(Quat::from_basis(&Mat3::from_columns([1.0, 0.0, 0.0], [0.5, 1.0, 0.0], [0.0, 0.0, 1.0])).is_none(), "a shear");
        assert!(Quat::from_basis(&Mat3::from_columns([-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])).is_none(), "a mirror");
    }

    #[test]
    fn slerp_hits_both_ends_and_the_halfway_bisector() {
        let start = Quat::from_axis_angle(AXIS_UP, 0.0).unwrap();
        let end = Quat::from_axis_angle(AXIS_UP, 90.0).unwrap();
        assert!(close(slerp_rotate(start, end, 0.0), start.rotate(AXIS_RIGHT)));
        assert!(close(slerp_rotate(start, end, 1.0), end.rotate(AXIS_RIGHT)));
        let middle = slerp_rotate(start, end, 0.5);
        assert!(close(middle, Quat::from_axis_angle(AXIS_UP, 45.0).unwrap().rotate(AXIS_RIGHT)), "{middle:?}");
    }

    fn slerp_rotate(a: Quat, b: Quat, t: f32) -> Vec3 {
        Quat::slerp(a, b, t).rotate(AXIS_RIGHT)
    }

    #[test]
    fn an_empty_box_absorbs_nothing_and_a_point_box_is_not_empty() {
        let empty = Aabb3::empty();
        assert!(empty.is_empty());
        assert!(empty.union(Aabb3::from_center_size([0.0, 0.0, 0.0], [2.0, 2.0, 2.0])).contains([0.0, 0.0, 0.0]));
        let point = Aabb3::from_points(&[[1.0, 2.0, 3.0]]);
        assert!(!point.is_empty());
        assert!(close(point.size(), [0.0, 0.0, 0.0]));
        assert!(point.contains([1.0, 2.0, 3.0]));
    }

    #[test]
    fn a_rotated_box_bounds_its_transformed_corners() {
        let box3 = Aabb3::from_center_size([0.0, 0.0, 0.0], [2.0, 2.0, 2.0]);
        let turn = Affine3::from_quat(Quat::from_axis_angle(AXIS_UP, 45.0).unwrap());
        let rotated = box3.transformed(&turn);
        let expected = 2.0 * std::f32::consts::SQRT_2;
        assert!((rotated.size()[0] - expected).abs() < 1e-3, "{:?}", rotated.size());
        assert!((rotated.size()[1] - 2.0).abs() < 1e-5, "the axis along the rotation is unchanged");
    }

    #[test]
    fn a_ray_from_the_front_enters_and_leaves_the_unit_box() {
        let box3 = Aabb3::from_center_size([0.0, 0.0, 0.0], [2.0, 2.0, 2.0]);
        let ray = Ray3::new([0.0, 0.0, 5.0], [0.0, 0.0, -1.0]).unwrap();
        let (near, far) = ray.intersect_aabb(&box3).unwrap();
        assert!((near - 4.0).abs() < 1e-5, "{near}");
        assert!((far - 6.0).abs() < 1e-5, "{far}");
        let parallel = Ray3::new([3.0, 0.0, 5.0], [0.0, 0.0, -1.0]).unwrap();
        assert!(parallel.intersect_aabb(&box3).is_none(), "a parallel ray outside the slab misses");
        let inside = Ray3::new([0.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap();
        assert_eq!(inside.intersect_aabb(&box3).unwrap().0, 0.0, "a ray starting inside enters at zero");
    }

    #[test]
    fn a_plane_projects_a_point_and_a_ray_crosses_it() {
        let plane = Plane::from_point_normal([0.0, 2.0, 0.0], AXIS_UP).unwrap();
        assert!((plane.signed_distance([0.0, 5.0, 0.0]) - 3.0).abs() < 1e-5);
        assert!(close(plane.project_point([4.0, 5.0, -1.0]), [4.0, 2.0, -1.0]));
        let ray = Ray3::new([0.0, 5.0, 0.0], [0.0, -1.0, 0.0]).unwrap();
        assert!((ray.intersect_plane(&plane).unwrap() - 3.0).abs() < 1e-5);
        let parallel = Ray3::new([0.0, 5.0, 0.0], [1.0, 0.0, 0.0]).unwrap();
        assert!(parallel.intersect_plane(&plane).is_none());
    }

    #[test]
    fn a_non_uniform_scale_needs_the_inverse_transpose_for_normals() {
        let transform = Affine3::scale([2.0, 1.0, 1.0]);
        let normal = normalize3([1.0, 1.0, 0.0]).unwrap();
        let naive = transform.apply_vector(normal);
        let correct = transform.m.normal_matrix().unwrap().apply(normal);
        assert!(!close(normalize3(naive).unwrap(), normalize3(correct).unwrap()), "the naive path tilts the normal");
        // The inverse-transpose keeps the normal perpendicular to the surface it
        // came from: a diagonal face's tangent stays orthogonal after scaling.
        let tangent = normalize3([-1.0, 1.0, 0.0]).unwrap();
        assert!(dot3(correct, transform.apply_vector(tangent)).abs() < 1e-5);
    }

    #[test]
    fn degenerate_rotations_and_directions_are_refused_instead_of_guessed() {
        assert!(Quat::from_axis_angle([0.0, 0.0, 0.0], 30.0).is_none());
        assert!(Ray3::new([0.0; 3], [0.0; 3]).is_none());
        assert!(Plane::from_point_normal([0.0; 3], [0.0; 3]).is_none());
        assert!(Quat { w: 0.0, x: 0.0, y: 0.0, z: 0.0 }.normalize().is_none());
        let singular = Mat3::from_columns([0.0; 3], [0.0; 3], [0.0; 3]);
        assert!(singular.inverse().is_none());
        assert!(singular.normal_matrix().is_none());
    }
}
