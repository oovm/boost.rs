//! A neutral 3D viewport: one camera, one depth buffer, review passes.
//!
//! Everything here is arithmetic a host can check by hand. An orthographic
//! height of 2000 mm over a 1000 px frame puts a 100 mm segment parallel to the
//! image plane at exactly 50 px; a perspective camera divides by the depth it
//! measured. The depth buffer stores millimetres along the view axis, so two
//! triangles that overlap on screen resolve by that number and never by the
//! order an author happened to place them in.
//!
//! The passes are derived facts, not opinions: [`Pass::Clay`] is one neutral
//! grey body under one key light, [`Pass::Wire`] is the same shading with the
//! visible edges overlaid, and the normal, depth and object-id passes report the
//! buffers the rasteriser actually filled. Materials, textures and lighting rigs
//! belong to the product that owns them.

use std::collections::BTreeMap;

use geometry::{Affine3, Mat3, Ray3, Vec3, add3, cross3, distance3, dot3, length3, lerp3, normalize3, scale3, sub3};
use data_binary_png::encode_png;
use media_image::{AlphaEncoding, ColorInterpretation, MipSet, Sampler, TextureCache, TextureCounters, TextureKey, WrapMode};
use media_mesh::{Influence, MaterialAlphaMode, MeshDocument, TextureUsage, VertexId, WeightedVertex};
use media_types::Error;
use serde::{Deserialize, Serialize};

pub mod lighting;
pub mod observation;
pub use lighting::{
    DirectionalLight, Exposure, LightingFrame, LightingRig, ShadowMap, SurfaceLook, SurfacePrint, render_shadow_map, shade_document,
};
pub use observation::{FrameToken, GridFrame, PickResult, pick_document};
/// Shared direct-light GGX/Smith/Fresnel shading (53-G1).
pub mod microfacet;

/// Linear HDR display chain: exposure, tone mapping and sRGB (53-G3).
pub mod display;

/// Largest frame side this build will rasterise; a bigger request is refused
/// before any memory is reserved.
pub const MAX_FRAME_SIDE: u32 = 8192;

/// Object id reported for a pixel no geometry reached.
pub const NO_OBJECT: u32 = u32::MAX;

/// Material slot reported for a pixel no face reached.
pub const NO_MATERIAL: u16 = u16::MAX;

/// Source face reported for a pixel no face reached.
pub const NO_FACE: u32 = u32::MAX;

fn up_axis() -> Vec3 {
    [0.0, 1.0, 0.0]
}

fn default_near() -> f32 {
    1.0
}

fn default_far() -> f32 {
    100_000.0
}

/// How a camera turns a direction in space into a place on the frame.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Projection {
    /// Parallel projection: `verticalSize` is the height of the visible band in
    /// millimetres, so distance does not change the scale.
    #[serde(rename_all = "camelCase")]
    Orthographic {
        /// Height of the visible band, in millimetres.
        vertical_size: f32,
    },
    /// Pinhole projection: `verticalFovDegrees` is the full vertical angle.
    #[serde(rename_all = "camelCase")]
    Perspective {
        /// Full vertical field of view, in degrees.
        vertical_fov_degrees: f32,
    },
}

/// Where a camera stands, what it looks at and how it projects.
///
/// Units are millimetres and the camera looks down its local −Z, so a point in
/// front of it has a negative camera-space Z. `near` and `far` are measured along
/// that axis; both are distances, never normalised depths.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Camera {
    /// Camera position in world space.
    pub eye: Vec3,
    /// The point the camera looks at.
    pub target: Vec3,
    /// Which way is up in the world; it only has to be non-parallel to the view.
    #[serde(default = "up_axis")]
    pub up: Vec3,
    /// Orthographic band or perspective angle.
    pub projection: Projection,
    /// Closest distance that still projects, in millimetres.
    #[serde(default = "default_near")]
    pub near: f32,
    /// Farthest distance that still projects, in millimetres.
    #[serde(default = "default_far")]
    pub far: f32,
}

impl Camera {
    /// A parallel camera with an explicit view direction and band height.
    pub fn orthographic(eye: Vec3, target: Vec3, up: Vec3, vertical_size: f32) -> Result<Self, Error> {
        let camera = Self { eye, target, up, projection: Projection::Orthographic { vertical_size }, near: default_near(), far: default_far() };
        camera.validate()?;
        Ok(camera)
    }

    /// A pinhole camera with an explicit full vertical angle.
    pub fn perspective(eye: Vec3, target: Vec3, up: Vec3, vertical_fov_degrees: f32) -> Result<Self, Error> {
        let camera =
            Self { eye, target, up, projection: Projection::Perspective { vertical_fov_degrees }, near: default_near(), far: default_far() };
        camera.validate()?;
        Ok(camera)
    }

    /// Replaces the clip distances; this is the only place `near`/`far` change.
    pub fn with_clip(mut self, near: f32, far: f32) -> Result<Self, Error> {
        self.near = near;
        self.far = far;
        self.validate()?;
        Ok(self)
    }

    /// Refuses a camera whose basis or numbers cannot produce a picture.
    pub fn validate(&self) -> Result<(), Error> {
        let finite = self.eye.iter().chain(self.target.iter()).chain(self.up.iter()).all(|value| value.is_finite());
        if !finite {
            return Err(Error::invalid_input("camera: eye, target and up must be finite"));
        }
        if distance3(self.eye, self.target) <= 1e-6 {
            return Err(Error::invalid_input("camera: eye and target are the same point"));
        }
        if !(self.near.is_finite() && self.far.is_finite() && self.near > 0.0 && self.far > self.near) {
            return Err(Error::invalid_input(format!("camera: near must be positive and below far, got near={} far={}", self.near, self.far)));
        }
        match self.projection {
            Projection::Orthographic { vertical_size } => {
                if !(vertical_size.is_finite() && vertical_size > 0.0) {
                    return Err(Error::invalid_input(format!("camera: an orthographic band must be positive, got {vertical_size}")));
                }
            }
            Projection::Perspective { vertical_fov_degrees } => {
                if !(vertical_fov_degrees.is_finite() && vertical_fov_degrees > 0.0 && vertical_fov_degrees < 180.0) {
                    return Err(Error::invalid_input(format!("camera: a perspective angle must sit in (0, 180), got {vertical_fov_degrees}")));
                }
            }
        }
        if self.basis().is_none() {
            return Err(Error::invalid_input("camera: up is parallel to the view direction"));
        }
        Ok(())
    }
    /// The world-to-camera basis: right, up, back and the eye translation.
    ///
    /// `None` when the view direction or the up hint is degenerate, which
    /// [`Camera::validate`] already refuses.
    #[must_use]
    pub fn basis(&self) -> Option<Affine3> {
        let forward = normalize3(sub3(self.target, self.eye))?;
        let right = normalize3(cross3(forward, self.up))?;
        let true_up = cross3(right, forward);
        let back = scale3(forward, -1.0);
        // The camera looks down its own −Z, so the rows of the rotation are
        // right, up and back; a matrix built from columns needs the transpose.
        let rotation = Mat3::from_columns([right[0], true_up[0], back[0]], [right[1], true_up[1], back[1]], [right[2], true_up[2], back[2]]);
        let translation = scale3(rotation.apply(self.eye), -1.0);
        Some(Affine3 { m: rotation, t: translation })
    }

    /// The projection for one frame size.
    pub fn framing(&self, width: u32, height: u32) -> Result<Framing, Error> {
        if width == 0 || height == 0 || width > MAX_FRAME_SIDE || height > MAX_FRAME_SIDE {
            return Err(Error::invalid_input(format!("frame: {width}x{height} is outside 1..={MAX_FRAME_SIDE} on both sides")));
        }
        self.validate()?;
        let view = self.basis().ok_or_else(|| Error::invalid_input("camera: up is parallel to the view direction"))?;
        Ok(Framing { view, projection: self.projection, near: self.near, far: self.far, width, height })
    }

    /// Unit direction from a surface point toward the eye.
    ///
    /// A pinhole camera looks at every surface point from a different
    /// direction, so shading that needs the reflection direction must query
    /// this per pixel. A parallel camera keeps one direction for the frame.
    #[must_use]
    pub fn view_vector(&self, world: Vec3) -> Vec3 {
        match self.projection {
            Projection::Perspective { .. } => normalize3(sub3(self.eye, world)),
            Projection::Orthographic { .. } => normalize3(sub3(self.eye, self.target)),
        }
        .unwrap_or([0.0, 0.0, 1.0])
    }

    /// Unit half vector between `light` (pointing toward the light) and the
    /// view vector of `world`.
    #[must_use]
    pub fn half_vector(&self, world: Vec3, light: Vec3) -> Vec3 {
        let light = normalize3(light).unwrap_or([0.0, 1.0, 0.0]);
        normalize3(add3(light, self.view_vector(world))).unwrap_or(light)
    }
}

/// One camera applied to one frame size.
#[derive(Clone, Copy, Debug)]
pub struct Framing {
    view: Affine3,
    projection: Projection,
    near: f32,
    far: f32,
    width: u32,
    height: u32,
}

/// One world point after projection: where it lands and how far away it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projected {
    /// Pixel coordinates; the centre of the top-left pixel is `[0.5, 0.5]`.
    pub screen: [f32; 2],
    /// Distance along the view axis, in millimetres.
    pub depth: f32,
    /// `1/depth` for a perspective camera and `1` for a parallel one; kept so
    /// the rasteriser interpolates attributes the same way in both cases.
    pub inverse_w: f32,
}

impl Framing {
    /// Frame width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Frame height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The world-to-camera transform this framing uses.
    #[must_use]
    pub fn view(&self) -> Affine3 {
        self.view
    }

    /// One world point in camera space.
    #[must_use]
    pub fn camera_point(&self, world: Vec3) -> Vec3 {
        self.view.apply_point(world)
    }

    /// Projects a camera-space point; the caller is expected to clip first.
    #[must_use]
    pub fn project_camera(&self, camera: Vec3) -> Projected {
        let depth = -camera[2];
        let aspect = self.width as f32 / self.height as f32;
        let (x, y, inverse_w) = match self.projection {
            Projection::Orthographic { vertical_size } => {
                let half_height = vertical_size * 0.5;
                let half_width = half_height * aspect;
                (camera[0] / half_width, camera[1] / half_height, 1.0)
            }
            Projection::Perspective { vertical_fov_degrees } => {
                let focal = 1.0 / (vertical_fov_degrees.to_radians() * 0.5).tan();
                let w = depth.max(1e-6);
                ((camera[0] / w) * focal / aspect, (camera[1] / w) * focal, 1.0 / w)
            }
        };
        Projected { screen: [(x * 0.5 + 0.5) * self.width as f32, (0.5 - y * 0.5) * self.height as f32], depth, inverse_w }
    }

    /// Projects a world point without clipping; prefer [`Framing::project_camera`].
    #[must_use]
    pub fn project(&self, world: Vec3) -> Projected {
        self.project_camera(self.camera_point(world))
    }

    /// The screen coordinate of the centre of pixel `(x, y)`.
    ///
    /// Pixel `(0, 0)` is the top-left pixel, so its centre is `[0.5, 0.5]`.
    #[must_use]
    pub fn pixel_center(x: u32, y: u32) -> [f32; 2] {
        [x as f32 + 0.5, y as f32 + 0.5]
    }

    /// The world-space ray through one screen point.
    ///
    /// A parallel camera starts every ray on its near plane, so `origin` moves
    /// with the point but `direction` does not; a pinhole camera starts every
    /// ray at its eye. Both directions point away from the camera and are
    /// normalized, so the ray parameter is a distance in millimetres.
    #[must_use]
    pub fn ray(&self, screen: [f32; 2]) -> Ray3 {
        let nx = (screen[0] / self.width as f32) * 2.0 - 1.0;
        let ny = 1.0 - (screen[1] / self.height as f32) * 2.0;
        let aspect = self.width as f32 / self.height as f32;
        let (origin, direction) = match self.projection {
            Projection::Orthographic { vertical_size } => {
                let half_height = vertical_size * 0.5;
                let half_width = half_height * aspect;
                ([nx * half_width, ny * half_height, -self.near], [0.0, 0.0, -1.0])
            }
            Projection::Perspective { vertical_fov_degrees } => {
                let focal = 1.0 / (vertical_fov_degrees.to_radians() * 0.5).tan();
                ([0.0, 0.0, 0.0], [nx * aspect / focal, ny / focal, -1.0])
            }
        };
        let inverse = self.view.inverse().unwrap_or(Affine3::IDENTITY);
        Ray3 {
            origin: inverse.apply_point(origin),
            direction: normalize3(inverse.apply_vector(direction)).unwrap_or([0.0, 0.0, -1.0]),
        }
    }

    /// The clip distances along the view axis, in millimetres.
    #[must_use]
    pub fn clip_range(&self) -> (f32, f32) {
        (self.near, self.far)
    }

    /// How this framing projects camera space onto the frame.
    #[must_use]
    pub fn projection(&self) -> Projection {
        self.projection
    }

    /// Camera-space point at a pixel centre and a view-axis depth.
    ///
    /// The exact inverse of [`Framing::project_camera`] for the same screen
    /// position: a parallel camera divides by its band, a pinhole camera
    /// multiplies the depth by the focal length.
    #[must_use]
    pub fn camera_point_at(&self, pixel: [f32; 2], depth: f32) -> Vec3 {
        let nx = 2.0 * pixel[0] / self.width as f32 - 1.0;
        let ny = 1.0 - 2.0 * pixel[1] / self.height as f32;
        let aspect = self.width as f32 / self.height as f32;
        match self.projection {
            Projection::Orthographic { vertical_size } => {
                let half_height = vertical_size * 0.5;
                let half_width = half_height * aspect;
                [nx * half_width, ny * half_height, -depth]
            }
            Projection::Perspective { vertical_fov_degrees } => {
                let focal = 1.0 / (vertical_fov_degrees.to_radians() * 0.5).tan();
                [nx * aspect * depth / focal, ny * depth / focal, -depth]
            }
        }
    }

    /// World-space point at a pixel centre and a view-axis depth.
    #[must_use]
    pub fn world_point_at(&self, pixel: [f32; 2], depth: f32) -> Vec3 {
        let camera = self.camera_point_at(pixel, depth);
        self.view.inverse().map_or(camera, |inverse| inverse.apply_point(camera))
    }
}

/// One bone to overlay: a head and a tail in world millimetres.
///
/// The viewport does not own a skeleton; a host that has one hands its posed
/// segments over and the picture shows where the bones ended up. Bones are drawn
/// through the body on purpose, so a rig can be read inside a solid blockout.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Bone {
    /// Start of the bone, in world millimetres.
    pub head: Vec3,
    /// End of the bone, in world millimetres.
    pub tail: Vec3,
}

/// Which picture a caller wants; each pass comes from the same buffers.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "camelCase")]
pub enum Pass {
    /// Neutral grey body under one key light, on the background colour.
    #[serde(alias = "beauty")]
    Clay,
    /// The clay shaded image with the visible edges drawn over it.
    Wire,
    /// The clay shading with an eight-by-eight uv checker in place of the grey.
    ///
    /// A face without a complete set of coordinates keeps the clay colour, so a
    /// missing atlas shows up as a grey patch instead of a fake pattern.
    Checker,
    /// The body in the document's own material colours, still under one key light.
    Material,
    /// Cel shading: three light bands, a small rim light and object-id outlines.
    Toon,
    /// A two-lobe surface highlight profile requested by stylized looks.
    ///
    /// 53-G2 has not replaced the physical material evaluation yet, so this
    /// pass rasterizes the same material buffer the Material pass does and
    /// only reserves the addressable pass name for product code.
    LayeredSpecular,
    /// The clay body with the bones a caller declared drawn over it.
    Bones,
    /// One joint's skin weight as a heat ramp: red is zero and white is one, and
    /// a covered pixel without a binding stays neutral grey.
    Weights,
    /// World-space normals encoded as `normal * 0.5 + 0.5`.
    Normals,
    /// Depth in millimetres, nearer is brighter; background is black.
    Depth,
    /// One stable colour per object id; background is black.
    ObjectId,
}

/// How the clay pass looks. Neutral by construction: one light, one grey.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Shade {
    /// Colour of an empty pixel.
    pub background: [u8; 3],
    /// Base colour of the body.
    pub clay: [u8; 3],
    /// Direction towards the key light; it is normalised before use.
    pub light: Vec3,
    /// Light that reaches every surface regardless of facing.
    pub ambient: f32,
    /// Colour of the dark squares of the uv checker.
    pub checker: [u8; 3],
}

impl Default for Shade {
    fn default() -> Self {
        Self { background: [242, 242, 244], clay: [157, 160, 167], light: [-0.35, 0.75, 0.55], ambient: 0.32, checker: [46, 48, 54] }
    }
}

/// Everything one review run needs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewOptions {
    /// Passes to produce; duplicate passes are ignored.
    pub passes: Vec<Pass>,
    /// Clay and background colours plus the key light.
    pub shade: Shade,
    /// Colour of the wire overlay.
    pub line: [u8; 3],
    /// Wire thickness in pixels, rounded and clamped to 1..=4.
    pub line_width: f32,
    /// Bones drawn by the `bones` pass, in world millimetres.
    pub bones: Vec<Bone>,
    /// Colour of the bone overlay.
    pub bone: [u8; 3],
    /// Bone thickness in pixels, rounded and clamped to 1..=4.
    pub bone_width: f32,
    /// Joint whose weight the `weights` pass reads.
    pub weight_joint: u32,
    /// Explicit depth range for the depth pass; the covered range is used when
    /// this is absent.
    pub depth_range: Option<[f32; 2]>,
}

impl Default for ReviewOptions {
    fn default() -> Self {
        Self {
            passes: vec![Pass::Clay],
            shade: Shade::default(),
            line: [38, 40, 45],
            line_width: 1.0,
            bones: Vec::new(),
            bone: [214, 84, 58],
            bone_width: 2.0,
            weight_joint: 0,
            depth_range: None,
        }
    }
}

/// Whether one effective surface flag came from the source material or from an
/// explicit per-evaluation style override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueSource {
    /// The value is the one authored on the source material slot.
    Inherited,
    /// The value replaced the authored one for this evaluation only.
    Overridden,
}

/// Surface flags an explicit style may override, applied in the same
/// evaluation that resolves visibility.
///
/// A `None` field inherits the value authored on the source material; a
/// `Some` value replaces it for this evaluation only. Product-specific cel
/// ramp stops, rim, outline, facial or hair settings do not live here: they
/// belong to the product side (46-R4/R5).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StyleOverrides {
    /// Replaces the source material's double-sided flag when `Some`.
    pub double_sided: Option<bool>,
    /// Replaces the source material's alpha mode when `Some`.
    pub alpha_mode: Option<MaterialAlphaMode>,
    /// Replaces the source material's cutoff when `Some`; must be in `[0, 1]`.
    pub alpha_cutoff: Option<f32>,
}

impl StyleOverrides {
    /// Keeps every source value; nothing is overridden.
    #[must_use]
    pub fn inherited() -> Self {
        Self::default()
    }

    /// Refuses a cutoff outside `[0, 1]` or a non-finite value.
    pub fn validate(&self) -> Result<(), Error> {
        match self.alpha_cutoff {
            Some(cutoff) if !cutoff.is_finite() || !(0.0..=1.0).contains(&cutoff) => {
                Err(Error::invalid_input(format!("style: alpha cutoff must be in [0, 1], got {cutoff}")))
            }
            _ => Ok(()),
        }
    }
}

/// The resolved surface contract of one material slot, after inheritance and
/// any explicit override.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceBinding {
    /// Effective alpha visibility mode.
    pub alpha_mode: MaterialAlphaMode,
    /// Effective MASK cutoff, in `[0, 1]`.
    pub alpha_cutoff: f32,
    /// Effective double-sided flag.
    pub double_sided: bool,
    /// Where the alpha mode came from.
    pub mode_source: ValueSource,
    /// Where the cutoff came from.
    pub cutoff_source: ValueSource,
    /// Where the double-sided flag came from.
    pub side_source: ValueSource,
}

/// Why a texture channel did or did not contribute its texels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextureStatus {
    /// The slot declares no texture for this channel.
    Unbound,
    /// The declared index does not exist in the document's texture table.
    Missing,
    /// Bytes are present but the decoder refused them; `detail` explains why.
    Undecodable {
        /// Decoder diagnosis, stable text for a host to surface.
        detail: String,
    },
    /// Decoded but the bitmap is empty or shorter than its declared size.
    InvalidBitmap {
        /// Declared width.
        width: u32,
        /// Declared height.
        height: u32,
    },
    /// Decoded and usable; reports decoded dimensions.
    Ok {
        /// Decoded width.
        width: u32,
        /// Decoded height.
        height: u32,
    },
}

/// One texture channel's evaluation record for one material slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureDiagnostic {
    /// Material slot this record belongs to.
    pub slot: u16,
    /// Which map of the slot the record describes.
    pub channel: TextureUsage,
    /// Decode / binding outcome.
    pub status: TextureStatus,
}

/// Where the winning fragment's normal came from, so a host can tell an
/// imported authored corner normal apart from the geometry fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NormalSource {
    /// No geometry reached the pixel.
    Empty,
    /// The winning fragment kept its authored corner normal.
    AuthoredCorner,
    /// The winning fragment uses the smoothed face/geometry fallback normal.
    GeometryFallback,
    /// The winning fragment's normal was tilted by its bound normal map.
    NormalMap,
}

/// One transparent fragment kept for the authoritative frame, in the order the
/// compositor reads it (far to near).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FragmentRecord {
    /// Depth along the view axis, in millimetres.
    pub depth: f32,
    /// Object id the fragment came from.
    pub object: u32,
    /// Effective material slot the fragment drew with.
    pub material: u16,
    /// Source face id the fragment came from; [`NO_FACE`] when unknown.
    pub face: u32,
    /// World-space shading normal after any normal-map tilt.
    pub normal: Vec3,
    /// Interpolated uv, when the face carried one.
    pub uv: Option<[f32; 2]>,
    /// Tangent in world space, derived from the uv gradient.
    pub tangent: Vec3,
    /// Tangent handedness sign: `+1`, `-1`, or `0` for a degenerate frame.
    pub tangent_sign: f32,
    /// Effective fragment alpha, linear.
    pub alpha: f32,
    /// Provenance of the winning fragment's normal.
    pub normal_source: NormalSource,
}

/// One fragment kept for the material pass so powered blending and masking do
/// not rely on the single nearest-depth pass used by clay and object ids.
#[derive(Clone, Copy, Debug)]
struct MaterialFragment {
    depth: f32,
    object: u32,
    material: u16,
    face: u32,
    normal: Vec3,
    uv: Option<[f32; 2]>,
    /// Worst-axis UV change per screen pixel, for mip level selection.
    uv_derivative: f32,
    tangent: Vec3,
    tangent_sign: f32,
    alpha: f32,
    normal_source: NormalSource,
}

/// Parsed surface contract of one material slot after inheritance and override.
#[derive(Clone, Copy, Debug)]
struct EffectiveSurface {
    binding: SurfaceBinding,
    color: [f32; 4],
}

impl EffectiveSurface {
    fn alpha_mode(&self) -> MaterialAlphaMode {
        self.binding.alpha_mode
    }

    fn alpha_cutoff(&self) -> f32 {
        self.binding.alpha_cutoff
    }

    fn double_sided(&self) -> bool {
        self.binding.double_sided
    }
}

