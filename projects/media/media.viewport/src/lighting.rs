//! Directional key light, hemisphere fill, contact occlusion, parallel-light
//! shadows, printed surfaces and a fixed-then-auto exposure.
//!
//! This is the reference lighting model behind the `G2` acceptance: every
//! channel (base colour, world normal, depth, shadow, occlusion, lit linear,
//! display sRGB) comes from the same rasterised buffers, so a test can look at
//! one channel without confusing it with another.

use geometry::{Aabb3, Vec3, add3, dot3, normalize3, scale3, sub3};
use media_mesh::MeshDocument;
use serde::{Deserialize, Serialize};

use super::{Camera, Error, NO_OBJECT, Projection, Render, linear_to_srgb_byte, render_document};

/// A parallel light: direction points from the scene towards the light.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DirectionalLight {
    /// Unit direction from the scene towards the light; `+Y` is up.
    pub direction: Vec3,
    /// Linear RGB colour of the light.
    pub color: Vec3,
    /// Multiplier applied to `color`.
    pub intensity: f32,
}

impl DirectionalLight {
    /// A white light of intensity 1 whose direction comes from an elevation
    /// above the horizon and an azimuth around `+Y`, both in degrees.
    #[must_use]
    pub fn from_angles(elevation_deg: f32, azimuth_deg: f32) -> Self {
        let elevation = elevation_deg.to_radians();
        let azimuth = azimuth_deg.to_radians();
        let direction = [elevation.cos() * azimuth.sin(), elevation.sin(), elevation.cos() * azimuth.cos()];
        Self { direction, color: [1.0, 1.0, 1.0], intensity: 1.0 }
    }

    /// Elevation of the light above the horizontal plane, in degrees.
    #[must_use]
    pub fn elevation_deg(&self) -> f32 {
        let length = dot3(self.direction, self.direction).sqrt();
        if length <= f32::EPSILON { 0.0 } else { (self.direction[1] / length).clamp(-1.0, 1.0).asin().to_degrees() }
    }

    /// Unit direction towards the light, or `None` for a zero direction.
    #[must_use]
    pub fn unit(&self) -> Option<Vec3> {
        normalize3(self.direction)
    }
}

/// Surface appearance of one material slot: linear base colour, roughness and
/// dielectric specular strength. Plastic, wood and paper are the three presets.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SurfaceLook {
    /// Linear RGB base colour.
    pub base_color: Vec3,
    /// Roughness in `0..=1`; higher is broader and dimmer highlights.
    pub roughness: f32,
    /// Dielectric specular strength in `0..=1`.
    pub specular: f32,
}

impl SurfaceLook {
    /// Smooth plastic: tight, bright dielectric highlight.
    #[must_use]
    pub fn plastic(base_color: Vec3) -> Self {
        Self { base_color, roughness: 0.25, specular: 0.5 }
    }
    /// Satin wood: medium highlight.
    #[must_use]
    pub fn wood(base_color: Vec3) -> Self {
        Self { base_color, roughness: 0.55, specular: 0.25 }
    }
    /// Matte paper: broad, weak highlight.
    #[must_use]
    pub fn paper(base_color: Vec3) -> Self {
        Self { base_color, roughness: 0.9, specular: 0.08 }
    }
}

/// A checker print applied to a material slot through its uv coordinates.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SurfacePrint {
    /// Material slot that carries the print.
    pub material: u16,
    /// Linear RGB ink colour.
    pub ink: Vec3,
    /// Number of checker cells across `u = 0..1` and `v = 0..1`.
    pub cells: u32,
}

/// How the linear image is mapped to display bytes.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Exposure {
    /// Fixed multiplier, calibrated first.
    Fixed {
        /// Linear multiplier.
        scale: f32,
    },
    /// Auto exposure towards a target average luminance.
    Auto {
        /// Target average luminance over covered pixels.
        target: f32,
        /// Lower clamp of the resolved multiplier.
        min: f32,
        /// Upper clamp of the resolved multiplier.
        max: f32,
    },
}

impl Default for Exposure {
    fn default() -> Self {
        Self::Fixed { scale: 1.0 }
    }
}

