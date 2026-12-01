//! The scene-free image pipeline: decode → process → encode, one call.
//!
//! This is the authoritative composition entry the photo and VFX hosts call
//! instead of orchestrating inside their bindings: `media.codec` decodes, one
//! `media.post` domain operation runs on the RGBA8 frame, `media.codec`
//! encodes the PNG. The output directory is prepared here, the decode budget
//! is the project-layer default, and the processing moment for time-varying
//! stacks is derived from the single rational time base. Bindings map host
//! values in and results out — nothing else.

use std::path::Path;

use media_codec::{DecodeLimits, MediaLibrary};
use media_image::Frame;
use media_post::{Adjustments, EffectContext, EffectStack};
use media_types::{Error, TimeBase};

/// Facts about a finished image pipeline run.
#[derive(serde::Serialize)]
pub struct ProcessedImage {
    pub out: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// Applied stack names in order; empty for the develop recipe.
    pub effects: Vec<&'static str>,
}

/// What runs between decode and encode.
pub enum ImageOperation<'a> {
    /// The deterministic develop recipe (display-space).
    Develop(&'a Adjustments),
    /// One effect stack at one moment (display-space, time-varying operators
    /// derive their phase from `time_base`).
    Stack { stack: &'a EffectStack, frame: u32, time_base: TimeBase },
}

/// Decodes `src`, applies `operation` and encodes the result as a PNG at
/// `out`, returning the observable facts of the run.
pub fn process_image(src: &Path, out: &Path, operation: &ImageOperation<'_>) -> Result<ProcessedImage, Error> {
    let src_str = src.to_str().ok_or_else(|| Error::invalid_input("source path is not valid UTF-8"))?;
    let mut library = MediaLibrary::new();
    // The project-layer decode budget: this entry trusts container sizes;
    // hosts with tighter budgets call the codec directly instead.
    let bitmap = library.image(src_str, DecodeLimits::unbounded())?;
    let (width, height) = (bitmap.width, bitmap.height);
    let mut frame = Frame::new(width, height);
    frame.pixels.copy_from_slice(&bitmap.rgba);
    let effects = match operation {
        ImageOperation::Develop(recipe) => {
            recipe.apply(&mut frame);
            Vec::new()
        }
        ImageOperation::Stack { stack, frame: index, time_base } => {
            stack.apply(&mut frame, &EffectContext::new(*index, *time_base));
            stack.names()
        }
    };
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    media_codec::write_png(out, width, height, &frame.pixels)?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(ProcessedImage { out: out.display().to_string(), width, height, bytes, effects })
}