/// Everything one rasterisation produced, before any pass is encoded.
#[derive(Clone, Debug)]
pub struct Render {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// The camera this render was taken with.
    pub camera: Camera,
    /// Millimetres along the view axis per pixel; infinite where nothing landed.
    pub depth_mm: Vec<f32>,
    /// Object id per pixel; [`NO_OBJECT`] where nothing landed.
    pub object_ids: Vec<u32>,
    /// Material slot per pixel; [`NO_MATERIAL`] where nothing landed.
    pub materials: Vec<u16>,
    /// World-space face normal per pixel, already turned towards the camera.
    pub normals: Vec<Vec3>,
    /// Interpolated uv per pixel; meaningful only where `uv_covered` is true.
    pub uvs: Vec<[f32; 2]>,
    /// Whether a uv reached that pixel.
    pub uv_covered: Vec<bool>,
    /// Tangent per pixel in world space, derived from the triangle's uv
    /// gradient; zero where the triangle has no uv or a degenerate one.
    ///
    /// A normal map is expressed in the surface's tangent frame, and the mesh
    /// does not carry tangents, so the rasteriser derives one per triangle and
    /// stores it beside the normal.
    pub tangents: Vec<Vec3>,
    /// Interpolated weight of one joint per pixel; meaningful only where
    /// `weight_covered` is true.
    pub weights: Vec<f32>,
    /// Whether a bound corner reached that pixel.
    pub weight_covered: Vec<bool>,
    /// Source face id per pixel; [`NO_FACE`] where no face reached.
    pub face_ids: Vec<u32>,
    /// Tangent handedness sign per pixel: `+1`, `-1`, or `0` degenerate.
    pub tangent_signs: Vec<f32>,
    /// Provenance of the winning fragment's normal per pixel.
    pub normal_sources: Vec<NormalSource>,
    /// Whether an outline decoration sits on this pixel.
    ///
    /// Outline pixels are a subset of the real-geometry coverage: the outline
    /// never writes depth, id or a new surface, so it cannot pollute the
    /// real-geometry mask.
    pub outline_mask: Vec<bool>,
    /// Per-slot, per-channel texture evaluation records.
    pub texture_diagnostics: Vec<TextureDiagnostic>,
    /// Resolved effective surface contract per material slot.
    pub surface_bindings: Vec<SurfaceBinding>,
    /// Named face groups aggregated from the evaluated meshes, by face id.
    pub face_groups: BTreeMap<String, Vec<u32>>,
    /// How many pixels geometry reached.
    pub covered: usize,
    /// Diagonal of the document bounds in millimetres, used for tolerances.
    pub extent_mm: f32,
    /// Nearest non-transparent fragment per pixel for the material pass.
    material_opaque: Vec<Option<MaterialFragment>>,
    /// Depth of that nearest non-transparent fragment.
    material_opaque_depth: Vec<f32>,
    /// Linear-blend fragments per pixel, sorted far to near when shaded.
    material_blends: Vec<Vec<MaterialFragment>>,
    /// Source hull fragments in front of the opaque surface. Never read by picking.
    mtoon_outlines: BTreeMap<usize, Vec<MaterialFragment>>,
    /// Resolved surface contract decoded once this evaluation.
    surfaces: Vec<EffectiveSurface>,
    /// Decoded slot maps, decoded once this evaluation.
    maps: Vec<SlotMaps>,
}

impl Render {
    /// The nearest and farthest covered depth, when anything was drawn.
    #[must_use]
    pub fn depth_range(&self) -> Option<[f32; 2]> {
        let mut range: Option<[f32; 2]> = None;
        for depth in self.depth_mm.iter().copied().filter(|depth| depth.is_finite()) {
            range = Some(match range {
                None => [depth, depth],
                Some([near, far]) => [near.min(depth), far.max(depth)],
            });
        }
        range
    }

    /// The clay image: neutral grey, one key light, no lines.
    #[must_use]
    pub fn clay(&self, options: &Shade) -> Vec<u8> {
        let light = normalize3(options.light).unwrap_or([0.0, 1.0, 0.0]);
        let ambient = options.ambient.clamp(0.0, 1.0);
        let mut image = Vec::with_capacity(self.depth_mm.len() * 4);
        for index in 0..self.depth_mm.len() {
            if self.object_ids[index] == NO_OBJECT {
                image.extend_from_slice(&[options.background[0], options.background[1], options.background[2], 255]);
                continue;
            }
            let facing = dot3(self.normals[index], light).max(0.0);
            let intensity = ambient + (1.0 - ambient) * facing;
            image.extend_from_slice(&[
                channel(options.clay[0], intensity),
                channel(options.clay[1], intensity),
                channel(options.clay[2], intensity),
                255,
            ]);
        }
        image
    }

    /// The clay shading with an eight-by-eight uv checker in place of the grey.
    ///
    /// A face without a complete set of coordinates keeps the clay colour, so a
    /// missing atlas reads as a grey patch rather than a fake pattern.
    #[must_use]
    pub fn checker(&self, options: &Shade) -> Vec<u8> {
        self.shaded(options, |index| {
            if self.uv_covered[index] {
                let uv = self.uvs[index];
                let cell = (uv[0] * 8.0).floor() as i32 + (uv[1] * 8.0).floor() as i32;
                Some(if cell.rem_euclid(2) == 0 { options.clay } else { options.checker })
            }
            else {
                None
            }
        })
    }

    /// The body in the document's own material colours and its maps.
    ///
    /// A base-colour map replaces the flat colour, a normal map tilts the shading
    /// normal in the per-pixel tangent frame, and a metallic-roughness map adds a
    /// specular lobe read from `g` and `b` as glTF writes them. A slot without
    /// these maps keeps the plain one-light look, and a pixel without a uv, a
    /// missing map or bytes that do not decode keeps the colour alone.
    #[must_use]
    pub fn material(&self, document: &MeshDocument, options: &Shade) -> Vec<u8> {
        let _ = document;
        let surfaces = &self.surfaces;
        let maps = &self.maps;
        let light = normalize3(options.light).unwrap_or([0.0, 1.0, 0.0]);
        let ambient = options.ambient.clamp(0.0, 1.0);
        let view = normalize3(sub3(self.camera.eye, self.camera.target)).unwrap_or([0.0, 0.0, 1.0]);
        let half = normalize3(add3(light, view)).unwrap_or(light);
        let background = [
            srgb_byte_to_linear(options.background[0]),
            srgb_byte_to_linear(options.background[1]),
            srgb_byte_to_linear(options.background[2]),
        ];
        let mut image = Vec::with_capacity(self.depth_mm.len() * 4);
        for index in 0..self.depth_mm.len() {
            let opaque = self.material_opaque[index];
            let blends = &self.material_blends[index];
            if opaque.is_none() && blends.is_empty() {
                image.extend_from_slice(&[options.background[0], options.background[1], options.background[2], 255]);
                continue;
            }
            let mut color = background;
            if let Some(fragment) = opaque {
                let (rgb, _) = shade_material_fragment(&fragment, surfaces, maps, self.camera, light, ambient, half);
                color = rgb;
            }
            let mut layers = blends.clone();
            layers.sort_by(|a, b| b.depth.partial_cmp(&a.depth).unwrap_or(std::cmp::Ordering::Equal));
            for fragment in &layers {
                let (rgb, alpha) = shade_material_fragment(fragment, surfaces, maps, self.camera, light, ambient, half);
                let alpha = alpha.clamp(0.0, 1.0);
                for axis in 0..3 {
                    color[axis] = rgb[axis] * alpha + color[axis] * (1.0 - alpha);
                }
            }
            image.extend_from_slice(&[
                linear_to_srgb_byte(color[0]),
                linear_to_srgb_byte(color[1]),
                linear_to_srgb_byte(color[2]),
                255,
            ]);
        }
        image
    }

    /// Cel shading with a fixed three-band ramp, a small rim light and outlines
    /// at object boundaries.
    ///
    /// This is the checkable Toon: its band stops, rim and outline rule are fixed
    /// in this crate so a host can verify the picture by hand. The base colour
    /// shares the material pass's surface resolver (factor times the sRGB
    /// decoded base map). A source ramp replaces the built-in bands and rim;
    /// an opaque sphere map contributes colour in camera normal coordinates.
    /// MToon slots use their own directional shading and optional authored hulls.
    /// Hull fragments only affect Toon colour; the geometry buffers are read-only.
    #[must_use]
    pub fn toon(&self, document: &MeshDocument, options: &Shade) -> Vec<u8> {
        let _ = document;
        let surfaces = &self.surfaces;
        let maps = &self.maps;
        let light = normalize3(options.light).unwrap_or([0.0, 1.0, 0.0]);
        let view = normalize3(sub3(self.camera.eye, self.camera.target)).unwrap_or([0.0, 0.0, 1.0]);
        let background = [
            srgb_byte_to_linear(options.background[0]),
            srgb_byte_to_linear(options.background[1]),
            srgb_byte_to_linear(options.background[2]),
        ];
        let camera_basis = self.camera.basis();
        let shade_fragment = |index: usize, fragment: &MaterialFragment| {
            let (base, _) = resolve_base(fragment, surfaces, maps);
            let slot = maps.get(fragment.material as usize);
            if let Some(mtoon) = slot.and_then(|slot| slot.mtoon.as_ref()) {
                let normal = surface_normal(
                    fragment,
                    slot.and_then(|slot| slot.normal.as_ref()),
                    slot.and_then(|slot| slot.normal_scale).unwrap_or(1.0),
                    camera_basis,
                );
                let mut rgb = shade_mtoon(fragment, mtoon, base, dot3(normal, light));
                if let (Some(rim), Some(basis)) = (mtoon.inputs.rim, camera_basis) {
                    let v = mtoon_view_ray(self.camera.projection, self.width, self.height, index);
                    let contribution = shade_mtoon_rim(fragment, mtoon, rim, basis.apply_vector(normal), v);
                    for i in 0..3 {
                        rgb[i] += contribution[i];
                    }
                }
                if let Some(layer) = slot.and_then(|slot| slot.emission.as_ref()) {
                    apply_emission(&mut rgb, base, fragment, layer);
                }
                return rgb;
            }
            let normal = fragment.normal;
            let facing = dot3(normal, light).max(0.0);
            let band = if facing > 0.6 { 1.0 } else if facing > 0.24 { 0.84 } else { 0.66 };
            let rim = (1.0 - dot3(normal, view).abs()).powi(3) * 0.18;
            let intensity = (band + rim).clamp(0.0, 1.12);
            let ramp = slot.and_then(|slot| slot.toon_ramp.as_ref()).map(|map| {
                let v = (0.5 - 0.5 * dot3(normal, light)).clamp(0.0, 1.0);
                sample_toon_layer(map, [0.0, v])
            });
            let mut rgb = base;
            if let (Some((map, blend)), Some(view)) = (slot.and_then(|slot| slot.sphere.as_ref()), camera_basis) {
                let normal = view.apply_vector(normal);
                let texel = sample_toon_layer(map, [normal[0] * 0.5 + 0.5, normal[1] * 0.5 + 0.5]);
                for axis in 0..3 {
                    match blend {
                        media_mesh::SphereBlend::Multiply => rgb[axis] *= texel[axis],
                        media_mesh::SphereBlend::Add => rgb[axis] += texel[axis],
                    }
                }
            }
            let mut rgb = std::array::from_fn(|axis| rgb[axis] * ramp.map_or(intensity, |texel| texel[axis]));
            if let Some(layer) = slot.and_then(|slot| slot.emission.as_ref()) {
                apply_emission(&mut rgb, base, fragment, layer);
            }
            rgb
        };
        let shade_outline = |index, fragment: &MaterialFragment| {
            let Some(outline) = maps[usize::from(fragment.material)].mtoon.as_ref().and_then(|mtoon| mtoon.inputs.outline) else {
                return [0.0; 3];
            };
            if outline.lighting_mix == 0.0 {
                return outline.color;
            }
            let lit = shade_fragment(index, fragment);
            std::array::from_fn(|i| outline.color[i] * (1.0 + (lit[i] - 1.0) * outline.lighting_mix))
        };
        let mut image = Vec::with_capacity(self.depth_mm.len() * 4);
        let mut hulls = self.mtoon_outlines.iter().peekable();
        for index in 0..self.depth_mm.len() {
            let outlines = if hulls.peek().is_some_and(|(pixel, _)| **pixel == index) {
                hulls.next().map_or(&[][..], |(_, fragments)| fragments.as_slice())
            } else {
                &[]
            };
            if self.object_ids[index] == NO_OBJECT && outlines.is_empty() {
                image.extend_from_slice(&[options.background[0], options.background[1], options.background[2], 255]);
                continue;
            }
            let opaque = self.material_opaque[index].as_ref();
            let outline = outlines.iter().filter(|outline| outline.alpha >= 1.0)
                .min_by(|a, b| a.depth.total_cmp(&b.depth));
            let mut color = if let Some(fragment) = outline {
                shade_outline(index, fragment)
            } else {
                opaque.map_or(background, |fragment| shade_fragment(index, fragment))
            };
            let far = outline.map_or(self.material_opaque_depth[index], |fragment| fragment.depth);
            let mut layers: Vec<_> = self.material_blends[index].iter().filter(|fragment| fragment.depth < far)
                .map(|fragment| (fragment, false)).collect();
            layers.extend(outlines.iter().filter(|fragment| fragment.alpha < 1.0 && fragment.depth < far)
                .map(|fragment| (fragment, true)));
            layers.sort_by(|(a, _), (b, _)| b.depth.total_cmp(&a.depth));
            for (fragment, hull) in layers {
                let rgb = if hull { shade_outline(index, fragment) } else { shade_fragment(index, fragment) };
                let alpha = fragment.alpha.clamp(0.0, 1.0);
                for axis in 0..3 {
                    color[axis] = rgb[axis] * alpha + color[axis] * (1.0 - alpha);
                }
            }
            image.extend_from_slice(&[
                linear_to_srgb_byte(color[0]),
                linear_to_srgb_byte(color[1]),
                linear_to_srgb_byte(color[2]),
                255,
            ]);
        }
        let width = self.width as usize;
        let ink = [26u8, 28, 34];
        for y in 0..self.height as usize {
            for x in 0..width {
                let index = y * width + x;
                let id = self.object_ids[index];
                // MToon outlines are authored separately from surface lighting.
                // The viewport's generic ink cannot represent those outlines.
                if id == NO_OBJECT || maps.get(self.materials[index] as usize).is_some_and(|slot| slot.mtoon.is_some()) {
                    continue;
                }
                let edge = (x > 0 && self.object_ids[index - 1] != id) || (y > 0 && self.object_ids[index - width] != id);
                if !edge {
                    continue;
                }
                let offset = index * 4;
                for axis in 0..3 {
                    let mixed = f32::from(image[offset + axis]) * 0.22 + f32::from(ink[axis]) * 0.78;
                    image[offset + axis] = mixed.clamp(0.0, 255.0) as u8;
                }
            }
        }
        image
    }

    /// Shades every pixel, asking `base` for a colour and falling back to grey.
    fn shaded(&self, options: &Shade, base: impl Fn(usize) -> Option<[u8; 3]>) -> Vec<u8> {
        let light = normalize3(options.light).unwrap_or([0.0, 1.0, 0.0]);
        let ambient = options.ambient.clamp(0.0, 1.0);
        let mut image = Vec::with_capacity(self.depth_mm.len() * 4);
        for index in 0..self.depth_mm.len() {
            if self.object_ids[index] == NO_OBJECT {
                image.extend_from_slice(&[options.background[0], options.background[1], options.background[2], 255]);
                continue;
            }
            let base = base(index).unwrap_or(options.clay);
            let facing = dot3(self.normals[index], light).max(0.0);
            let intensity = ambient + (1.0 - ambient) * facing;
            image.extend_from_slice(&[channel(base[0], intensity), channel(base[1], intensity), channel(base[2], intensity), 255]);
        }
        image
    }

    /// The clay image with the visible edges of the document drawn over it.
    ///
    /// An edge is drawn where it is no farther than the depth buffer plus a
    /// tolerance scaled by the model size, so a hidden edge stays hidden no
    /// matter which object was placed first.
    #[must_use]
    pub fn wire(&self, document: &MeshDocument, options: &ReviewOptions) -> Vec<u8> {
        let mut image = self.clay(&options.shade);
        let Ok(framing) = self.camera.framing(self.width, self.height)
        else {
            return image;
        };
        let tolerance = (self.extent_mm * 0.0005).max(0.05);
        let thickness = options.line_width.round().clamp(1.0, 4.0) as i64;
        for object in document.objects() {
            if !object.visible {
                continue;
            }
            let Some(mesh) = document.evaluated_mesh(object.definition).ok().flatten()
            else {
                continue;
            };
            let transform = object.transform;
            let mut world = BTreeMap::new();
            for vertex in mesh.vertices() {
                world.insert(vertex.id.0, transform.apply_point(vertex.position));
            }
            for face in mesh.faces() {
                let loop_ids = &face.vertices;
                for corner in 0..loop_ids.len() {
                    let (Some(&from), Some(&to)) = (world.get(&loop_ids[corner].0), world.get(&loop_ids[(corner + 1) % loop_ids.len()].0))
                    else {
                        continue;
                    };
                    let Some((from, to)) = clip_segment(&framing, camera_vertex(&framing, from), camera_vertex(&framing, to))
                    else {
                        continue;
                    };
                    draw_segment(&mut image, self, &framing, from, to, options.line, thickness, tolerance, true);
                }
            }
        }
        image
    }

    /// The clay body with the bones a caller declared drawn over it.
    ///
    /// Bones are drawn through the body: a rig has to be readable inside a solid
    /// blockout, so this pass skips the depth test that [`Render::wire`] uses. A
    /// bone that misses the frame leaves the picture untouched.
    #[must_use]
    pub fn bones(&self, options: &ReviewOptions) -> Vec<u8> {
        let mut image = self.clay(&options.shade);
        let Ok(framing) = self.camera.framing(self.width, self.height)
        else {
            return image;
        };
        let thickness = options.bone_width.round().clamp(1.0, 4.0) as i64;
        for bone in &options.bones {
            let Some((from, to)) = clip_segment(&framing, camera_vertex(&framing, bone.head), camera_vertex(&framing, bone.tail))
            else {
                continue;
            };
            draw_segment(&mut image, self, &framing, from, to, options.bone, thickness, 0.0, false);
        }
        image
    }

    /// Depth as greyscale, nearer brighter; `range` overrides the covered one.
    #[must_use]
    pub fn depth_image(&self, range: Option<[f32; 2]>) -> Vec<u8> {
        let range = range.or_else(|| self.depth_range());
        let mut image = Vec::with_capacity(self.depth_mm.len() * 4);
        for depth in &self.depth_mm {
            let level = match range {
                Some([near, far]) if depth.is_finite() && far > near => {
                    let position = ((depth - near) / (far - near)).clamp(0.0, 1.0);
                    (255.0 * (1.0 - position)).round() as u8
                }
                Some(_) if depth.is_finite() => 255,
                _ => 0,
            };
            image.extend_from_slice(&[level, level, level, 255]);
        }
        image
    }

    /// World normals as colour; the background stays black.
    #[must_use]
    pub fn normal_image(&self) -> Vec<u8> {
        let mut image = Vec::with_capacity(self.depth_mm.len() * 4);
        for index in 0..self.depth_mm.len() {
            if self.object_ids[index] == NO_OBJECT {
                image.extend_from_slice(&[0, 0, 0, 255]);
                continue;
            }
            let normal = self.normals[index];
            image.extend_from_slice(&[
                (normal[0] * 127.5 + 127.5).round() as u8,
                (normal[1] * 127.5 + 127.5).round() as u8,
                (normal[2] * 127.5 + 127.5).round() as u8,
                255,
            ]);
        }
        image
    }

    /// One joint's skin weight as a heat ramp: red is zero, white is one, and a
    /// covered pixel whose definition carries no binding stays neutral grey.
    ///
    /// A red body still reads as a body, which a black-on-black zero would not.
    #[must_use]
    pub fn weight_image(&self) -> Vec<u8> {
        let mut image = Vec::with_capacity(self.depth_mm.len() * 4);
        for index in 0..self.depth_mm.len() {
            if self.object_ids[index] == NO_OBJECT {
                image.extend_from_slice(&[0, 0, 0, 255]);
                continue;
            }
            if !self.weight_covered[index] {
                image.extend_from_slice(&[96, 96, 96, 255]);
                continue;
            }
            let weight = self.weights[index].clamp(0.0, 1.0);
            let mix = |cold: u8| (f32::from(cold) + (255.0 - f32::from(cold)) * weight).round() as u8;
            image.extend_from_slice(&[mix(200), mix(40), mix(40), 255]);
        }
        image
    }

    /// One stable colour per object id, so a host can find a part by eye.
    #[must_use]
    pub fn object_image(&self) -> Vec<u8> {
        let mut image = Vec::with_capacity(self.depth_mm.len() * 4);
        for id in &self.object_ids {
            let color = if *id == NO_OBJECT { [0, 0, 0] } else { id_color(*id) };
            image.extend_from_slice(&[color[0], color[1], color[2], 255]);
        }
        image
    }
}

/// One review: the images a caller asked for, keyed by pass.
#[derive(Clone, Debug)]
pub struct Review {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixels geometry reached.
    pub covered: usize,
    /// RGBA8 images by pass; a requested pass always appears.
    pub images: BTreeMap<Pass, Vec<u8>>,
}

impl Review {
    /// PNG bytes of one pass, or `None` when the pass was not requested.
    pub fn png(&self, pass: Pass) -> Result<Option<Vec<u8>>, Error> {
        self.images
            .get(&pass)
            .map(|image| encode_png(self.width, self.height, image).map_err(|error| Error::invalid_input(error.to_string())))
            .transpose()
    }

    /// Which passes this review carries.
    #[must_use]
    pub fn passes(&self) -> Vec<Pass> {
        self.images.keys().copied().collect()
    }
}

/// Rasterises one document with one camera.
///
/// Only visible objects contribute. Every face is fan-triangulated from its
/// authored loop, clipped against the near and far planes in camera space and
/// depth-tested per pixel, so a placement order cannot decide what is in front.
pub fn render_document(document: &MeshDocument, camera: &Camera, width: u32, height: u32) -> Result<Render, Error> {
    let mut cache = TextureCache::new();
    evaluate_render(document, camera, width, height, None, &StyleOverrides::inherited(), &mut cache)
}

/// Averages the incident face normals within sixty degrees of `face`.
///
/// A curved surface (a head, a sleeve) keeps one normal per vertex, while a box
/// corner stays crisp because its three faces miss that threshold. The result
/// falls back to the face normal when no neighbour qualifies.
fn smooth_normal(incident: &[Vec3], face: Vec3) -> Vec3 {
    let mut sum = [0.0f32; 3];
    for normal in incident {
        if dot3(*normal, face) >= 0.5 {
            sum = add3(sum, *normal);
        }
    }
    normalize3(sum).unwrap_or(face)
}

/// Rasterises one document and records one joint's weight per pixel.
///
/// `weight_joint` selects the joint a weight pass reads; the weight comes from
/// the definition's binding and is looked up by vertex id, so a definition whose
/// modifier stack renumbers vertices keeps no weights on its evaluated mesh.
pub fn render_document_with(
    document: &MeshDocument,
    camera: &Camera,
    width: u32,
    height: u32,
    weight_joint: Option<u32>,
) -> Result<Render, Error> {
    let mut cache = TextureCache::new();
    evaluate_render(document, camera, width, height, weight_joint, &StyleOverrides::inherited(), &mut cache)
}

