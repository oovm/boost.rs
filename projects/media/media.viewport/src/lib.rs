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
use media_mesh::{Influence, MeshDocument, VertexId, WeightedVertex};
use media_types::Error;
use serde::{Deserialize, Serialize};

pub mod lighting;
pub mod observation;
pub use lighting::{
    DirectionalLight, Exposure, LightingFrame, LightingRig, ShadowMap, SurfaceLook, SurfacePrint, render_shadow_map, shade_document,
};
pub use observation::{FrameToken, GridFrame, PickResult, pick_document};

/// Largest frame side this build will rasterise; a bigger request is refused
/// before any memory is reserved.
pub const MAX_FRAME_SIDE: u32 = 8192;

/// Object id reported for a pixel no geometry reached.
pub const NO_OBJECT: u32 = u32::MAX;

/// Material slot reported for a pixel no face reached.
pub const NO_MATERIAL: u16 = u16::MAX;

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

/// One fragment kept for the material pass so powered blending and masking do
/// not rely on the single nearest-depth pass used by clay and object ids.
#[derive(Clone, Copy, Debug)]
struct MaterialFragment {
    depth: f32,
    material: u16,
    normal: Vec3,
    uv: Option<[f32; 2]>,
    tangent: Vec3,
}

/// Parsed surface contract of one material slot.
#[derive(Clone, Copy, Debug)]
struct SurfaceInfo {
    alpha_mode: media_mesh::MaterialAlphaMode,
    alpha_cutoff: f32,
    double_sided: bool,
    color: [f32; 4],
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
    /// Tangent per pixel in camera space, derived from the triangle's uv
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
        let surfaces: Vec<SurfaceInfo> = document.materials().iter().map(surface_info).collect();
        let maps = slot_maps(document);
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
                let (rgb, _) = shade_material_fragment(
                    &fragment,
                    &surfaces,
                    &maps,
                    self.camera,
                    light,
                    ambient,
                    half,
                );
                color = rgb;
            }
            let mut layers = blends.clone();
            layers.sort_by(|a, b| b.depth.partial_cmp(&a.depth).unwrap_or(std::cmp::Ordering::Equal));
            for fragment in &layers {
                let (rgb, alpha) = shade_material_fragment(
                    fragment,
                    &surfaces,
                    &maps,
                    self.camera,
                    light,
                    ambient,
                    half,
                );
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

    /// Cel shading with a three-band ramp, a small rim light and outlines at
    /// object boundaries. Texture maps are deliberately ignored: this pass
    /// judges form and silhouette, so a missing atlas cannot hide a modelling
    /// problem behind a pattern.
    #[must_use]
    pub fn toon(&self, document: &MeshDocument, options: &Shade) -> Vec<u8> {
        let palette: Vec<Option<[u8; 3]>> = document.materials().iter().map(|slot| parse_hex(&slot.color)).collect();
        let light = normalize3(options.light).unwrap_or([0.0, 1.0, 0.0]);
        let view = normalize3(sub3(self.camera.eye, self.camera.target)).unwrap_or([0.0, 0.0, 1.0]);
        let mut image = Vec::with_capacity(self.depth_mm.len() * 4);
        for index in 0..self.depth_mm.len() {
            if self.object_ids[index] == NO_OBJECT {
                image.extend_from_slice(&[options.background[0], options.background[1], options.background[2], 255]);
                continue;
            }
            let base = palette.get(self.materials[index] as usize).copied().flatten().unwrap_or(options.clay);
            let normal = self.normals[index];
            let facing = dot3(normal, light).max(0.0);
            let band = if facing > 0.6 {
                1.0
            }
            else if facing > 0.24 {
                0.84
            }
            else {
                0.66
            };
            let rim = (1.0 - dot3(normal, view).abs()).powi(3) * 0.18;
            let intensity = (band + rim).clamp(0.0, 1.12);
            image.extend_from_slice(&[channel(base[0], intensity), channel(base[1], intensity), channel(base[2], intensity), 255]);
        }
        let width = self.width as usize;
        let ink = [26u8, 28, 34];
        for y in 0..self.height as usize {
            for x in 0..width {
                let index = y * width + x;
                let id = self.object_ids[index];
                if id == NO_OBJECT {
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

    /// Turns a camera-space direction into a world-space one.
    ///
    /// The camera basis stores its axes in world space as columns, so a camera
    /// vector is the same combination of those columns.
    fn tangent_in_world(&self, velocity: Vec3) -> Vec3 {
        let Some(basis) = self.camera.basis()
        else {
            return velocity;
        };
        add3(add3(scale3(basis.m.x, velocity[0]), scale3(basis.m.y, velocity[1])), scale3(basis.m.z, velocity[2]))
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
    render_document_with(document, camera, width, height, None)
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
        covered: 0,
        extent_mm: length3(document.evaluated_world_bounds()?.size()).max(1.0),
        material_opaque: vec![None; pixels],
        material_opaque_depth: vec![f32::INFINITY; pixels],
        material_blends: vec![Vec::new(); pixels],
    };
    let surfaces: Vec<SurfaceInfo> = document.materials().iter().map(surface_info).collect();
    let maps = slot_maps(document);
    for object in document.objects() {
        if !object.visible {
            continue;
        }
        let Some(mesh) = document.evaluated_mesh(object.definition)?
        else {
            continue;
        };
        let transform = object.transform;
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
            let mut corners: Vec<(Vec3, Vec3, Option<[f32; 2]>, Option<f32>)> = Vec::with_capacity(face.vertices.len());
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
            let material = object.material_overrides.get(&face.material).copied().unwrap_or(face.material);
            let surface = surfaces.get(material as usize).copied().unwrap_or(SurfaceInfo {
                alpha_mode: media_mesh::MaterialAlphaMode::Opaque,
                alpha_cutoff: 0.5,
                double_sided: false,
                color: [0.5, 0.5, 0.5, 1.0],
            });
            if flip && !surface.double_sided {
                continue;
            }
            for (corner, id) in face.vertices.iter().enumerate() {
                let Some(point) = world.get(&id.0)
                else {
                    continue;
                };
                let weight = binding.as_ref().map(|map| map.get(&id.0).copied().unwrap_or(0.0));
                let (corner_normal, _) = if let Some(authored) = mesh.corner_normal(face.id, corner) {
                    let world = normalize3(transform.apply_vector(authored)).unwrap_or(authored);
                    (world, true)
                }
                else {
                    let smoothed = smooth_normal(incident.get(&id.0).map_or(&[][..], Vec::as_slice), raw);
                    (smoothed, false)
                };
                let corner_normal = if flip { scale3(corner_normal, -1.0) } else { corner_normal };
                corners.push((*point, corner_normal, mesh.corner_uv(face.id, corner), weight));
            }
            let polygon: Vec<CameraVertex> = corners
                .iter()
                .map(|(point, corner_normal, uv, weight)| CameraVertex {
                    camera: framing.camera_point(*point),
                    normal: *corner_normal,
                    uv: *uv,
                    weight: *weight,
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
                    material,
                    &surfaces,
                    &maps,
                );
            }
        }
    }
    Ok(render)
}

/// Renders one document and returns the requested passes as RGBA8 images.
pub fn review(document: &MeshDocument, camera: &Camera, width: u32, height: u32, options: &ReviewOptions) -> Result<Review, Error> {
    let weight_joint = if options.passes.contains(&Pass::Weights) { Some(options.weight_joint) } else { None };
    let render = render_document_with(document, camera, width, height, weight_joint)?;
    let mut images = BTreeMap::new();
    for pass in &options.passes {
        let image = match pass {
            Pass::Clay => render.clay(&options.shade),
            Pass::Checker => render.checker(&options.shade),
            Pass::Material => render.material(document, &options.shade),
            Pass::Toon => render.toon(document, &options.shade),
            Pass::Bones => render.bones(options),
            Pass::Weights => render.weight_image(),
            Pass::Wire => render.wire(document, options),
            Pass::Normals => render.normal_image(),
            Pass::Depth => render.depth_image(options.depth_range),
            Pass::ObjectId => render.object_image(),
        };
        images.insert(*pass, image);
    }
    Ok(Review { width, height, covered: render.covered, images })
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
}

fn camera_vertex(framing: &Framing, world: Vec3) -> CameraVertex {
    CameraVertex { camera: framing.camera_point(world), normal: [0.0; 3], uv: None, weight: None }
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
            out.push(CameraVertex { camera: lerp3(current.camera, next.camera, t), normal: current.normal, uv, weight });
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
    surfaces: &[SurfaceInfo],
    maps: &[SlotMaps],
) {
    let pa = framing.project_camera(a.camera);
    let pb = framing.project_camera(b.camera);
    let pc = framing.project_camera(c.camera);
    let area = (pb.screen[0] - pa.screen[0]) * (pc.screen[1] - pa.screen[1]) - (pb.screen[1] - pa.screen[1]) * (pc.screen[0] - pa.screen[0]);
    if area.abs() < 1e-6 {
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
    let tangent = match (a.uv, b.uv, c.uv) {
        (Some(ua), Some(ub), Some(uc)) => {
            let edge1 = sub3(b.camera, a.camera);
            let edge2 = sub3(c.camera, a.camera);
            let d1 = [ub[0] - ua[0], ub[1] - ua[1]];
            let d2 = [uc[0] - ua[0], uc[1] - ua[1]];
            let determinant = d1[0] * d2[1] - d2[0] * d1[1];
            if determinant.abs() > 1e-9 { scale3(sub3(scale3(edge1, d2[1]), scale3(edge2, d1[1])), 1.0 / determinant) } else { [0.0, 0.0, 0.0] }
        }
        _ => [0.0, 0.0, 0.0],
    };
    let surface = surfaces.get(material as usize).copied().unwrap_or(SurfaceInfo {
        alpha_mode: media_mesh::MaterialAlphaMode::Opaque,
        alpha_cutoff: 0.5,
        double_sided: false,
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
                && let Some(texel) = sample_map_rgba(base, uv)
            {
                alpha *= (texel[3] / 255.0).clamp(0.0, 1.0);
            }
            if surface.alpha_mode == media_mesh::MaterialAlphaMode::Mask && alpha < surface.alpha_cutoff {
                continue;
            }
            let fragment = MaterialFragment { depth, material, normal: normal_value, uv: uv_value, tangent };
            match surface.alpha_mode {
                media_mesh::MaterialAlphaMode::Blend => {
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
    let cut = CameraVertex { camera: lerp3(segment[0].camera, segment[1].camera, t), normal: [0.0; 3], uv, weight: None };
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

/// `#rgb` or `#rrggbb` to display-space bytes; alpha is ignored.
fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let hex = text.strip_prefix('#')?;
    let pair = |slice: &str| u8::from_str_radix(slice, 16).ok();
    match hex.len() {
        3 => Some([pair(&hex[0..1])? * 17, pair(&hex[1..2])? * 17, pair(&hex[2..3])? * 17]),
        6 | 8 => Some([pair(&hex[0..2])?, pair(&hex[2..4])?, pair(&hex[4..6])?]),
        _ => None,
    }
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
fn parse_color_linear(text: &str) -> Option<[f32; 4]> {
    let hex = text.strip_prefix('#')?;
    let pair = |slice: &str| u8::from_str_radix(slice, 16).ok();
    let (r, g, b, a) = match hex.len() {
        3 => (pair(&hex[0..1])? * 17, pair(&hex[1..2])? * 17, pair(&hex[2..3])? * 17, 255),
        6 | 8 => {
            let r = pair(&hex[0..2])?;
            let g = pair(&hex[2..4])?;
            let b = pair(&hex[4..6])?;
            let a = if hex.len() == 8 { pair(&hex[6..8])? } else { 255 };
            (r, g, b, a)
        }
        _ => return None,
    };
    Some([srgb_byte_to_linear(r), srgb_byte_to_linear(g), srgb_byte_to_linear(b), f32::from(a) / 255.0])
}

fn surface_info(slot: &media_mesh::MaterialSlot) -> SurfaceInfo {
    SurfaceInfo {
        alpha_mode: slot.alpha_mode,
        alpha_cutoff: slot.alpha_cutoff.clamp(0.0, 1.0),
        double_sided: slot.double_sided,
        color: slot.base_color_factor.unwrap_or_else(|| parse_color_linear(&slot.color).unwrap_or([0.5, 0.5, 0.5, 1.0])),
    }
}

/// Pixel budget one review pass may spend on a single embedded texture.
///
/// A preview is not a batch job, so a map whose header claims more than this
/// is left undecoded and the slot colour shows instead.
const TEXTURE_LIMITS: media_image::DecodeLimits = media_image::DecodeLimits::pixel_budget(1 << 24);

/// One texel of a map at an atlas uv, as display bytes.
///
/// The atlas's `v` axis points up while an image's first row is its top, so the
/// row is flipped here exactly once, by the same convention the glTF writer
/// flips on the way out. `u` and `v` wrap, which matches the repeat sampler the
/// file carries.
fn sample_map(map: &media_image::Bitmap, uv: [f32; 2]) -> Option<[u8; 3]> {
    let texel = sample_map_linear(map, uv)?;
    Some([(texel[0] * 255.0).round() as u8, (texel[1] * 255.0).round() as u8, (texel[2] * 255.0).round() as u8])
}

/// One texel of a map at an atlas uv, as `0..=1` components.
fn sample_map_linear(map: &media_image::Bitmap, uv: [f32; 2]) -> Option<[f32; 3]> {
    let texel = sample_map_rgba(map, uv)?;
    Some([texel[0] / 255.0, texel[1] / 255.0, texel[2] / 255.0])
}

fn sample_map_rgba(map: &media_image::Bitmap, uv: [f32; 2]) -> Option<[f32; 4]> {
    if map.width == 0 || map.height == 0 || map.rgba.len() < (map.width as usize) * (map.height as usize) * 4 {
        return None;
    }
    let u = uv[0] - uv[0].floor();
    let v = uv[1] - uv[1].floor();
    let x = u * map.width as f32 - 0.5;
    let y = (1.0 - v) * map.height as f32 - 0.5;
    Some(map.sample(x, y))
}

/// Base-colour texel decoded from sRGB bytes to linear RGB, keeping alpha linear.
fn sample_map_base_linear(map: &media_image::Bitmap, uv: [f32; 2]) -> Option<[f32; 4]> {
    let texel = sample_map_rgba(map, uv)?;
    Some([
        srgb_byte_to_linear(texel[0].round().clamp(0.0, 255.0) as u8),
        srgb_byte_to_linear(texel[1].round().clamp(0.0, 255.0) as u8),
        srgb_byte_to_linear(texel[2].round().clamp(0.0, 255.0) as u8),
        (texel[3] / 255.0).clamp(0.0, 1.0),
    ])
}

#[allow(clippy::too_many_arguments)]
fn shade_material_fragment(
    fragment: &MaterialFragment,
    surfaces: &[SurfaceInfo],
    maps: &[SlotMaps],
    camera: Camera,
    light: Vec3,
    ambient: f32,
    half: Vec3,
) -> ([f32; 3], f32) {
    let surface = surfaces.get(fragment.material as usize).copied().unwrap_or(SurfaceInfo {
        alpha_mode: media_mesh::MaterialAlphaMode::Opaque,
        alpha_cutoff: 0.5,
        double_sided: false,
        color: [0.5, 0.5, 0.5, 1.0],
    });
    let slot = maps.get(fragment.material as usize);
    let mut base = [surface.color[0], surface.color[1], surface.color[2]];
    let mut alpha = surface.color[3];
    if let (Some(uv), Some(map)) = (fragment.uv, slot.and_then(|slot| slot.base.as_ref()))
        && let Some(texel) = sample_map_base_linear(map, uv)
    {
        for axis in 0..3 {
            base[axis] *= texel[axis];
        }
        alpha *= texel[3];
    }
    let mut normal = fragment.normal;
    if let (Some(uv), Some(map)) = (fragment.uv, slot.and_then(|slot| slot.normal.as_ref()))
        && let Some(texel) = sample_map_linear(map, uv)
    {
        let tangent = match camera.basis() {
            Some(basis) => add3(
                add3(scale3(basis.m.x, fragment.tangent[0]), scale3(basis.m.y, fragment.tangent[1])),
                scale3(basis.m.z, fragment.tangent[2]),
            ),
            None => fragment.tangent,
        };
        if length3(tangent) > 1e-6
            && let Some(along_u) = normalize3(sub3(tangent, scale3(normal, dot3(normal, tangent))))
        {
            let along_v = cross3(normal, along_u);
            let tilted = add3(
                add3(scale3(along_u, texel[0] * 2.0 - 1.0), scale3(along_v, texel[1] * 2.0 - 1.0)),
                scale3(normal, texel[2] * 2.0 - 1.0),
            );
            normal = normalize3(tilted).unwrap_or(normal);
        }
    }
    let facing = dot3(normal, light).max(0.0);
    let intensity = ambient + (1.0 - ambient) * facing;
    let mut rgb = [base[0] * intensity, base[1] * intensity, base[2] * intensity];
    if let (Some(uv), Some(map)) = (fragment.uv, slot.and_then(|slot| slot.metallic_roughness.as_ref()))
        && let Some(texel) = sample_map_linear(map, uv)
    {
        let roughness = texel[1].clamp(0.04, 1.0);
        let metallic = texel[2].clamp(0.0, 1.0);
        let shininess = (2.0 / roughness.powi(4) - 2.0).clamp(1.0, 2048.0);
        let specular = dot3(normal, half).max(0.0).powf(shininess);
        for axis in 0..3 {
            let albedo = rgb[axis] * (1.0 - metallic * 0.85);
            let tint = base[axis] * metallic + 0.04 * (1.0 - metallic);
            rgb[axis] = albedo + specular * tint;
        }
    }
    (rgb, alpha)
}

/// Decoded maps of one material slot, in the three usages a document names.
#[derive(Default)]
struct SlotMaps {
    base: Option<media_image::Bitmap>,
    normal: Option<media_image::Bitmap>,
    metallic_roughness: Option<media_image::Bitmap>,
}

fn slot_maps(document: &MeshDocument) -> Vec<SlotMaps> {
    document
        .materials()
        .iter()
        .map(|slot| SlotMaps {
            base: decode_map(document, slot.texture),
            normal: decode_map(document, slot.normal_texture),
            metallic_roughness: decode_map(document, slot.metallic_roughness_texture),
        })
        .collect()
}

/// A texture decoded once per pass; a missing or undecodable map answers `None`.
fn decode_map(document: &MeshDocument, index: Option<u16>) -> Option<media_image::Bitmap> {
    let texture = document.textures().get(index? as usize)?;
    media_image::decode_png(&texture.bytes, TEXTURE_LIMITS).ok().map(|image| image.bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_mesh::{FaceId, Mesh};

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
        let camera = Camera::orthographic([0.0, 0.0, 5000.0], [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 40.0).expect("a camera");
        let options = ReviewOptions {
            passes,
            shade: Shade { ambient: 1.0, background: [3, 5, 7], ..Shade::default() },
            ..ReviewOptions::default()
        };
        review(document, &camera, 32, 32, &options).expect("a review").images.remove(&Pass::Material).expect("material pass")
    }

    fn center_pixel(image: &[u8]) -> [u8; 3] {
        let offset = (16 * 32 + 16) * 4;
        [image[offset], image[offset + 1], image[offset + 2]]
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
}