/// Everything the lighting model needs besides the document itself.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LightingRig {
    /// Parallel key light.
    pub key: DirectionalLight,
    /// Hemisphere sky fill seen by `+Y` normals.
    pub sky: Vec3,
    /// Hemisphere ground fill seen by `-Y` normals.
    pub ground: Vec3,
    /// Whether the parallel-light shadow map is applied.
    pub shadows: bool,
    /// Strength of the shadow darkening in `0..=1`; 1 means full key occlusion.
    pub shadow_strength: f32,
    /// Depth offset in millimetres that keeps lit surfaces off their own shadow.
    pub shadow_bias_mm: f32,
    /// Shadow map side in texels.
    pub shadow_resolution: u32,
    /// Whether contact occlusion is applied to the fill term.
    pub ambient_occlusion: bool,
    /// Contact occlusion reach in millimetres.
    pub occlusion_radius_mm: f32,
    /// Contact occlusion strength in `0..=1`.
    pub occlusion_strength: f32,
    /// Fixed or automatic exposure.
    pub exposure: Exposure,
    /// Looks per material slot; missing slots fall back to a neutral grey.
    pub looks: Vec<SurfaceLook>,
    /// Surface prints applied through uv.
    pub prints: Vec<SurfacePrint>,
}

impl Default for LightingRig {
    fn default() -> Self {
        Self {
            key: DirectionalLight::from_angles(45.0, 30.0),
            sky: [0.28, 0.30, 0.33],
            ground: [0.16, 0.14, 0.12],
            shadows: true,
            shadow_strength: 1.0,
            shadow_bias_mm: 1.0,
            shadow_resolution: 512,
            ambient_occlusion: true,
            occlusion_radius_mm: 30.0,
            occlusion_strength: 0.6,
            exposure: Exposure::default(),
            looks: Vec::new(),
            prints: Vec::new(),
        }
    }
}

/// Depth image rendered from the light's orthographic camera.
#[derive(Clone, Debug)]
pub struct ShadowMap {
    /// The orthographic camera the depth image was rendered from.
    pub camera: Camera,
    /// Depth image width and height in texels.
    pub size: u32,
    /// Nearest depth along the light axis in millimetres; `f32::INFINITY` is empty.
    pub depth: Vec<f32>,
    /// Width of one depth texel on the light plane, in millimetres.
    pub texel_world_mm: f32,
}

fn light_camera(bounds: &Aabb3, unit: Vec3, resolution: u32) -> Result<(Camera, f32), Error> {
    let center = scale3(add3(bounds.min, bounds.max), 0.5);
    let extent = sub3(bounds.max, bounds.min);
    let diagonal = dot3(extent, extent).sqrt().max(1.0);
    let up = if unit[1].abs() > 0.95 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
    let distance = diagonal * 2.0 + 50.0;
    let eye = add3(center, scale3(unit, distance));
    let vertical = diagonal * 1.25;
    let near = 0.5;
    let far = distance * 2.0 + diagonal + 50.0;
    let _ = resolution;
    let camera = Camera::orthographic(eye, center, up, vertical)?.with_clip(near, far)?;
    Ok((camera, vertical / resolution as f32))
}

/// Renders the document's depth from the light's point of view.
///
/// # Errors
/// Empty document bounds, zero resolution or a failed rasterisation.
pub fn render_shadow_map(document: &MeshDocument, light: &DirectionalLight, resolution: u32) -> Result<ShadowMap, Error> {
    let unit = light.unit().ok_or_else(|| Error::invalid_input("light: direction is zero"))?;
    if resolution == 0 {
        return Err(Error::invalid_input("shadow map: resolution must be positive"));
    }
    let bounds = document.world_bounds();
    let (camera, texel_world_mm) = light_camera(&bounds, unit, resolution)?;
    let render = render_document(document, &camera, resolution, resolution)?;
    Ok(ShadowMap { camera, size: resolution, depth: render.depth_mm, texel_world_mm })
}

impl ShadowMap {
    /// `1.0` when `world` reaches the light, `0.0` when the depth image holds
    /// something closer to the light than `world` is. Points outside the map
    /// are treated as lit.
    #[must_use]
    pub fn factor(&self, world: Vec3, bias_mm: f32) -> f32 {
        self.factor_with_normal(world, [0.0, 1.0, 0.0], bias_mm)
    }

    /// Slope-scaled shadow test: `normal` widens the bias by the depth change
    /// one texel spans across the receiver, which keeps grazing ground free of
    /// self-shadowing acne without lifting real shadows.
    #[must_use]
    pub fn factor_with_normal(&self, world: Vec3, normal: Vec3, bias_mm: f32) -> f32 {
        let Ok(framing) = self.camera.framing(self.size, self.size) else {
            return 1.0;
        };
        let projected = framing.project(world);
        if !projected.depth.is_finite() {
            return 1.0;
        }
        let x = projected.screen[0].floor();
        let y = projected.screen[1].floor();
        if x < 0.0 || y < 0.0 || x >= self.size as f32 || y >= self.size as f32 {
            return 1.0;
        }
        let index = y as usize * self.size as usize + x as usize;
        let stored = self.depth.get(index).copied().unwrap_or(f32::INFINITY);
        if !stored.is_finite() {
            return 1.0;
        }
        let Some(unit) = normalize3(sub3(self.camera.target, self.camera.eye)) else {
            return 1.0;
        };
        let cosine = dot3(normal, unit).abs().max(0.05);
        let slope = ((1.0 - cosine * cosine).sqrt() / cosine).min(8.0);
        let bias = bias_mm + self.texel_world_mm * slope;
        if projected.depth > stored + bias { 0.0 } else { 1.0 }
    }
}

