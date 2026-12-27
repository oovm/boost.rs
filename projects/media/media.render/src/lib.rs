//! Frame orchestration for a media project.
//!
//! Independent composition entries, each behind its own feature:
//!
//! - `scene` (default): [`render_project`] evaluates the scene IR, mixes the
//!   audio bed and pushes both through the encoder.
//! - `sfx-export`: [`write_sfx`] renders one `media.synthesis` spec and
//!   encodes it through `media.codec`, while [`write_sfx_mix`] does the same for
//!   a layered mix and [`write_console_mix`] sends rendered stems through the
//!   `media.audio` console — no scene, no visual stack.
//! - `voice-export`: [`write_voice`] renders one `media.voice` song and
//!   encodes it through `media.codec` — no scene, no visual stack.
//! - `image-pipeline`: [`process_image`] decodes an image, runs one domain
//!   operation (develop recipe or effect stack) and encodes a PNG, while
//!   [`process_sequence`] does the same for a frame range from a single decode
//!   and a per-frame stack compile — no scene, no text, no audio in the
//!   dependency graph.
//! - `vector-export`: [`write_vector`] normalizes a `media.vector` document
//!   and encodes either a PNG (raster paint through `media.raster`) or the
//!   SVG artifact (through `media.codec`) — no scene, no text, no audio.
//! - `voxel-export`: [`write_voxel`] resolves a `media.voxel` spec into the
//!   deterministic face list and encodes either an isometric PNG (plan paint
//!   through `media.raster`) or the OBJ artifact (through `media.codec`) —
//!   no scene, no text, no audio.
//! - `layout-export`: [`write_page`] and [`write_overview`] resolve a
//!   `media.layout` comic spec, lower its page or contact-sheet plan through
//!   `media.raster` and the `paint` layer of `media.text`, and encode a PNG
//!   through `media.codec` — fonts and images are explicit resource inputs,
//!   no scene and no audio in the dependency graph.
#![warn(missing_docs)]

/// Writes RGBA pixels as a PNG file, mapping bitstream errors into the media error type.
pub(crate) fn write_png_file(
    path: &std::path::Path,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(), media_types::Error> {
    data_binary_png::write_png(path, width, height, rgba)
        .map_err(|error| media_types::Error::invalid_input(error.to_string()))
}

/// Writes PCM16 samples as a WAV file, mapping bitstream errors into the media error type.
pub(crate) fn write_wav_file(path: &str, samples: &[i16], sample_rate: u32) -> Result<(), media_types::Error> {
    data_binary_wav::write_wav(path, samples, sample_rate)
        .map_err(|error| media_types::Error::invalid_input(error.to_string()))
}

/// Writes float32 samples as a WAV file, mapping bitstream errors into the media error type.
pub(crate) fn write_wav_f32_file(path: &str, samples: &[f32], sample_rate: u32) -> Result<(), media_types::Error> {
    data_binary_wav::write_wav_f32(path, samples, sample_rate)
        .map_err(|error| media_types::Error::invalid_input(error.to_string()))
}

#[cfg(feature = "scene")]
pub mod render;


#[cfg(feature = "scene")]
pub mod audition;

#[cfg(feature = "scene")]
pub use audition::{AudioPreview, AudioSelection, MonitorTrack, monitor_tracks};

#[cfg(feature = "scene")]
pub mod delivery;

#[cfg(feature = "scene")]
pub use delivery::{
    AudioReport, DeliveryReport, LoudnessGate, SampleReport, VideoBasis, VideoReport, inspect_delivery, inspect_delivery_with,
};

#[cfg(feature = "scene")]
pub mod archive;

#[cfg(feature = "scene")]
pub use archive::{ArchiveReport, AssetCheck, check_archive};

#[cfg(feature = "scene")]
pub use render::{
    AudioAuditionSession, BurnInCue, FrameRange, PreviewStats, RenderOptions, RenderStats, audition_audio, lower_audio,
    open_audio_audition_default, preview_frame, render_audio_with, render_frame_at, render_project, render_project_with,
};

#[cfg(all(feature = "scene", feature = "layout-export"))]
pub mod storyboard;

#[cfg(all(feature = "scene", feature = "layout-export"))]
pub use storyboard::{
    ComparisonPage, CoverCandidate, StoryboardCell, StoryboardOptions, StoryboardPage, write_chapters, write_comparison, write_contact_sheet,
    write_cover_candidates, write_motion_preview, write_scene_overview, write_seams, write_storyboard, write_storyboard_selected,
    write_timeline,
};

#[cfg(all(feature = "scene", feature = "trace"))]
pub use render::{TracedRender, render_project_traced};

#[cfg(feature = "sfx-export")]
pub mod sfx;

#[cfg(feature = "sfx-export")]
pub use sfx::{ConsoleMixReport, write_console_mix, write_sfx, write_sfx_catalogue, write_sfx_mix};

#[cfg(feature = "sfx-export")]
pub use media_audio::ConsoleMixSpec;

#[cfg(feature = "sfx-export")]
pub mod music;

#[cfg(feature = "sfx-export")]
pub use music::{write_instrument, write_instrument_catalogue, write_pattern, write_pattern_catalogue, write_phrase};

#[cfg(feature = "voice-export")]
pub mod voice;

#[cfg(feature = "voice-export")]
pub use voice::{voice_samples, write_voice, write_voice_frames};

#[cfg(feature = "image-pipeline")]
pub mod image_pipeline;

#[cfg(feature = "image-pipeline")]
pub use image_pipeline::{
    AdjustmentLayer, CompositeLayer, CompositeSpec, CompositedImage, FrameSequence, ImageOperation, LayerBlend, LayeredImage,
    MAX_SEQUENCE_FRAMES, ProcessedImage, SequencedFrame, SequencedImages, composite_images, develop_composite, develop_layers, develop_masked,
    process_image, process_sequence,
};

#[cfg(feature = "image-pipeline")]
pub mod scene_composite;

#[cfg(feature = "image-pipeline")]
pub use scene_composite::{
    FillSpec, MAX_SCENE_FRAMES, MAX_SCENE_LAYERS, MAX_SCENE_SCALE, SceneFrame, SceneLayer, SceneSequence, SceneSpec, SceneTransform,
    render_scene, render_scene_frame,
};

#[cfg(feature = "vector-export")]
pub mod vector_export;

#[cfg(feature = "vector-export")]
pub use vector_export::{ExportedVector, VectorFormat, render_frame, write_normalized, write_vector};

#[cfg(feature = "voxel-export")]
pub mod voxel_export;

#[cfg(feature = "voxel-export")]
pub use voxel_export::{ExportedVoxel, VoxelFormat, render_preview, write_voxel, write_voxel_at, write_voxel_shaded};

#[cfg(feature = "layout-export")]
pub mod layout_export;

#[cfg(feature = "layout-export")]
pub use layout_export::{
    BookExport, BookSpreadFile, ExportedPage, FontAssets, LayoutAssets, MediaImages, render_overview, render_page, render_spread, write_book,
    write_overview, write_page, write_spread,
};