/// Internal evaluator: one visibility pass, applying `style` overrides in the
/// same evaluation that resolves what is in front.
fn evaluate_render(
    document: &MeshDocument,
    camera: &Camera,
    width: u32,
    height: u32,
    weight_joint: Option<u32>,
    style: &StyleOverrides,
    cache: &mut TextureCache,
) -> Result<Render, Error> {
    style.validate()?;
    let framing = camera.framing(width, height)?;
    let pixels = (width as usize) * (height as usize);
    let mut render = Render {
        width,
        height,
        camera: *camera,
        depth_mm: vec![f32::INFINITY; pixels],
        object_ids: vec![NO_OBJECT; pixels],
        materials: vec![NO_MATERIAL; pixels],
        normals: vec![[0.0; 3]; pixels],
        uvs: vec![[0.0; 2]; pixels],
        uv_covered: vec![false; pixels],
        tangents: vec![[0.0, 0.0, 0.0]; pixels],
        weights: vec![0.0; pixels],
        weight_covered: vec![false; pixels],
        face_ids: vec![NO_FACE; pixels],
        tangent_signs: vec![0.0; pixels],
        normal_sources: vec![NormalSource::Empty; pixels],
        outline_mask: vec![false; pixels],
        texture_diagnostics: Vec::new(),
        surface_bindings: Vec::new(),
        face_groups: BTreeMap::new(),
        covered: 0,
        extent_mm: length3(document.evaluated_world_bounds()?.size()).max(1.0),
        material_opaque: vec![None; pixels],
        material_opaque_depth: vec![f32::INFINITY; pixels],
        material_blends: vec![Vec::new(); pixels],
        mtoon_outlines: BTreeMap::new(),
        surfaces: Vec::new(),
        maps: Vec::new(),
    };
    let surfaces: Vec<EffectiveSurface> = document.materials().iter().map(|slot| bind_surface(slot, style)).collect();
    let (maps, diagnostics) = slot_maps(document, cache);
    render.texture_diagnostics = diagnostics;
    render.surface_bindings = surfaces.iter().map(|surface| surface.binding).collect();
    render.surfaces = surfaces.clone();
    render.maps = maps.clone();
    let mut outline_triangles = Vec::new();
    for object in document.objects() {
        if !object.visible {
            continue;
        }
        let Some(mesh) = document.evaluated_mesh(object.definition)?
        else {
            continue;
        };
        for (name, faces) in mesh.face_groups() {
            let entries = render.face_groups.entry(name.clone()).or_default();
            for face in faces {
                entries.push(face.0);
            }
        }
        let transform = object.transform;
        let material_overrides = &object.material_overrides;
        let binding: Option<BTreeMap<u32, f32>> = match weight_joint {
            None => None,
            Some(joint) => {
                let weights = document.weights(object.definition);
                if weights.is_empty() {
                    None
                }
                else {
                    // A bound vertex that never mentions this joint reads zero,
                    // which is what a weight map should show for it.
                    Some(
                        weights
                            .iter()
                            .map(|weighted| {
                                let weight = weighted.influences.iter().find(|influence| influence.joint == joint);
                                (weighted.vertex.0, weight.map_or(0.0, |influence| influence.weight))
                            })
                            .collect(),
                    )
                }
            }
        };
        let mut world = BTreeMap::new();
        for vertex in mesh.vertices() {
            world.insert(vertex.id.0, transform.apply_point(vertex.position));
        }
        // One normal per vertex, then one averaged normal per face corner: the
        // rasteriser interpolates those so a curved surface shades smoothly.
        let mut incident: BTreeMap<u32, Vec<Vec3>> = BTreeMap::new();
        for face in mesh.faces() {
            let points: Vec<Vec3> = face.vertices.iter().filter_map(|id| world.get(&id.0).copied()).collect();
            if points.len() < 3 {
                continue;
            }
            if let Some(unit) = normalize3(newell(&points)) {
                for id in &face.vertices {
                    incident.entry(id.0).or_default().push(unit);
                }
            }
        }
        for face in mesh.faces() {
            let mut corners: Vec<(Vec3, Vec3, Option<[f32; 2]>, Option<f32>, bool)> = Vec::with_capacity(face.vertices.len());
            let points: Vec<Vec3> = face.vertices.iter().filter_map(|id| world.get(&id.0).copied()).collect();
            if points.len() < 3 {
                continue;
            }
            let raw = newell(&points);
            // 朝向按整个多边形一次决定：从多边形世界形心指向相机（正交时沿
            // 视轴），不能按扇分三角形各自翻转，否则同一平面上会出现半明半暗。
            let centroid = points.iter().fold([0.0f32; 3], |sum, point| [sum[0] + point[0], sum[1] + point[1], sum[2] + point[2]]);
            let centroid = scale3(centroid, 1.0 / points.len() as f32);
            let toward_camera = match camera.projection {
                Projection::Perspective { .. } => normalize3(sub3(camera.eye, centroid)),
                Projection::Orthographic { .. } => normalize3(sub3(camera.eye, camera.target)),
            };
            let flip = toward_camera.is_some_and(|view| dot3(raw, view) < 0.0);
            // 对象对材质槽的局部覆盖在光栅前解析一次：后续表面参数与像素材质都读这个结果。
            let slot = material_overrides.get(&face.material).copied().unwrap_or(face.material);
            let surface = surfaces.get(slot as usize).copied().unwrap_or(EffectiveSurface {
                binding: SurfaceBinding {
                    alpha_mode: MaterialAlphaMode::Opaque,
                    alpha_cutoff: 0.5,
                    double_sided: false,
                    mode_source: ValueSource::Inherited,
                    cutoff_source: ValueSource::Inherited,
                    side_source: ValueSource::Inherited,
                },
                color: [0.5, 0.5, 0.5, 1.0],
            });
            let draw_surface = !flip || surface.double_sided();
            let mtoon = maps.get(usize::from(slot)).and_then(|maps| maps.mtoon.as_ref());
            let outline = mtoon.and_then(|mtoon| mtoon.inputs.outline.filter(|outline| {
                outline.width.amount() > 0.0 && (outline.mask.is_none() || mtoon.outline_mask.is_some())
            }));
            if !draw_surface && outline.is_none() {
                continue;
            }
            let uv_transform = document.materials().get(usize::from(slot)).and_then(|material| material.uv_transform);
            let mut hull = Vec::new();
            let mut expanded = false;
            for (corner, id) in face.vertices.iter().enumerate() {
                let Some(point) = world.get(&id.0)
                else {
                    continue;
                };
                let weight = binding.as_ref().map(|map| map.get(&id.0).copied().unwrap_or(0.0));
                let (corner_normal, authored) = if let Some(authored_normal) = mesh.corner_normal(face.id, corner) {
                    let world = normalize3(transform.apply_vector(authored_normal)).unwrap_or(authored_normal);
                    (world, true)
                }
                else {
                    let smoothed = smooth_normal(incident.get(&id.0).map_or(&[][..], Vec::as_slice), raw);
                    (smoothed, false)
                };
                let raw_uv = mesh.corner_uv(face.id, corner);
                let uv = raw_uv.map(|uv| uv_transform.map_or(uv, |transform| transform.apply(uv)));
                let shaded_normal = if flip { scale3(corner_normal, -1.0) } else { corner_normal };
                if let Some(outline) = outline {
                    let point = framing.camera_point(*point);
                    let mask = outline.mask.map_or(1.0, |mask| {
                        let width_map = mtoon.and_then(|map| map.outline_mask.as_ref());
                        raw_uv.and_then(|[u, v]| {
                            let (sin, cos) = mask.rotation.sin_cos();
                            let [x, y] = [u * mask.transform.scale[0], (1.0 - v) * mask.transform.scale[1]];
                            let uv = [cos * x - sin * y + mask.transform.offset[0],
                                1.0 - (sin * x + cos * y + mask.transform.offset[1])];
                            sample_mip(width_map, ColorInterpretation::Linear, uv, 0.0)
                        }).map_or(0.0, |rgba| rgba[usize::from(!mask.legacy_red)])
                    });
                    let camera = outline_vertex(&framing, point, corner_normal, outline.width, mask);
                    expanded |= camera != point;
                    // Back-facing hulls light with the surface-facing normal, as in the Toon surface pass.
                    hull.push(CameraVertex { camera, normal: shaded_normal, uv, weight: None, authored_normal: authored });
                }
                if draw_surface {
                    corners.push((*point, shaded_normal, uv, weight, authored));
                }
            }
            if expanded {
                let hull = clip_polygon(hull, |vertex| -framing.near - vertex.camera[2]);
                let hull = clip_polygon(hull, |vertex| vertex.camera[2] + framing.far);
                for corner in 1..hull.len().saturating_sub(1) {
                    outline_triangles.push(([hull[0], hull[corner], hull[corner + 1]], slot));
                }
            }
            if !draw_surface {
                continue;
            }
            let polygon: Vec<CameraVertex> = corners
                .iter()
                .map(|(point, corner_normal, uv, weight, authored)| CameraVertex {
                    camera: framing.camera_point(*point),
                    normal: *corner_normal,
                    uv: *uv,
                    weight: *weight,
                    authored_normal: *authored,
                })
                .collect();
            let polygon = clip_polygon(polygon, |vertex| -framing.near - vertex.camera[2]);
            let polygon = clip_polygon(polygon, |vertex| vertex.camera[2] + framing.far);
            for corner in 1..polygon.len().saturating_sub(1) {
                raster_triangle(
                    &mut render,
                    &framing,
                    polygon[0],
                    polygon[corner],
                    polygon[corner + 1],
                    object.id.0,
                    slot,
                    face.id.0,
                    &surfaces,
                    &maps,
                    false,
                );
            }
        }
    }
    // With real visibility already resolved, discard hidden hull fragments
    // immediately. This pass only writes the sparse decoration buffer.
    for ([a, b, c], slot) in outline_triangles {
        raster_triangle(&mut render, &framing, a, b, c, NO_OBJECT, slot, NO_FACE, &surfaces, &maps, true);
    }
    mark_outline(&mut render);
    Ok(render)
}

/// Renders one document and returns the requested passes as RGBA8 images.
pub fn review(document: &MeshDocument, camera: &Camera, width: u32, height: u32, options: &ReviewOptions) -> Result<Review, Error> {
    let weight_joint = if options.passes.contains(&Pass::Weights) { Some(options.weight_joint) } else { None };
    let render = render_document_with(document, camera, width, height, weight_joint)?;
    Ok(build_review(&render, document, options))
}

/// One evaluation result: the requested review images together with the
/// read-only authoritative frame the shading was derived from.
#[derive(Clone, Debug)]
pub struct Evaluated {
    /// Requested pass images, keyed by pass.
    pub review: Review,
    /// Read-only authoritative frame for the same single visibility pass.
    pub frame: Frame,
}

/// Runs one visibility evaluation and returns both the review and the
/// authoritative frame in the same pass.
///
/// Visibility, depth, ids, materials, faces, normals, uvs, tangents and the
/// transparent fragment order are resolved once; every pass and any product
/// styling reads that same frame instead of rasterising again. `style`
/// overrides are applied in this same evaluation: unset fields inherit the
/// source material's `doubleSided`, `alphaMode` and `cutoff`.
pub fn evaluate(
    document: &MeshDocument,
    camera: &Camera,
    width: u32,
    height: u32,
    options: &ReviewOptions,
    style: &StyleOverrides,
) -> Result<Evaluated, Error> {
    let weight_joint = if options.passes.contains(&Pass::Weights) { Some(options.weight_joint) } else { None };
    let mut cache = TextureCache::new();
    let render = evaluate_render(document, camera, width, height, weight_joint, style, &mut cache)?;
    let review = build_review(&render, document, options);
    let frame = Frame { inner: render };
    Ok(Evaluated { review, frame })
}

/// A viewport host that owns the resident texture cache across consecutive
/// evaluations. Maps decoded through this host are registered once; a later
/// frame reuses the resident bitmaps instead of decoding or uploading again.
///
/// The free functions keep a per-call fresh cache for backward compatibility;
/// use a [`ViewportSession`] when the same document is reviewed frame after
/// frame.
#[derive(Clone, Debug, Default)]
pub struct ViewportSession {
    cache: TextureCache,
}

impl ViewportSession {
    /// An empty session with no resident textures.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resident texture counters so far: decoded, uploaded and readback hits.
    #[must_use]
    pub fn texture_counters(&self) -> TextureCounters {
        self.cache.counters()
    }

    /// Rasterises one document, reusing the session's resident textures.
    pub fn render_document(
        &mut self,
        document: &MeshDocument,
        camera: &Camera,
        width: u32,
        height: u32,
    ) -> Result<Render, Error> {
        evaluate_render(document, camera, width, height, None, &StyleOverrides::inherited(), &mut self.cache)
    }

    /// Rasterises one document with a single weight joint, reusing the cache.
    pub fn render_document_with(
        &mut self,
        document: &MeshDocument,
        camera: &Camera,
        width: u32,
        height: u32,
        weight_joint: Option<u32>,
    ) -> Result<Render, Error> {
        evaluate_render(document, camera, width, height, weight_joint, &StyleOverrides::inherited(), &mut self.cache)
    }

    /// Builds the requested pass images, reusing the session's resident textures.
    pub fn review(
        &mut self,
        document: &MeshDocument,
        camera: &Camera,
        width: u32,
        height: u32,
        options: &ReviewOptions,
    ) -> Result<Review, Error> {
        let weight_joint = if options.passes.contains(&Pass::Weights) { Some(options.weight_joint) } else { None };
        let render = evaluate_render(document, camera, width, height, weight_joint, &StyleOverrides::inherited(), &mut self.cache)?;
        Ok(build_review(&render, document, options))
    }

    /// Runs one visibility evaluation and returns review plus authoritative frame.
    pub fn evaluate(
        &mut self,
        document: &MeshDocument,
        camera: &Camera,
        width: u32,
        height: u32,
        options: &ReviewOptions,
        style: &StyleOverrides,
    ) -> Result<Evaluated, Error> {
        let weight_joint = if options.passes.contains(&Pass::Weights) { Some(options.weight_joint) } else { None };
        let render = evaluate_render(document, camera, width, height, weight_joint, style, &mut self.cache)?;
        let review = build_review(&render, document, options);
        let frame = Frame { inner: render };
        Ok(Evaluated { review, frame })
    }
}

/// Builds the requested pass images from one already-evaluated render.
fn build_review(render: &Render, document: &MeshDocument, options: &ReviewOptions) -> Review {
    let mut images = BTreeMap::new();
    for pass in &options.passes {
        let image = match pass {
            Pass::Clay => render.clay(&options.shade),
            Pass::Checker => render.checker(&options.shade),
            Pass::Material => render.material(document, &options.shade),
            Pass::Toon => render.toon(document, &options.shade),
            Pass::LayeredSpecular => render.material(document, &options.shade),
            Pass::Bones => render.bones(options),
            Pass::Weights => render.weight_image(),
            Pass::Wire => render.wire(document, options),
            Pass::Normals => render.normal_image(),
            Pass::Depth => render.depth_image(options.depth_range),
            Pass::ObjectId => render.object_image(),
        };
        images.insert(*pass, image);
    }
    Review { width: render.width, height: render.height, covered: render.covered, images }
}

/// Read-only authoritative frame for one visibility evaluation.
///
/// Accessors index pixel-major: `y * width + x`. Every value comes from the
/// single visibility pass; passes and product styling never re-run the
/// rasteriser. Outline decoration is reported separately from the real
/// geometry coverage and never adds a surface, depth or id.
#[derive(Clone, Debug)]
pub struct Frame {
    inner: Render,
}

impl Frame {
    /// Frame width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.inner.width
    }

    /// Frame height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.inner.height
    }

    /// The camera this frame was taken with.
    #[must_use]
    pub fn camera(&self) -> &Camera {
        &self.inner.camera
    }

    /// Number of pixels real geometry reached.
    #[must_use]
    pub fn covered(&self) -> usize {
        self.inner.covered
    }

    /// Total pixel count (`width * height`).
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.depth_mm.len()
    }

    /// Whether the frame has no pixels.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Object id at a pixel; [`NO_OBJECT`] when nothing reached it.
    #[must_use]
    pub fn object_at(&self, index: usize) -> u32 {
        self.inner.object_ids[index]
    }

    /// Effective material slot at a pixel; [`NO_MATERIAL`] when nothing reached it.
    #[must_use]
    pub fn material_at(&self, index: usize) -> u16 {
        self.inner.materials[index]
    }

    /// Source face id at a pixel; [`NO_FACE`] when unknown.
    #[must_use]
    pub fn face_at(&self, index: usize) -> u32 {
        self.inner.face_ids[index]
    }

    /// Depth along the view axis in millimetres; infinite where nothing landed.
    #[must_use]
    pub fn depth_at(&self, index: usize) -> f32 {
        self.inner.depth_mm[index]
    }

    /// World-space shading normal at a pixel.
    #[must_use]
    pub fn normal_at(&self, index: usize) -> Vec3 {
        self.inner.normals[index]
    }

    /// Interpolated uv at a pixel, when the face carried one.
    #[must_use]
    pub fn uv_at(&self, index: usize) -> Option<[f32; 2]> {
        self.inner.uv_covered[index].then_some(self.inner.uvs[index])
    }

    /// Tangent in world space at a pixel, derived from the uv gradient.
    #[must_use]
    pub fn tangent_at(&self, index: usize) -> Vec3 {
        self.inner.tangents[index]
    }

    /// Tangent handedness sign at a pixel: `+1`, `-1`, or `0` degenerate.
    #[must_use]
    pub fn tangent_sign_at(&self, index: usize) -> f32 {
        self.inner.tangent_signs[index]
    }

    /// World-space position of the surface recorded at a pixel; `None` where
    /// nothing reached the pixel.
    ///
    /// Recovered from the pixel centre and the depth this frame recorded, so
    /// it is exactly the point the visibility pass sampled.
    #[must_use]
    pub fn position_at(&self, index: usize) -> Option<Vec3> {
        if !self.covered_at(index) {
            return None;
        }
        let width = self.inner.width as usize;
        let framing = self.inner.camera.framing(self.inner.width, self.inner.height).ok()?;
        let pixel = [(index % width) as f32 + 0.5, (index / width) as f32 + 0.5];
        Some(framing.world_point_at(pixel, self.inner.depth_mm[index]))
    }

    /// Unit direction from the recorded surface toward the eye at a pixel.
    ///
    /// A pinhole frame gives every pixel its own view direction; a parallel
    /// frame gives one direction for the whole frame.
    #[must_use]
    pub fn view_direction_at(&self, index: usize) -> Option<Vec3> {
        let position = self.position_at(index)?;
        Some(self.inner.camera.view_vector(position))
    }

    /// Unit half vector between `light` and the per-pixel view direction.
    #[must_use]
    pub fn half_vector_at(&self, index: usize, light: Vec3) -> Option<Vec3> {
        let position = self.position_at(index)?;
        Some(self.inner.camera.half_vector(position, light))
    }

    /// Provenance of the winning fragment's normal at a pixel.
    #[must_use]
    pub fn normal_source_at(&self, index: usize) -> NormalSource {
        self.inner.normal_sources[index]
    }

    /// Contributing transparent fragments at a pixel, ordered far to near for
    /// the compositor. A BLEND fragment whose sampled alpha is `<= 0`
    /// contributes no visibility: it is neither the pixel surface nor listed
    /// here, and the nearest valid layer behind keeps the frame record.
    #[must_use]
    pub fn blend_fragments_at(&self, index: usize) -> Vec<FragmentRecord> {
        let mut layers = self.inner.material_blends[index].clone();
        layers.sort_by(|a, b| b.depth.partial_cmp(&a.depth).unwrap_or(std::cmp::Ordering::Equal));
        layers
            .into_iter()
            .map(|fragment| FragmentRecord {
                depth: fragment.depth,
                object: fragment.object,
                material: fragment.material,
                face: fragment.face,
                normal: fragment.normal,
                uv: fragment.uv,
                tangent: fragment.tangent,
                tangent_sign: fragment.tangent_sign,
                alpha: fragment.alpha,
                normal_source: fragment.normal_source,
            })
            .collect()
    }

    /// Whether real geometry reached the pixel.
    #[must_use]
    pub fn covered_at(&self, index: usize) -> bool {
        self.inner.object_ids[index] != NO_OBJECT
    }

    /// Whether an outline decoration sits on the pixel.
    ///
    /// Outline pixels are always a subset of [`Frame::covered_at`]; the outline
    /// never writes a separate surface, depth or id.
    #[must_use]
    pub fn outline_at(&self, index: usize) -> bool {
        self.inner.outline_mask[index]
    }

    /// Per-slot, per-channel texture evaluation records.
    #[must_use]
    pub fn texture_diagnostics(&self) -> &[TextureDiagnostic] {
        &self.inner.texture_diagnostics
    }

    /// Resolved effective surface contract for one slot, when it exists.
    #[must_use]
    pub fn surface_binding(&self, slot: u16) -> Option<SurfaceBinding> {
        self.inner.surface_bindings.get(slot as usize).copied()
    }

    /// Named face groups aggregated from the evaluated meshes, by face id.
    #[must_use]
    pub fn face_groups(&self) -> &BTreeMap<String, Vec<u32>> {
        &self.inner.face_groups
    }

    /// The nearest and farthest covered depth, when anything was drawn.
    #[must_use]
    pub fn depth_range(&self) -> Option<[f32; 2]> {
        self.inner.depth_range()
    }
}

/// Marks outline-decorated pixels from the object-id adjacency.
///
/// The outline only annotates pixels real geometry already reached; it does not
/// touch the depth, id, material or face arrays, so the real-geometry coverage
/// stays clean.
fn mark_outline(render: &mut Render) {
    let width = render.width as usize;
    for y in 0..render.height as usize {
        for x in 0..width {
            let index = y * width + x;
            let id = render.object_ids[index];
            if id == NO_OBJECT {
                continue;
            }
            let edge = (x > 0 && render.object_ids[index - 1] != id) || (y > 0 && render.object_ids[index - width] != id);
            render.outline_mask[index] = edge;
        }
    }
}

/// Expands evaluated positions before clipping. Screen width acts in the
/// camera XY plane, preserving clip Z/W and scaling with frame height.
fn outline_vertex(framing: &Framing, point: Vec3, normal: Vec3, width: media_mesh::MtoonOutlineWidth, mask: f32) -> Vec3 {
    use media_mesh::MtoonOutlineWidth as Width;
    let normal = framing.view.apply_vector(normal);
    if let Width::World { millimetres } = width {
        let displaced = add3(point, scale3(normal, millimetres * mask));
        return if displaced.into_iter().all(f32::is_finite) { displaced } else { point };
    }
    let depth = (-point[2]).max(0.0);
    let legacy = matches!(width, Width::LegacyScreen { .. });
    let max_distance = match width {
        Width::LegacyScreen { max_distance_mm, .. } => max_distance_mm,
        _ => f32::INFINITY,
    };
    let span = match framing.projection {
        Projection::Orthographic { vertical_size } => vertical_size * (max_distance / 1000.0).min(1.0),
        Projection::Perspective { vertical_fov_degrees } => 2.0 * depth.min(max_distance) * (vertical_fov_degrees.to_radians() * 0.5).tan(),
    };
    let axial = normal[2].abs().min(1.0);
    let falloff = if legacy { 1.0 - axial } else { 1.0 - axial * axial };
    let lateral = normalize3([normal[0], normal[1], 0.0]).unwrap_or([0.0; 3]);
    let displaced = add3(point, scale3(lateral, span * (width.amount() * mask) * falloff));
    if displaced.into_iter().all(f32::is_finite) { displaced } else { point }
}

/// One polygon corner in camera space, carrying the face normal and the uv it
/// was authored with.
#[derive(Clone, Copy, Debug)]
struct CameraVertex {
    camera: Vec3,
    normal: Vec3,
    uv: Option<[f32; 2]>,
    /// Weight of one joint at this corner; `None` when the corner is unbound.
    weight: Option<f32>,
    /// Whether the corner normal came from an authored corner normal.
    authored_normal: bool,
}

fn camera_vertex(framing: &Framing, world: Vec3) -> CameraVertex {
    CameraVertex { camera: framing.camera_point(world), normal: [0.0; 3], uv: None, weight: None, authored_normal: false }
}

/// Newell normal of a loop; a degenerate loop falls back to +Z.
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