/// All channels of one lit frame. Uncovered pixels hold neutral values:
/// `depth_mm` is infinite, `shadow`/`occlusion` are `1.0`, colours are zero.
#[derive(Clone, Debug)]
pub struct LightingFrame {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Linear base colour with prints, before lighting.
    pub base: Vec<Vec3>,
    /// World normal per pixel (camera-facing).
    pub normal: Vec<Vec3>,
    /// Depth in millimetres along the camera axis; infinite where empty.
    pub depth_mm: Vec<f32>,
    /// Shadow term: `1.0` lit, `0.0` fully shadowed by the key light.
    pub shadow: Vec<f32>,
    /// Contact occlusion term: `1.0` unoccluded.
    pub occlusion: Vec<f32>,
    /// Linear shaded colour before exposure.
    pub lit: Vec<Vec3>,
    /// Resolved exposure multiplier applied to `lit` for `display`.
    pub exposure: f32,
    /// Display sRGB RGBA bytes; background is transparent black.
    pub display: Vec<[u8; 4]>,
    /// Pixels that geometry reached.
    pub covered: usize,
    /// Object id per pixel, copied from the raster.
    pub object_ids: Vec<u32>,
}

fn pixel_world(camera: &Camera, framing: &super::Framing, screen: [f32; 2], depth: f32) -> Option<Vec3> {
    let ray = framing.ray(screen);
    let forward = normalize3(sub3(camera.target, camera.eye))?;
    match camera.projection {
        Projection::Orthographic { .. } => Some(add3(ray.origin, scale3(ray.direction, depth - camera.near))),
        Projection::Perspective { .. } => {
            let along = dot3(ray.direction, forward);
            if along.abs() <= f32::EPSILON {
                None
            } else {
                Some(add3(ray.origin, scale3(ray.direction, depth / along)))
            }
        }
    }
    .map(|point: Vec3| point)
}

fn look_for(rig: &LightingRig, material: u16, uv: Option<[f32; 2]>) -> Vec3 {
    let look = rig.looks.get(material as usize).copied().unwrap_or(SurfaceLook { base_color: [0.5, 0.5, 0.5], roughness: 0.6, specular: 0.2 });
    let mut base = look.base_color;
    if let Some(uv) = uv {
        for print in &rig.prints {
            if print.material == material && print.cells > 0 {
                let cx = (uv[0] * print.cells as f32).floor() as i64;
                let cy = (uv[1] * print.cells as f32).floor() as i64;
                if (cx + cy).rem_euclid(2) == 0 {
                    base = print.ink;
                }
            }
        }
    }
    base
}

fn contact_occlusion(render: &Render, camera: &Camera, radius_mm: f32, strength: f32) -> Vec<f32> {
    let width = render.width as usize;
    let height = render.height as usize;
    let mut occlusion = vec![1.0f32; width * height];
    if radius_mm <= 0.0 || strength <= 0.0 {
        return occlusion;
    }
    let directions: [(i32, i32); 8] = [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (-1, 1), (1, -1), (-1, -1)];
    let vertical_fov = match camera.projection {
        super::Projection::Perspective { vertical_fov_degrees } => Some((vertical_fov_degrees.to_radians() * 0.5).tan()),
        super::Projection::Orthographic { .. } => None,
    };
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            let depth = render.depth_mm[index];
            if !depth.is_finite() {
                continue;
            }
            let world_per_pixel = match (vertical_fov, camera.projection) {
                (Some(tan), _) => (2.0 * depth * tan / height as f32).max(1e-6),
                (None, super::Projection::Orthographic { vertical_size }) => vertical_size / height as f32,
                (None, _) => 1.0,
            };
            let steps = ((radius_mm / world_per_pixel).ceil() as i32).clamp(1, 16);
            let mut sum = 0.0f32;
            let mut samples = 0.0f32;
            for (dx, dy) in directions {
                for step in 1..=steps {
                    let sx = x as i32 + dx * step;
                    let sy = y as i32 + dy * step;
                    if sx < 0 || sy < 0 || sx >= width as i32 || sy >= height as i32 {
                        continue;
                    }
                    let neighbour = render.depth_mm[sy as usize * width + sx as usize];
                    samples += 1.0;
                    if neighbour.is_finite() {
                        let closer = depth - neighbour;
                        if closer > 0.0 && closer < radius_mm {
                            sum += 1.0 - closer / radius_mm;
                        }
                    }
                }
            }
            if samples > 0.0 {
                occlusion[index] = (1.0 - strength * (sum / samples) * 16.0).clamp(0.0, 1.0);
            }
        }
    }
    occlusion
}

