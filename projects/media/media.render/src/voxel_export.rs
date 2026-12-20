//! Voxel export: the authoritative voxel-plus-raster-plus-codec composition.
//!
//! A [`VoxelSpec`] is resolved by `media.voxel` into a grid, then driven
//! through exactly one of two encoders over the same exposed-face list: the
//! PNG path paints the preview plan with `media.raster` onto `media.image`
//! storage and encodes through `media.codec`, the OBJ path encodes the face
//! list through the codec's `obj` feature. Because both readings consume the
//! one deterministic face sequence, the source promise that the preview and
//! the mesh never disagree holds across the ownership split.
//!
//! The source binding wrote the PNG always and the OBJ only when the host
//! passed a second path; the composed entry picks one artifact per call and
//! hosts that want both call it twice over the same grid. File IO is gated
//! behind the `voxel-export` feature, mirroring the scene, sfx,
//! image-pipeline and vector-export entries. The preview defaults, the
//! background and the shading strategy are resolved here, not in a binding.

use std::path::Path;

use media_image::Frame;
use media_raster::Paint;
use media_types::Error;
use media_voxel::{Shading, VoxelGrid, VoxelPreview, VoxelSpec, faces, preview};

/// Export format. An absent host spelling means PNG, the artifact the
/// source always wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoxelFormat {
    Png,
    Obj,
}

impl VoxelFormat {
    /// Resolves the host spelling. Anything unknown is an explicit
    /// `invalid_input` error instead of a silent fallback.
    pub fn parse(name: Option<&str>) -> Result<Self, Error> {
        match name {
            None | Some("png") => Ok(Self::Png),
            Some("obj") => Ok(Self::Obj),
            Some(other) => Err(Error::invalid_input(format!("voxel export: unknown format '{other}'"))),
        }
    }

    /// The stable spelling, the same as the serde discriminant.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Obj => "obj",
        }
    }
}

/// Facts about a finished voxel export run.
#[derive(Debug, data_model::ToData)]
pub struct ExportedVoxel {
    pub out: String,
    pub format: &'static str,
    pub bytes: u64,
}

/// Paints the preview plan through `media.raster` into RGBA8 storage.
///
/// This is the raster half of the shared-face-list contract: every
/// projection, fit, sort and shading decision already happened in the
/// `media.voxel` plan, so this function only dispatches resolved quads onto
/// the `Paint` trait, exactly as the absorbed preview loop did.
#[must_use]
pub fn render_preview(plan: &VoxelPreview) -> Frame {
    let mut frame = Frame::new(plan.width, plan.height);
    frame.fill(plan.background);
    for polygon in &plan.polygons {
        frame.fill_polygon(&polygon.points, polygon.color, false);
    }
    frame
}

/// Exports the scene with the default [`Shading::FixedSixDir`] preset.
pub fn write_voxel(spec: &VoxelSpec, out: &Path, format: VoxelFormat) -> Result<ExportedVoxel, Error> {
    write_voxel_shaded(spec, out, format, Shading::default())
}

/// Exports the scene under an explicit shading strategy.
pub fn write_voxel_shaded(spec: &VoxelSpec, out: &Path, format: VoxelFormat, shading: Shading) -> Result<ExportedVoxel, Error> {
    write_grid(spec, out, format, shading, spec.grid()?)
}

/// Exports the model as it stands at `at` seconds: only the edits that have
/// already happened take part, so a host can step a build-up animation.
///
/// # Errors
/// A non-finite or negative time, or any of the grid and format errors the
/// fully assembled export reports.
pub fn write_voxel_at(spec: &VoxelSpec, out: &Path, format: VoxelFormat, at: f32) -> Result<ExportedVoxel, Error> {
    write_grid(spec, out, format, Shading::default(), spec.grid_at(at)?)
}

fn write_grid(spec: &VoxelSpec, out: &Path, format: VoxelFormat, shading: Shading, grid: VoxelGrid) -> Result<ExportedVoxel, Error> {
    let background = spec.background()?;
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    match format {
        VoxelFormat::Obj => {
            std::fs::write(out, media_codec::to_obj_string(&faces(&grid)).as_bytes())?;
        }
        VoxelFormat::Png => {
            let plan = preview(&grid, spec.width(), spec.height(), background, shading);
            let frame = render_preview(&plan);
            crate::write_png_file(out, frame.width, frame.height, &frame.pixels)?;
        }
    }
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(ExportedVoxel { out: out.display().to_string(), format: format.as_str(), bytes })
}