/// Keeps the part of a polygon where `distance` is non-negative.
fn clip_polygon<F>(polygon: Vec<CameraVertex>, distance: F) -> Vec<CameraVertex>
where
    F: Fn(&CameraVertex) -> f32,
{
    let mut out = Vec::with_capacity(polygon.len() + 1);
    for index in 0..polygon.len() {
        let current = polygon[index];
        let next = polygon[(index + 1) % polygon.len()];
        let (dc, dn) = (distance(&current), distance(&next));
        if dc >= 0.0 {
            out.push(current);
        }
        if (dc >= 0.0) != (dn >= 0.0) {
            let span = dc - dn;
            let t = if span.abs() <= f32::EPSILON { 0.0 } else { (dc / span).clamp(0.0, 1.0) };
            let uv = match (current.uv, next.uv) {
                (Some(from), Some(to)) => Some([from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t]),
                _ => None,
            };
            let weight = match (current.weight, next.weight) {
                (Some(from), Some(to)) => Some(from + (to - from) * t),
                _ => None,
            };
            out.push(CameraVertex { camera: lerp3(current.camera, next.camera, t), normal: current.normal, uv, weight, authored_normal: current.authored_normal });
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn raster_triangle(
    render: &mut Render,
    framing: &Framing,
    a: CameraVertex,
    b: CameraVertex,
    c: CameraVertex,
    object: u32,
    material: u16,
    face: u32,
    surfaces: &[EffectiveSurface],
    maps: &[SlotMaps],
    source_outline: bool,
) {
    let pa = framing.project_camera(a.camera);
    let pb = framing.project_camera(b.camera);
    let pc = framing.project_camera(c.camera);
    let area = (pb.screen[0] - pa.screen[0]) * (pc.screen[1] - pa.screen[1]) - (pb.screen[1] - pa.screen[1]) * (pc.screen[0] - pa.screen[0]);
    // Screen Y points down; front faces have negative area.
    if area.abs() < 1e-6 || (source_outline && area < 0.0) {
        return;
    }
    let inverse_area = 1.0 / area;
    let min_x = pa.screen[0].min(pb.screen[0]).min(pc.screen[0]).floor().max(0.0) as i64;
    let max_x = pa.screen[0].max(pb.screen[0]).max(pc.screen[0]).ceil().min(render.width as f32) as i64;
    let min_y = pa.screen[1].min(pb.screen[1]).min(pc.screen[1]).floor().max(0.0) as i64;
    let max_y = pa.screen[1].max(pb.screen[1]).max(pc.screen[1]).ceil().min(render.height as f32) as i64;
    let width = render.width as usize;
    // 每个角点携带自己的平滑法线，按透视校正权重插值后再归一化；多边形整体
    // 已按相机方向翻转，这里不再按三角形各自翻转。
    // One tangent per triangle, from the uv gradient: the surface is flat over a
    // triangle, so the direction along increasing `u` is constant there.
    let (tangent, tangent_sign) = match (a.uv, b.uv, c.uv) {
        (Some(ua), Some(ub), Some(uc)) => {
            let edge1 = sub3(b.camera, a.camera);
            let edge2 = sub3(c.camera, a.camera);
            let d1 = [ub[0] - ua[0], ub[1] - ua[1]];
            let d2 = [uc[0] - ua[0], uc[1] - ua[1]];
            let determinant = d1[0] * d2[1] - d2[0] * d1[1];
            if determinant.abs() > 1e-9 {
                // The gradient is built in camera space because that is where
                // the clipped corners live; shading happens in world space, so
                // the direction is turned back by the inverse camera basis.
                let camera_tangent = scale3(sub3(scale3(edge1, d2[1]), scale3(edge2, d1[1])), 1.0 / determinant);
                let world_tangent =
                    framing.view().inverse().map_or(camera_tangent, |inverse| inverse.apply_vector(camera_tangent));
                (world_tangent, determinant.signum())
            }
            else {
                ([0.0, 0.0, 0.0], 0.0)
            }
        }
        _ => ([0.0, 0.0, 0.0], 0.0),
    };
    // Screen-space UV derivative (worst axis, per pixel): how much uv changes
    // over one output pixel, used to pick the mip level that matches the
    // minification footprint.
    let uv_derivative = match (a.uv, b.uv, c.uv) {
        (Some(ua), Some(ub), Some(uc)) => {
            let dx1 = pb.screen[0] - pa.screen[0];
            let dy1 = pb.screen[1] - pa.screen[1];
            let dx2 = pc.screen[0] - pa.screen[0];
            let dy2 = pc.screen[1] - pa.screen[1];
            let det = dx1 * dy2 - dx2 * dy1;
            if det.abs() > 1e-6 {
                let du1 = ub[0] - ua[0];
                let du2 = uc[0] - ua[0];
                let dv1 = ub[1] - ua[1];
                let dv2 = uc[1] - ua[1];
                let ux = (du1 * dy2 - du2 * dy1) / det;
                let uy = (dx1 * du2 - dx2 * du1) / det;
                let vx = (dv1 * dy2 - dv2 * dy1) / det;
                let vy = (dx1 * dv2 - dx2 * dv1) / det;
                ux.abs().max(uy.abs()).max(vx.abs()).max(vy.abs())
            }
            else {
                0.0
            }
        }
        _ => 0.0,
    };
    let authored = a.authored_normal && b.authored_normal && c.authored_normal;
    let surface = surfaces.get(material as usize).copied().unwrap_or(EffectiveSurface {
        binding: SurfaceBinding {
            alpha_mode: MaterialAlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            mode_source: ValueSource::Inherited,
            cutoff_source: ValueSource::Inherited,
            side_source: ValueSource::Inherited,
        },
        color: [0.5, 0.5, 0.5, 1.0],
    });
    for y in min_y..max_y {
        for x in min_x..max_x {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let w0 = ((pb.screen[0] - px) * (pc.screen[1] - py) - (pb.screen[1] - py) * (pc.screen[0] - px)) * inverse_area;
            let w1 = ((pc.screen[0] - px) * (pa.screen[1] - py) - (pc.screen[1] - py) * (pa.screen[0] - px)) * inverse_area;
            let w2 = 1.0 - w0 - w1;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let denominator = w0 * pa.inverse_w + w1 * pb.inverse_w + w2 * pc.inverse_w;
            if denominator <= 0.0 {
                continue;
            }
            let depth = (w0 * pa.depth * pa.inverse_w + w1 * pb.depth * pb.inverse_w + w2 * pc.depth * pc.inverse_w) / denominator;
            let index = y as usize * width + x as usize;
            if source_outline && depth + 1e-4 >= render.material_opaque_depth[index] {
                continue;
            }
            let interpolated = [
                (w0 * a.normal[0] * pa.inverse_w + w1 * b.normal[0] * pb.inverse_w + w2 * c.normal[0] * pc.inverse_w) / denominator,
                (w0 * a.normal[1] * pa.inverse_w + w1 * b.normal[1] * pb.inverse_w + w2 * c.normal[1] * pc.inverse_w) / denominator,
                (w0 * a.normal[2] * pa.inverse_w + w1 * b.normal[2] * pb.inverse_w + w2 * c.normal[2] * pc.inverse_w) / denominator,
            ];
            let normal_value = normalize3(interpolated).unwrap_or(a.normal);
            let uv_value = if let (Some(ua), Some(ub), Some(uc)) = (a.uv, b.uv, c.uv) {
                let u = (w0 * ua[0] * pa.inverse_w + w1 * ub[0] * pb.inverse_w + w2 * uc[0] * pc.inverse_w) / denominator;
                let v = (w0 * ua[1] * pa.inverse_w + w1 * ub[1] * pb.inverse_w + w2 * uc[1] * pc.inverse_w) / denominator;
                Some([u, v])
            }
            else {
                None
            };
            let mut alpha = surface.color[3];
            if let Some(uv) = uv_value
                && let Some(base) = maps.get(material as usize).and_then(|slot| slot.base.as_ref())
                && let Some(texel) = sample_mip(Some(base), ColorInterpretation::Srgb, uv, uv_derivative)
            {
                alpha *= texel[3].clamp(0.0, 1.0);
            }
            if surface.alpha_mode() == MaterialAlphaMode::Mask && alpha < surface.alpha_cutoff() {
                continue;
            }
            // A fully transparent blend contributes nothing to visibility: it
            // neither takes the pixel surface nor occupies a blend layer, so the
            // nearest valid layer behind (or the opaque fragment behind) keeps
            // the frame record. The product side must not re-derive this
            // visibility itself.
            if surface.alpha_mode() == MaterialAlphaMode::Blend && alpha <= 0.0 {
                continue;
            }
            let normal_source = if authored { NormalSource::AuthoredCorner } else { NormalSource::GeometryFallback };
            let fragment = MaterialFragment {
                depth,
                object,
                material,
                face,
                normal: normal_value,
                uv: uv_value,
                uv_derivative,
                tangent,
                tangent_sign,
                alpha,
                normal_source,
            };
            if source_outline {
                let alpha = if surface.alpha_mode() == MaterialAlphaMode::Blend { alpha } else { 1.0 };
                let outlines = render.mtoon_outlines.entry(index).or_default();
                if outlines.iter().any(|outline| outline.alpha >= 1.0 && outline.depth <= depth) {
                    continue;
                }
                if alpha >= 1.0 {
                    outlines.retain(|outline| outline.depth < depth);
                }
                outlines.push(MaterialFragment { alpha, ..fragment });
                continue;
            }
            match surface.alpha_mode() {
                MaterialAlphaMode::Blend => {
                    if depth < render.material_opaque_depth[index] {
                        render.material_blends[index].push(fragment);
                    }
                }
                _ => {
                    if depth < render.material_opaque_depth[index] {
                        render.material_opaque_depth[index] = depth;
                        render.material_opaque[index] = Some(fragment);
                        render.material_blends[index].retain(|entry| entry.depth < depth);
                    }
                }
            }
            if depth >= render.depth_mm[index] {
                continue;
            }
            if render.depth_mm[index].is_infinite() {
                render.covered += 1;
            }
            render.depth_mm[index] = depth;
            render.object_ids[index] = object;
            render.materials[index] = material;
            render.normals[index] = normal_value;
            render.tangents[index] = tangent;
            render.face_ids[index] = face;
            render.tangent_signs[index] = tangent_sign;
            render.normal_sources[index] = normal_source;
            if let Some(uv) = uv_value {
                render.uvs[index] = uv;
                render.uv_covered[index] = true;
            }
            else {
                render.uv_covered[index] = false;
            }
            if let (Some(wa), Some(wb), Some(wc)) = (a.weight, b.weight, c.weight) {
                let weight = (w0 * wa * pa.inverse_w + w1 * wb * pb.inverse_w + w2 * wc * pc.inverse_w) / denominator;
                render.weights[index] = weight.clamp(0.0, 1.0);
                render.weight_covered[index] = true;
            }
            else {
                render.weight_covered[index] = false;
            }
        }
    }
}

/// Clips a segment against the near and far planes; `None` when it is fully out.
fn clip_segment(framing: &Framing, from: CameraVertex, to: CameraVertex) -> Option<(CameraVertex, CameraVertex)> {
    let mut segment = [from, to];
    if !clip_side(&mut segment, |vertex| -framing.near - vertex.camera[2]) {
        return None;
    }
    if !clip_side(&mut segment, |vertex| vertex.camera[2] + framing.far) {
        return None;
    }
    Some((segment[0], segment[1]))
}

/// Keeps the part of a segment where `distance` is non-negative.
fn clip_side(segment: &mut [CameraVertex; 2], distance: impl Fn(&CameraVertex) -> f32) -> bool {
    let (d0, d1) = (distance(&segment[0]), distance(&segment[1]));
    if d0 < 0.0 && d1 < 0.0 {
        return false;
    }
    if d0 >= 0.0 && d1 >= 0.0 {
        return true;
    }
    let span = d0 - d1;
    let t = if span.abs() <= f32::EPSILON { 0.0 } else { (d0 / span).clamp(0.0, 1.0) };
    let uv = match (segment[0].uv, segment[1].uv) {
        (Some(from), Some(to)) => Some([from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t]),
        _ => None,
    };
    let cut = CameraVertex { camera: lerp3(segment[0].camera, segment[1].camera, t), normal: [0.0; 3], uv, weight: None, authored_normal: false };
    if d0 < 0.0 {
        segment[0] = cut
    }
    else {
        segment[1] = cut
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn draw_segment(
    image: &mut [u8],
    render: &Render,
    framing: &Framing,
    from: CameraVertex,
    to: CameraVertex,
    color: [u8; 3],
    thickness: i64,
    tolerance: f32,
    depth_tested: bool,
) {
    let start = framing.project_camera(from.camera);
    let end = framing.project_camera(to.camera);
    let steps = (end.screen[0] - start.screen[0]).abs().max((end.screen[1] - start.screen[1]).abs()).ceil() as i64;
    let steps = steps.max(1);
    let half = thickness / 2;
    let width = render.width as i64;
    let height = render.height as i64;
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        let x = start.screen[0] + (end.screen[0] - start.screen[0]) * t;
        let y = start.screen[1] + (end.screen[1] - start.screen[1]) * t;
        let inverse_w = start.inverse_w + (end.inverse_w - start.inverse_w) * t;
        if inverse_w <= 0.0 {
            continue;
        }
        let depth = (start.depth * start.inverse_w + (end.depth * end.inverse_w - start.depth * start.inverse_w) * t) / inverse_w;
        for oy in 0..thickness {
            for ox in 0..thickness {
                let px = x.floor() as i64 + ox - half;
                let py = y.floor() as i64 + oy - half;
                if px < 0 || py < 0 || px >= width || py >= height {
                    continue;
                }
                let index = py as usize * width as usize + px as usize;
                if depth_tested && depth > render.depth_mm[index] + tolerance {
                    continue;
                }
                let offset = index * 4;
                image[offset] = color[0];
                image[offset + 1] = color[1];
                image[offset + 2] = color[2];
                image[offset + 3] = 255;
            }
        }
    }
}

/// A stable colour for one object id: high bits keep it away from pure black.
fn id_color(id: u32) -> [u8; 3] {
    let mut hash = id.wrapping_mul(2_654_435_761);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(0x5bd1_e995);
    hash ^= hash >> 15;
    [(hash & 0xff) as u8 | 0x40, ((hash >> 8) & 0xff) as u8 | 0x40, ((hash >> 16) & 0xff) as u8 | 0x40]
}

fn channel(value: u8, intensity: f32) -> u8 {
    (f32::from(value) * intensity).clamp(0.0, 255.0).round() as u8
}

fn srgb_byte_to_linear(byte: u8) -> f32 {
    let value = f32::from(byte) / 255.0;
    if value <= 0.040_45 {
        value / 12.92
    }
    else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_byte(value: f32) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let srgb = if value <= 0.003_130_8 { 12.92 * value } else { 1.055 * value.powf(1.0 / 2.4) - 0.055 };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa` to linear RGBA; alpha stays linear.
/// Resolves one slot's effective surface contract, applying `style` overrides
/// on top of the authored source values.
fn bind_surface(slot: &media_mesh::MaterialSlot, style: &StyleOverrides) -> EffectiveSurface {
    let mode_source = if style.alpha_mode.is_some() { ValueSource::Overridden } else { ValueSource::Inherited };
    let cutoff_source = if style.alpha_cutoff.is_some() { ValueSource::Overridden } else { ValueSource::Inherited };
    let side_source = if style.double_sided.is_some() { ValueSource::Overridden } else { ValueSource::Inherited };
    let binding = SurfaceBinding {
        alpha_mode: style.alpha_mode.unwrap_or(slot.alpha_mode),
        alpha_cutoff: style.alpha_cutoff.unwrap_or(slot.alpha_cutoff).clamp(0.0, 1.0),
        double_sided: style.double_sided.unwrap_or(slot.double_sided),
        mode_source,
        cutoff_source,
        side_source,
    };
    EffectiveSurface {
        binding,
        color: slot.linear_base_color(),
    }
}

/// Pixel budget one review pass may spend on a single embedded texture.
///
/// A preview is not a batch job, so a map whose header claims more than this
/// is left undecoded and the slot colour shows instead.
const TEXTURE_LIMITS: media_image::DecodeLimits = media_image::DecodeLimits::pixel_budget(1 << 24);

/// Repeat wrap sampler in the recorded colour interpretation and straight
/// alpha. The atlas's `v` axis points up while an image's first row is its top,
/// so the row is flipped here exactly once, by the same convention the glTF
/// writer flips on the way out.
fn sampler_for(interpretation: ColorInterpretation) -> Sampler {
    Sampler { wrap_u: WrapMode::Repeat, wrap_v: WrapMode::Repeat, interpretation, alpha: AlphaEncoding::NonPremultiplied }
}

/// Samples a mip pyramid at `uv`, choosing the level from the worst-axis UV
/// footprint one output pixel covers. `derivative` is the normalized UV change
/// per screen pixel; it is scaled by the level-0 map size to texel space.
fn sample_mip(
    mips: Option<&MipSet>,
    interpretation: ColorInterpretation,
    uv: [f32; 2],
    derivative: f32,
) -> Option<[f32; 4]> {
    let mips = mips?;
    let sampler = sampler_for(interpretation);
    let (width, height) = mips.level0_size();
    let footprint = derivative.max(0.0) * (width.max(height) as f32);
    Some(mips.sample(&sampler, [uv[0], 1.0 - uv[1]], footprint))
}

/// One texel of a data map at an atlas uv, as `0..=1` linear components.
fn sample_map_linear(mips: Option<&MipSet>, uv: [f32; 2], derivative: f32) -> Option<[f32; 3]> {
    let texel = sample_mip(mips, ColorInterpretation::Linear, uv, derivative)?;
    Some([texel[0], texel[1], texel[2]])
}

/// Base-colour texel: sRGB bytes decoded to linear RGB before the interpolation,
/// alpha kept linear.
fn sample_map_base_linear(mips: Option<&MipSet>, uv: [f32; 2], derivative: f32) -> Option<[f32; 4]> {
    sample_mip(mips, ColorInterpretation::Srgb, uv, derivative)
}

fn sample_toon_layer(mips: &MipSet, uv_top_left: [f32; 2]) -> [f32; 4] {
    let sampler = Sampler {
        wrap_u: WrapMode::ClampToEdge,
        wrap_v: WrapMode::ClampToEdge,
        interpretation: ColorInterpretation::Srgb,
        alpha: AlphaEncoding::NonPremultiplied,
    };
    mips.sample(&sampler, uv_top_left, 0.0)
}

/// Shared base surface resolution: the slot's linear factor times the base
/// map, decoded from sRGB to linear before the multiply.
///
/// Both the material pass and the fixed checkable Toon pass read their base
/// colour through this one resolver, so the two cannot disagree about what the
/// authored surface says. A missing or undecodable map leaves the slot factor
/// as-is; the outcome is recorded in [`TextureDiagnostic`] rather than painted
/// white or crashing.
fn resolve_base(fragment: &MaterialFragment, surfaces: &[EffectiveSurface], maps: &[SlotMaps]) -> ([f32; 3], f32) {
    let surface = surfaces.get(fragment.material as usize).copied().unwrap_or(EffectiveSurface {
        binding: SurfaceBinding {
            alpha_mode: MaterialAlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            mode_source: ValueSource::Inherited,
            cutoff_source: ValueSource::Inherited,
            side_source: ValueSource::Inherited,
        },
        color: [0.5, 0.5, 0.5, 1.0],
    });
    let slot = maps.get(fragment.material as usize);
    let mut base = [surface.color[0], surface.color[1], surface.color[2]];
    let mut alpha = surface.color[3];
    if let (Some(uv), Some(map)) = (fragment.uv, slot.and_then(|slot| slot.base.as_ref()))
        && let Some(texel) = sample_map_base_linear(Some(map), uv, fragment.uv_derivative)
    {
        for axis in 0..3 {
            base[axis] *= texel[axis];
        }
        alpha *= texel[3];
    }
    (base, alpha)
}

fn shade_mtoon(fragment: &MaterialFragment, maps: &MtoonMaps, base: [f32; 3], ndotl: f32) -> [f32; 3] {
    let inputs = maps.inputs;
    let shift = fragment.uv.and_then(|uv| sample_map_linear(maps.shift.as_ref(), uv, fragment.uv_derivative))
        .map_or(0.0, |texel| texel[0]);
    let x = ndotl + inputs.shift + shift * inputs.shift_scale;
    let feather = 1.0 - inputs.toony;
    let lit = if feather == 0.0 { if x >= 0.0 { 1.0 } else { 0.0 } } else { ((x + feather) / (2.0 * feather)).clamp(0.0, 1.0) };
    let shade = fragment.uv.and_then(|uv| sample_map_base_linear(maps.shade.as_ref(), uv, fragment.uv_derivative))
        .unwrap_or([1.0; 4]);
    std::array::from_fn(|axis| inputs.shade_color[axis] * shade[axis] * (1.0 - lit) + base[axis] * lit)
}

/// Camera-space direction from the fragment to the eye (parallel for an orthographic camera).
fn mtoon_view_ray(projection: Projection, width: u32, height: u32, index: usize) -> Vec3 {
    let Projection::Perspective { vertical_fov_degrees } = projection else { return [0.0, 0.0, 1.0] };
    let w = width as usize;
    let x = (index % w) as f32 + 0.5;
    let y = (index / w) as f32 + 0.5;
    let k = (vertical_fov_degrees.to_radians() * 0.5).tan();
    normalize3([(width as f32 - 2.0 * x) * k / height as f32, (2.0 * y / height as f32 - 1.0) * k, 1.0])
        .unwrap_or([0.0, 0.0, 1.0])
}

fn shade_mtoon_rim(fragment: &MaterialFragment, maps: &MtoonMaps, rim: media_mesh::MtoonRim, normal: Vec3, view: Vec3) -> [f32; 3] {
    let edge = (1.0 - dot3(normal, view) + rim.lift).clamp(0.0, 1.0).powf(rim.power.max(1e-5));
    let matcap = rim.matcap.zip(maps.matcap.as_ref()).map_or([0.0; 3], |(map, texture)| {
        let right = normalize3([view[2], 0.0, -view[0]]).unwrap_or([1.0, 0.0, 0.0]);
        let up = cross3(view, right);
        let [u, v] = [0.5 + 0.495 * dot3(right, normal), 0.5 - 0.495 * dot3(up, normal)];
        let (sin, cos) = map.rotation.sin_cos();
        let [x, y] = [u * map.transform.scale[0], v * map.transform.scale[1]];
        let uv = [cos * x - sin * y + map.transform.offset[0], sin * x + cos * y + map.transform.offset[1]];
        let pixel = sample_toon_layer(texture, uv);
        std::array::from_fn(|i| pixel[i] * map.factor[i])
    });
    let mask = fragment.uv.and_then(|uv| sample_map_base_linear(maps.rim_mask.as_ref(), uv, fragment.uv_derivative))
        .unwrap_or([1.0; 4]);
    // The CPU Toon pass uses a unit white directional light, so the spec's
    // mix between white and incident light is white for every lighting_mix.
    std::array::from_fn(|i| (matcap[i] + rim.color[i] * edge) * mask[i])
}

fn surface_normal(fragment: &MaterialFragment, map: Option<&MipSet>, normal_scale: f32, camera_basis: Option<Affine3>) -> Vec3 {
    let mut normal = fragment.normal;
    if let Some(texel) = fragment.uv.and_then(|uv| sample_map_linear(map, uv, fragment.uv_derivative)) {
        let tangent = camera_basis.map_or(fragment.tangent, |basis| add3(add3(scale3(basis.m.x, fragment.tangent[0]), scale3(basis.m.y, fragment.tangent[1])), scale3(basis.m.z, fragment.tangent[2])));
        if length3(tangent) > 1e-6
            && let Some(along_u) = normalize3(sub3(tangent, scale3(normal, dot3(normal, tangent))))
        {
            let along_v = cross3(normal, along_u);
            let tilted = add3(
                add3(scale3(along_u, (texel[0] * 2.0 - 1.0) * normal_scale), scale3(along_v, (texel[1] * 2.0 - 1.0) * normal_scale)),
                scale3(normal, texel[2] * 2.0 - 1.0),
            );
            normal = normalize3(tilted).unwrap_or(normal);
        }
    }
    normal
}

#[allow(clippy::too_many_arguments)]
fn shade_material_fragment(
    fragment: &MaterialFragment,
    surfaces: &[EffectiveSurface],
    maps: &[SlotMaps],
    camera: Camera,
    light: Vec3,
    ambient: f32,
    half: Vec3,
) -> ([f32; 3], f32) {
    let slot = maps.get(fragment.material as usize);
    let (base, alpha) = resolve_base(fragment, surfaces, maps);
    let normal_scale = slot.and_then(|slot| slot.normal_scale).unwrap_or(1.0);
    let normal = surface_normal(fragment, slot.and_then(|slot| slot.normal.as_ref()), normal_scale, camera.basis());
    let facing = dot3(normal, light).max(0.0);
    let intensity = ambient + (1.0 - ambient) * facing;
    let mut rgb = [base[0] * intensity, base[1] * intensity, base[2] * intensity];
    let scalar_factors_set = slot.is_some_and(|slot| slot.metallic_factor.is_some() || slot.roughness_factor.is_some());
    let mr_sample = match (fragment.uv, slot.and_then(|slot| slot.metallic_roughness.as_ref())) {
        (Some(uv), Some(map)) => sample_map_linear(Some(map), uv, fragment.uv_derivative),
        _ => None,
    };
    if mr_sample.is_some() || scalar_factors_set {
        let texel = mr_sample.unwrap_or([1.0; 3]);
        let default_metallic = if mr_sample.is_some() { 1.0 } else { 0.0 };
        let roughness = (texel[1] * slot.and_then(|slot| slot.roughness_factor).unwrap_or(1.0)).clamp(0.04, 1.0);
        let metallic = (texel[2] * slot.and_then(|slot| slot.metallic_factor).unwrap_or(default_metallic)).clamp(0.0, 1.0);
        let shininess = (2.0 / roughness.powi(4) - 2.0).clamp(1.0, 2048.0);
        let specular = dot3(normal, half).max(0.0).powf(shininess);
        for axis in 0..3 {
            let albedo = rgb[axis] * (1.0 - metallic * 0.85);
            let tint = base[axis] * metallic + 0.04 * (1.0 - metallic);
            rgb[axis] = albedo + specular * tint;
        }
    }
    if let Some(layer) = slot.and_then(|slot| slot.emission.as_ref()).filter(|layer| layer.mode == media_mesh::EmissionMode::GltfAdd) {
        apply_emission(&mut rgb, base, fragment, layer);
    }
    (rgb, alpha)
}

fn apply_emission(rgb: &mut [f32; 3], base: [f32; 3], fragment: &MaterialFragment, layer: &EmissionMaps) {
    use media_mesh::EmissionMode;
    let sample = |map: &Option<MipSet>| match map {
        None => [1.0; 4],
        Some(map) => fragment.uv.and_then(|uv| sample_map_base_linear(Some(map), uv, fragment.uv_derivative)).unwrap_or([0.0; 4]),
    };
    let texel = sample(&layer.texture);
    let mask = sample(&layer.mask);
    for axis in 0..3 {
        let alpha = if layer.mode == EmissionMode::GltfAdd { 1.0 } else { texel[3] };
        let emission = texel[axis] * alpha * mask[axis] * mask[3] * layer.color[axis] * layer.strength;
        rgb[axis] = match layer.mode {
            EmissionMode::Add | EmissionMode::GltfAdd => rgb[axis] + emission,
            EmissionMode::Replace => emission,
            EmissionMode::Multiply => rgb[axis] * emission,
            EmissionMode::Relight => rgb[axis] * (1.0 - emission).max(0.0) + base[axis] * emission,
            EmissionMode::Subtract => (rgb[axis] - emission).max(0.0),
        };
    }
}

/// Decoded maps of one material slot.
/// Each map carries its own mip pyramid so minification can pick a coarse level.
#[derive(Clone, Debug, Default)]
struct SlotMaps {
    base: Option<MipSet>,
    normal: Option<MipSet>,
    metallic_roughness: Option<MipSet>,
    metallic_factor: Option<f32>,
    roughness_factor: Option<f32>,
    normal_scale: Option<f32>,
    toon_ramp: Option<MipSet>,
    sphere: Option<(MipSet, media_mesh::SphereBlend)>,
    emission: Option<EmissionMaps>,
    mtoon: Option<MtoonMaps>,
}

#[derive(Clone, Debug)]
struct MtoonMaps {
    inputs: media_mesh::MtoonShading,
    shade: Option<MipSet>,
    shift: Option<MipSet>,
    matcap: Option<MipSet>,
    rim_mask: Option<MipSet>,
    outline_mask: Option<MipSet>,
}

#[derive(Clone, Debug)]
struct EmissionMaps {
    texture: Option<MipSet>,
    mask: Option<MipSet>,
    color: [f32; 3],
    strength: f32,
    mode: media_mesh::EmissionMode,
}

/// Resolves every declared channel of every slot and records a per-channel
/// diagnostic, so a missing or undecodable map is visible instead of silent.
///
/// The supplied [`TextureCache`] is owned by the caller's session: the same
/// bytes registered under the same colour interpretation are decoded once and
/// handed back on later channels and later frames instead of decoded again.
fn slot_maps(document: &MeshDocument, cache: &mut TextureCache) -> (Vec<SlotMaps>, Vec<TextureDiagnostic>) {
    let mut maps = Vec::with_capacity(document.materials().len());
    let mut diagnostics = Vec::new();
    for (slot_index, slot_def) in document.materials().iter().enumerate() {
        let slot = slot_index as u16;
        let (base, base_status) = decode_map(document, slot_def.texture, cache, TextureUsage::Base);
        let (normal, normal_status) = decode_map(document, slot_def.normal_texture, cache, TextureUsage::Normal);
        let (metallic_roughness, mr_status) =
            decode_map(document, slot_def.metallic_roughness_texture, cache, TextureUsage::MetallicRoughness);
        let layers = slot_def.toon_layers.unwrap_or_default();
        let toon_ramp = decode_map(document, layers.ramp, cache, TextureUsage::Base).0;
        let sphere = layers.sphere.and_then(|(texture, mode)| {
            decode_map(document, Some(texture), cache, TextureUsage::Base).0.map(|map| (map, mode))
        });
        let emission = slot_def.emission.and_then(|layer| {
            let texture = decode_map(document, layer.texture, cache, TextureUsage::Base).0;
            let mask = decode_map(document, layer.mask, cache, TextureUsage::Base).0;
            if (layer.texture.is_some() && texture.is_none()) || (layer.mask.is_some() && mask.is_none()) {
                return None;
            }
            Some(EmissionMaps { texture, mask, color: layer.color, strength: layer.strength, mode: layer.mode })
        });
        let mtoon = slot_def.mtoon.map(|inputs| MtoonMaps {
            inputs,
            shade: decode_map_with(document, inputs.shade_texture, cache, ColorInterpretation::Srgb, false).0,
            shift: decode_map_with(document, inputs.shift_texture, cache, ColorInterpretation::Linear, false).0,
            matcap: decode_map_with(document, inputs.rim.and_then(|rim| rim.matcap).map(|map| map.texture), cache, ColorInterpretation::Srgb, false).0,
            rim_mask: decode_map_with(document, inputs.rim.and_then(|rim| rim.mask), cache, ColorInterpretation::Srgb, false).0,
            outline_mask: decode_map_with(document, inputs.outline.and_then(|outline| outline.mask).map(|mask| mask.texture), cache, ColorInterpretation::Linear, false).0,
        });
        maps.push(SlotMaps {
            base,
            normal,
            metallic_roughness,
            metallic_factor: slot_def.metallic_factor,
            roughness_factor: slot_def.roughness_factor,
            normal_scale: slot_def.normal_scale,
            toon_ramp,
            sphere,
            emission,
            mtoon,
        });
        diagnostics.push(TextureDiagnostic { slot, channel: TextureUsage::Base, status: base_status });
        diagnostics.push(TextureDiagnostic { slot, channel: TextureUsage::Normal, status: normal_status });
        diagnostics.push(TextureDiagnostic { slot, channel: TextureUsage::MetallicRoughness, status: mr_status });
    }
    (maps, diagnostics)
}

/// A texture resolved through the resident cache; returns its mip pyramid and
/// status. The usage selects the recorded colour interpretation.
fn decode_map(
    document: &MeshDocument,
    index: Option<u16>,
    cache: &mut TextureCache,
    usage: TextureUsage,
) -> (Option<MipSet>, TextureStatus) {
    let interpretation = match usage {
        TextureUsage::Base => ColorInterpretation::Srgb,
        TextureUsage::Normal | TextureUsage::MetallicRoughness => ColorInterpretation::Linear,
    };
    decode_map_with(document, index, cache, interpretation, usage == TextureUsage::Base)
}

fn decode_map_with(
    document: &MeshDocument,
    index: Option<u16>,
    cache: &mut TextureCache,
    interpretation: ColorInterpretation,
    bleed_alpha: bool,
) -> (Option<MipSet>, TextureStatus) {
    let Some(index) = index
    else {
        return (None, TextureStatus::Unbound);
    };
    let Some(texture) = document.textures().get(index as usize)
    else {
        return (None, TextureStatus::Missing);
    };
    let key = TextureKey {
        resource: texture.name.clone(),
        base: String::new(),
        interpretation,
        alpha: AlphaEncoding::NonPremultiplied,
    };
    match cache.obtain(&key, &texture.bytes, TEXTURE_LIMITS) {
        Ok(resident) => {
            let mut bitmap = resident.bitmap.clone();
            let (width, height) = (bitmap.width, bitmap.height);
            if width == 0 || height == 0 || bitmap.rgba.len() < (width as usize) * (height as usize) * 4 {
                return (None, TextureStatus::InvalidBitmap { width, height });
            }
            // Colour edges bleed the opaque colour into transparent texels so a
            // clamped or filtered boundary does not pull a black/white fringe.
            if bleed_alpha {
                bitmap.bleed_transparent(1);
            }
            let mips = MipSet::from_bitmap(bitmap, interpretation);
            (Some(mips), TextureStatus::Ok { width, height })
        }
        Err(error) => (None, TextureStatus::Undecodable { detail: error.to_string() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_mesh::{FaceId, Mesh};

    #[test]
    fn mtoon_shade_is_independent_of_base_and_alpha_and_shift_is_linear() {
        let mut doc = uv_plane();
        let shade_png = data_binary_png::encode_png(1, 1, &[0, 128, 0, 255]).unwrap();
        let shift_png = data_binary_png::encode_png(1, 1, &[128, 0, 255, 255]).unwrap();
        let shade = doc.add_texture("shade.png", "image/png", shade_png).unwrap();
        let shift = doc.add_texture("shift.png", "image/png", shift_png).unwrap();
        doc.set_material_base_factor(0, Some([1.0, 0.0, 0.0, 0.75])).unwrap();
        doc.set_material_surface(0, MaterialAlphaMode::Mask, 0.5, false).unwrap();
        let fallback = doc.clone();
        doc.set_material_mtoon(0, Some(media_mesh::MtoonShading {
            shade_color: [0.0, 1.0, 0.0], shade_texture: Some(shade),
            shift: -64.0 / 255.0, shift_texture: Some(shift), shift_scale: 0.5, toony: 0.5,
            rim: None, outline: None,
        })).unwrap();
        let saved = doc.to_json().unwrap();
        let doc = MeshDocument::from_json(&saved).unwrap();
        let cam = Camera::orthographic([0.0, 0.0, 100.0], [0.0; 3], [0.0, 1.0, 0.0], 25.0).unwrap();
        let draw = |doc: &MeshDocument| render_document(doc, &cam, 64, 64).unwrap();
        let frame = draw(&doc);
        let original = draw(&fallback);
        assert_eq!(frame.object_ids, original.object_ids);
        assert_eq!(frame.depth_mm, original.depth_mm);
        let center = 4 * (32 * 64 + 32);
        let pixel = |light| {
            let image = frame.toon(&doc, &Shade { light, ..Shade::default() });
            <[u8; 4]>::try_from(&image[center..center + 4]).unwrap()
        };
        assert_eq!(pixel([0.6, 0.0, -0.8]), [0, 128, 0, 255]);
        assert_eq!(pixel([0.6, 0.0, 0.8]), [255, 0, 0, 255]);
        // 128/255 linear red * 0.5 cancels -64/255; the light is at the midpoint.
        // The sRGB shade channel 128 becomes ~0.216 linear and then contributes half.
        let mid = pixel([1.0, 0.0, 0.0]);
        assert!((mid[0].abs_diff(188) <= 1) && (mid[1].abs_diff(92) <= 1), "{mid:?}");
        let mut masked = doc;
        masked.set_material_base_factor(0, Some([1.0, 0.0, 0.0, 0.25])).unwrap();
        assert_eq!(draw(&masked).object_ids[32 * 64 + 32], NO_OBJECT);
    }

    #[test]
    fn mtoon_matcap_and_rim_add_in_linear_light_without_changing_depth_or_alpha() {
        use media_mesh::{MaterialUvTransform, MtoonMatcap, MtoonRim, MtoonShading};
        let mut doc = uv_plane();
        let definition = doc.definitions()[0].id;
        let mut mesh = doc.definition_mesh(definition).unwrap().clone();
        for i in 0..4 {
            mesh.set_corner_normal(FaceId(0), i, [0., 0.8, 0.6]).unwrap();
        }
        doc.set_definition_mesh(definition, mesh).unwrap();
        let image = data_binary_png::encode_png(1, 2, &[0, 128, 0, 0, 0, 0, 128, 0]).unwrap();
        let cap = doc.add_texture("matcap.png", "image/png", image).unwrap();
        let image = data_binary_png::encode_png(1, 1, &[128, 255, 255, 0]).unwrap();
        let mask = doc.add_texture("rim.png", "image/png", image).unwrap();
        doc.set_material_base_factor(0, Some([0.0, 0.0, 0.0, 0.75])).unwrap();
        doc.set_material_surface(0, MaterialAlphaMode::Mask, 0.5, false).unwrap();
        let rim = MtoonRim { color: [0.5, 0., 0.], power: 2., lift: 0., lighting_mix: 1., mask: Some(mask),
            matcap: Some(MtoonMatcap { factor: [0.5; 3], texture: cap, transform: MaterialUvTransform::IDENTITY, rotation: 0. }) };
        let mut fallback = doc.clone();
        let shade = MtoonShading { shade_color: [0.; 3], shade_texture: None, shift: 0., shift_texture: None,
            shift_scale: 1., toony: 0.9, rim: None, outline: None };
        fallback.set_material_mtoon(0, Some(shade)).unwrap();
        doc.set_material_mtoon(0, Some(MtoonShading { rim: Some(rim), ..shade })).unwrap();
        let doc = MeshDocument::from_json(&doc.to_json().unwrap()).unwrap();
        let look = |up| Camera::orthographic([0., 0., 100.], [0.; 3], up, 25.).unwrap();
        for (up, rgb) in [([0., 1., 0.], [36u8, 92, 0]), ([0., -1., 0.], [36u8, 0, 92])] {
            let cam = look(up);
            let render = render_document(&doc, &cam, 65, 65).unwrap();
            let without = render_document(&fallback, &cam, 65, 65).unwrap();
            assert_eq!(render.object_ids, without.object_ids);
            assert_eq!(render.depth_mm, without.depth_mm);
            assert_eq!(render.face_ids, without.face_ids);
            let i = 32 * 65 + 32;
            let rgba = render.toon(&doc, &Shade::default());
            // Rim = 0.5 * (1 - 0.6)^2 * srgb_to_linear(128/255).
            // MatCap reaches the first/last texel centre after a 180° camera roll.
            for axis in 0..3 { assert!(rgba[4 * i + axis].abs_diff(rgb[axis]) <= 1, "{:?}", &rgba[4 * i..4 * i + 4]); }
            assert_eq!(rgba[4 * i + 3], 255);
        }
        let ray = mtoon_view_ray(Projection::Perspective { vertical_fov_degrees: 90.0 }, 5, 5, 10);
        // The left pixel's centre is x=-0.8 on the depth-one image plane.
        assert!((ray[0] / ray[2] - 0.8).abs() < 1e-6);
        assert_eq!(ray[1], 0.0);
    }

    #[test]
    fn source_outline_width_alpha_and_occlusion_leave_geometry_intact() {
        use media_mesh::{MaterialUvTransform, MtoonOutline, MtoonOutlineMask, MtoonOutlineWidth, MtoonShading};
        let mut doc = uv_plane();
        let mut back = Mesh::from_indexed(&[[-10., -10., -1.], [-10., 10., -1.], [10., 10., -1.], [10., -10., -1.]],
            &[vec![0, 1, 2, 3]]).unwrap();
        for (corner, uv) in [[0.25, 0.75], [0.25, 0.75], [0.75, 0.75], [0.75, 0.75]].into_iter().enumerate() {
            back.set_corner_uv(FaceId(0), corner, uv).unwrap();
            back.set_corner_normal(FaceId(0), corner, [1., 0., 0.]).unwrap();
        }
        let back_def = doc.add_definition("back", back).unwrap();
        doc.add_object("back", back_def, Affine3::IDENTITY).unwrap();
        let tex = |doc: &mut MeshDocument, name, w, rgba: &[u8]| {
            doc.add_texture(name, "image/png", data_binary_png::encode_png(w, 1, rgba).unwrap()).unwrap()
        };
        let width_tex = tex(&mut doc, "width.png", 1, &[0, 255, 0, 255]);
        let alpha_tex = tex(&mut doc, "hole.png", 2, &[255, 255, 255, 255, 255, 255, 255, 0]);
        let outline = MtoonOutline { width: MtoonOutlineWidth::World { millimetres: 4.0 }, color: [1., 0., 0.], lighting_mix: 0.,
            mask: Some(MtoonOutlineMask { texture: width_tex, transform: MaterialUvTransform::IDENTITY, rotation: 0., legacy_red: false }) };
        let shade = MtoonShading { shade_color: [0.; 3], shade_texture: None, shift: 0., shift_texture: None, shift_scale: 1.,
            toony: 1., rim: None, outline: None };
        doc.set_material_mtoon(0, Some(shade)).unwrap();
        let baseline = doc.clone();
        doc.set_material_mtoon(0, Some(MtoonShading { outline: Some(outline), ..shade })).unwrap();
        let mut doc = MeshDocument::from_json(&doc.to_json().unwrap()).unwrap();
        let cam = Camera::orthographic([0., 0., 100.], [0.; 3], [0., 1., 0.], 32.).unwrap();
        let draw = |doc: &MeshDocument, n| render_document(doc, &cam, n, n).unwrap();
        let frame = draw(&doc, 64);
        let reference = draw(&baseline, 64);
        assert_eq!(frame.covered, reference.covered);
        assert_eq!(frame.depth_mm, reference.depth_mm);
        assert_eq!(frame.face_ids, reference.face_ids);
        assert_eq!(frame.object_ids, reference.object_ids);
        assert_eq!(frame.outline_mask, reference.outline_mask);
        let option = Shade { background: [23, 36, 42], ..Shade::default() };
        let line = |doc: &MeshDocument, n: u32, first: usize, end: usize| {
            let pixels = draw(doc, n).toon(doc, &option);
            let row = n as usize * (n as usize / 2);
            let red: Vec<_> = (0..n as usize).filter(|x| pixels[4 * (row + x)..4 * (row + x) + 4] == [255, 0, 0, 255]).collect();
            assert_eq!(red, (first..end).collect::<Vec<_>>());
        };
        // Twenty millimetres spans 40 px and ends at x=52; 4 mm adds 8 px.
        line(&doc, 64, 52, 60);
        line(&doc, 128, 104, 120);
        assert_eq!(frame.object_ids[32 * 64 + 55], NO_OBJECT);
        assert!(frame.depth_mm[32 * 64 + 55].is_infinite());
        let mut no_width = doc.clone();
        let mask = MtoonOutlineMask { legacy_red: true, ..outline.mask.unwrap() };
        no_width.set_material_mtoon(0, Some(MtoonShading { outline: Some(MtoonOutline { mask: Some(mask), ..outline }), ..shade })).unwrap();
        assert_eq!(draw(&no_width, 64).toon(&no_width, &option), reference.toon(&baseline, &option));
        let mut zero_width = doc.clone();
        let zero = MtoonOutline { width: MtoonOutlineWidth::Screen { fraction: 0.0 }, ..outline };
        zero_width.set_material_mtoon(0, Some(MtoonShading { outline: Some(zero), ..shade })).unwrap();
        assert_eq!(draw(&zero_width, 64).toon(&zero_width, &option), reference.toon(&baseline, &option));
        let mut occluded = doc.clone();
        let blocker = Mesh::from_indexed(&[[10., -2., 1.], [12., -2., 1.], [12., 2., 1.], [10., 2., 1.]], &[vec![0, 1, 2, 3]]).unwrap();
        let blocker_def = occluded.add_definition("blocker", blocker).unwrap();
        occluded.add_object("blocker", blocker_def, Affine3::IDENTITY).unwrap();
        line(&occluded, 64, 56, 60);
        doc.assign_texture_usage(0, Some(alpha_tex), TextureUsage::Base).unwrap();
        doc.set_material_surface(0, MaterialAlphaMode::Mask, 0.5, false).unwrap();
        let pixels = draw(&doc, 64).toon(&doc, &option);
        for x in 52..60 {
            let i = 4 * (32 * 64 + x);
            assert_eq!(pixels[i..i+4], [23, 36, 42, 255]);
        }
    }

    #[test]
    fn screen_outline_uses_frame_height_and_legacy_caps_with_distance() {
        use media_mesh::MtoonOutlineWidth as Width;
        let cam = Camera::perspective([0., 0., 2000.], [0.; 3], [0., 1., 0.], 60.).unwrap();
        let span = |n: u32, depth: f32, width: Width| {
            let framing = cam.framing(n * 2, n).unwrap();
            let a = [0., 0., -depth];
            let b = outline_vertex(&framing, a, [1., 0., 0.], width, 1.);
            framing.project_camera(b).screen[0] - framing.project_camera(a).screen[0]
        };
        let screen = Width::Screen { fraction: 0.01 };
        let legacy = Width::LegacyScreen { fraction: 0.01, max_distance_mm: 1000. };
        let world = Width::World { millimetres: 10. };
        for (n, depth, expected) in [(400, 500., 4.), (400, 2000., 4.), (800, 2000., 8.)] {
            assert!((span(n, depth, screen) - expected).abs() < 1e-4);
        }
        assert!((span(400, 500., legacy) - 4.).abs() < 1e-4);
        assert!((span(400, 2000., legacy) - 2.).abs() < 1e-4);
        assert!((span(400, 500., world) / span(400, 2000., world) - 4.).abs() < 1e-4);
    }

    /// A twenty-millimetre quad filling the frame, with an explicit atlas.
    fn uv_plane() -> MeshDocument {
        let mut mesh =
            Mesh::from_indexed(&[[-10.0, -10.0, 0.0], [10.0, -10.0, 0.0], [10.0, 10.0, 0.0], [-10.0, 10.0, 0.0]], &[vec![0, 1, 2, 3]])
                .expect("a quad");
        for (corner, uv) in [(0usize, [0.0f32, 0.0f32]), (1, [1.0, 0.0]), (2, [1.0, 1.0]), (3, [0.0, 1.0])] {
            mesh.set_corner_uv(FaceId(0), corner, uv).expect("a uv");
        }
        let mut document = MeshDocument::new();
        let definition = document.add_definition("plane", mesh).expect("a plane");
        document.add_object("plane", definition, Affine3::IDENTITY).expect("a placement");
        document
    }

    #[test]
    fn authored_corner_normals_drive_the_normals_and_clay_passes() {
        let mut mesh = Mesh::from_indexed(
            &[[-10.0, -10.0, 0.0], [10.0, -10.0, 0.0], [10.0, 10.0, 0.0], [-10.0, 10.0, 0.0]],
            &[vec![0, 1, 2], vec![0, 2, 3]],
        )
        .expect("two triangles");
        for corner in 0..3 {
            mesh.set_corner_normal(FaceId(0), corner, [0.0, 0.0, 1.0]).expect("front normal");
            mesh.set_corner_normal(FaceId(1), corner, [0.6, 0.0, 0.8]).expect("authored turn");
        }
        let mut document = MeshDocument::new();
        let definition = document.add_definition("plane", mesh).expect("a plane");
        document.add_object("plane", definition, Affine3::IDENTITY).expect("a placement");
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Normals, Pass::Clay], ..ReviewOptions::default() };
        let review = review(&document, &camera, 80, 80, &options).expect("a review");
        let normals = &review.images[&Pass::Normals];
        let pixel = |x: usize, y: usize| {
            let offset = (y * 80 + x) * 4;
            [normals[offset], normals[offset + 1], normals[offset + 2]]
        };
        let turned = pixel(20, 20);
        assert!((i32::from(turned[0]) - 204).abs() <= 1 && (i32::from(turned[2]) - 230).abs() <= 1, "upper-left triangle uses its authored normal: {turned:?}");
        let plain = pixel(60, 60);
        assert!((i32::from(plain[0]) - 128).abs() <= 1 && (i32::from(plain[2]) - 255).abs() <= 1, "lower-right triangle keeps +Z: {plain:?}");
        // Shading follows the same authored direction: the turned triangle receives less key light.
        let clay = &review.images[&Pass::Clay];
        let clay_luma = |x: usize, y: usize| {
            let offset = (y * 80 + x) * 4;
            u32::from(clay[offset]) + u32::from(clay[offset + 1]) + u32::from(clay[offset + 2])
        };
        assert!(clay_luma(60, 60) > clay_luma(20, 20), "the authored turn changes shading without changing coverage");
    }

    #[test]
    fn the_checker_follows_the_uv_atlas_not_the_screen() {
        let document = uv_plane();
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Checker], ..ReviewOptions::default() };
        let review = review(&document, &camera, 80, 80, &options).expect("a review");
        let image = &review.images[&Pass::Checker];
        let pixel = |x: usize, y: usize| {
            let offset = (y * 80 + x) * 4;
            [image[offset], image[offset + 1], image[offset + 2]]
        };
        // The plane fills the frame, so every pixel's uv is known: u runs with the
        // column and v is flipped because the screen's y grows downwards. The
        // colour must follow that parity and nothing else.
        let (mut even, mut odd) = (None, None);
        for y in 2..78 {
            for x in 2..78 {
                let u = (x as f32 + 0.5) / 80.0;
                let v = 1.0 - (y as f32 + 0.5) / 80.0;
                let cell = (u * 8.0) as i32 + (v * 8.0) as i32;
                let colour = pixel(x, y);
                if cell.rem_euclid(2) == 0 {
                    assert!(even.is_none_or(|known| known == colour), "even cells share one colour at ({x}, {y})");
                    even = Some(colour);
                }
                else {
                    assert!(odd.is_none_or(|known| known == colour), "odd cells share one colour at ({x}, {y})");
                    odd = Some(colour);
                }
            }
        }
        let (even, odd) = (even.expect("even cells"), odd.expect("odd cells"));
        assert_ne!(even, odd, "the atlas produces two colours");
        assert!(even[0] > odd[0], "the even cell keeps the lighter clay: {even:?} vs {odd:?}");
    }

    #[test]
    fn a_face_without_uvs_keeps_the_clay_colour() {
        let document = crate_document();
        let options = ReviewOptions { passes: vec![Pass::Checker, Pass::Clay], ..ReviewOptions::default() };
        let review = review(&document, &camera(), 64, 64, &options).expect("a review");
        assert_eq!(review.images[&Pass::Checker], review.images[&Pass::Clay], "no atlas, no checker");
    }

    #[test]
    fn the_material_pass_reads_the_document_slots() {
        let mut document = crate_document();
        let definition = document.definitions()[0].id;
        document.add_material("brass", "#c04040").expect("a second slot");
        let mut mesh = document.definition_mesh(definition).expect("a cage").clone();
        // Colour the +X side so a three-quarter view shows both slots at once.
        let side = mesh.face_group("+x").and_then(|faces| faces.first().copied()).expect("the +x face");
        mesh.set_material(side, 1).expect("a slot");
        document.set_definition_mesh(definition, mesh).expect("the mesh");
        let camera = Camera::orthographic([3000.0, 3000.0, 3000.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 300.0).expect("a camera");
        let render = render_document(&document, &camera, 128, 128).expect("a render");
        let options = ReviewOptions { passes: vec![Pass::Material], ..ReviewOptions::default() };
        let review = review(&document, &camera, 128, 128, &options).expect("a review");
        let image = &review.images[&Pass::Material];
        let (mut warm, mut grey) = (0, 0);
        for (index, slot) in render.materials.iter().enumerate() {
            if *slot == NO_MATERIAL {
                continue;
            }
            let offset = index * 4;
            let (r, g, b) = (image[offset], image[offset + 1], image[offset + 2]);
            if *slot == 1 {
                assert!(r > g && r > b, "the brass face reads warm: {r},{g},{b}");
                warm += 1;
            }
            else {
                assert!(r == g && g.abs_diff(b) <= 8, "the default slot stays near grey: {r},{g},{b}");
                grey += 1;
            }
        }
        assert!(warm > 0 && grey > 0, "both slots are on screen: {warm} warm, {grey} grey");
    }

    /// A two-by-two map whose four texels are red, green, blue and yellow from
    /// the top-left corner, so a flipped or transposed sample reads differently.
    fn four_corner_png() -> Vec<u8> {
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, // top row: red, green
            0, 0, 255, 255, 255, 255, 0, 255, // bottom row: blue, yellow
        ];
        encode_png(2, 2, &rgba).expect("a png")
    }

    fn map_plane() -> MeshDocument {
        let mut document = uv_plane();
        let texture = document.add_texture("corners", "image/png", four_corner_png()).expect("a map");
        document.assign_texture(0, Some(texture)).expect("the slot takes it");
        document
    }

    fn ortho_review(document: &MeshDocument, passes: Vec<Pass>) -> Vec<u8> {
        let pass = passes[0];
        let camera = Camera::orthographic([0.0, 0.0, 5000.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 40.0).expect("a camera");
        let options = ReviewOptions {
            passes,
            shade: Shade { ambient: 1.0, background: [3, 5, 7], light: [0.0, 0.0, 1.0], ..Shade::default() },
            ..ReviewOptions::default()
        };
        review(document, &camera, 32, 32, &options).expect("a review").images.remove(&pass).expect("requested pass")
    }

    fn center_pixel(image: &[u8]) -> [u8; 3] {
        let offset = (16 * 32 + 16) * 4;
        [image[offset], image[offset + 1], image[offset + 2]]
    }

    #[test]
    fn source_toon_layers_shade_without_changing_blend_or_pick() {
        let mut doc = uv_plane();
        doc.set_material_base_factor(0, Some([1.0, 1.0, 1.0, 0.5])).unwrap();
        doc.set_material_surface(0, MaterialAlphaMode::Blend, 0.5, false).unwrap();
        let ids = ortho_review(&doc, vec![Pass::ObjectId]);
        let ramp = doc.add_texture("ramp", "image/png", encode_png(1, 2, &[0, 255, 0, 255, 255, 0, 0, 255]).unwrap()).unwrap();
        let sphere = doc.add_texture("sphere", "image/png", encode_png(1, 1, &[0, 128, 255, 255]).unwrap()).unwrap();
        doc.set_material_toon_layers(0, media_mesh::ToonLayers { ramp: Some(ramp), sphere: Some((sphere, media_mesh::SphereBlend::Multiply)) }).unwrap();
        let rgb = center_pixel(&ortho_review(&doc, vec![Pass::Toon]));
        // Facing +Z reaches the top (green) row. Multiplication applies the
        // linear value of sRGB 128 before compositing at half opacity.
        let green = linear_to_srgb_byte((srgb_byte_to_linear(128) + srgb_byte_to_linear(5)) * 0.5);
        assert!(rgb[0] <= 3 && rgb[1].abs_diff(green) <= 1 && rgb[2] <= 7, "{rgb:?}");
        assert_eq!(ortho_review(&doc, vec![Pass::ObjectId]), ids);
        doc.set_material_toon_layers(0, media_mesh::ToonLayers { ramp: Some(ramp), sphere: Some((sphere, media_mesh::SphereBlend::Add)) }).unwrap();
        let rgb = center_pixel(&ortho_review(&doc, vec![Pass::Toon]));
        assert!(rgb[1] > 188 && rgb[0] <= 3 && rgb[2] <= 7, "{rgb:?}");
        assert_eq!(ortho_review(&doc, vec![Pass::ObjectId]), ids);
    }

    #[test]
    fn material_pose_replaces_rest_atlas_region_before_color_and_alpha_sampling() {
        let mut doc = uv_plane();
        let texels = [255, 0, 0, 255, 0, 0, 255, 255, 0, 255, 0, 0, 255, 255, 255, 255];
        let atlas = doc.add_texture("atlas", "image/png", encode_png(2, 2, &texels).unwrap()).unwrap();
        doc.assign_texture(0, Some(atlas)).unwrap();
        doc.set_material_base_factor(0, Some([1.0; 4])).unwrap();
        doc.set_material_surface(0, MaterialAlphaMode::Mask, 0.5, false).unwrap();
        let uv = |offset| media_mesh::MaterialUvTransform::from_top_left([0.0, 0.0], offset);
        doc.set_material_uv_transform(0, uv([0.25, 0.25])).unwrap();
        for (name, offset) in [("blue", [0.75, 0.25]), ("hidden", [0.25, 0.75])] {
            doc.add_clip(media_mesh::ClipRecord {
                name: name.into(), length: 1, loop_mode: Default::default(), window: None,
                tracks: vec![], translations: vec![], objects: vec![], morphs: vec![], fbx_motion: None, vmd_motion: None,
                timed_motion: None,
                binary_expression: false,
                expression_overrides: None,
                material_poses: vec![media_mesh::MaterialPose { slot: 0, uv_transform: Some(uv(offset)), ..Default::default() }],
            }).unwrap();
        }
        let project = MeshDocument::from_json(&doc.to_json().unwrap()).unwrap();
        let view = |name| project.evaluated_view(&project.evaluate_clip(name, 0.0).unwrap()).unwrap();
        let blue = view("blue");
        let hidden = view("hidden");
        assert_eq!(center_pixel(&ortho_review(&project, vec![Pass::Material])), [255, 0, 0]);
        assert_eq!(center_pixel(&ortho_review(&blue, vec![Pass::Material])), [0, 0, 255]);
        assert_eq!(center_pixel(&ortho_review(&hidden, vec![Pass::Material])), [3, 5, 7]);
        assert_eq!(ortho_review(&project, vec![Pass::ObjectId]), ortho_review(&blue, vec![Pass::ObjectId]));
        assert_ne!(ortho_review(&project, vec![Pass::ObjectId]), ortho_review(&hidden, vec![Pass::ObjectId]));
        assert_eq!(project.to_json().unwrap(), doc.to_json().unwrap());
    }

    #[test]
    fn gltf_emission_reads_rgb_even_at_zero_emissive_alpha() {
        let mut doc = uv_plane();
        doc.set_material_base_factor(0, Some([0.0, 0.0, 0.0, 1.0])).unwrap();
        let texture = doc.add_texture("emission", "image/png", encode_png(1, 1, &[0, 255, 0, 0]).unwrap()).unwrap();
        doc.set_material_emission(0, Some(media_mesh::EmissionLayer {
            texture: Some(texture), mask: None, color: [1.0; 3], strength: 0.5, mode: media_mesh::EmissionMode::GltfAdd,
        })).unwrap();
        for pass in [Pass::Material, Pass::Toon] {
            assert_eq!(center_pixel(&ortho_review(&doc, vec![pass])), [0, 188, 0]);
        }
    }

    #[test]
    fn emission_relight_respects_mask_alpha_and_preserves_coverage() {
        use media_mesh::{EmissionLayer, EmissionMode};
        let mut doc = uv_plane();
        doc.set_material_base_factor(0, Some([1.0, 0.0, 0.0, 1.0])).unwrap();
        let shade = doc.add_texture("dark ramp", "image/png", encode_png(1, 1, &[0, 0, 0, 255]).unwrap()).unwrap();
        doc.set_material_toon_layers(0, media_mesh::ToonLayers { ramp: Some(shade), sphere: None }).unwrap();
        let map = doc.add_texture("emission", "image/png", encode_png(1, 1, &[255, 255, 255, 128]).unwrap()).unwrap();
        let off = doc.add_texture("transparent mask", "image/png", encode_png(1, 1, &[255, 255, 255, 0]).unwrap()).unwrap();
        let ids = ortho_review(&doc, vec![Pass::ObjectId]);
        let original = ortho_review(&doc, vec![Pass::Toon]);
        let layer = EmissionLayer { texture: Some(map), mask: None, color: [1.0; 3], strength: 1.0, mode: EmissionMode::Relight };
        doc.set_material_emission(0, Some(EmissionLayer { mask: Some(off), ..layer })).unwrap();
        assert_eq!(ortho_review(&doc, vec![Pass::Toon]), original);
        doc.set_material_emission(0, Some(layer)).unwrap();
        assert_eq!(center_pixel(&ortho_review(&doc, vec![Pass::Toon])), [188, 0, 0]);
        assert_eq!(ortho_review(&doc, vec![Pass::ObjectId]), ids);
    }

    fn triangle_document(z: f32, reverse: bool, material: &str, factor: Option<[f32; 4]>) -> MeshDocument {
        let faces = if reverse { vec![vec![0, 2, 1]] } else { vec![vec![0, 1, 2]] };
        let mesh = Mesh::from_indexed(&[[-10.0, -10.0, z], [10.0, -10.0, z], [0.0, 10.0, z]], &faces).expect("a triangle");
        let mut document = MeshDocument::new();
        document.update_material(0, material).expect("a colour");
        document.set_material_base_factor(0, factor).expect("a factor");
        let definition = document.add_definition("tri", mesh).expect("a definition");
        document.add_object("tri", definition, Affine3::IDENTITY).expect("a placement");
        document
    }

    #[test]
    fn the_material_factor_multiplies_the_base_map_and_alpha_stays_linear() {
        let mut document = uv_plane();
        let png = encode_png(1, 1, &[0, 255, 0, 255]).expect("a png");
        let texture = document.add_texture("green", "image/png", png).expect("a map");
        document.assign_texture(0, Some(texture)).expect("a base map");
        document.set_material_base_factor(0, Some([0.0, 0.5, 0.0, 1.0])).expect("a factor");
        let half = center_pixel(&ortho_review(&document, vec![Pass::Material]));
        assert_eq!(half, [0, 188, 0], "a half green factor multiplies the map in linear space");
        document.set_material_base_factor(0, Some([0.0, 1.0, 0.0, 1.0])).expect("full factor");
        assert_eq!(center_pixel(&ortho_review(&document, vec![Pass::Material])), [0, 255, 0]);

        document.assign_texture(0, None).expect("clear map");
        document.set_material_base_factor(0, Some([0.5, 0.0, 0.0, 1.0])).expect("red factor");
        assert_eq!(center_pixel(&ortho_review(&document, vec![Pass::Material])), [188, 0, 0], "flat linear red encodes to 188");
    }

    #[test]
    fn black_white_boundary_interpolates_in_linear_space() {
        let mut document = uv_plane();
        // Half black, half white side by side; the centre pixel sits on the
        // boundary. Sampling in linear space gives the 0.5 linear midpoint,
        // which encodes to 188; a byte-space average would give 128.
        let png = encode_png(2, 1, &[0, 0, 0, 255, 255, 255, 255, 255]).expect("a png");
        let texture = document.add_texture("boundary", "image/png", png).expect("a map");
        document.assign_texture(0, Some(texture)).expect("a base map");
        document.set_material_base_factor(0, Some([1.0, 1.0, 1.0, 1.0])).expect("white factor");
        let center = center_pixel(&ortho_review(&document, vec![Pass::Material]));
        // Exact midpoint encodes 188 (0.5 linear -> sRGB 0.735); the raster
        // samples a pixel centre, so the value lands slightly off the boundary.
        // A byte-space average would encode 128, well below this band.
        assert!(center[0] > 150 && center[0] <= 210, "linear midpoint band, not 128: {center:?}");
        assert_eq!(center[1], center[0]);
        assert_eq!(center[2], center[0]);
    }

    #[test]
    fn session_reuses_resident_texture_across_consecutive_frames() {
        let document = map_plane();
        let camera = Camera::orthographic([0.0, 0.0, 5000.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 40.0).expect("a camera");
        let options = ReviewOptions {
            passes: vec![Pass::Material],
            shade: Shade { ambient: 1.0, background: [3, 5, 7], ..Shade::default() },
            ..ReviewOptions::default()
        };
        let mut session = ViewportSession::new();
        let _ = session.review(&document, &camera, 32, 32, &options).expect("first frame");
        let first = session.texture_counters();
        let _ = session.review(&document, &camera, 32, 32, &options).expect("second frame");
        let second = session.texture_counters();
        assert_eq!(second.decoded, first.decoded, "second frame decodes no new bytes: {first:?} -> {second:?}");
        assert_eq!(second.uploaded, first.uploaded, "second frame uploads no new slot: {first:?} -> {second:?}");
        assert!(second.readbacks > first.readbacks, "second frame reads the resident slot: {first:?} -> {second:?}");
    }

    #[test]
    fn minification_picks_coarse_mip_and_averages_the_checker() {
        let mut rgba = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64 {
            for x in 0..64 {
                let value = if (x + y) % 2 == 0 { 255 } else { 0 };
                rgba.extend_from_slice(&[value, value, value, 255]);
            }
        }
        let png = encode_png(64, 64, &rgba).expect("a checker png");
        let mut document = uv_plane();
        let texture = document.add_texture("checker", "image/png", png).expect("a map");
        document.assign_texture(0, Some(texture)).expect("a base map");
        document.set_material_base_factor(0, Some([1.0, 1.0, 1.0, 1.0])).expect("white factor");
        let center = center_pixel(&ortho_review(&document, vec![Pass::Material]));
        // Level 1 averages each black/white pair to linear 0.5, which encodes to
        // ~188; a level-0 aliased sample would land near 0 or 255 instead.
        assert!(center[0] > 150 && center[0] <= 210, "coarse mip averages the checker: {center:?}");
        assert_eq!(center[1], center[0]);
        assert_eq!(center[2], center[0]);
    }

    #[test]
    fn double_sided_controls_back_face_visibility() {
        let mut document = triangle_document(0.0, true, "#ff0000", Some([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(center_pixel(&ortho_review(&document, vec![Pass::Material])), [3, 5, 7], "a single-sided back face is culled");
        document.set_material_surface(0, media_mesh::MaterialAlphaMode::Opaque, 0.5, true).expect("double sided");
        assert_eq!(center_pixel(&ortho_review(&document, vec![Pass::Material])), [255, 0, 0], "double sided shows it");
    }

    #[test]
    fn mask_cutoff_runs_before_depth_and_blend_composites_in_linear_space() {
        let mut document = triangle_document(100.0, false, "#ff0000", Some([1.0, 0.0, 0.0, 0.25]));
        let far = triangle_document(0.0, false, "#0000ff", Some([0.0, 0.0, 1.0, 1.0]));
        let far_definition = far.definitions()[0].id;
        document.add_material("far", "#0000ff").expect("far slot");
        document.set_material_base_factor(1, Some([0.0, 0.0, 1.0, 1.0])).expect("blue factor");
        let mut far_mesh = far.definition_mesh(far_definition).expect("far mesh").clone();
        let far_face = far_mesh.faces().next().expect("far face").id;
        far_mesh.set_material(far_face, 1).expect("far slot");
        let far_definition_new = document.add_definition("far", far_mesh).expect("far definition");
        document.add_object("far", far_definition_new, Affine3::IDENTITY).expect("far placement");
        document.set_material_surface(0, media_mesh::MaterialAlphaMode::Mask, 0.5, false).expect("mask");
        assert_eq!(center_pixel(&ortho_review(&document, vec![Pass::Material])), [0, 0, 255], "alpha .25 below .5 is discarded before depth");
        document.set_material_surface(0, media_mesh::MaterialAlphaMode::Mask, 0.2, false).expect("lower cutoff");
        assert_eq!(center_pixel(&ortho_review(&document, vec![Pass::Material])), [255, 0, 0], "above cutoff the mask writes red");

        document.set_material_surface(0, media_mesh::MaterialAlphaMode::Blend, 0.5, false).expect("blend");
        document.set_material_base_factor(0, Some([1.0, 0.0, 0.0, 0.5])).expect("half alpha");
        let blended = center_pixel(&ortho_review(&document, vec![Pass::Material]));
        assert_eq!(blended, [188, 0, 188], "half red blends over blue in linear RGB");
        assert_eq!(center_pixel(&ortho_review(&document, vec![Pass::Toon])), blended, "Toon uses the same visible layers at full lighting");
        // Swapping the submission order must not change the depth-ordered result.
        let mut swapped = triangle_document(0.0, false, "#0000ff", Some([0.0, 0.0, 1.0, 1.0]));
        swapped.add_material("near", "#ff0000").expect("near slot");
        swapped.set_material_base_factor(1, Some([1.0, 0.0, 0.0, 0.5])).expect("half red");
        swapped.set_material_surface(1, media_mesh::MaterialAlphaMode::Blend, 0.5, false).expect("blend");
        let near_mesh_source = triangle_document(100.0, false, "#ff0000", Some([1.0, 0.0, 0.0, 0.5]));
        let near_definition = swapped.add_definition("near", near_mesh_source.definition_mesh(near_mesh_source.definitions()[0].id).expect("near mesh").clone()).expect("near def");
        let mut near_mesh = swapped.definition_mesh(near_definition).expect("near mesh").clone();
        let near_face = near_mesh.faces().next().expect("near face").id;
        near_mesh.set_material(near_face, 1).expect("near slot");
        swapped.set_definition_mesh(near_definition, near_mesh).expect("near mesh set");
        swapped.add_object("near", near_definition, Affine3::IDENTITY).expect("near placement");
        assert_eq!(center_pixel(&ortho_review(&swapped, vec![Pass::Material])), [188, 0, 188], "submission order does not change the blend");
        assert_eq!(center_pixel(&ortho_review(&swapped, vec![Pass::Toon])), blended, "Toon blends far to near");
    }

    #[test]
    fn the_material_pass_draws_the_base_colour_map_at_the_atlas_uv() {
        let document = map_plane();
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Material], ..ReviewOptions::default() };
        let mapped = review(&document, &camera, 40, 40, &options).expect("a review");
        let image = &mapped.images[&Pass::Material];
        let pixel = |x: usize, y: usize| {
            let offset = (y * 40 + x) * 4;
            [image[offset], image[offset + 1], image[offset + 2]]
        };
        // The quad fills the frame and its atlas runs u right, v up, so the map's
        // top row has to appear at the top: red top-left, green top-right, blue
        // bottom-left, yellow bottom-right. A v flip in the wrong direction would
        // put blue at the top, and the sky-light scales every channel alike, so
        // the ordering, not the absolute value, is the evidence.
        let [red, green, blue, yellow] = [pixel(10, 10), pixel(30, 10), pixel(10, 30), pixel(30, 30)];
        assert!(red[0] > red[1].max(red[2]), "top-left is red: {red:?}");
        assert!(green[1] > green[0].max(green[2]), "top-right is green: {green:?}");
        assert!(blue[2] > blue[0].max(blue[1]), "bottom-left is blue: {blue:?}");
        assert!(yellow[0] > yellow[2] && yellow[1] > yellow[2], "bottom-right is yellow: {yellow:?}");
        // Removing the map goes back to the slot colour, which is near grey.
        let mut plain = document.clone();
        plain.assign_texture(0, None).expect("clear the map");
        let flat_review = review(&plain, &camera, 40, 40, &options).expect("a review");
        let flat = &flat_review.images[&Pass::Material];
        let centre = (20 * 40 + 20) * 4;
        assert!(flat[centre].abs_diff(flat[centre + 2]) <= 8, "no map, the slot colour: {:?}", &flat[centre..centre + 3]);
    }

    #[test]
    fn a_normal_map_tilts_the_shading_normal() {
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Material], ..ReviewOptions::default() };
        let plain = uv_plane();
        let plain_review = review(&plain, &camera, 40, 40, &options).expect("a review");
        let mut tilted = uv_plane();
        // A one-texel map tilting the whole surface towards +X. The key light comes
        // from -X, so a +X tilt must darken the plane.
        let png = encode_png(1, 1, &[255, 128, 255, 255]).expect("a png");
        let texture = tilted.add_texture("tilt", "image/png", png).expect("a map");
        tilted.assign_texture_usage(0, Some(texture), media_mesh::TextureUsage::Normal).expect("a normal map");
        let tilted_review = review(&tilted, &camera, 40, 40, &options).expect("a review");
        let centre = (20 * 40 + 20) * 4;
        let plain_image = &plain_review.images[&Pass::Material];
        let tilted_image = &tilted_review.images[&Pass::Material];
        assert_ne!(plain_image, tilted_image, "the normal map reaches the shading");
        assert!(
            tilted_image[centre] < plain_image[centre],
            "a tilt towards the shaded side darkens the plane: {} vs {}",
            tilted_image[centre],
            plain_image[centre]
        );
    }

    #[test]
    fn scalar_pbr_factors_shade_without_a_metallic_map_and_keep_defaults_exact() {
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Material], ..ReviewOptions::default() };
        let plain = uv_plane();
        let plain_image = review(&plain, &camera, 40, 40, &options).expect("plain").images[&Pass::Material].clone();

        let mut explicit_empty = plain.clone();
        explicit_empty.set_material_pbr_factors(0, None, None, None).expect("none factors");
        assert_eq!(
            review(&explicit_empty, &camera, 40, 40, &options).expect("none review").images[&Pass::Material].as_slice(),
            plain_image.as_slice(),
            "cleared factors keep legacy untextured pixels byte-identical"
        );

        let mut rough_nonmetal = plain.clone();
        rough_nonmetal.set_material_pbr_factors(0, Some(0.0), Some(0.98), None).expect("rough");
        let rough_image = review(&rough_nonmetal, &camera, 40, 40, &options).expect("rough review").images[&Pass::Material].clone();
        assert_ne!(rough_image, plain_image, "scalar roughness alone changes untextured material shading");
        let centre = (20 * 40 + 20) * 4;
        assert!(
            rough_image[centre] > plain_image[centre],
            "untextured metallic defaults to dielectric 0 rather than darkening albedo: {} vs {}",
            rough_image[centre],
            plain_image[centre]
        );

        let mut smooth_nonmetal = plain.clone();
        smooth_nonmetal.set_material_pbr_factors(0, Some(0.0), Some(0.12), None).expect("smooth");
        let smooth_image = review(&smooth_nonmetal, &camera, 40, 40, &options).expect("smooth review").images[&Pass::Material].clone();
        assert_ne!(smooth_image, rough_image, "scalar roughness lobe width changes the highlight");

        let mut full_metal = plain.clone();
        full_metal.set_material_pbr_factors(0, Some(1.0), Some(0.12), None).expect("metal");
        let metal_image = review(&full_metal, &camera, 40, 40, &options).expect("metal review").images[&Pass::Material].clone();
        assert_ne!(metal_image, smooth_image, "scalar metallic changes albedo/tint balance without a texture");
    }

    #[test]
    fn scalar_factors_multiply_the_metallic_roughness_texture_channels() {
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Material], ..ReviewOptions::default() };
        let mut base = uv_plane();
        let png = encode_png(1, 1, &[0, 160, 255, 255]).expect("a png");
        let texture = base.add_texture("mr", "image/png", png).expect("a map");
        base.assign_texture_usage(0, Some(texture), media_mesh::TextureUsage::MetallicRoughness).expect("mr binding");

        let legacy = review(&base, &camera, 40, 40, &options).expect("legacy").images[&Pass::Material].clone();
        let mut unity = base.clone();
        unity.set_material_pbr_factors(0, Some(1.0), Some(1.0), None).expect("unity factors");
        assert_eq!(
            review(&unity, &camera, 40, 40, &options).expect("unity review").images[&Pass::Material].as_slice(),
            legacy.as_slice(),
            "factors of 1.0 multiply texture G/B unchanged"
        );

        let mut nonmetal = base.clone();
        nonmetal.set_material_pbr_factors(0, Some(0.0), Some(1.0), None).expect("zero metallic");
        let nonmetal_image = review(&nonmetal, &camera, 40, 40, &options).expect("nonmetal review").images[&Pass::Material].clone();
        assert_ne!(nonmetal_image, legacy, "metallicFactor = 0 overrides the texture blue channel");
    }

    #[test]
    fn normal_scale_scales_normal_map_strength_and_zero_restores_flat_normal() {
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Material], ..ReviewOptions::default() };
        let plain = uv_plane();
        let plain_image = review(&plain, &camera, 40, 40, &options).expect("plain").images[&Pass::Material].clone();

        let mut tilted = uv_plane();
        let png = encode_png(1, 1, &[255, 128, 255, 255]).expect("a png");
        let texture = tilted.add_texture("tilt", "image/png", png).expect("a map");
        tilted.assign_texture_usage(0, Some(texture), media_mesh::TextureUsage::Normal).expect("normal binding");
        let default_tilt = review(&tilted, &camera, 40, 40, &options).expect("default tilt").images[&Pass::Material].clone();
        assert_ne!(default_tilt, plain_image);

        let mut full_strength = tilted.clone();
        full_strength.set_material_pbr_factors(0, None, None, Some(1.0)).expect("scale 1");
        assert_eq!(
            review(&full_strength, &camera, 40, 40, &options).expect("scale 1 review").images[&Pass::Material].as_slice(),
            default_tilt.as_slice(),
            "normalScale 1.0 matches omitted normal scale byte-for-byte"
        );

        let mut zero_strength = tilted.clone();
        zero_strength.set_material_pbr_factors(0, None, None, Some(0.0)).expect("scale 0");
        assert_eq!(
            review(&zero_strength, &camera, 40, 40, &options).expect("scale 0 review").images[&Pass::Material].as_slice(),
            plain_image.as_slice(),
            "normalScale 0.0 flattens the normal perturbation back to geometric normal"
        );

        let mut half_strength = tilted.clone();
        half_strength.set_material_pbr_factors(0, None, None, Some(0.5)).expect("scale 0.5");
        let half_image = review(&half_strength, &camera, 40, 40, &options).expect("scale 0.5 review").images[&Pass::Material].clone();
        assert_ne!(half_image, default_tilt);
        assert_ne!(half_image, plain_image);
        let centre = (20 * 40 + 20) * 4;
        assert!(
            half_image[centre] < plain_image[centre] && half_image[centre] >= default_tilt[centre].saturating_sub(1),
            "half strength sits between untilted and full tilt: {} in [{}, {}]",
            half_image[centre],
            default_tilt[centre],
            plain_image[centre]
        );
    }

    #[test]
    fn a_metallic_roughness_map_changes_the_specular_lobe() {
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Material], ..ReviewOptions::default() };
        let plain = uv_plane();
        let plain_review = review(&plain, &camera, 40, 40, &options).expect("a review");
        let shade = |roughness: u8| {
            let mut document = uv_plane();
            // Roughness is the green channel and metalness the blue one, as glTF
            // packs them into one map.
            let png = encode_png(1, 1, &[0, roughness, 255, 255]).expect("a png");
            let texture = document.add_texture("sheen", "image/png", png).expect("a map");
            document.assign_texture_usage(0, Some(texture), media_mesh::TextureUsage::MetallicRoughness).expect("a metallic map");
            let review = review(&document, &camera, 40, 40, &options).expect("a review");
            review.images[&Pass::Material].clone()
        };
        let smooth = shade(20);
        let rough = shade(240);
        let centre = (20 * 40 + 20) * 4;
        let plain_image = &plain_review.images[&Pass::Material];
        assert_ne!(smooth, rough, "roughness reaches the highlight");
        assert_ne!(&smooth, plain_image, "the metallic map reaches the shading");
        // A smooth metal has almost no diffuse lobe and no highlight at this
        // angle, so the plane goes dark; a rough one spreads a wide lobe.
        assert!(smooth[centre] < plain_image[centre], "a smooth metal loses its diffuse: {} vs {}", smooth[centre], plain_image[centre]);
        assert!(rough[centre] > smooth[centre], "a rough metal spreads its highlight: {} vs {}", rough[centre], smooth[centre]);
    }

    #[test]
    fn an_undecodable_map_falls_back_to_the_slot_colour() {
        let mut document = uv_plane();
        // The document checks the signature only, so these bytes get in and then
        // fail to decode: the pass must show the colour rather than black.
        let texture =
            document.add_texture("broken", "image/png", [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 9, 9].to_vec()).expect("a map");
        document.assign_texture(0, Some(texture)).expect("the slot takes it");
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Material], ..ReviewOptions::default() };
        let review = review(&document, &camera, 20, 20, &options).expect("a review");
        let image = &review.images[&Pass::Material];
        let centre = (10 * 20 + 10) * 4;
        assert!(image[centre].abs_diff(image[centre + 2]) <= 8, "a broken map shows the slot colour: {:?}", &image[centre..centre + 3]);
        assert!(image[centre] > 100, "and that colour is the light grey clay, not black: {}", image[centre]);
    }

    fn crate_document() -> MeshDocument {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).expect("a box");
        document.add_object("crate", definition, Affine3::IDENTITY).expect("one placement");
        document
    }

    fn camera() -> Camera {
        Camera::orthographic([0.0, 0.0, 5000.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 2000.0).expect("a camera")
    }

    #[test]
    fn a_side_camera_keeps_the_body_in_front() {
        let document = crate_document();
        let side = Camera::orthographic([5000.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 2000.0).expect("a camera");
        let framing = side.framing(100, 100).expect("a framing");
        assert!((framing.project([0.0, 0.0, 0.0]).depth - 5000.0).abs() < 1e-3);
        assert!((framing.project([100.0, 0.0, 0.0]).depth - 4900.0).abs() < 1e-3, "+X is nearer to a camera on +X");
        let render = render_document(&document, &side, 100, 100).expect("a render");
        assert!(render.covered > 0, "a camera beside the crate still sees it");
        assert!(!render.depth_mm[50 * 100 + 50].is_infinite(), "the centre pixel is the near side face");
    }

    #[test]
    fn an_orthographic_band_maps_millimetres_to_pixels_by_hand() {
        let framing = camera().framing(1000, 1000).expect("a framing");
        let centre = framing.project([0.0, 0.0, 0.0]);
        assert!((centre.screen[0] - 500.0).abs() < 1e-4, "{centre:?}");
        assert!((centre.screen[1] - 500.0).abs() < 1e-4, "{centre:?}");
        // 100 mm right and 100 mm up: 50 px each, because 2000 mm is 1000 px.
        let offset = framing.project([100.0, 100.0, 0.0]);
        assert!((offset.screen[0] - 550.0).abs() < 1e-4, "{offset:?}");
        assert!((offset.screen[1] - 450.0).abs() < 1e-4, "screen y grows downwards: {offset:?}");
        // Depth is measured from the eye, so a point on the origin plane is 5000 mm away.
        assert!((offset.depth - 5000.0).abs() < 1e-4, "{offset:?}");
        assert!((framing.project([0.0, 0.0, 50.0]).depth - 4950.0).abs() < 1e-4, "the crate's front face is 50 mm closer");
        assert!((framing.project([0.0, 0.0, 5000.0]).depth).abs() < 1e-4, "a point at the eye is zero deep");
    }

    #[test]
    fn a_perspective_frame_puts_half_the_angle_at_the_edge() {
        let camera = Camera::perspective([0.0, 0.0, 3000.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 60.0).expect("a camera");
        let framing = camera.framing(1000, 1000).expect("a framing");
        let half_height = 3000.0 * (30.0f32).to_radians().tan();
        let edge = framing.project([0.0, half_height, 0.0]);
        assert!((edge.screen[1] - 0.0).abs() < 1e-3, "the 30 degree ray lands on the top edge: {edge:?}");
        assert!((framing.project([0.0, 0.0, 0.0]).screen[0] - 500.0).abs() < 1e-3);
    }

    #[test]
    fn a_planar_face_keeps_one_normal_across_its_fan_triangles() {
        // A flat quad 20 mm above the origin, seen from the front-right-above
        // like the hinge review camera. Every pixel of the top face must carry
        // the same +Y normal; flipping per fan triangle painted half the lid dark.
        let mut document = MeshDocument::new();
        let mut mesh = Mesh::new();
        let a = mesh.add_vertex([-150.0, 20.0, 0.0]);
        let b = mesh.add_vertex([-150.0, 20.0, 196.0]);
        let c = mesh.add_vertex([150.0, 20.0, 196.0]);
        let d = mesh.add_vertex([150.0, 20.0, 0.0]);
        mesh.add_face(&[a, b, c, d]).expect("top quad");
        let definition = document.add_definition("lid-top", mesh).expect("definition");
        document.add_object("lid-top", definition, Affine3::IDENTITY).expect("placement");
        let camera = Camera::orthographic([600.0, 300.0, 600.0], [60.0, 30.0, 60.0], [0.0, 1.0, 0.0], 520.0).expect("camera");
        let render = render_document(&document, &camera, 200, 150).expect("render");
        let mut covered = 0;
        for (index, normal) in render.normals.iter().enumerate() {
            if render.object_ids[index] != NO_OBJECT {
                covered += 1;
                assert!(normal[1] > 0.99, "every top-face pixel looks up: {normal:?}");
            }
        }
        assert!(covered > 300, "the quad fills a sensible part of the frame: {covered}");
    }

    #[test]
    fn a_curved_sheet_interpolates_one_normal_per_pixel() {
        // A three-quad sheet curved towards the camera. Flat shading gives each
        // quad one normal; smooth shading must tilt the normal across a quad. The
        // box test above keeps the other half of the contract: a ninety degree
        // corner stays crisp because its neighbours miss the sixty degree window.
        let mut document = MeshDocument::new();
        let mut mesh = Mesh::new();
        let xs = [-80.0f32, -40.0, 0.0, 40.0, 80.0];
        let zs = [-16.0f32, -4.0, 0.0, -4.0, -16.0];
        let mut bottom = Vec::new();
        let mut top = Vec::new();
        for axis in 0..5 {
            bottom.push(mesh.add_vertex([xs[axis], -60.0, zs[axis]]));
            top.push(mesh.add_vertex([xs[axis], 60.0, zs[axis]]));
        }
        for axis in 0..4 {
            mesh.add_face(&[bottom[axis], bottom[axis + 1], top[axis + 1], top[axis]]).expect("a curved quad");
        }
        let definition = document.add_definition("sheet", mesh).expect("definition");
        document.add_object("sheet", definition, Affine3::IDENTITY).expect("placement");
        let camera = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 200.0).expect("camera");
        let render = render_document(&document, &camera, 200, 200).expect("render");
        let normal_at = |x: usize| {
            let index = 100 * 200 + x;
            assert_ne!(render.object_ids[index], NO_OBJECT, "the sheet covers column {x}");
            render.normals[index]
        };
        let left = normal_at(30);
        let middle = normal_at(50);
        assert!(left[0] < 0.0 && middle[0] < 0.0, "the left half tilts left: {left:?} and {middle:?}");
        assert!((left[0] - middle[0]).abs() > 0.02, "the normal follows the curve inside one quad: {left:?} vs {middle:?}");
    }

    #[test]
    fn the_toon_pass_bands_the_body_and_draws_an_outline() {
        let document = crate_document();
        let options = ReviewOptions { passes: vec![Pass::Toon, Pass::Material], ..ReviewOptions::default() };
        let camera = Camera::orthographic([0.0, 0.0, 5000.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 300.0).expect("a camera");
        let review = review(&document, &camera, 96, 96, &options).expect("a review");
        let toon = &review.images[&Pass::Toon];
        let material = &review.images[&Pass::Material];
        assert_ne!(toon, material, "the toon ramp is not the plain material shade");
        let width = 96usize;
        let background = [options.shade.background[0], options.shade.background[1], options.shade.background[2]];
        let covered = |x: usize, y: usize| {
            let offset = (y * width + x) * 4;
            [toon[offset], toon[offset + 1], toon[offset + 2]] != background
        };
        let luminance = |x: usize, y: usize| {
            let offset = (y * width + x) * 4;
            u32::from(toon[offset]) + u32::from(toon[offset + 1]) + u32::from(toon[offset + 2])
        };
        let mut outline = 0;
        let mut lit = 0;
        for y in 1..95 {
            for x in 1..95 {
                if !covered(x, y) {
                    continue;
                }
                lit += 1;
                if covered(x + 1, y) && luminance(x + 1, y) > luminance(x, y) + 60 {
                    outline += 1;
                }
            }
        }
        assert!(lit > 500, "the crate reaches the toon pass: {lit}");
        assert!(outline > 20, "at least the silhouette is inked: {outline}");
    }

    #[test]
    fn depth_decides_what_is_in_front_whatever_the_placement_order() {
        let mut far_first = MeshDocument::new();
        let definition = far_first.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).expect("a box");
        far_first.add_object("far", definition, Affine3::IDENTITY).expect("far");
        far_first.add_object("near", definition, Affine3::translate([0.0, 0.0, 400.0])).expect("near");
        let mut near_first = MeshDocument::new();
        let definition = near_first.add_definition("crate", Mesh::boxy([100.0, 100.0, 100.0])).expect("a box");
        near_first.add_object("near", definition, Affine3::translate([0.0, 0.0, 400.0])).expect("near");
        near_first.add_object("far", definition, Affine3::IDENTITY).expect("far");

        let first = render_document(&far_first, &camera(), 100, 100).expect("a render");
        let second = render_document(&near_first, &camera(), 100, 100).expect("a render");
        let index = 50 * 100 + 50;
        assert_eq!(first.object_ids[index], 1, "the near crate was placed second");
        assert_eq!(second.object_ids[index], 0, "the near crate was placed first");
        assert!(first.depth_mm[index] < 4700.0, "the near face is 4550 mm away: {}", first.depth_mm[index]);
        assert!((first.depth_mm[index] - 4550.0).abs() < 1e-3, "the front face of the near crate: {}", first.depth_mm[index]);
    }

    #[test]
    fn a_hidden_object_leaves_no_pixels_and_no_depth() {
        let mut document = crate_document();
        let object = document.objects()[0].id;
        document.set_object_visible(object, false).expect("visible flag");
        let render = render_document(&document, &camera(), 64, 64).expect("a render");
        assert_eq!(render.covered, 0);
        assert!(render.object_ids.iter().all(|id| *id == NO_OBJECT));
        assert!(render.object_image().chunks(4).all(|pixel| pixel == [0, 0, 0, 255]));
        assert_eq!(render.depth_image(None).chunks(4).next(), Some(&[0, 0, 0, 255][..]));
    }

    #[test]
    fn the_png_is_written_at_the_requested_size() {
        let document = crate_document();
        let options = ReviewOptions { passes: vec![Pass::Clay, Pass::Wire, Pass::Depth], ..ReviewOptions::default() };
        let review = review(&document, &camera(), 320, 240, &options).expect("a review");
        assert_eq!(review.passes(), vec![Pass::Clay, Pass::Wire, Pass::Depth]);
        let png = review.png(Pass::Clay).expect("encoded").expect("requested");
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 320);
        assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 240);
        assert!(review.png(Pass::ObjectId).expect("lookup").is_none(), "an unrequested pass has no image");
    }

    #[test]
    fn the_wire_pass_draws_edges_a_clay_pass_does_not() {
        let document = crate_document();
        let clay =
            review(&document, &camera(), 200, 200, &ReviewOptions { passes: vec![Pass::Clay], ..ReviewOptions::default() }).expect("a review");
        let options = ReviewOptions { passes: vec![Pass::Wire], ..ReviewOptions::default() };
        let wire = review(&document, &camera(), 200, 200, &options).expect("a review");
        let line = options.line;
        let painted = wire.images[&Pass::Wire].chunks(4).filter(|pixel| pixel[..3] == line).count();
        let in_clay = clay.images[&Pass::Clay].chunks(4).filter(|pixel| pixel[..3] == line).count();
        assert!(painted > 0, "the wire pass paints the cube edges");
        assert_eq!(in_clay, 0, "the clay pass never uses the line colour");
        assert!(painted < 200 * 200 / 2, "only the edges are painted, not the whole body: {painted}");
    }

    #[test]
    fn the_bones_pass_draws_bones_through_the_body() {
        let document = crate_document();
        // A bone runs through the middle of the crate, so every pixel along it is
        // behind the front cover: a depth-tested line would vanish there.
        let options = ReviewOptions {
            passes: vec![Pass::Bones],
            bones: vec![Bone { head: [-200.0, 0.0, 0.0], tail: [200.0, 0.0, 0.0] }],
            ..ReviewOptions::default()
        };
        let review = review(&document, &camera(), 200, 200, &options).expect("a review");
        let image = &review.images[&Pass::Bones];
        let row = 100 * 200;
        let painted: usize = (0..200).filter(|x| image[(row + x) * 4..(row + x) * 4 + 3] == options.bone).count();
        assert!(painted >= 30 && painted <= 60, "the bone spans forty pixels of the middle row: {painted}");
        let total = image.chunks(4).filter(|pixel| pixel[..3] == options.bone).count();
        assert!(total < 200 * 200 / 2, "one bone, not the whole body: {total}");
    }

    #[test]
    fn a_bone_outside_the_frame_leaves_the_picture_alone() {
        let document = crate_document();
        let clay =
            review(&document, &camera(), 128, 128, &ReviewOptions { passes: vec![Pass::Clay], ..ReviewOptions::default() }).expect("a review");
        let options = ReviewOptions {
            passes: vec![Pass::Bones],
            bones: vec![Bone { head: [10_000.0, 0.0, 0.0], tail: [10_000.0, 500.0, 0.0] }],
            ..ReviewOptions::default()
        };
        let bones = review(&document, &camera(), 128, 128, &options).expect("a review");
        assert_eq!(bones.images[&Pass::Bones], clay.images[&Pass::Clay], "an off-frame bone changes nothing");
    }

    #[test]
    fn a_weight_pass_reads_the_binding_from_black_to_white() {
        let mut document = MeshDocument::new();
        let quad = Mesh::from_indexed(&[[-50.0, 0.0, 0.0], [50.0, 0.0, 0.0], [50.0, 100.0, 0.0], [-50.0, 100.0, 0.0]], &[vec![0, 1, 2, 3]])
            .expect("a quad");
        let definition = document.add_definition("quad", quad).expect("a definition");
        document.add_object("quad", definition, Affine3::IDENTITY).expect("a placement");
        let weights = vec![
            WeightedVertex { vertex: VertexId(0), influences: vec![Influence { joint: 0, weight: 1.0 }] },
            WeightedVertex { vertex: VertexId(1), influences: vec![Influence { joint: 0, weight: 1.0 }] },
            WeightedVertex { vertex: VertexId(2), influences: vec![Influence { joint: 1, weight: 1.0 }] },
            WeightedVertex { vertex: VertexId(3), influences: vec![Influence { joint: 1, weight: 1.0 }] },
        ];
        // Joint 0 carries the near edge and joint 1 the far one, so this pass
        // reads a gradient from one to zero across the quad.
        document.set_weights(definition, weights).expect("a full binding");
        let options = ReviewOptions { passes: vec![Pass::Weights], weight_joint: 0, ..ReviewOptions::default() };
        let camera = Camera::orthographic([0.0, 50.0, 5000.0], [0.0, 50.0, 0.0], [0.0, 1.0, 0.0], 200.0).expect("a camera");
        let graded = review(&document, &camera, 100, 100, &options).expect("a review");
        let image = &graded.images[&Pass::Weights];
        // 200 mm over 100 px: the quad covers rows 25 to 75, and joint 0 carries
        // the bottom edge with weight one while joint 1 carries the top.
        let pixel = |y: usize| &image[(y * 100 + 50) * 4..(y * 100 + 50) * 4 + 3];
        let bottom = pixel(72);
        assert!(bottom[0] > 230 && bottom[1] > 220, "the bound edge is white: {bottom:?}");
        let top = pixel(27);
        assert!((180..=220).contains(&top[0]) && top[1] < 60, "the other joint reads red: {top:?}");
        let middle = pixel(50);
        assert!((90..=200).contains(&middle[1]), "the middle is a ramp: {middle:?}");
        // An unbound definition keeps the neutral grey instead of pretending.
        let plain = crate_document();
        let unskinned = review(&plain, &camera, 100, 100, &options).expect("a review");
        let covered = unskinned.images[&Pass::Weights].chunks(4).filter(|pixel| pixel[0] == 96 && pixel[1] == 96 && pixel[2] == 96).count();
        assert!(covered > 0, "an unskinned body shows neutral grey");
    }

    #[test]
    fn a_degenerate_camera_is_refused_before_any_pixel() {
        let error = Camera::orthographic([0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 2000.0).expect_err("no direction");
        assert!(error.message.contains("same point"), "{}", error.message);
        let camera = camera();
        let error = camera.framing(0, 100).expect_err("an empty frame");
        assert!(error.message.contains("frame"), "{}", error.message);
        let parallel = Camera { up: [0.0, 0.0, 1.0], ..camera };
        let error = parallel.framing(100, 100).expect_err("up parallel to the view");
        assert!(error.message.contains("parallel"), "{}", error.message);
    }

    #[test]
    fn an_empty_document_renders_one_flat_background() {
        let document = MeshDocument::new();
        let render = render_document(&document, &camera(), 32, 32).expect("a render");
        assert_eq!(render.covered, 0);
        let clay = render.clay(&Shade::default());
        assert_eq!(clay.len(), 32 * 32 * 4);
        assert_eq!(&clay[..4], &[242, 242, 244, 255]);
        assert!(render.depth_range().is_none());
    }

    // ---- 46-R0: shared base surface sampling, sRGB factor and diagnostics ----

    /// One 1×1 white texel PNG with the given alpha.
    fn white_png(alpha: u8) -> Vec<u8> {
        encode_png(1, 1, &[255, 255, 255, alpha]).expect("a png")
    }

    fn eval_camera() -> Camera {
        Camera::orthographic([0.0, 0.0, 5000.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera")
    }

    /// One evaluation with a front-aligned key light and full ambient, so the
    /// fixed Toon band is one and the rim is zero; the reported colour is just
    /// the shared base surface.
    fn flat_shade() -> Shade {
        Shade { ambient: 1.0, light: [0.0, 0.0, 1.0], background: [3, 5, 7], ..Shade::default() }
    }

    fn center_of(image: &[u8], side: usize) -> [u8; 3] {
        let offset = (side / 2 * side + side / 2) * 4;
        [image[offset], image[offset + 1], image[offset + 2]]
    }

    #[test]
    fn material_and_toon_share_the_same_base_surface_resolution() {
        // Full factor on a white map: both passes read white.
        let mut full = uv_plane();
        let texture = full.add_texture("white", "image/png", white_png(255)).expect("a map");
        full.assign_texture(0, Some(texture)).expect("the base map");
        full.set_material_base_factor(0, Some([1.0, 1.0, 1.0, 1.0])).expect("full factor");
        let full_review = review(&full, &eval_camera(), 32, 32, &ReviewOptions {
            passes: vec![Pass::Material, Pass::Toon],
            shade: flat_shade(),
            ..ReviewOptions::default()
        }).expect("a review");
        assert_eq!(center_of(&full_review.images[&Pass::Material], 32), [255, 255, 255]);
        assert_eq!(center_of(&full_review.images[&Pass::Toon], 32), [255, 255, 255]);

        // Half-strength factor multiplies in linear space; sRGB lands on 188.
        let mut half = uv_plane();
        let texture = half.add_texture("white", "image/png", white_png(255)).expect("a map");
        half.assign_texture(0, Some(texture)).expect("the base map");
        half.set_material_base_factor(0, Some([0.5, 0.5, 0.5, 1.0])).expect("half factor");
        let half_review = review(&half, &eval_camera(), 32, 32, &ReviewOptions {
            passes: vec![Pass::Material, Pass::Toon],
            shade: flat_shade(),
            ..ReviewOptions::default()
        }).expect("a review");
        assert_eq!(center_of(&half_review.images[&Pass::Material], 32), [188, 188, 188]);
        assert_eq!(center_of(&half_review.images[&Pass::Toon], 32), [188, 188, 188]);

        // No texture keeps the old flat-factor behaviour in both passes.
        let flat = uv_plane();
        let mut flat_factor = flat.clone();
        flat_factor.set_material_base_factor(0, Some([0.5, 0.0, 0.0, 1.0])).expect("red factor");
        let flat_review = review(&flat_factor, &eval_camera(), 32, 32, &ReviewOptions {
            passes: vec![Pass::Material, Pass::Toon],
            shade: flat_shade(),
            ..ReviewOptions::default()
        }).expect("a review");
        assert_eq!(center_of(&flat_review.images[&Pass::Material], 32), [188, 0, 0]);
        assert_eq!(center_of(&flat_review.images[&Pass::Toon], 32), [188, 0, 0]);
    }

    #[test]
    fn the_two_by_two_map_reads_atlas_uv_in_both_passes() {
        let document = map_plane();
        let review = review(&document, &eval_camera(), 40, 40, &ReviewOptions {
            passes: vec![Pass::Material, Pass::Toon],
            shade: flat_shade(),
            ..ReviewOptions::default()
        }).expect("a review");
        for pass in [Pass::Material, Pass::Toon] {
            let image = &review.images[&pass];
            let pixel = |x: usize, y: usize| {
                let offset = (y * 40 + x) * 4;
                [image[offset], image[offset + 1], image[offset + 2]]
            };
            let [red, green, blue, yellow] = [pixel(10, 10), pixel(30, 10), pixel(10, 30), pixel(30, 30)];
            assert!(red[0] > red[1].max(red[2]), "{pass:?} top-left is red: {red:?}");
            assert!(green[1] > green[0].max(green[2]), "{pass:?} top-right is green: {green:?}");
            assert!(blue[2] > blue[0].max(blue[1]), "{pass:?} bottom-left is blue: {blue:?}");
            assert!(yellow[0] > yellow[2] && yellow[1] > yellow[2], "{pass:?} bottom-right is yellow: {yellow:?}");
        }
    }

    #[test]
    fn changing_only_the_base_rgb_moves_shading_but_not_id_depth_or_normal() {
        let mut green = uv_plane();
        let green_map = green.add_texture("g", "image/png", encode_png(1, 1, &[0, 255, 0, 255]).expect("png")).expect("map");
        green.assign_texture(0, Some(green_map)).expect("base");
        let mut red = uv_plane();
        let red_map = red.add_texture("r", "image/png", encode_png(1, 1, &[255, 0, 0, 255]).expect("png")).expect("map");
        red.assign_texture(0, Some(red_map)).expect("base");
        let options = ReviewOptions { passes: vec![Pass::Material, Pass::Toon], shade: flat_shade(), ..ReviewOptions::default() };
        let left = evaluate(&green, &eval_camera(), 32, 32, &options, &StyleOverrides::inherited()).expect("left");
        let right = evaluate(&red, &eval_camera(), 32, 32, &options, &StyleOverrides::inherited()).expect("right");
        // Identity, depth, material, normal and uv are geometry facts and must be identical.
        assert_eq!(left.frame.inner.object_ids, right.frame.inner.object_ids);
        assert_eq!(left.frame.inner.depth_mm, right.frame.inner.depth_mm);
        assert_eq!(left.frame.inner.materials, right.frame.inner.materials);
        assert_eq!(left.frame.inner.normals, right.frame.inner.normals);
        assert_ne!(left.review.images[&Pass::Material], right.review.images[&Pass::Material]);
        assert_ne!(left.review.images[&Pass::Toon], right.review.images[&Pass::Toon]);
    }

    #[test]
    fn missing_and_broken_textures_record_a_diagnostic_instead_of_painting_white() {
        let mut document = uv_plane();
        let broken = document
            .add_texture("broken", "image/png", [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 9, 9].to_vec())
            .expect("a map");
        document.assign_texture(0, Some(broken)).expect("broken base");
        document.add_material("ghost", "#808080").expect("second slot");
        // Slot 1 binds no texture at all; that records `Unbound`, distinct from a
        // declared index that dangles (the defensive `Missing` branch).
        document.assign_texture(1, None).expect("no texture");
        let good = document.add_texture("good", "image/png", white_png(255)).expect("a good map");
        document.add_material("good", "#808080").expect("third slot");
        document.assign_texture(2, Some(good)).expect("good base");

        let options = ReviewOptions { passes: vec![Pass::Material], shade: flat_shade(), ..ReviewOptions::default() };
        let evaluated = evaluate(&document, &eval_camera(), 20, 20, &options, &StyleOverrides::inherited()).expect("evaluate");
        let diagnostics = evaluated.frame.texture_diagnostics();
        let base = |slot: u16| diagnostics.iter().find(|record| record.slot == slot && record.channel == TextureUsage::Base);
        assert!(matches!(base(0).expect("slot 0").status, TextureStatus::Undecodable { .. }));
        assert!(matches!(base(1).expect("slot 1").status, TextureStatus::Unbound));
        assert!(matches!(base(2).expect("slot 2").status, TextureStatus::Ok { width: 1, height: 1 }));
        // A broken map falls back to the slot colour rather than white or a crash.
        let image = &evaluated.review.images[&Pass::Material];
        let centre = (10 * 20 + 10) * 4;
        assert!(image[centre].abs_diff(image[centre + 2]) <= 8, "broken map shows the slot colour: {:?}", &image[centre..centre + 3]);
        assert!(image[centre] > 100, "that colour is not black: {}", image[centre]);
    }

    // ---- 46-R1: one evaluation yields the review and the authoritative frame ----

    #[test]
    fn evaluate_returns_review_and_authoritative_frame_from_one_pass() {
        let document = uv_plane();
        let options = ReviewOptions {
            passes: vec![Pass::Material, Pass::Normals, Pass::Depth, Pass::ObjectId],
            shade: flat_shade(),
            ..ReviewOptions::default()
        };
        let evaluated = evaluate(&document, &eval_camera(), 32, 32, &options, &StyleOverrides::inherited()).expect("evaluate");
        assert_eq!(evaluated.review.covered, evaluated.frame.covered());
        assert_eq!(evaluated.frame.len(), 32 * 32);
        let centre = 16 * 32 + 16;
        assert!(evaluated.frame.covered_at(centre));
        assert_eq!(evaluated.frame.object_at(centre), 0);
        assert_eq!(evaluated.frame.material_at(centre), 0);
        assert!(evaluated.frame.depth_at(centre).is_finite());
        let normal = evaluated.frame.normal_at(centre);
        assert!(normal.iter().any(|component| component.abs() > 0.5));
        assert!(evaluated.frame.uv_at(centre).is_some());
        assert_ne!(evaluated.frame.tangent_sign_at(centre), 0.0);
        assert_eq!(evaluated.frame.normal_source_at(centre), NormalSource::GeometryFallback);
        assert!(evaluated.frame.blend_fragments_at(centre).is_empty());
        // Every outline pixel sits on real geometry; the outline adds no coverage.
        for index in 0..evaluated.frame.len() {
            if evaluated.frame.outline_at(index) {
                assert!(evaluated.frame.covered_at(index), "outline pixel {index} is real geometry");
            }
        }
    }

    #[test]
    fn style_overrides_inherit_source_flags_and_replace_them_in_one_evaluation() {
        // A back-facing triangle, single-sided and opaque by source.
        let mut document = triangle_document(0.0, true, "#ff0000", Some([1.0, 0.0, 0.0, 1.0]));
        let inherited = evaluate(&document, &eval_camera(), 32, 32, &ReviewOptions::default(), &StyleOverrides::inherited()).expect("inherited");
        let binding = inherited.frame.surface_binding(0).expect("a binding");
        assert_eq!(binding.side_source, ValueSource::Inherited);
        assert_eq!(binding.mode_source, ValueSource::Inherited);
        assert!(!binding.double_sided);
        assert_eq!(binding.alpha_mode, media_mesh::MaterialAlphaMode::Opaque);
        let centre = 16 * 32 + 16;
        assert!(!inherited.frame.covered_at(centre), "single-sided back face is culled");

        let overrides = StyleOverrides {
            double_sided: Some(true),
            alpha_mode: Some(media_mesh::MaterialAlphaMode::Blend),
            alpha_cutoff: Some(0.45),
        };
        let replaced = evaluate(&document, &eval_camera(), 32, 32, &ReviewOptions::default(), &overrides).expect("replaced");
        let binding = replaced.frame.surface_binding(0).expect("a binding");
        assert_eq!(binding.side_source, ValueSource::Overridden);
        assert_eq!(binding.mode_source, ValueSource::Overridden);
        assert_eq!(binding.cutoff_source, ValueSource::Overridden);
        assert!(binding.double_sided);
        assert_eq!(binding.alpha_mode, media_mesh::MaterialAlphaMode::Blend);
        assert_eq!(binding.alpha_cutoff, 0.45);
        assert!(replaced.frame.covered_at(centre), "the double-sided override shows the face");

        let bad = StyleOverrides { alpha_cutoff: Some(1.5), ..StyleOverrides::default() };
        assert!(bad.validate().is_err(), "an out-of-range cutoff is refused");
    }

    #[test]
    fn mask_cutoff_0_45_steps_and_zero_alpha_leaves_no_ghost() {
        let far = triangle_document(0.0, false, "#0000ff", Some([0.0, 0.0, 1.0, 1.0]));
        let far_definition = far.definitions()[0].id;
        let mut document = triangle_document(100.0, false, "#ff0000", Some([1.0, 0.0, 0.0, 1.0]));
        document.add_material("far", "#0000ff").expect("far slot");
        document.set_material_base_factor(1, Some([0.0, 0.0, 1.0, 1.0])).expect("blue factor");
        let mut far_mesh = far.definition_mesh(far_definition).expect("far mesh").clone();
        let far_face = far_mesh.faces().next().expect("far face").id;
        far_mesh.set_material(far_face, 1).expect("far slot");
        let far_definition_new = document.add_definition("far", far_mesh).expect("far definition");
        document.add_object("far", far_definition_new, Affine3::IDENTITY).expect("far placement");
        document.set_material_surface(0, media_mesh::MaterialAlphaMode::Mask, 0.45, false).expect("mask 0.45");

        for alpha in [0.0, 0.44, 0.45, 0.46, 1.0] {
            document.set_material_base_factor(0, Some([1.0, 0.0, 0.0, alpha])).expect("alpha");
            let evaluated = evaluate(&document, &eval_camera(), 32, 32, &ReviewOptions::default(), &StyleOverrides::inherited()).expect("evaluate");
            let centre = 16 * 32 + 16;
            let kept = alpha >= 0.45;
            if kept {
                assert_eq!(evaluated.frame.material_at(centre), 0, "alpha {alpha}: the near red fragment wins");
                assert_eq!(evaluated.frame.object_at(centre), 0, "alpha {alpha}: near object owns the pixel");
            }
            else {
                // The discarded near fragment leaves no ghost: the far opaque blue
                // still owns the pixel, and the near slot/id do not appear.
                assert_eq!(evaluated.frame.material_at(centre), 1, "alpha {alpha}: discarded near leaves no ghost material");
                assert_eq!(evaluated.frame.object_at(centre), 1, "alpha {alpha}: discarded near leaves no ghost object");
                assert!(evaluated.frame.depth_at(centre).is_finite(), "alpha {alpha}: the far fragment still lands");
            }
        }
    }

    #[test]
    fn opaque_mode_ignores_the_base_map_alpha() {
        let mut document = uv_plane();
        let texture = document.add_texture("see", "image/png", white_png(0)).expect("transparent map");
        document.assign_texture(0, Some(texture)).expect("base map");
        document.set_material_surface(0, media_mesh::MaterialAlphaMode::Opaque, 0.5, false).expect("opaque");
        let evaluated = evaluate(&document, &eval_camera(), 32, 32, &ReviewOptions { passes: vec![Pass::Material], ..ReviewOptions::default() }, &StyleOverrides::inherited()).expect("evaluate");
        let centre = 16 * 32 + 16;
        assert!(evaluated.frame.covered_at(centre), "opaque keeps the pixel despite zero map alpha");
        let image = &evaluated.review.images[&Pass::Material];
        let offset = centre * 4;
        assert!(image[offset] > 100, "the opaque body is not the background: {}", image[offset]);
    }

    // ---- 46-R-A2: a zero-alpha BLEND contributes no visibility ----

    /// Two aligned triangles: a near layer at z=100 and a far layer at z=0.
    /// The near layer keeps slot 0 / object 0; the far layer uses slot 1 /
    /// object 1, matching the existing mask test's object and material ids.
    fn two_layer_document(
        near_factor: [f32; 4],
        near_mode: media_mesh::MaterialAlphaMode,
        far_color: &str,
        far_factor: [f32; 4],
        far_mode: media_mesh::MaterialAlphaMode,
    ) -> MeshDocument {
        let mut document = triangle_document(100.0, false, "#ff0000", Some(near_factor));
        document.set_material_surface(0, near_mode, 0.45, false).expect("near surface");
        let far = triangle_document(0.0, false, far_color, Some(far_factor));
        let far_definition = far.definitions()[0].id;
        document.add_material("far", far_color).expect("far slot");
        document.set_material_base_factor(1, Some(far_factor)).expect("far factor");
        let mut far_mesh = far.definition_mesh(far_definition).expect("far mesh").clone();
        let far_face = far_mesh.faces().next().expect("far face").id;
        far_mesh.set_material(far_face, 1).expect("far slot");
        let far_definition_new = document.add_definition("far", far_mesh).expect("far definition");
        document.add_object("far", far_definition_new, Affine3::IDENTITY).expect("far placement");
        document.set_material_surface(1, far_mode, 0.45, false).expect("far surface");
        document
    }

    #[test]
    fn zero_alpha_blend_leaves_no_pixel_surface_at_all() {
        let mut document = triangle_document(0.0, false, "#ff0000", Some([1.0, 0.0, 0.0, 0.0]));
        document.set_material_surface(0, media_mesh::MaterialAlphaMode::Blend, 0.45, false).expect("blend");
        let options = ReviewOptions { passes: vec![Pass::Material], shade: flat_shade(), ..ReviewOptions::default() };
        let evaluated = evaluate(&document, &eval_camera(), 32, 32, &options, &StyleOverrides::inherited()).expect("evaluate");
        let centre = 16 * 32 + 16;
        assert!(!evaluated.frame.covered_at(centre), "a transparent blend leaves no coverage");
        assert_eq!(evaluated.frame.object_at(centre), NO_OBJECT);
        assert_eq!(evaluated.frame.material_at(centre), NO_MATERIAL);
        assert!(evaluated.frame.depth_at(centre).is_infinite());
        assert!(evaluated.frame.blend_fragments_at(centre).is_empty());
        let image = &evaluated.review.images[&Pass::Material];
        assert_eq!(center_of(image, 32), [3, 5, 7], "the background shows through");
    }

    #[test]
    fn zero_alpha_blend_over_opaque_back_reveals_the_back_layer() {
        let document = two_layer_document(
            [1.0, 0.0, 0.0, 0.0],
            media_mesh::MaterialAlphaMode::Blend,
            "#0000ff",
            [0.0, 0.0, 1.0, 1.0],
            media_mesh::MaterialAlphaMode::Opaque,
        );
        let options = ReviewOptions { passes: vec![Pass::Material], shade: flat_shade(), ..ReviewOptions::default() };
        let evaluated = evaluate(&document, &eval_camera(), 32, 32, &options, &StyleOverrides::inherited()).expect("evaluate");
        let centre = 16 * 32 + 16;
        assert!(evaluated.frame.covered_at(centre), "the opaque back still lands");
        assert_eq!(evaluated.frame.object_at(centre), 1, "hit the back object, not the transparent near layer");
        assert_eq!(evaluated.frame.material_at(centre), 1, "hit the back material slot");
        assert!(evaluated.frame.depth_at(centre).is_finite());
        assert!(evaluated.frame.blend_fragments_at(centre).is_empty());
        let image = &evaluated.review.images[&Pass::Material];
        assert_eq!(center_of(image, 32), [0, 0, 255], "the opaque back colour shows through");
    }

    #[test]
    fn zero_alpha_blend_over_a_valid_blend_reads_the_valid_layer() {
        let document = two_layer_document(
            [1.0, 0.0, 0.0, 0.0],
            media_mesh::MaterialAlphaMode::Blend,
            "#0000ff",
            [0.0, 0.0, 1.0, 0.6],
            media_mesh::MaterialAlphaMode::Blend,
        );
        let options = ReviewOptions { passes: vec![Pass::Material], shade: flat_shade(), ..ReviewOptions::default() };
        let evaluated = evaluate(&document, &eval_camera(), 32, 32, &options, &StyleOverrides::inherited()).expect("evaluate");
        let centre = 16 * 32 + 16;
        assert!(evaluated.frame.covered_at(centre), "the valid blend still lands");
        assert_eq!(evaluated.frame.object_at(centre), 1, "read the later valid blend layer");
        assert_eq!(evaluated.frame.material_at(centre), 1);
        let layers = evaluated.frame.blend_fragments_at(centre);
        assert_eq!(layers.len(), 1, "the dropped zero-alpha layer is not recorded");
        assert_eq!(layers[0].object, 1);
        assert_eq!(layers[0].material, 1);
        assert!(layers[0].alpha > 0.0);
    }

    #[test]
    fn two_zero_alpha_blend_layers_leave_no_hit() {
        let document = two_layer_document(
            [1.0, 0.0, 0.0, 0.0],
            media_mesh::MaterialAlphaMode::Blend,
            "#0000ff",
            [0.0, 0.0, 1.0, 0.0],
            media_mesh::MaterialAlphaMode::Blend,
        );
        let options = ReviewOptions { passes: vec![Pass::Material], shade: flat_shade(), ..ReviewOptions::default() };
        let evaluated = evaluate(&document, &eval_camera(), 32, 32, &options, &StyleOverrides::inherited()).expect("evaluate");
        let centre = 16 * 32 + 16;
        assert!(!evaluated.frame.covered_at(centre), "neither transparent blend leaves a hit");
        assert_eq!(evaluated.frame.object_at(centre), NO_OBJECT);
        assert_eq!(evaluated.frame.material_at(centre), NO_MATERIAL);
        assert!(evaluated.frame.depth_at(centre).is_infinite());
        assert!(evaluated.frame.blend_fragments_at(centre).is_empty());
    }

    #[test]
    fn view_direction_is_per_pixel_in_perspective_and_constant_in_orthographic() {
        let document = uv_plane();
        let options = ReviewOptions { passes: vec![Pass::Normals], ..ReviewOptions::default() };
        let perspective = Camera::perspective([0.0, 0.0, 60.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 30.0).expect("a pinhole camera");
        let evaluated = evaluate(&document, &perspective, 32, 32, &options, &StyleOverrides::inherited()).expect("evaluate");
        let frame = &evaluated.frame;
        let centre = 16 * 32 + 16;
        let edge = 16 * 32 + 8;
        assert!(frame.covered_at(centre) && frame.covered_at(edge));
        let centre_pos = frame.position_at(centre).expect("a position");
        let edge_pos = frame.position_at(edge).expect("a position");
        // The plane is z = 0 and spans ±10 mm; the recovered positions sit on it.
        assert!(centre_pos[2].abs() < 1e-3 && edge_pos[2].abs() < 1e-3, "{centre_pos:?} {edge_pos:?}");
        let centre_view = frame.view_direction_at(centre).expect("a view");
        let edge_view = frame.view_direction_at(edge).expect("a view");
        let expected = normalize3(sub3(perspective.eye, centre_pos)).expect("unit");
        for axis in 0..3 {
            assert!((centre_view[axis] - expected[axis]).abs() < 1e-5, "centre view equals eye - P");
        }
        let angle = dot3(centre_view, edge_view).clamp(-1.0, 1.0).acos().to_degrees();
        assert!(angle > 0.5, "two pixels of one plane see different directions: {angle}°");
        // Half vector follows the per-pixel view: H = normalize(L + V).
        let light = normalize3([0.3, 0.8, 0.5]).expect("a light");
        let half = frame.half_vector_at(edge, light).expect("a half vector");
        let expected_half = normalize3(add3(light, edge_view)).expect("unit");
        for axis in 0..3 {
            assert!((half[axis] - expected_half[axis]).abs() < 1e-5);
        }

        let orthographic = Camera::orthographic([0.0, 0.0, 500.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a parallel camera");
        let parallel = evaluate(&document, &orthographic, 32, 32, &options, &StyleOverrides::inherited()).expect("evaluate");
        let frame = &parallel.frame;
        let left = frame.view_direction_at(edge).expect("a view");
        let right = frame.view_direction_at(centre).expect("a view");
        for axis in 0..3 {
            assert!((left[axis] - right[axis]).abs() < 1e-6, "a parallel frame keeps one direction");
        }
        assert!((left[2] - 1.0).abs() < 1e-6, "a parallel frame looks straight down +Z: {left:?}");
    }

    #[test]
    fn the_tangent_is_world_space_and_mirrored_uv_flips_its_handedness() {
        let document = uv_plane();
        let camera = Camera::orthographic([300.0, 200.0, 400.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 20.0).expect("a camera");
        let options = ReviewOptions { passes: vec![Pass::Normals], ..ReviewOptions::default() };
        let evaluated = evaluate(&document, &camera, 32, 32, &options, &StyleOverrides::inherited()).expect("evaluate");
        let centre = 16 * 32 + 16;
        let tangent = normalize3(evaluated.frame.tangent_at(centre)).expect("a tangent");
        // u grows with world +X, so the tangent of the quad is world +X whatever
        // the camera does; a camera-space tangent would not be axis aligned.
        assert!(
            (tangent[0] - 1.0).abs() < 1e-4 && tangent[1].abs() < 1e-4 && tangent[2].abs() < 1e-4,
            "tangent is world +X: {tangent:?}"
        );
        assert_eq!(evaluated.frame.tangent_sign_at(centre), 1.0);

        // Mirror u: the same quad runs u from 1 to 0 along +X, so dP/du is -X and
        // the determinant sign flips; N x T times that sign still gives +Y.
        let mut mesh =
            Mesh::from_indexed(&[[-10.0, -10.0, 0.0], [10.0, -10.0, 0.0], [10.0, 10.0, 0.0], [-10.0, 10.0, 0.0]], &[vec![0, 1, 2, 3]])
                .expect("a quad");
        for (corner, uv) in [(0usize, [1.0f32, 0.0f32]), (1, [0.0, 0.0]), (2, [0.0, 1.0]), (3, [1.0, 1.0])] {
            mesh.set_corner_uv(FaceId(0), corner, uv).expect("a uv");
        }
        let mut mirrored = MeshDocument::new();
        let definition = mirrored.add_definition("mirror", mesh).expect("a plane");
        mirrored.add_object("mirror", definition, Affine3::IDENTITY).expect("a placement");
        let evaluated = evaluate(&mirrored, &camera, 32, 32, &options, &StyleOverrides::inherited()).expect("evaluate");
        let tangent = normalize3(evaluated.frame.tangent_at(centre)).expect("a tangent");
        assert!((tangent[0] + 1.0).abs() < 1e-4, "mirrored u reverses the tangent: {tangent:?}");
        assert_eq!(evaluated.frame.tangent_sign_at(centre), -1.0);
    }
}