/// Lights one frame of `document` from `camera` with `rig`.
///
/// # Errors
/// Zero frame size, invalid camera, a failed shadow render or a failed raster.
pub fn shade_document(document: &MeshDocument, camera: &Camera, width: u32, height: u32, rig: &LightingRig) -> Result<LightingFrame, Error> {
    let unit = rig.key.unit().ok_or_else(|| Error::invalid_input("light: direction is zero"))?;
    let render = render_document(document, camera, width, height)?;
    let framing = camera.framing(width, height)?;
    let shadow_map = if rig.shadows { Some(render_shadow_map(document, &rig.key, rig.shadow_resolution)?) } else { None };
    let occlusion = if rig.ambient_occlusion { contact_occlusion(&render, camera, rig.occlusion_radius_mm, rig.occlusion_strength) } else { vec![1.0; render.width as usize * render.height as usize] };

    let pixels = render.width as usize * render.height as usize;
    let mut base = vec![[0.0f32; 3]; pixels];
    let mut shadow = vec![1.0f32; pixels];
    let mut lit = vec![[0.0f32; 3]; pixels];
    let mut normals = vec![[0.0f32; 3]; pixels];
    let camera_dir = normalize3(sub3(camera.eye, camera.target)).unwrap_or([0.0, 0.0, 1.0]);

    for y in 0..render.height {
        for x in 0..render.width {
            let index = y as usize * render.width as usize + x as usize;
            if render.object_ids[index] == NO_OBJECT {
                continue;
            }
            let depth = render.depth_mm[index];
            let normal = normalize3(render.normals[index]).unwrap_or([0.0, 1.0, 0.0]);
            normals[index] = normal;
            let uv = if render.uv_covered[index] { Some(render.uvs[index]) } else { None };
            let albedo = look_for(rig, render.materials[index], uv);
            base[index] = albedo;
            let shadow_factor = match (&shadow_map, pixel_world(camera, &framing, [x as f32 + 0.5, y as f32 + 0.5], depth)) {
                (Some(map), Some(world)) => {
                    let raw = map.factor_with_normal(world, normal, rig.shadow_bias_mm);
                    1.0 - rig.shadow_strength.clamp(0.0, 1.0) * (1.0 - raw)
                }
                _ => 1.0,
            };
            shadow[index] = shadow_factor;
            let ao = occlusion[index];
            let n_dot_l = dot3(normal, unit).max(0.0);
            let hemisphere = (normal[1] * 0.5 + 0.5).clamp(0.0, 1.0);
            let fill = [
                (rig.ground[0] + (rig.sky[0] - rig.ground[0]) * hemisphere) * albedo[0],
                (rig.ground[1] + (rig.sky[1] - rig.ground[1]) * hemisphere) * albedo[1],
                (rig.ground[2] + (rig.sky[2] - rig.ground[2]) * hemisphere) * albedo[2],
            ];
            let key_scale = n_dot_l * shadow_factor;
            let mut color = [0.0f32; 3];
            for channel in 0..3 {
                color[channel] = albedo[channel] * rig.key.color[channel] * rig.key.intensity * key_scale + fill[channel] * ao;
            }
            // Dielectric highlight on top of the base colour.
            let half = normalize3(add3(unit, camera_dir)).unwrap_or(unit);
            let n_dot_h = dot3(normal, half).max(0.0);
            let look = rig.looks.get(render.materials[index] as usize).copied().unwrap_or(SurfaceLook { base_color: [0.5, 0.5, 0.5], roughness: 0.6, specular: 0.2 });
            let roughness = look.roughness.clamp(0.05, 1.0);
            let shininess = (2.0 / (roughness * roughness * roughness * roughness) - 2.0).clamp(1.0, 512.0);
            let highlight = n_dot_h.powf(shininess) * look.specular * rig.key.intensity * key_scale;
            for channel in 0..3 {
                color[channel] += rig.key.color[channel] * highlight;
            }
            lit[index] = color;
        }
    }

    let exposure = match rig.exposure {
        Exposure::Fixed { scale } => scale.max(0.0),
        Exposure::Auto { target, min, max } => {
            let mut sum = 0.0f32;
            let mut count = 0.0f32;
            for (index, color) in lit.iter().enumerate() {
                if render.object_ids[index] != NO_OBJECT {
                    let luma = 0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2];
                    sum += luma;
                    count += 1.0;
                }
            }
            if count == 0.0 || sum <= 1e-6 { 1.0 } else { (target * count / sum).clamp(min, max) }
        }
    };
    let mut display = vec![[0u8; 4]; pixels];
    let mut covered = 0usize;
    for index in 0..pixels {
        if render.object_ids[index] == NO_OBJECT {
            continue;
        }
        covered += 1;
        let color = lit[index];
        display[index] = [
            linear_to_srgb_byte(color[0] * exposure),
            linear_to_srgb_byte(color[1] * exposure),
            linear_to_srgb_byte(color[2] * exposure),
            255,
        ];
    }
    Ok(LightingFrame {
        width,
        height,
        base,
        normal: normals,
        depth_mm: render.depth_mm,
        shadow,
        occlusion,
        lit,
        exposure,
        display,
        covered,
        object_ids: render.object_ids,
    })
}

impl LightingFrame {
    /// World position of a covered pixel, reconstructed from its depth.
    #[must_use]
    pub fn world_at(&self, camera: &Camera, x: u32, y: u32) -> Option<Vec3> {
        let framing = camera.framing(self.width, self.height).ok()?;
        let index = y as usize * self.width as usize + x as usize;
        let depth = self.depth_mm[index];
        if !depth.is_finite() {
            return None;
        }
        pixel_world(camera, &framing, super::Framing::pixel_center(x, y), depth)
    }

    /// Samples a per-pixel channel at a world point through a camera: `None`
    /// outside the frame or where nothing landed.
    #[must_use]
    pub fn sample<T: Copy>(&self, camera: &Camera, values: &[T], world: Vec3) -> Option<T> {
        let framing = camera.framing(self.width, self.height).ok()?;
        let projected = framing.project(world);
        if !projected.depth.is_finite() {
            return None;
        }
        let x = projected.screen[0].floor();
        let y = projected.screen[1].floor();
        if x < 0.0 || y < 0.0 || x >= self.width as f32 || y >= self.height as f32 {
            return None;
        }
        let index = y as usize * self.width as usize + x as usize;
        values.get(index).copied()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use geometry::Affine3;
    use media_mesh::ParametricShape;

    fn doc_with_material() -> MeshDocument {
        let mut doc = MeshDocument::new();
        doc.add_material("ground", "#cccccc").unwrap();
        doc
    }

    fn add_shape(doc: &mut MeshDocument, name: &str, shape: ParametricShape, transform: Affine3, material: u16) -> media_mesh::ObjectId {
        let mesh = shape.build().unwrap();
        let definition = doc.add_definition(name, mesh).unwrap();
        let id = doc.add_object(name, definition, transform).unwrap();
        doc.set_material_override(id, 0, Some(material)).unwrap();
        id
    }

    fn top_camera(vertical: f32) -> Camera {
        Camera::orthographic([0.0, 600.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, -1.0], vertical).unwrap()
    }

    fn scene_with_poles(z_offsets: &[f32]) -> MeshDocument {
        let mut doc = doc_with_material();
        add_shape(&mut doc, "ground", ParametricShape::Box { size: [600.0, 10.0, 600.0] }, Affine3::translate([0.0, -5.0, 0.0]), 0);
        for (index, z) in z_offsets.iter().enumerate() {
            add_shape(
                &mut doc,
                &format!("pole{index}"),
                ParametricShape::Box { size: [20.0, 60.0, 20.0] },
                Affine3::translate([0.0, 30.0, *z]),
                0,
            );
        }
        doc
    }

    fn shadow_extent_end(frame: &LightingFrame, camera: &Camera, start: f32, limit: f32) -> f32 {
        let mut x = start;
        while x > limit {
            let factor = frame.sample(camera, &frame.shadow, [x, 0.0, 0.0]).unwrap();
            if factor > 0.5 {
                return x;
            }
            x -= 0.5;
        }
        limit
    }

    #[test]
    fn shadow_length_is_height_over_tan_elevation() {
        for (elevation, expected_tan_len) in [(45.0f32, 60.0f32), (30.0, 60.0 / 0.577_350_26)] {
            let doc = scene_with_poles(&[0.0]);
            let camera = top_camera(500.0);
            let mut rig = LightingRig::default();
            rig.key = DirectionalLight::from_angles(elevation, 90.0);
            rig.shadow_resolution = 512;
            let frame = shade_document(&doc, &camera, 500, 500, &rig).unwrap();
            let close = frame.sample(&camera, &frame.shadow, [-20.0, 0.0, 0.0]).unwrap();
            assert!(close < 0.05, "elevation {elevation}: point beside pole should be shadowed, got {close}");
            let far = frame.sample(&camera, &frame.shadow, [-200.0, 0.0, 0.0]).unwrap();
            assert!(far > 0.95, "elevation {elevation}: far ground should be lit, got {far}");
            let end = shadow_extent_end(&frame, &camera, -11.5, -260.0);
            let length = -10.0 - end;
            assert!((length - expected_tan_len).abs() < 3.0, "elevation {elevation}: shadow length {length} mm, expected {expected_tan_len} mm");
        }
        let forty_five = DirectionalLight::from_angles(45.0, 0.0);
        assert!((forty_five.elevation_deg() - 45.0).abs() < 1e-3);
    }

    #[test]
    fn two_bars_give_two_separable_stripes() {
        let doc = scene_with_poles(&[-40.0, 40.0]);
        let camera = top_camera(500.0);
        let mut rig = LightingRig::default();
        rig.key = DirectionalLight::from_angles(45.0, 90.0);
        let frame = shade_document(&doc, &camera, 500, 500, &rig).unwrap();
        let stripe_a = frame.sample(&camera, &frame.shadow, [-50.0, 0.0, 40.0]).unwrap();
        let stripe_b = frame.sample(&camera, &frame.shadow, [-50.0, 0.0, -40.0]).unwrap();
        let between = frame.sample(&camera, &frame.shadow, [-50.0, 0.0, 0.0]).unwrap();
        assert!(stripe_a < 0.05 && stripe_b < 0.05, "both bars shadow: {stripe_a}, {stripe_b}");
        assert!(between > 0.95, "gap between stripes stays lit: {between}");
    }

    #[test]
    fn shadows_follow_edits_and_agree_across_cameras() {
        let mut doc = scene_with_poles(&[0.0]);
        let top = top_camera(500.0);
        let mut rig = LightingRig::default();
        rig.key = DirectionalLight::from_angles(45.0, 90.0);
        let before = shade_document(&doc, &top, 500, 500, &rig).unwrap();
        let end_before = shadow_extent_end(&before, &top, -11.5, -260.0);
        let pole = doc.objects().iter().find(|object| object.name == "pole0").unwrap().id;
        doc.set_object_transform(pole, Affine3::translate([60.0, 30.0, 0.0])).unwrap();
        let after = shade_document(&doc, &top, 500, 500, &rig).unwrap();
        let old_point = after.sample(&top, &after.shadow, [-40.0, 0.0, 0.0]).unwrap();
        let new_point = after.sample(&top, &after.shadow, [20.0, 0.0, 0.0]).unwrap();
        assert!(old_point > 0.95, "old shadow spot becomes lit after moving: {old_point}");
        assert!(new_point < 0.05, "new shadow spot is shadowed after moving: {new_point}");
        let end_after = shadow_extent_end(&after, &top, 45.0, -260.0);
        assert!((end_after - (end_before + 60.0)).abs() < 3.0, "shadow endpoint follows pole: {end_before} -> {end_after}");

        let tilt = Camera::perspective([0.0, 320.0, 360.0], [0.0, 30.0, 0.0], [0.0, 1.0, 0.0], 42.0).unwrap();
        let tilted = shade_document(&doc, &tilt, 640, 640, &rig).unwrap();
        let end_tilted = shadow_extent_end(&tilted, &tilt, 45.0, -260.0);
        assert!((end_tilted - end_after).abs() < 5.0, "world shadow extent independent of camera: top {end_after}, tilted {end_tilted}");
        let covered = tilted.covered > 0;
        assert!(covered);
        let world = tilted.world_at(&tilt, 320, 320).expect("centre covered");
        assert!((world[1] - 0.0).abs() < 3.0, "centre of tilted frame lands on ground, got {world:?}");
    }

    #[test]
    fn toggling_occlusion_keeps_edges_and_depth() {
        let doc = scene_with_poles(&[0.0]);
        let camera = top_camera(500.0);
        let mut on = LightingRig::default();
        on.ambient_occlusion = true;
        on.occlusion_radius_mm = 80.0;
        on.key = DirectionalLight::from_angles(45.0, 90.0);
        let mut off = on.clone();
        off.ambient_occlusion = false;
        let with = shade_document(&doc, &camera, 500, 500, &on).unwrap();
        let without = shade_document(&doc, &camera, 500, 500, &off).unwrap();
        assert_eq!(with.object_ids, without.object_ids, "occlusion must not change coverage");
        assert_eq!(with.depth_mm, without.depth_mm, "occlusion must not move geometry edges");
        assert_eq!(with.covered, without.covered);
        let near = with.sample(&camera, &with.occlusion, [11.0, 0.0, 0.0]).unwrap();
        let far = with.sample(&camera, &with.occlusion, [180.0, 0.0, 0.0]).unwrap();
        let near_off = without.sample(&camera, &without.occlusion, [11.0, 0.0, 0.0]).unwrap();
        assert!(near < 0.98, "ground next to pole is occluded: {near}");
        assert!(far > 0.99, "far ground is unoccluded: {far}");
        assert!((near_off - 1.0).abs() < 1e-6);
    }

    #[test]
    fn hole_is_background_and_backfaces_are_culled_and_negative_scale_faces_camera() {
        let mut doc = doc_with_material();
        add_shape(
            &mut doc,
            "ring",
            ParametricShape::Ring { outer_radius: 60.0, inner_radius: 25.0, height: 30.0, segments: 32 },
            Affine3::translate([0.0, 15.0, 0.0]),
            0,
        );
        let top = top_camera(200.0);
        let ring = render_document(&doc, &top, 200, 200).unwrap();
        let centre = 100 * 200 + 100;
        assert_eq!(ring.object_ids[centre], NO_OBJECT, "hole centre shows background");
        let mut covered = 0;
        for y in 0..200usize {
            for x in 0..200usize {
                let point = [x as f32 + 0.5 - 100.0, 0.0, -(y as f32 + 0.5 - 100.0)];
                let index = y * 200 + x;
                if ring.object_ids[index] != NO_OBJECT {
                    covered += 1;
                    let radius = (point[0] * point[0] + point[2] * point[2]).sqrt();
                    assert!(radius > 18.0, "no geometry inside the hole radius, found at r={radius}");
                }
            }
        }
        assert!(covered > 1000);
        let frame = shade_document(&doc, &top, 200, 200, &LightingRig::default()).unwrap();
        assert_eq!(frame.display[centre], [0, 0, 0, 0], "hole pixels stay transparent background");

        let positions = [[-30.0, 10.0, -30.0], [-30.0, 10.0, 30.0], [30.0, 10.0, 30.0], [30.0, 10.0, -30.0]];
        let downward = media_mesh::Mesh::from_indexed(&positions, &[vec![3, 2, 1, 0]]).unwrap();
        let mut back_doc = MeshDocument::new();
        let back_def = back_doc.add_definition("down", downward).unwrap();
        back_doc.add_object("down", back_def, Affine3::IDENTITY).unwrap();
        let back = render_document(&back_doc, &top, 100, 100).unwrap();
        assert_eq!(back.covered, 0, "a face pointing away from the camera is culled");
        let upward = media_mesh::Mesh::from_indexed(&positions, &[vec![0, 1, 2, 3]]).unwrap();
        let mut front_doc = MeshDocument::new();
        let front_def = front_doc.add_definition("up", upward).unwrap();
        front_doc.add_object("up", front_def, Affine3::IDENTITY).unwrap();
        let front = render_document(&front_doc, &top, 100, 100).unwrap();
        assert!(front.covered > 100, "a face pointing at the camera is drawn");

        let mut mirror_doc = doc_with_material();
        add_shape(
            &mut mirror_doc,
            "mirrored",
            ParametricShape::Box { size: [40.0, 40.0, 40.0] },
            Affine3 { m: Affine3::scale([1.0, -1.0, 1.0]).m, t: [0.0, 40.0, 0.0] },
            0,
        );
        let mirrored = render_document(&mirror_doc, &top, 200, 200).unwrap();
        let lit = shade_document(&mirror_doc, &top, 200, 200, &LightingRig::default()).unwrap();
        let mut checked = 0;
        for y in 0..200usize {
            for x in 0..200usize {
                let index = y * 200 + x;
                if mirrored.object_ids[index] == NO_OBJECT {
                    continue;
                }
                assert!(lit.normal[index][1] > 0.5, "negative scale still yields camera-facing normals: {:?}", lit.normal[index]);
                checked += 1;
            }
        }
        assert!(checked > 100, "mirrored box is visible from above");
    }

    #[test]
    fn printed_surface_and_look_presets_reach_their_own_channels() {
        let positions = [[-40.0, 10.0, -40.0], [-40.0, 10.0, 40.0], [40.0, 10.0, 40.0], [40.0, 10.0, -40.0]];
        let mut mesh = media_mesh::Mesh::from_indexed(&positions, &[vec![0, 1, 2, 3]]).unwrap();
        let face = mesh.faces().next().unwrap().id;
        for (corner, uv) in [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]].into_iter().enumerate() {
            mesh.set_corner_uv(face, corner, uv).unwrap();
        }
        let mut doc = MeshDocument::new();
        let slot = doc.add_material("print", "#ffffff").unwrap();
        let definition = doc.add_definition("sheet", mesh).unwrap();
        let sheet = doc.add_object("sheet", definition, Affine3::IDENTITY).unwrap();
        doc.set_material_override(sheet, 0, Some(slot)).unwrap();
        let top = top_camera(100.0);
        let base_look = SurfaceLook::paper([0.8, 0.2, 0.1]);
        let mut rig = LightingRig::default();
        let mut looks = vec![SurfaceLook::paper([0.5, 0.5, 0.5]); slot as usize + 1];
        looks[slot as usize] = base_look;
        rig.looks = looks;
        rig.prints = vec![SurfacePrint { material: slot, ink: [0.05, 0.1, 0.7], cells: 4 }];
        rig.ambient_occlusion = false;
        let frame = shade_document(&doc, &top, 200, 200, &rig).unwrap();
        let ink = frame.sample(&top, &frame.base, [-30.0, 10.0, -30.0]).unwrap();
        let paper = frame.sample(&top, &frame.base, [-10.0, 10.0, -30.0]).unwrap();
        assert!(ink[2] > ink[0] && (ink[0] - 0.05).abs() < 1e-4, "even checker cell takes ink: {ink:?} vs paper {paper:?}");
        assert!((paper[0] - 0.8).abs() < 1e-4 && (paper[2] - 0.1).abs() < 1e-4, "odd cell keeps the look base: {paper:?}");
        rig.prints.clear();
        let plain = shade_document(&doc, &top, 200, 200, &rig).unwrap();
        let plain_base = plain.sample(&top, &plain.base, [-30.0, 10.0, -30.0]).unwrap();
        assert!((plain_base[0] - 0.8).abs() < 1e-4, "without print the look base shows: {plain_base:?}");

        let plastic = SurfaceLook::plastic([0.2, 0.2, 0.2]);
        let paper = SurfaceLook::paper([0.2, 0.2, 0.2]);
        assert!(plastic.specular > paper.specular && plastic.roughness < paper.roughness);
        let wood = SurfaceLook::wood([0.2, 0.2, 0.2]);
        assert!(wood.specular < plastic.specular && wood.specular > paper.specular);
    }

    #[test]
    fn fixed_exposure_is_calibrated_then_auto_tracks_target() {
        let doc = scene_with_poles(&[0.0]);
        let camera = top_camera(500.0);
        let mut fixed = LightingRig::default();
        fixed.key = DirectionalLight::from_angles(45.0, 90.0);
        fixed.exposure = Exposure::Fixed { scale: 1.0 };
        let reference = shade_document(&doc, &camera, 300, 300, &fixed).unwrap();
        let average = |frame: &LightingFrame| {
            let mut sum = 0.0f32;
            let mut count = 0.0f32;
            for (index, color) in frame.lit.iter().enumerate() {
                if frame.object_ids[index] != NO_OBJECT {
                    sum += (0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2]) * frame.exposure;
                    count += 1.0;
                }
            }
            sum / count
        };
        let target = average(&reference);
        assert!(target > 0.05 && target < 1.5, "calibrated scene luminance in range: {target}");
        let mut auto = fixed.clone();
        auto.exposure = Exposure::Auto { target, min: 0.1, max: 10.0 };
        let tracked = shade_document(&doc, &camera, 300, 300, &auto).unwrap();
        assert!((tracked.exposure - 1.0).abs() < 1e-3, "auto exposure resolves to 1.0 at calibrated target: {}", tracked.exposure);
        assert_eq!(tracked.display, reference.display, "auto at calibrated target matches fixed exposure byte for byte");
        auto.exposure = Exposure::Auto { target: target * 2.0, min: 0.1, max: 10.0 };
        let bright = shade_document(&doc, &camera, 300, 300, &auto).unwrap();
        assert!((bright.exposure - 2.0).abs() < 1e-2, "auto exposure follows a doubled target: {}", bright.exposure);
        assert!(average(&bright) > average(&reference) * 1.5);
        auto.exposure = Exposure::Auto { target: target * 1000.0, min: 0.1, max: 4.0 };
        let clamped = shade_document(&doc, &camera, 300, 300, &auto).unwrap();
        assert!((clamped.exposure - 4.0).abs() < 1e-4, "auto exposure respects its upper clamp: {}", clamped.exposure);
    }
}
