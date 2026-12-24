//! Frame orchestration: compile the scene IR into pixels and push them
//! through the encoder together with the synthesized audio bed.

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use geometry::{Rgba, apply, camera_at, fade, parse, parse_or, smooth_polyline};
use media_audio::{
    AudioPlan, BgmPlan, ClipPlacement, InstrumentRequest, NarrationPlacement, NotePlacement, PatternPlacement, PatternRequest,
    PatternTrackRequest, PhraseNoteRequest, PhrasePlacement, PhraseRequest, SfxPlacement, SfxRequest, VoicePlacement, build_audio_range_with,
    build_audio_with,
};
use media_codec::{DecodeLimits, Encoder, MediaLibrary};
use media_image::{Bitmap, Fit, Frame};
use media_motion::Motion;
use media_post_processing::{EffectContext, EffectStack, Vignette};
use media_raster::{AlphaMatte, BlendMode, CompositeSpace, Paint, composite_over_in};

/// 工程声明的合成空间映射到光栅合同。
fn composite_space(project: &media_scene::Project) -> CompositeSpace {
    match project.compositing {
        media_scene::Compositing::Stored => CompositeSpace::Stored,
        media_scene::Compositing::LinearSrgb => CompositeSpace::LinearSrgb,
    }
}
use media_scene::{
    Align, Background, Blend, Component, GradeMapSpec, Item, KaraokeSegment, KaraokeSpec, Node, PostScope, Project, Scene, ShapeKind,
    SourceCrop, Space, TransitionKind, resolve_design,
};
use media_text::Fonts;
use media_types::{Error, hash};

/// Facts about a finished render.
///
/// The stats are the render's provenance: they name the exact frame range,
/// the font files actually loaded and the hash of the project that produced
/// the file, so a success can be traced back to its inputs.
#[derive(serde::Serialize, Debug)]
pub struct RenderStats {
    pub frames: u32,
    pub width: u32,
    pub height: u32,
    /// Rounded frames per second, kept for older consumers.
    pub fps: u32,
    /// The exact video clock `[numerator, denominator]` the container was
    /// written with (NTSC: `[30000, 1001]`), so a report can never claim a
    /// duration the file does not carry.
    pub time_base: [u32; 2],
    pub seconds: f64,
    pub out: String,
    pub bytes: u64,
    pub backend: String,
    /// The compositor that painted the frames: `gpu: <adapter> (<backend>)`,
    /// `cpu`, or `cpu (degraded: <reason>)` when `auto` found no adapter.
    /// A CPU fallback is always named, never silent (ADR 0005).
    pub compositor: String,
    pub audio: bool,
    /// Half-open frame range written, in project frames.
    pub range: [u32; 2],
    /// Font files the render actually loaded, in role order.
    pub fonts: Vec<String>,
    /// FNV-1a hash of each loaded font file's bytes, in the same order.
    pub font_hashes: Vec<String>,
    /// FNV-1a hash of the project JSON that was rendered.
    pub project_hash: String,
    /// Fingerprints of every external file the render actually loaded, in
    /// declaration order.
    pub assets: Vec<AssetFingerprint>,
    /// Every scene with its frame range and whether it was written.
    pub scenes: Vec<SceneSpan>,
    /// Peak/RMS facts of the mixed audio bed, when the film has one.
    ///
    /// Measured on the exact samples that are interleaved with the video, so a
    /// silent or clipped bed is visible in the report instead of only in the
    /// file. A film without audio reports `None`, never a zero level.
    pub audio_level: Option<media_harness::LevelStats>,
    /// What the delivery limiter did, when one was requested.
    pub limiter: Option<LimiterStats>,
    /// What loudness normalization did, when a target was requested.
    pub loudness: Option<LoudnessStats>,
    /// Where the wall time went, per stage.
    pub timings: RenderTimings,
    /// Per-frame paint wall time in microseconds, one entry per written frame,
    /// in frame order. The median and p95 below are computed from this sample.
    pub frame_micros: Vec<u64>,
    /// Median per-frame paint wall time (microseconds) over `frame_micros`.
    pub frame_median_micros: u64,
    /// 95th-percentile per-frame paint wall time (microseconds) over `frame_micros`.
    pub frame_p95_micros: u64,
    /// GPU failures the compositor recovered from by reopening the device.
    ///
    /// A run that finished after a silent reopen is not a clean run; this is
    /// where that shows up.
    pub recovered: Vec<RecoveredFailure>,
    /// Declared optional resources that were absent; each is documented silence.
    pub optional_missing: Vec<String>,
    /// Compositor policy this run requested: `auto`, `gpu` or `cpu`.
    pub requested_compositor: String,
    /// Why an `auto` run fell back to CPU, when it did. A GPU run has `None`.
    pub degraded_reason: Option<String>,
    /// GPU traffic, residency and device-loss counters; zeros on the CPU path.
    pub gpu: GpuTelemetryReport,
    /// Per-class declared routing for this run.
    pub draw_routing: Vec<DrawRoute>,
    /// Draw classes that remain CPU islands while the selected backend is active.
    pub software_islands: Vec<String>,
}

/// Wall time a render spent in each stage, in microseconds.
///
/// Without this a slow run and a stalled run look identical from the outside,
/// and a GPU run that dies halfway cannot be told apart from one that was
/// simply slow to dispatch.
#[derive(serde::Serialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderTimings {
    /// Mixing, normalizing and limiting the audio bed.
    pub audio_micros: u64,
    /// CPU painting, with the GPU stages already subtracted.
    pub paint_micros: u64,
    /// Allocating device buffers.
    pub prepare_micros: u64,
    /// Copying sources into device memory.
    pub upload_micros: u64,
    /// Running compute dispatches.
    pub dispatch_micros: u64,
    /// Copying frames back to host memory.
    pub readback_micros: u64,
    /// Project-level post processing.
    pub post_micros: u64,
    /// Encoding frames and audio into the container.
    pub encode_micros: u64,
    /// The whole run.
    pub total_micros: u64,
}

/// Median of a sample of microsecond durations; empty sample yields zero.
fn median_u64(sample: &[u64]) -> u64 {
    quantile_u64(sample, 0.5)
}

/// Linear-free quantile (nearest-rank) of a microsecond sample; empty yields zero.
fn quantile_u64(sample: &[u64], q: f64) -> u64 {
    if sample.is_empty() {
        return 0;
    }
    let mut sorted = sample.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    let rank = (q * n as f64).ceil().clamp(1.0, n as f64) as usize - 1;
    sorted[rank]
}

/// A GPU failure the compositor recovered from by reopening the device.
#[derive(serde::Serialize, Debug, Clone, PartialEq, Eq)]
pub struct RecoveredFailure {
    /// Stage that failed.
    pub stage: String,
    /// Operator that was running, when the failure happened inside one.
    pub op: Option<String>,
    /// Raw platform status code, as hex.
    pub hresult: Option<String>,
    /// Status code the driver gave for taking the device away, as hex.
    pub device_removed: Option<String>,
    /// What failed, in one sentence.
    pub message: String,
}

/// Per-frame stage timings a run accumulates while painting.
#[derive(Debug, Default)]
struct FrameTimings {
    /// Project-level post processing, in microseconds.
    post_micros: u64,
}

/// GPU compositor traffic and residency facts, independent of the stage timers.
///
/// Stage timers split inclusive CPU wall time and the GPU dispatch interval;
/// these counters answer "how much traffic, how much residency, did the device
/// get lost" without overlapping those intervals.
#[derive(serde::Serialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuTelemetryReport {
    /// Texture lookups served from the device-resident cache.
    pub texture_hits: u64,
    /// Texture lookups that had to upload a fresh buffer.
    pub texture_misses: u64,
    /// Source/gradient uploads into device memory.
    pub upload_calls: u64,
    /// Bytes uploaded into device memory.
    pub upload_bytes: u64,
    /// Device-to-host readbacks.
    pub readback_calls: u64,
    /// Bytes read back to host memory.
    pub readback_bytes: u64,
    /// Time spent waiting for the device to finish, in microseconds.
    pub sync_wait_micros: u64,
    /// High-water mark of resident bytes observed, in bytes.
    pub vram_peak_bytes: u64,
    /// Times the device was reported lost, including recovered reopens.
    pub device_loss_count: u64,
}

/// Where one declared draw class actually went this run.
#[derive(serde::Serialize, Debug, Clone, PartialEq, Eq)]
pub struct DrawRoute {
    /// Declared draw class, e.g. `background.fill`, `image`, `transformed-node`.
    pub class: String,
    /// `gpu` (selected backend), `cpu` (reference path), or `cpu-island`
    /// (an operation still computed on the CPU even while the GPU backend is
    /// active for the classes routed to it).
    pub route: String,
    /// One-line note, e.g. why a class is still a CPU island.
    pub note: String,
}

/// Declared capability routing for the current compositor variant.
///
/// This is the static capability map: which classes the selected backend can
/// take and which stay CPU islands. It does not claim a class ran when the
/// frame never declared it.
fn draw_routing(gpu_active: bool) -> Vec<DrawRoute> {
    let gpu = |class: &str, note: &str| DrawRoute { class: class.to_string(), route: "gpu".to_string(), note: note.to_string() };
    let island = |class: &str, note: &str| DrawRoute { class: class.to_string(), route: "cpu-island".to_string(), note: note.to_string() };
    let cpu = |class: &str, note: &str| DrawRoute { class: class.to_string(), route: "cpu".to_string(), note: note.to_string() };
    if !gpu_active {
        return vec![
            cpu("background.fill", "CPU reference painter"),
            cpu("background.v_gradient", "CPU reference painter"),
            cpu("background.radial", "CPU reference painter"),
            cpu("background.starfield", "dots and base gradient on the CPU reference"),
            cpu("camera.resample", "CPU reference resample"),
            cpu("vignette", "CPU reference vignette"),
            cpu("image", "CPU bitmap draw"),
            cpu("video", "CPU bitmap draw per decoded frame"),
            cpu("transformed-node", "isolated buffer, blur and transformed composite on CPU"),
            cpu("text", "CPU font layout and raster"),
            cpu("shape", "CPU raster"),
            cpu("transition", "CPU crossfade/wipe/flash"),
            cpu("post-stack", "CPU effect chain, grade and adjustments"),
        ];
    }
    vec![
        gpu("background.fill", "D3D12 fill operator"),
        gpu("background.v_gradient", "D3D12 vertical gradient operator"),
        gpu("background.radial", "D3D12 radial gradient operator"),
        island("background.starfield", "base gradient may go GPU; starfield dots stay CPU"),
        gpu("camera.resample", "D3D12 resample operator"),
        gpu("vignette", "D3D12 vignette operator"),
        gpu("image", "D3D12 texture-quad composite over the existing backdrop; source rect/local crop/anchor/parent/frame clip decomposed first (P0-B), decoded bytes cached by digest/colour/sampling/device gen"),
        gpu("video", "per-frame decoded bitmap follows the same direct transformed texture-quad path as image"),
        island("transformed-node", "text/shape/path and blurred bitmaps still go through an isolated layer buffer; blur and transformed composite on CPU"),
        island("text", "font layout and raster on CPU"),
        island("shape", "rect/ellipse/line raster on CPU"),
        island("transition", "crossfade/wipe/flash on CPU"),
        island("post-stack", "effect chain, grade and adjustments on CPU"),
    ]
}

/// Declared classes that remain CPU islands while the GPU backend is active.
fn software_islands(gpu_active: bool) -> Vec<String> {
    draw_routing(gpu_active)
        .into_iter()
        .filter(|route| route.route == "cpu-island")
        .map(|route| route.class)
        .collect()
}

/// The film-level look, compiled once per run.
///
/// Corner darkening belongs to the world frame, because it is a lens property
/// and screen-space elements should not get darker edges. The effect chain and
/// the colour work run afterwards, and `scope` decides whether they see the
/// screen-space elements at all.
struct PostChain {
    /// Corner darkening on the world frame.
    vignette: Option<Vignette>,
    /// Ordered effect chain.
    stack: Option<EffectStack>,
    /// Gradient map and how far it is blended.
    grade: Option<(media_post_processing::GradeMap, f32)>,
    /// Deterministic develop recipe.
    adjustments: Option<media_post_processing::Adjustments>,
    /// What the look may touch.
    scope: PostScope,
}

impl PostChain {
    /// Compiles the declared look, loading any strip a gradient map names.
    fn compile(project: &Project, media: &mut MediaLibrary, limits: DecodeLimits) -> Result<Self, Error> {
        let post = &project.post;
        let stack = match &post.stack {
            Some(spec) => Some(spec.compile().map_err(|error| Error::invalid(format!("post stack: {error}")))?),
            None => None,
        };
        let grade = match post.grade.as_ref() {
            Some(grade) => {
                let mix = grade.mix.clamp(0.0, 1.0);
                match &grade.map {
                    None => None,
                    Some(GradeMapSpec::Identity) => Some((media_post_processing::GradeMap::identity(), mix)),
                    Some(GradeMapSpec::Stops { stops }) => {
                        let mut parsed = Vec::with_capacity(stops.len());
                        for stop in stops {
                            let color = parse(&stop.color).ok_or_else(|| {
                                Error::invalid(format!("grade stop at {} has an unreadable colour `{}`", stop.at, stop.color))
                            })?;
                            parsed.push((stop.at, [color.0[0], color.0[1], color.0[2]]));
                        }
                        Some((media_post_processing::GradeMap::from_stops(&parsed), mix))
                    }
                    Some(GradeMapSpec::Strip { src }) => {
                        let strip = media.image(src, limits).map_err(|error| Error::media(format!("grade strip `{src}`: {error}")))?;
                        Some((media_post_processing::GradeMap::from_strip(&strip.rgba, strip.width, strip.height), mix))
                    }
                }
            }
            None => None,
        };
        Ok(Self {
            vignette: post.vignette.map(Vignette::new),
            stack,
            grade,
            adjustments: post.grade.as_ref().and_then(|g| g.adjustments),
            scope: post.scope,
        })
    }

    /// Whether the look runs before screen-space elements are drawn.
    fn grades_world_only(&self) -> bool {
        self.scope == PostScope::World
    }

    /// Applies the effect chain and the colour work in their declared order.
    fn apply(&self, frame: &mut Frame, frame_index: u32, project: &Project) {
        if let Some(stack) = &self.stack {
            stack.apply(frame, &EffectContext::new(frame_index, project.time_base()));
        }
        if let Some((map, mix)) = &self.grade {
            map.apply(frame, *mix);
        }
        if let Some(adjustments) = &self.adjustments {
            adjustments.apply(frame);
        }
    }

    /// Whether the look has anything to do at all.
    fn is_empty(&self) -> bool {
        self.vignette.is_none() && self.stack.is_none() && self.grade.is_none() && self.adjustments.is_none()
    }
}

/// Report of one loudness normalization pass.
///
/// Every number here describes the **pre-encode PCM bed**. A delivery target is
/// a request; what the encoded file actually measures is reported by
/// [`crate::delivery::inspect_delivery`], never by this struct.
#[derive(serde::Serialize, Debug, Clone, Copy)]
pub struct LoudnessStats {
    /// Requested integrated loudness in LUFS.
    pub target_lufs: f32,
    /// Loudness of the bed before any gain, in LUFS.
    pub pcm_before_lufs: f32,
    /// Loudness of the bed after gain and limiting, in LUFS.
    pub pcm_after_lufs: f32,
    /// Gain that was applied, in dB.
    pub gain_db: f32,
    /// Passes the true-peak closed loop needed.
    pub iterations: u32,
}

/// Report of one limiter pass, in the render's own serializable shape.
#[derive(serde::Serialize, Debug, Clone, Copy)]
pub struct LimiterStats {
    /// Deepest gain reduction applied, in dB (negative or zero).
    pub max_reduction_db: f32,
    /// Sample peak of the limited output, in dBFS.
    pub output_peak_db: f32,
    /// Oversampled true peak of the limited output, in dBFS.
    pub output_true_peak_db: f32,
    /// Samples that pulled the gain down.
    pub limited: usize,
    /// Passes the true-peak closed loop needed.
    pub iterations: u32,
}

/// How far the limiter may leave the oversampled peak above the ceiling before
/// it lowers the sample-peak ceiling and runs again.
const LIMITER_TRUE_PEAK_TOLERANCE_DB: f32 = 0.1;
/// Upper bound on limiter passes; the closed loop converges in one or two.
const MAX_LIMITER_PASSES: u32 = 2;

/// One declared external resource and the bytes that were loaded for it.
///
/// Fonts have their own fingerprint list because they are resolved by role;
/// images, videos and audio clips are recorded here so a finished file can be
/// traced to the exact inputs even after the source files change.
#[derive(serde::Serialize, Debug, Clone)]
pub struct AssetFingerprint {
    /// How the project uses the file: `image`, `video`, `audio` or `narration`.
    pub kind: String,
    /// The path as declared in the project.
    pub path: String,
    /// Byte length of the loaded file.
    pub bytes: u64,
    /// FNV-1a hash of the loaded bytes.
    pub hash: String,
}

/// One project scene mapped into frames.
///
/// The span is what a storyboard, a review note or an interval re-render points
/// at: the declared scene identity plus the exact half-open frame range it
/// occupies, independent of scene order in the file.
#[derive(serde::Serialize, Debug, Clone)]
pub struct SceneSpan {
    /// Declared scene id, or `scene-{index}` when the project did not name it.
    pub id: String,
    /// Half-open project frame range of the scene.
    pub range: [u32; 2],
    /// Whether this scene intersects the frame range that was written.
    pub rendered: bool,
}

/// A half-open range of project frames to render.
///
/// Frames are renumbered from zero in the output, so an interval export is a
/// standalone file that plays from its own start.
#[derive(Clone, Copy, Debug)]
pub struct FrameRange {
    pub start: u32,
    pub end: u32,
}

/// One subtitle cue burned into the picture.
///
/// Lines are already wrapped by the subtitle owner; this type only carries the
/// absolute frame range the final lines and the vertical anchor, so burning
/// uses the same text layout as the exported subtitle file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BurnInCue {
    /// Half-open absolute frame range.
    pub range: [u32; 2],
    /// Lines shown while the cue is on screen.
    pub lines: Vec<String>,
    /// 竖直位置：底部被工程元素占用时为 `Top`。
    pub anchor: media_scene::CueAnchor,
}

/// Execution options for one render.
///
/// `range` selects an interval and `cancel` is polled between frames; both are
/// explicit so a host never has to guess whether a run can be stopped or
/// trimmed. The default is the whole film, uncancellable.
#[derive(Default)]
pub struct RenderOptions<'a> {
    pub range: Option<FrameRange>,
    pub cancel: Option<&'a dyn Fn() -> bool>,
    /// Decode budget; `None` uses [`DecodeLimits::project_default`].
    pub limits: Option<DecodeLimits>,
    /// Cues painted into the picture by the same painter that renders the film.
    /// Absent means the delivered file carries no burned subtitles.
    pub subtitles: Option<&'a [BurnInCue]>,
    /// Audio codec the delivery promises. `None` negotiates (AAC, falling back
    /// to FLAC); naming one makes a missing encoder an error instead of a
    /// silent substitution.
    pub audio_codec: Option<&'a str>,
    /// Peak ceiling in dBFS applied to the mixed bed before encoding. `None`
    /// delivers the mix untouched; a value runs the shared limiter and never
    /// raises a quieter signal.
    pub limiter_ceiling_db: Option<f32>,
    /// Integrated loudness target in LUFS applied to the mixed bed. The gain is
    /// clamped to +/-24 dB and applied before the limiter, which must be
    /// declared too: normalizing without a ceiling is rejected rather than
    /// hard-clipped. The report names the pre-encode values only.
    pub loudness_target_lufs: Option<f32>,
    /// Compositor policy for this run: `auto`, `gpu` or `cpu`. `None` uses
    /// `auto`. The host supplies any product configuration explicitly. `gpu`
    /// fails the run when no adapter exists; `auto` prefers GPU and reports
    /// the CPU fallback in [`RenderStats::compositor`] (ADR 0005).
    pub compositor: Option<&'a str>,
}

impl RenderOptions<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.is_some_and(|poll| poll())
    }
}

/// The compositor that actually paints frames for one run.
///
/// `Cpu` is the reference path and always available. `Gpu` exists only when
/// the `gpu` feature is compiled in and a D3D12 adapter was acquired; every
/// operator mirrors the CPU reference operation by operation (ADR 0005), so
/// switching backends is a throughput decision, never a semantic one.
enum RunCompositor {
    /// The CPU reference path.
    Cpu,
    /// The D3D12 compute pipeline.
    #[cfg(feature = "gpu-compositor")]
    Gpu(media_gpu_compositor::GpuCompositor),
}

impl RunCompositor {
    /// The provenance string reported in [`RenderStats::compositor`].
    fn label(&self) -> String {
        match self {
            Self::Cpu => "cpu".to_string(),
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => format!("gpu: {} ({})", compositor.adapter_name(), compositor.backend()),
        }
    }

    /// GPU stage timings accumulated since the last call, as
    /// `[prepare, upload, dispatch, readback]`; all zero on the CPU path.
    fn take_gpu_timings(&mut self) -> [u64; 4] {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => {
                let timings = compositor.take_timings();
                [timings.prepare_micros, timings.upload_micros, timings.dispatch_micros, timings.readback_micros]
            }
            Self::Cpu => [0; 4],
        }
    }

    /// Whether this run holds the GPU backend (false on the CPU path).
    #[cfg(feature = "gpu-compositor")]
    fn is_gpu(&self) -> bool {
        matches!(self, Self::Gpu(..))
    }

    /// Whether this run holds the GPU backend (false on the CPU path).
    #[cfg(not(feature = "gpu-compositor"))]
    fn is_gpu(&self) -> bool {
        false
    }

    /// GPU traffic/residency counters since the last call; zeros on the CPU path.
    fn take_telemetry(&mut self) -> GpuTelemetryReport {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => {
                let t = compositor.take_telemetry();
                GpuTelemetryReport {
                    texture_hits: t.texture_hits,
                    texture_misses: t.texture_misses,
                    upload_calls: t.upload_calls,
                    upload_bytes: t.upload_bytes,
                    readback_calls: t.readback_calls,
                    readback_bytes: t.readback_bytes,
                    sync_wait_micros: t.sync_wait_micros,
                    vram_peak_bytes: t.vram_peak_bytes,
                    device_loss_count: t.device_loss_count,
                }
            }
            Self::Cpu => GpuTelemetryReport::default(),
        }
    }

    /// A GPU failure the compositor recovered from by reopening the device.
    fn take_recovered(&mut self) -> Vec<RecoveredFailure> {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => compositor
                .take_recovered()
                .map(|error| RecoveredFailure {
                    stage: error.stage.as_str().to_string(),
                    op: error.op.map(str::to_string),
                    hresult: error.hresult.map(|code| format!("{code:#010x}")),
                    device_removed: error.device_removed.map(|code| format!("{code:#010x}")),
                    message: error.message,
                })
                .into_iter()
                .collect(),
            Self::Cpu => Vec::new(),
        }
    }

    /// Solid fill, mirroring `Paint::fill`.
    fn fill(&mut self, frame: &mut Frame, color: Rgba) -> Result<(), Error> {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => compositor.fill(frame, color.0).map_err(gpu_failure)?,
            Self::Cpu => frame.fill(color),
        }
        Ok(())
    }

    /// Vertical gradient through evenly spaced stops, mirroring `Paint::v_gradient`.
    fn v_gradient(&mut self, frame: &mut Frame, stops: &[Rgba]) -> Result<(), Error> {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => {
                let bytes: Vec<[u8; 4]> = stops.iter().map(|stop| stop.0).collect();
                compositor.v_gradient(frame, &bytes).map_err(gpu_failure)?
            }
            Self::Cpu => frame.v_gradient(stops),
        }
        Ok(())
    }

    /// Radial center-to-edge gradient, mirroring `Paint::radial`.
    fn radial(&mut self, frame: &mut Frame, center: Rgba, edge: Rgba) -> Result<(), Error> {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => compositor.radial(frame, center.0, edge.0).map_err(gpu_failure)?,
            Self::Cpu => frame.radial(center, edge),
        }
        Ok(())
    }

    /// The authored vignette formula, mirroring `Vignette::apply`.
    fn vignette(&mut self, frame: &mut Frame, strength: f32) -> Result<(), Error> {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => compositor.vignette(frame, strength).map_err(gpu_failure)?,
            Self::Cpu => Vignette::new(strength).apply(frame),
        }
        Ok(())
    }

    /// Camera resample, mirroring `Paint::resample_from`.
    fn resample(&mut self, dst: &mut Frame, src: &Frame, zoom: f32, focus: [f32; 2], rotate: f32) -> Result<(), Error> {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => compositor.resample(dst, src, zoom, focus, rotate).map_err(gpu_failure)?,
            Self::Cpu => dst.resample_from(src, zoom, focus, rotate),
        }
        Ok(())
    }

    /// Texture-quad composite over the destination through the node transform.
    #[cfg(feature = "gpu-compositor")]
    fn composite_quad(
        &mut self,
        frame: &mut Frame,
        bitmap: &Bitmap,
        placement: &media_gpu_compositor::QuadPlacement,
    ) -> Result<(), Error> {
        match self {
            Self::Gpu(compositor) => compositor.composite_quad(frame, bitmap, placement).map_err(gpu_failure),
            Self::Cpu => Err(Error::invalid("composite_quad called on the CPU path")),
        }
    }

    /// Copies the resident GPU frame back into the host `frame` at an explicit
    /// CPU-island / encode boundary. No-op on the CPU reference path, where the
    /// host frame is already current.
    fn sync_to_host(&mut self, frame: &mut Frame) -> Result<(), Error> {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => compositor.sync_to_host(frame).map_err(gpu_failure),
            Self::Cpu => Ok(()),
        }
    }

    /// Count of GPU passes dispatched; detects a nested GPU quad inside a CPU
    /// island. Always 0 on the CPU reference path.
    fn gpu_pass_count(&self) -> u64 {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => compositor.gpu_pass_count(),
            Self::Cpu => 0,
        }
    }

    /// Records that a CPU island mutated `frame`; the next GPU pass on it
    /// re-uploads it instead of reading a stale resident surface. No-op on the
    /// CPU reference path.
    fn mark_host_dirty(&mut self, frame: &Frame) {
        match self {
            #[cfg(feature = "gpu-compositor")]
            Self::Gpu(compositor) => compositor.mark_host_dirty(frame),
            Self::Cpu => {}
        }
    }

    /// Paints a scene background. Starfield dots stay on the CPU reference;
    /// only the base fill/gradient goes through the selected backend.
    fn paint_background(&mut self, frame: &mut Frame, bg: &Background, seconds: f32) -> Result<(), Error> {
        match bg {
            Background::Solid { color } => self.fill(frame, parse_or(Some(color), Rgba([8, 10, 20, 255]))),
            Background::VGradient { colors } => {
                let stops: Vec<Rgba> = colors.iter().filter_map(|c| parse(c)).collect();
                if stops.is_empty() { self.fill(frame, Rgba([8, 10, 20, 255])) } else { self.v_gradient(frame, &stops) }
            }
            Background::Radial { center, edge } => {
                self.radial(frame, parse_or(Some(center), Rgba([12, 18, 38, 255])), parse_or(Some(edge), Rgba([4, 6, 12, 255])))
            }
            Background::Starfield { base, stars, tint, drift, twinkle } => {
                let stops: Vec<Rgba> = base.iter().filter_map(|c| parse(c)).collect();
                if stops.is_empty() {
                    self.fill(frame, Rgba([5, 7, 15, 255]))?;
                }
                else {
                    self.v_gradient(frame, &stops)?;
                }
                let tint = parse_or(tint.as_deref(), Rgba([180, 205, 255, 255]));
                frame.starfield(*stars, tint, *drift, *twinkle, seconds);
                Ok(())
            }
        }
    }
}

/// Turns a compositor failure into the render's error vocabulary: the frame
/// was not produced, so the run fails explicitly instead of silently
/// switching paths mid-film (ADR 0005).
///
/// The stage, operator, status code and device-removed verdict travel as
/// structured context. A render that dies on one frame out of thousands has to
/// say which stage died and why, otherwise "the compositor failed" is all a
/// host can report.
#[cfg(feature = "gpu-compositor")]
fn gpu_failure(error: media_gpu_compositor::GpuError) -> Error {
    let mut failure = Error::compositor(error.to_string()).with_context("stage", error.stage.as_str());
    if let Some(op) = error.op {
        failure = failure.with_context("op", op);
    }
    if let Some(hresult) = error.hresult {
        failure = failure.with_context("hresult", format!("{hresult:#010x}"));
    }
    if let Some(reason) = error.device_removed {
        failure = failure.with_context("device_removed", format!("{reason:#010x}"));
    }
    if let Some([width, height]) = error.frame {
        failure = failure.with_context("frame", format!("{width}x{height}"));
    }
    failure
}

/// The compositor a run will use plus its provenance label.
struct CompositorSetup {
    compositor: RunCompositor,
    label: String,
    /// Policy the caller requested: `auto`, `gpu` or `cpu`.
    requested: String,
    /// Why an `auto` run fell back to CPU, when it did.
    degraded: Option<String>,
}

/// Resolves the explicit compositor policy, defaulting to `auto`.
///
/// `cpu` never touches the backend. `gpu` makes a missing adapter a hard
/// error. `auto` prefers GPU and names the CPU fallback in the label — a
/// silent fallback is never acceptable (ADR 0005).
fn resolve_compositor(request: Option<&str>) -> Result<CompositorSetup, Error> {
    let preference = request.unwrap_or("auto").trim().to_ascii_lowercase();
    match preference.as_str() {
        "cpu" => Ok(CompositorSetup {
            compositor: RunCompositor::Cpu,
            label: "cpu".to_string(),
            requested: preference,
            degraded: None,
        }),
        "gpu" | "auto" => match acquire_gpu() {
            Ok(compositor) => {
                let label = compositor.label();
                Ok(CompositorSetup { compositor, label, requested: preference, degraded: None })
            }
            Err(reason) if preference == "gpu" => Err(Error::unsupported(format!("compositor `gpu` requested but unavailable: {reason}"))),
            Err(reason) => Ok(CompositorSetup {
                compositor: RunCompositor::Cpu,
                label: format!("cpu (degraded: {reason})"),
                requested: preference,
                degraded: Some(reason),
            }),
        },
        other => Err(Error::invalid_input(format!("compositor must be `auto`, `gpu` or `cpu`, got {other:?}"))),
    }
}

/// Acquires the GPU pipeline from a hardware adapter only.
///
/// Software adapters (WARP et al.) are refused by the backend and stay on the
/// CPU path: their D3D12 compute path is best effort and crashes on some
/// hosts, so a silent software fallback is not acceptable.
#[cfg(feature = "gpu-compositor")]
fn acquire_gpu() -> Result<RunCompositor, String> {
    #[cfg(test)]
    if std::env::var("MEDIA_FORCE_NO_GPU").is_ok() {
        return Err("adapter suppressed by test harness".to_string());
    }
    media_gpu_compositor::GpuCompositor::new().map(RunCompositor::Gpu).map_err(|error| error.message)
}

/// Without the backend compiled in, there is nothing to acquire.
#[cfg(not(feature = "gpu-compositor"))]
fn acquire_gpu() -> Result<RunCompositor, String> {
    Err("media-render built without the `gpu` feature".to_string())
}

/// Removes a partially written artifact unless it was published.
///
/// Declared before the encoder so it drops *after* it: the writer releases the
/// file first, then this guard deletes it.
struct PartialOutput {
    path: PathBuf,
    published: bool,
}

impl PartialOutput {
    fn new(out: &Path) -> Self {
        Self::for_format(out, "mp4")
    }

    fn for_format(out: &Path, extension: &str) -> Self {
        // The encoder picks its container from the temporary file extension.
        let name = out.file_name().unwrap_or_default().to_string_lossy();
        let stem = name.strip_suffix(&format!(".{extension}")).unwrap_or(&name);
        let path = out.with_file_name(format!("{stem}.{}.partial.{extension}", std::process::id()));
        Self { path, published: false }
    }

    fn publish(&mut self, out: &Path) -> Result<(), Error> {
        std::fs::rename(&self.path, out).map_err(|e| Error::io(format!("cannot publish {} -> {}: {e}", self.path.display(), out.display())))?;
        self.published = true;
        Ok(())
    }
}

impl Drop for PartialOutput {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        // The sink writer may still be releasing the file when this runs, so
        // removal is retried briefly instead of silently leaving a stray file.
        for attempt in 0..12 {
            match std::fs::remove_file(&self.path) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1))),
            }
        }
    }
}

/// The system font candidates, per role. A project that declares `fonts` never
/// reaches this list.
///
/// The portable encoder runs on every host, so the candidates cover the
/// Windows install root, the Noto CJK packages shipped by Linux distributions
/// and the faces that ship with macOS. A missing role is still an explicit
/// error listing every path that was tried.
const SYSTEM_FONTS: [(&str, &[&str]); 3] = [
    (
        "regular",
        &[
            "C:\\Windows\\Fonts\\msyh.ttc",
            "C:\\Windows\\Fonts\\NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        ],
    ),
    (
        "bold",
        &[
            "C:\\Windows\\Fonts\\msyhbd.ttc",
            "C:\\Windows\\Fonts\\NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Bold.ttc",
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        ],
    ),
    (
        "mono",
        &[
            "C:\\Windows\\Fonts\\consola.ttf",
            "C:\\Windows\\Fonts\\DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/System/Library/Fonts/Menlo.ttc",
            "/System/Library/Fonts/Supplemental/Menlo.ttc",
        ],
    ),
];

/// Loads the three faces and returns the paths that were used.
///
/// Declared project fonts are an input contract: a missing or undecodable file
/// is an error, never a silent swap to another face. Without a declaration the
/// host probes the system candidates and still reports which files it loaded.
pub(crate) fn resolve_fonts(project: &Project) -> Result<(Fonts, Vec<String>, Vec<String>), Error> {
    let (bytes, used) = read_font_sources(project, |path| std::fs::read(path))?;
    let fonts = Fonts::from_bytes(&bytes[0], &bytes[1], &bytes[2])?;
    let hashes = bytes.iter().map(|data| fnv1a(data)).collect();
    Ok((fonts, used, hashes))
}

fn read_font_sources<T>(project: &Project, mut read: impl FnMut(&str) -> std::io::Result<T>) -> Result<(Vec<T>, Vec<String>), Error> {
    Ok(match &project.fonts {
        Some(spec) => {
            let mut bytes = Vec::with_capacity(3);
            let mut used = Vec::with_capacity(3);
            for (role, path) in spec.faces() {
                let data = read(path).map_err(|e| Error::io(format!("project font `{role}` at {path} cannot be read: {e}")))?;
                bytes.push(data);
                used.push(path.to_string());
            }
            (bytes, used)
        }
        None => {
            let mut bytes = Vec::with_capacity(3);
            let mut used = Vec::with_capacity(3);
            for (role, candidates) in SYSTEM_FONTS {
                let mut hit = None;
                for path in candidates {
                    if let Ok(data) = read(path) {
                        hit = Some((data, *path));
                        break;
                    }
                }
                let Some((data, path)) = hit
                else {
                    return Err(Error::io(format!("no {role} font found among: {}; declare `fonts` in the project", candidates.join(", "))));
                };
                bytes.push(data);
                used.push(path.to_string());
            }
            (bytes, used)
        }
    })
}

fn fnv1a(bytes: &[u8]) -> String {
    media_types::digest(bytes)
}

/// Names the encoder that actually wrote the file.
///
/// The portable MJPEG/PCM backend runs wherever no system H.264 encoder is
/// available, so a fixed `media-foundation` label would make a portable
/// delivery look like a Media Foundation one.
fn backend_label(backend: &str, has_audio: bool, audio_codec: &str) -> String {
    let container = match backend {
        "portable" => "portable+mjpeg",
        "videotoolbox" => "videotoolbox+h264",
        _ => "media-foundation+h264",
    };
    if has_audio && !audio_codec.is_empty() { format!("{container}+{audio_codec}") } else { container.to_string() }
}

/// Draws the cue covering `frame` near the bottom of the picture.
///
/// The backing box keeps white text legible over bright footage and is part of
/// the same frame the encoder receives, so the burned file and the exported
/// subtitle file show the same words at the same time.
fn paint_burned_subtitles(fonts: &mut Fonts, frame: &mut Frame, frame_index: u32, cues: &[BurnInCue]) {
    let Some(cue) = cues.iter().find(|cue| frame_index >= cue.range[0] && frame_index < cue.range[1])
    else {
        return;
    };
    if cue.lines.is_empty() {
        return;
    }
    let size = (frame.height as f32 * 0.045).max(12.0);
    let line_height = size * 1.25;
    let margin = frame.height as f32 * 0.06;
    let pad = size * 0.3;
    let count = cue.lines.len() as f32;
    let top = matches!(cue.anchor, media_scene::CueAnchor::Top);
    for (index, line) in cue.lines.iter().enumerate() {
        let width = fonts.measure(line, size, false, false);
        let x = (frame.width as f32 - width) / 2.0;
        let baseline = if top {
            margin + size * 1.05 + index as f32 * line_height
        }
        else {
            frame.height as f32 - margin - (count - 1.0 - index as f32) * line_height
        };
        frame.rect(x - pad, baseline - size * 1.05, width + pad * 2.0, size * 1.3, Rgba([0, 0, 0, 150]));
        fonts.draw_line(frame, line, x, baseline, size, media_text::FontId::Regular, Rgba([255, 255, 255, 255]));
    }
}

/// Parses, validates and renders a project JSON string into `out`.
pub fn render_project(json: &str, out: &Path, progress: &mut dyn FnMut(u32, u32)) -> Result<RenderStats, Error> {
    render_project_with(json, out, &RenderOptions::default(), progress)
}

/// Renders `out` with explicit range and cancellation.
///
/// The artifact is written to a sibling partial file and renamed only after the
/// encoder closes cleanly, so a cancelled or failed run never replaces the last
/// good output.
pub fn render_project_with(
    json: &str,
    out: &Path,
    options: &RenderOptions<'_>,
    progress: &mut dyn FnMut(u32, u32),
) -> Result<RenderStats, Error> {
    let mut project: Project = serde_json::from_str(json).map_err(|e| Error::invalid(format!("project json: {e}")))?;
    let run_started = Instant::now();
    // Semantic colors are resolved before validation, so every later stage
    // only ever sees concrete values and no paint path knows about tokens.
    resolve_design(&mut project)?;
    validate(&project)?;
    // The compositor is chosen once per run and its identity is reported in
    // the stats: `gpu` hard-fails without an adapter, `auto` names any CPU
    // degradation instead of crawling silently (ADR 0005).
    let compositor_setup = resolve_compositor(options.compositor)?;
    let mut compositor = compositor_setup.compositor;
    let (w, h) = (project.width, project.height);
    // The single clock for the whole run: the encoder, the audio interleave and
    // the report all derive their seconds from this rational base, never from
    // a rounded integer fps.
    let time_base = project.time_base();
    let fps_rounded =
        ((u64::from(time_base.numerator()) * 2 + u64::from(time_base.denominator())) / (2 * u64::from(time_base.denominator()))) as u32;
    let (fonts, font_paths, font_hashes) = resolve_fonts(&project)?;
    let mut fonts = fonts;
    let mut media = MediaLibrary::new();
    // The project layer's decode budget is bounded: a huge or hostile container
    // fails explicitly instead of exhausting memory mid-render.
    let limits = options.limits.unwrap_or_else(DecodeLimits::project_default);
    let range = resolve_range(&project, options)?;
    let (first, last) = (range.start, range.end);
    let scenes = scene_spans(&project, first, last);
    // 暗角唯一正式语义：`media.post-processing::Vignette`（G7 裁决，旧 raster 掩码已删）。
    // 强度完全来自 `project.post`；未声明就是不压暗。效果链与调色同属项目级
    // 观感，一并在这里编译一次。
    let post = PostChain::compile(&project, &mut media, limits)?;
    let plan = lower_audio(&project)?;
    // Embedded video audio can be the only reason this film has a sound track.
    let has_audio = project.audio.is_some() || !plan.clips.is_empty();
    let optional_missing = preflight(&project, &mut fonts, &mut media, limits, &plan, &|| options.cancelled())?;
    if options.cancelled() {
        return Err(Error::cancelled("render cancelled after resource preflight"));
    }
    let assets = fingerprint_assets(&project, &plan, &optional_missing);
    let audio_started = Instant::now();
    let (audio, audio_origin, loudness, limiter) = mix_export_audio(&project, &plan, &mut media, limits, options, range, has_audio)?;
    let audio_level = has_audio.then(|| media_harness::measure_f32(&audio));
    let audio_micros = audio_started.elapsed().as_micros() as u64;
    if options.cancelled() {
        return Err(Error::cancelled("render cancelled after the audio bed was built"));
    }
    let bitrate = (w * h * fps_rounded.max(1) / 2).clamp(2_000_000, 20_000_000);
    let mut partial = PartialOutput::new(out);
    if let Some(parent) = partial.path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(format!("cannot create output directory {}: {e}", parent.display())))?;
    }
    let mut encoder =
        Encoder::open_with_audio_codec(&partial.path, w, h, time_base, bitrate, plan.sample_rate, has_audio, options.audio_codec)?;
    let backend = encoder.backend().to_string();
    let audio_codec = encoder.audio_codec().to_string();

    let mut frame = Frame::new(w, h);
    let mut nv12 = Vec::new();
    let mut pcm16 = Vec::new();
    // Rasterize the world at the largest zoom the film uses, so a push-in has
    // full-resolution detail instead of a blown-up 1:1 frame.
    let ss = supersample(&project);
    let mut pool = FramePool::new((w as f32 * ss).round() as u32, (h as f32 * ss).round() as u32);
    let total = last - first;
    // The reported duration covers the interval that was actually written: the
    // loop below encodes exactly `total = last - first` frames, so a range
    // export never reports the whole film's `duration_frames` instead.
    let seconds = project.time_base().to_seconds(total);
    let mut written_samples = 0usize;
    let mut frame_micros = 0u64;
    let mut encode_micros = 0u64;
    let mut frame_paint_samples: Vec<u64> = Vec::with_capacity(total as usize);
    let mut frame_timings = FrameTimings::default();
    for f in first..last {
        if options.cancelled() {
            return Err(Error::cancelled(format!("render cancelled at frame {f} of {first}..{last}")));
        }
        let paint_started = Instant::now();
        paint_frame(&project, &mut fonts, &mut media, &post, &mut compositor, &mut pool, f, &mut frame, limits, &mut frame_timings)?;
        if let Some(cues) = options.subtitles {
            // Burn-in subtitles are a CPU island drawing on the host frame;
            // sync the resident GPU result back before they read it.
            compositor.sync_to_host(&mut frame)?;
            paint_burned_subtitles(&mut fonts, &mut frame, f, cues);
            compositor.mark_host_dirty(&frame);
        }
        let paint_elapsed = paint_started.elapsed().as_micros() as u64;
        frame_micros += paint_elapsed;
        frame_paint_samples.push(paint_elapsed);
        let encode_started = Instant::now();
        // Software encoding consumes host NV12 bytes: this is the single
        // per-frame whole-frame readback boundary.
        compositor.sync_to_host(&mut frame)?;
        frame.write_nv12(&mut nv12);
        encoder.write_video(&nv12, f - first)?;
        // Interleave audio with video in one-second blocks.
        if has_audio && ((f + 1 - first) % fps_rounded.max(1) == 0 || f + 1 == last) {
            let end_samples = project.time_base().to_samples(f + 1, plan.sample_rate);
            let start_samples = project.time_base().to_samples(first, plan.sample_rate);
            let start_samples = start_samples - audio_origin;
            let end_samples = (end_samples - audio_origin).min(audio.len() / 2);
            if end_samples > written_samples + start_samples {
                let chunk = &audio[(written_samples + start_samples) * 2..end_samples * 2];
                // Quantize only the block about to cross the encoder boundary.
                media_audio::write_pcm16(chunk, &mut pcm16);
                encoder.write_audio(&pcm16, written_samples as u64)?;
                written_samples = end_samples - start_samples;
            }
        }
        encode_micros += encode_started.elapsed().as_micros() as u64;
        progress(f + 1 - first, total);
    }
    let finish_started = Instant::now();
    encoder.finish()?;
    partial.publish(out)?;
    encode_micros += finish_started.elapsed().as_micros() as u64;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    let gpu_active = compositor.is_gpu();
    let gpu = compositor.take_gpu_timings();
    let recovered = compositor.take_recovered();
    let gpu_telemetry = compositor.take_telemetry();
    let gpu_micros = gpu.iter().sum::<u64>();
    let timings = RenderTimings {
        audio_micros,
        paint_micros: frame_micros.saturating_sub(gpu_micros + frame_timings.post_micros),
        prepare_micros: gpu[0],
        upload_micros: gpu[1],
        dispatch_micros: gpu[2],
        readback_micros: gpu[3],
        post_micros: frame_timings.post_micros,
        encode_micros,
        total_micros: run_started.elapsed().as_micros() as u64,
    };
    let frame_median_micros = median_u64(&frame_paint_samples);
    let frame_p95_micros = quantile_u64(&frame_paint_samples, 0.95);
    Ok(RenderStats {
        frames: total,
        width: w,
        height: h,
        fps: fps_rounded,
        time_base: [time_base.numerator(), time_base.denominator()],
        seconds,
        out: out.display().to_string(),
        bytes,
        backend: backend_label(&backend, has_audio, &audio_codec),
        compositor: compositor_setup.label,
        audio: has_audio,
        range: [first, last],
        fonts: font_paths,
        font_hashes,
        project_hash: fnv1a(json.as_bytes()),
        assets,
        scenes,
        audio_level,
        limiter,
        loudness,
        timings,
        frame_micros: frame_paint_samples,
        frame_median_micros,
        frame_p95_micros,
        recovered,
        optional_missing,
        requested_compositor: compositor_setup.requested,
        degraded_reason: compositor_setup.degraded,
        gpu: gpu_telemetry,
        draw_routing: draw_routing(gpu_active),
        software_islands: software_islands(gpu_active),
    })
}

/// The outcome of one traced render: the same result an untraced call returns,
/// plus everything the run recorded.
#[cfg(feature = "trace")]
#[derive(Debug)]
pub struct TracedRender {
    /// The render result, unchanged.
    pub result: Result<RenderStats, Error>,
    /// Recorded execution facts.
    pub trace: media_harness::Trace,
}

/// Renders like [`render_project_with`] and records the run.
///
/// The trace is aggregate: project shape, font files, declared optional slots,
/// the encoder configuration, published bytes and the failure class. Per-frame
/// and per-item detail belongs to the caller's own spans around this call.
#[cfg(feature = "trace")]
pub fn render_project_traced(json: &str, out: &Path, options: &RenderOptions<'_>, progress: &mut dyn FnMut(u32, u32)) -> TracedRender {
    use media_harness::{AssetKind, EventKind, Tracer};

    let mut tracer = Tracer::new();
    // The run-level span is orchestration, not a media stage; inner spans the
    // host adds are what the slow-span rule should judge.
    let result = tracer.span("run", |tracer| {
        if let Ok(project) = serde_json::from_str::<Project>(json) {
            tracer.record(EventKind::ProjectLoaded {
                scenes: project.scenes.len(),
                frames: project.duration_frames,
                fps: project.fps,
                width: project.width,
                height: project.height,
            });
        }
        match render_project_with(json, out, options, progress) {
            Ok(stats) => {
                for (role, path) in ["regular", "bold", "mono"].into_iter().zip(&stats.fonts) {
                    tracer.record(EventKind::FontResolved { role: role.to_string(), path: path.clone() });
                }
                for asset in &stats.assets {
                    let kind = match asset.kind.as_str() {
                        "image" => AssetKind::Image,
                        "video" => AssetKind::Video,
                        "audio" | "narration" => AssetKind::Audio,
                        _ => AssetKind::Other,
                    };
                    tracer.record(EventKind::AssetLoaded { path: asset.path.clone(), kind, bytes: asset.bytes });
                }
                for path in &stats.optional_missing {
                    tracer.record(EventKind::AssetMissing {
                        path: path.clone(),
                        kind: AssetKind::Other,
                        slot: "declared optional".to_string(),
                        required: false,
                    });
                }
                tracer.record(EventKind::EncodeOpened {
                    backend: stats.backend.clone(),
                    width: stats.width,
                    height: stats.height,
                    fps: stats.fps,
                    frames: stats.frames,
                });
                // A degraded `auto` is an observable event, not just a label.
                if let Some(rest) = stats.compositor.strip_prefix("cpu (degraded: ") {
                    tracer.record(EventKind::Degraded {
                        from: "gpu".to_string(),
                        to: "cpu".to_string(),
                        reason: rest.strip_suffix(')').unwrap_or(rest).to_string(),
                    });
                }
                tracer.record(EventKind::Encoded { frames: stats.frames, bytes: stats.bytes });
                tracer.record(EventKind::Published { path: stats.out.clone(), bytes: stats.bytes });
                // Stage timings and recovered compositor failures are what make
                // a finished run reviewable: a run that reopened its device
                // halfway through is not the same as one that never did.
                for recovered in &stats.recovered {
                    tracer.record(EventKind::GpuRecovered { stage: recovered.stage.clone(), message: recovered.message.clone() });
                }
                for (stage, micros) in [
                    ("audio", stats.timings.audio_micros),
                    ("paint", stats.timings.paint_micros),
                    ("prepare", stats.timings.prepare_micros),
                    ("upload", stats.timings.upload_micros),
                    ("dispatch", stats.timings.dispatch_micros),
                    ("readback", stats.timings.readback_micros),
                    ("post", stats.timings.post_micros),
                    ("encode", stats.timings.encode_micros),
                    ("total", stats.timings.total_micros),
                ] {
                    tracer.record(EventKind::StageTimed { stage: stage.to_string(), micros });
                }
                Ok(stats)
            }
            Err(error) => {
                match error.code() {
                    "invalid_scene" | "invalid_input" => {
                        tracer.record(EventKind::ValidationFailed { subject: "render".to_string(), message: error.message.clone() })
                    }
                    "cancelled" => tracer.record(EventKind::Cancelled { frame: cancelled_frame(&error.message) }),
                    "compositor" => tracer.record(EventKind::PaintFailed {
                        scene: 0,
                        item: None,
                        message: format!("{}: {}", error.message, render_error_context(&error)),
                    }),
                    "encode" | "unsupported_platform" => {
                        tracer.record(EventKind::EncodeFailed { message: format!("{}: {}", error.code(), error.message) })
                    }
                    _ => tracer.record(EventKind::Note { message: format!("{}: {}", error.code(), error.message) }),
                };
                Err(error)
            }
        }
    });
    TracedRender { result, trace: tracer.finish() }
}

/// Reads the frame number out of `render cancelled at frame {f} of …`.
#[cfg(feature = "trace")]
fn cancelled_frame(message: &str) -> u32 {
    message.split("frame ").nth(1).and_then(|rest| rest.split_whitespace().next()).and_then(|frame| frame.parse().ok()).unwrap_or(0)
}

/// Renders an error's structured context as `key=value` pairs.
#[cfg(feature = "trace")]
fn render_error_context(error: &Error) -> String {
    error.context().iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join(" ")
}

/// Facts about one previewed frame.
#[derive(serde::Serialize, Debug)]
pub struct PreviewStats {
    pub frame: u32,
    pub width: u32,
    pub height: u32,
    /// Font files the preview loaded, in role order.
    pub fonts: Vec<String>,
    pub project_hash: String,
}

/// Evaluates one project frame and writes it as a PNG.
///
/// This is the preview path. It resolves fonts, runs the same contract checks
/// and paints through the same [`paint_frame`] as an export, so reviewing frame
/// 137 is reviewing the frame the encoder will receive. It does not synthesize
/// the audio bed: the preview is a picture.
pub fn preview_frame(json: &str, frame: u32, out: &Path) -> Result<PreviewStats, Error> {
    let (frame_buffer, font_paths) = render_frame_value(json, frame)?;
    let (w, h) = (frame_buffer.width, frame_buffer.height);
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(format!("cannot create {}: {e}", parent.display())))?;
    }
    crate::write_png_file(out, w, h, &frame_buffer.pixels)?;
    Ok(PreviewStats { frame, width: w, height: h, fonts: font_paths, project_hash: fnv1a(json.as_bytes()) })
}

/// Evaluates one project frame and returns the rasterized frame.
///
/// Same contract checks, design resolution, font resolution and painter as
/// [`preview_frame`], so review tooling that composes frames (storyboards,
/// contact sheets) shows the frame the encoder receives instead of a second
/// interpretation of the scene.
pub fn render_frame_at(json: &str, frame: u32) -> Result<Frame, Error> {
    render_frame_value(json, frame).map(|(frame, _)| frame)
}

/// Shared body of the preview paths: paints `frame` and reports the fonts used.
fn render_frame_value(json: &str, frame: u32) -> Result<(Frame, Vec<String>), Error> {
    let mut project: Project = serde_json::from_str(json).map_err(|e| Error::invalid(format!("project json: {e}")))?;
    resolve_design(&mut project)?;
    validate(&project)?;
    if frame >= project.duration_frames {
        return Err(Error::invalid(format!("frame {frame} is outside 0..{}", project.duration_frames)));
    }
    let (fonts, font_paths, _font_hashes) = resolve_fonts(&project)?;
    let mut fonts = fonts;
    let mut media = MediaLibrary::new();
    let limits = DecodeLimits::project_default();
    let plan = lower_audio(&project)?;
    preflight(&project, &mut fonts, &mut media, limits, &plan, &|| false)?;
    let (w, h) = (project.width, project.height);
    let ss = supersample(&project);
    let mut pool = FramePool::new((w as f32 * ss).round() as u32, (h as f32 * ss).round() as u32);
    let mut frame_buffer = Frame::new(w, h);
    let post = PostChain::compile(&project, &mut media, limits)?;
    let mut compositor = resolve_compositor(None)?.compositor;
    let mut frame_timings = FrameTimings::default();
    paint_frame(&project, &mut fonts, &mut media, &post, &mut compositor, &mut pool, frame, &mut frame_buffer, limits, &mut frame_timings)?;
    // Preview returns the host frame, so bring the resident GPU result back at
    // this single-frame boundary.
    compositor.sync_to_host(&mut frame_buffer)?;
    Ok((frame_buffer, font_paths))
}

/// Validates the requested interval against the film.
fn resolve_range(project: &Project, options: &RenderOptions<'_>) -> Result<FrameRange, Error> {
    let Some(range) = options.range
    else {
        return Ok(FrameRange { start: 0, end: project.duration_frames });
    };
    if range.start >= range.end {
        return Err(Error::invalid(format!("frame range {range:?} is empty (start must be below end)")));
    }
    if range.end > project.duration_frames {
        return Err(Error::invalid(format!("frame range ends at {} but the film is {} frames", range.end, project.duration_frames)));
    }
    Ok(range)
}

/// Which audio sources can sound inside one preview window.
///
/// A preview is a picture, so nothing here changes pixels: the digest still
/// carries the audio inputs preflight has to check *inside* this range. A
/// source that cannot sound in the window is elided, which is what keeps a
/// word or beat edit from invalidating every unrelated preview cache entry.
/// Windows stay conservative: a duration that cannot be resolved keeps the
/// source in every range instead of dropping a broken input from the report.
struct AudioScope {
    bgm: bool,
    narration: bool,
    sfx: Vec<bool>,
    voice: Vec<bool>,
    notes: Vec<bool>,
    phrases: Vec<bool>,
    patterns: Vec<bool>,
    clips: Vec<bool>,
    /// An embedded video track can sound through any nested instance, so its
    /// local time is not guessed and the whole plan is kept instead.
    embedded: bool,
}

impl AudioScope {
    fn collect(project: &Project, plan: &AudioPlan, range: FrameRange) -> Self {
        let time_base = project.time_base();
        let fps = f64::from(time_base.numerator()) / f64::from(time_base.denominator()).max(1.0);
        let film_end = f64::from(project.duration_frames);
        let (start, end) = (f64::from(range.start), f64::from(range.end));
        let to_frames = |seconds: f64| if seconds.is_finite() { seconds * fps } else { film_end };
        let hits = |from: f64, to: f64| {
            let to = if to.is_finite() { to.max(from) } else { film_end };
            from < end && start < to
        };
        let open = |from: f64| from < end;
        let window = |from: f64, duration: Option<f64>| match duration {
            Some(duration) if duration.is_finite() && duration > 0.0 => hits(from, from + duration),
            _ => open(from),
        };
        Self {
            bgm: plan.bgm.is_some(),
            narration: plan.narration.as_ref().is_some_and(|narration| open(f64::from(narration.delay_frames))),
            sfx: plan
                .sfx
                .iter()
                .map(|placement| {
                    let from = placement.onset.map(to_frames).unwrap_or(f64::from(placement.at_frames));
                    window(from, placement.request.resolve().ok().map(|spec| f64::from(spec.duration)))
                })
                .collect(),
            voice: plan
                .voice
                .iter()
                .map(|placement| window(f64::from(placement.at_frames), Some(placement.samples.len() as f64 / f64::from(plan.sample_rate))))
                .collect(),
            notes: plan
                .notes
                .iter()
                .map(|placement| {
                    let from = placement.onset.map(to_frames).unwrap_or(f64::from(placement.at_frames));
                    window(from, placement.request.resolve().ok().map(|spec| f64::from(spec.duration)))
                })
                .collect(),
            phrases: plan
                .phrases
                .iter()
                .map(|placement| {
                    // The release of the last note rings past its written
                    // duration; printing the phrase a little long is cheaper
                    // than invalidating a tail that still sounds.
                    let written =
                        placement.request.notes.iter().map(|note| f64::from(note.at) + f64::from(note.duration)).fold(0.0_f64, f64::max);
                    window(f64::from(placement.at_frames), Some(written + 0.5))
                })
                .collect(),
            patterns: plan
                .patterns
                .iter()
                .map(|placement| {
                    window(
                        f64::from(placement.at_frames),
                        placement.request.resolve().ok().map(|pattern| f64::from(pattern.duration_seconds())),
                    )
                })
                .collect(),
            clips: plan
                .clips
                .iter()
                .map(|placement| window(f64::from(placement.at_frames), placement.duration_frames.map(|frames| f64::from(frames))))
                .collect(),
            embedded: has_embedded_audio(project.scenes.iter().flat_map(|scene| scene.items.iter()))
                || has_embedded_audio(project.components.iter().flat_map(|component| component.items.iter())),
        }
    }

    fn any(&self) -> bool {
        self.bgm
            || self.narration
            || self.embedded
            || self
                .sfx
                .iter()
                .chain(&self.voice)
                .chain(&self.notes)
                .chain(&self.phrases)
                .chain(&self.patterns)
                .chain(&self.clips)
                .any(|keep| *keep)
    }
}

/// Whether any node in the tree opts into its video's embedded audio track.
fn has_embedded_audio<'a>(nodes: impl IntoIterator<Item = &'a Node>) -> bool {
    for node in nodes {
        if matches!(&node.item, Item::Video { audio: Some(_), .. }) {
            return true;
        }
        if has_embedded_audio(node.item.children()) {
            return true;
        }
    }
    false
}

/// Drops the entries whose parallel scope mask is `false`.
fn retain_masked<T>(items: &mut Vec<T>, mask: &[bool]) {
    let mut index = 0;
    items.retain(|_| {
        let keep = mask.get(index).copied().unwrap_or(false);
        index += 1;
        keep
    });
}

/// Hashes the inputs of a preview, excluding out-of-range shot backgrounds,
/// shot cameras, shot anchors and artwork that cannot contribute to preflight.
/// Audio sources that cannot sound inside the range are elided too. The
/// complete project is validated before any definition is elided. File
/// content and the selected font faces also contribute to the digest.
pub fn preview_dependency_digest(json: &str, range: FrameRange) -> Result<String, Error> {
    let mut project: Project = serde_json::from_str(json).map_err(|error| Error::invalid(format!("project json: {error}")))?;
    resolve_design(&mut project)?;
    validate(&project)?;
    resolve_range(&project, &RenderOptions { range: Some(range), ..Default::default() })?;
    let scope = AudioScope::collect(&project, &lower_audio(&project)?, range);

    fn collect(nodes: &[Node], pending: &mut Vec<media_scene::NodeId>) {
        for node in nodes {
            match &node.item {
                Item::Instance { component, .. } => pending.push(component.clone()),
                _ => {
                    for child in node.item.children() {
                        collect(std::slice::from_ref(child), pending);
                    }
                }
            }
        }
    }
    fn retain_preflight_inputs(node: &mut Node) -> bool {
        match &mut node.item {
            Item::Shape { .. } | Item::Path { .. } | Item::Morph { .. } | Item::Glow { .. } => false,
            Item::Layer { items, .. } => {
                items.retain_mut(retain_preflight_inputs);
                !items.is_empty()
            }
            Item::Matte { items, matte, .. } => {
                items.retain_mut(retain_preflight_inputs);
                if retain_preflight_inputs(matte) {
                    return true;
                }
                // A matte slot is mandatory in the IR. Use an empty group in
                // the digest when the mask has no preflight dependencies.
                **matte = Node::plain(Item::Layer { at: 0, dur: 0, zoom_from: 1.0, zoom_to: 1.0, edge: 0.0, items: Vec::new() });
                !items.is_empty()
            }
            _ => true,
        }
    }

    let mut pending = Vec::new();
    for scene in &mut project.scenes {
        if scene.start < range.end && range.start < scene.start + scene.duration {
            collect(&scene.items, &mut pending);
        }
        else {
            // An invisible shot cannot contribute pixels, so its anchor is not
            // a preview input either. Canonicalize the timeline fields: moving
            // a shot that lives outside this window must not invalidate it.
            scene.start = 0;
            scene.duration = 0;
            scene.transition = None;
            scene.design = None;
            scene.background = Background::default();
            scene.camera = None;
            scene.items.retain_mut(retain_preflight_inputs);
        }
    }
    let mut visible = std::collections::BTreeSet::new();
    while let Some(id) = pending.pop() {
        if visible.insert(id.clone()) {
            if let Some(component) = find_component(&project, &id) {
                collect(&component.items, &mut pending);
            }
        }
    }
    for component in &mut project.components {
        if !visible.contains(&component.id) {
            component.items.retain_mut(retain_preflight_inputs);
        }
    }
    if !scope.embedded {
        if !scope.any() {
            project.audio = None;
        }
        else if let Some(audio) = &mut project.audio {
            if !scope.bgm {
                audio.bgm = None;
            }
            if !scope.narration {
                audio.narration = None;
            }
            retain_masked(&mut audio.sfx, &scope.sfx);
            retain_masked(&mut audio.voice, &scope.voice);
            retain_masked(&mut audio.notes, &scope.notes);
            retain_masked(&mut audio.phrases, &scope.phrases);
            retain_masked(&mut audio.patterns, &scope.patterns);
            retain_masked(&mut audio.clips, &scope.clips);
            let silent = audio.bgm.is_none()
                && audio.narration.is_none()
                && audio.sfx.is_empty()
                && audio.voice.is_empty()
                && audio.notes.is_empty()
                && audio.phrases.is_empty()
                && audio.patterns.is_empty()
                && audio.clips.is_empty();
            if silent {
                project.audio = None;
            }
        }
    }
    let (font_hashes, font_paths) = read_font_sources(&project, |path| fingerprint_file(path).map(|(_, hash)| hash))?;
    // A newly readable optional file must change the key even if it was absent
    // from the previous render report. Fingerprint before decoder preflight.
    let assets = fingerprint_assets(&project, &lower_audio(&project)?, &[]);
    let bytes = serde_json::to_vec(&(project, font_paths, font_hashes, assets))
        .map_err(|error| Error::invalid(format!("preview dependencies: {error}")))?;
    Ok(fnv1a(&bytes))
}

fn mix_export_audio(
    project: &Project,
    plan: &AudioPlan,
    media: &mut MediaLibrary,
    limits: DecodeLimits,
    options: &RenderOptions<'_>,
    range: FrameRange,
    has_audio: bool,
) -> Result<(Vec<f32>, usize, Option<LoudnessStats>, Option<LimiterStats>), Error> {
    let mastering = options.loudness_target_lufs.is_some() || options.limiter_ceiling_db.is_some();
    if !mastering {
        if !has_audio {
            return Ok((Vec::new(), 0, None, None));
        }
        let start = plan.time_base.to_samples(range.start, plan.sample_rate);
        let end = plan.time_base.to_samples(range.end, plan.sample_rate);
        let cancel = || options.cancelled();
        match lower_console(project) {
            None => return Ok((build_audio_range_with(plan, media, limits, start..end, &cancel)?, start, None, None)),
            Some(console) if range.start != 0 || range.end != plan.duration_frames => {
                return Ok((console.mix_range(plan, media, limits, start..end, &cancel)?, start, None, None));
            }
            Some(_) => {}
        }
    }
    let (pcm, loudness, limiter) = mix_project(project, plan, media, limits, options)?;
    Ok((pcm, 0, loudness, limiter))
}

fn mix_project(
    project: &Project,
    plan: &AudioPlan,
    media: &mut MediaLibrary,
    limits: DecodeLimits,
    options: &RenderOptions<'_>,
) -> Result<(Vec<f32>, Option<LoudnessStats>, Option<LimiterStats>), Error> {
    let mut audio = if let Some(console) = lower_console(project) {
        console.mix(plan, media, limits, &|| options.cancelled())?
    }
    else {
        build_audio_with(plan, media, limits, &|| options.cancelled())?
    };
    // Normalization and limiting are one pass over the floating bed: a gain toward a
    // target raises peaks, so the ceiling has to be the last word on the same
    // samples. A target without a ceiling would have to hard-clip, which is
    // never a silent fallback.
    let mut loudness = None;
    let mut limiter = None;
    if options.loudness_target_lufs.is_some() || options.limiter_ceiling_db.is_some() {
        let channels = usize::from(plan.channels.max(1));
        let floats = &mut audio;
        let mut gain = None;
        if let Some(target) = options.loudness_target_lufs {
            if options.limiter_ceiling_db.is_none() {
                return Err(Error::invalid_input(
                    "a loudness target needs `limiter_ceiling_db`: normalizing without a ceiling would hard-clip the bed",
                ));
            }
            let measured = media_digital_signal_processing::measure_loudness(floats, channels, plan.sample_rate);
            let gain_db = (target - measured.integrated_lufs).clamp(-24.0, 24.0);
            let linear = 10f32.powf(gain_db / 20.0);
            for sample in floats.iter_mut() {
                *sample *= linear;
            }
            gain = Some((target, measured.integrated_lufs, gain_db));
        }
        let mut iterations = 0u32;
        if let Some(ceiling) = options.limiter_ceiling_db {
            // The limiter works on sample peaks, so an oversampled peak can
            // still land above the ceiling. Lower the sample-peak ceiling by
            // the excess and run again instead of shipping an over-ceiling file.
            let gained = floats.clone();
            let mut ceiling_db = ceiling;
            let mut report = media_digital_signal_processing::LimiterReport { max_reduction_db: 0.0, output_peak_db: 0.0, limited: 0 };
            let mut true_peak = 0.0f32;
            for attempt in 0..MAX_LIMITER_PASSES {
                iterations = attempt + 1;
                floats.clear();
                floats.extend_from_slice(&gained);
                report = media_digital_signal_processing::limit_interleaved(floats, ceiling_db, 60.0, plan.sample_rate as f32);
                true_peak = media_digital_signal_processing::true_peak_db(floats, channels);
                if true_peak <= ceiling + LIMITER_TRUE_PEAK_TOLERANCE_DB {
                    break;
                }
                ceiling_db -= true_peak - ceiling;
            }
            limiter = Some(LimiterStats {
                max_reduction_db: report.max_reduction_db,
                output_peak_db: report.output_peak_db,
                output_true_peak_db: true_peak,
                limited: report.limited,
                iterations,
            });
        }
        if let Some((target, before, gain_db)) = gain {
            let after = media_digital_signal_processing::measure_loudness(floats, channels, plan.sample_rate);
            loudness = Some(LoudnessStats {
                target_lufs: target,
                pcm_before_lufs: before,
                pcm_after_lufs: after.integrated_lufs,
                gain_db,
                iterations,
            });
        }
    }
    Ok((audio, loudness, limiter))
}

/// Write the film's stereo float mix without opening a compositor or encoder.
/// Apply mastering to the whole bed before clipping the interval, so a seek
/// preserves incoming tails, limiter state and integrated loudness.
pub fn render_audio_with(json: &str, out: &Path, options: &RenderOptions<'_>) -> Result<usize, Error> {
    Ok(audition_audio(json, out, options, &crate::AudioSelection::default())?.samples)
}

/// A host-owned audition for one project revision and track selection.
/// Samples are returned before mastering; project or asset edits require a
/// new session.
pub struct AudioAuditionSession {
    mixer: media_audio::bus::ConsoleSession,
    time_base: media_types::TimeBase,
    sample_rate: u32,
    duration_frames: u32,
}

impl AudioAuditionSession {
    /// Prepare exact mixer checkpoints at intervals of this many sample frames.
    pub fn prepare_seek_index(
        &mut self,
        stride: std::num::NonZeroUsize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<media_audio::bus::SeekPreparation, Error> {
        self.mixer.prepare_seek_index(stride, cancel)
    }

    /// Output sample rate in Hz. The output is interleaved stereo.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Publish a WAV for this interval and return its preview and replay work.
    pub fn write_wav(
        &mut self,
        range: FrameRange,
        out: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(crate::AudioPreview, std::ops::Range<usize>, usize), Error> {
        let start = self.time_base.to_samples(range.start, self.sample_rate);
        let end = self.time_base.to_samples(range.end, self.sample_rate);
        validate_audio_wav_span(start, end)?;
        let audition = self.audition(range, cancel)?;
        let preview = publish_audio_wav(&audition.samples, self.sample_rate, range, out, cancel)?;
        Ok((preview, audition.processed, audition.max_block_frames))
    }

    /// Read a half-open interval in project frames, retaining mixer checkpoints
    /// for later requests. The result reports the actual sample span processed.
    pub fn audition(&mut self, range: FrameRange, cancel: &dyn Fn() -> bool) -> Result<media_audio::bus::ConsoleAudition, Error> {
        if range.start >= range.end || range.end > self.duration_frames {
            return Err(Error::invalid("audio audition range is empty or outside the film"));
        }
        let start = self.time_base.to_samples(range.start, self.sample_rate);
        let end = self.time_base.to_samples(range.end, self.sample_rate);
        self.mixer.audition(start..end, cancel)
    }
}

/// Prepare a stateful console audition without opening an encoder or GPU.
pub fn open_audio_audition(json: &str, selection: &crate::AudioSelection, limits: DecodeLimits) -> Result<AudioAuditionSession, Error> {
    let (project, plan) = prepare_audio_audition(json, selection)?;
    let console = lower_console(&project).ok_or_else(|| Error::invalid("an audition session requires an audio mix console"))?;
    let (time_base, sample_rate, duration_frames) = (plan.time_base, plan.sample_rate, plan.duration_frames);
    let mixer = console.into_session(plan, limits)?;
    Ok(AudioAuditionSession { mixer, time_base, sample_rate, duration_frames })
}

/// Prepare a stateful audition with the normal project decode budget.
pub fn open_audio_audition_default(json: &str, selection: &crate::AudioSelection) -> Result<AudioAuditionSession, Error> {
    open_audio_audition(json, selection, DecodeLimits::project_default())
}

fn prepare_audio_audition(json: &str, selection: &crate::AudioSelection) -> Result<(Project, AudioPlan), Error> {
    let mut project: Project = serde_json::from_str(json).map_err(|e| Error::invalid(format!("project json: {e}")))?;
    crate::audition::select(&mut project, selection)?;
    resolve_design(&mut project)?;
    validate(&project)?;
    let plan = lower_audio(&project)?;
    if project.audio.is_none() && plan.clips.is_empty() {
        return Err(Error::invalid("project has no audio"));
    }
    Ok((project, plan))
}

/// Render a selected mix with a waveform measured on the same published samples.
pub fn audition_audio(
    json: &str,
    out: &Path,
    options: &RenderOptions<'_>,
    selection: &crate::AudioSelection,
) -> Result<crate::AudioPreview, Error> {
    let (project, plan) = prepare_audio_audition(json, selection)?;
    let range = resolve_range(&project, options)?;
    let start = plan.time_base.to_samples(range.start, plan.sample_rate);
    let end = plan.time_base.to_samples(range.end, plan.sample_rate);
    validate_audio_wav_span(start, end)?;
    let limits = options.limits.unwrap_or_else(DecodeLimits::project_default);
    let mut media = MediaLibrary::new();
    let audio;
    let dry_range = options.loudness_target_lufs.is_none() && options.limiter_ceiling_db.is_none();
    let console = if dry_range { lower_console(&project) } else { None };
    let pcm = if let Some(console) = console {
        audio = console.mix_range(&plan, &mut media, limits, start..end, &|| options.cancelled())?;
        &audio[..]
    }
    else if dry_range {
        audio = build_audio_range_with(&plan, &mut media, limits, start..end, &|| options.cancelled())?;
        &audio[..]
    }
    else {
        (audio, _, _) = mix_project(&project, &plan, &mut media, limits, options)?;
        &audio[start * 2..end * 2]
    };
    publish_audio_wav(pcm, plan.sample_rate, range, out, &|| options.cancelled())
}

fn validate_audio_wav_span(start: usize, end: usize) -> Result<(), Error> {
    if end <= start || end - start > (u32::MAX as usize - 36) / 8 {
        return Err(Error::invalid("audio interval cannot fit in a stereo float WAV"));
    }
    Ok(())
}

fn publish_audio_wav(
    pcm: &[f32],
    sample_rate: u32,
    range: FrameRange,
    out: &Path,
    cancel: &dyn Fn() -> bool,
) -> Result<crate::AudioPreview, Error> {
    let mut partial = PartialOutput::for_format(out, "wav");
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(format!("cannot create output directory {}: {e}", parent.display())))?;
    }
    let path = partial.path.to_str().ok_or_else(|| Error::invalid("WAV output path must be UTF-8"))?;
    let report = crate::AudioPreview::measure(pcm, sample_rate, range);
    crate::write_wav_f32_file(path, pcm, sample_rate)?;
    if cancel() {
        return Err(Error::cancelled("audio render cancelled"));
    }
    partial.publish(out)?;
    Ok(report)
}

fn lower_console(project: &Project) -> Option<media_audio::bus::Console> {
    use media_audio::bus::{Console, Source, Strip};
    let audio = project.audio.as_ref()?;
    let mix = audio.mix.as_ref()?;
    let mut routes = std::collections::BTreeMap::new();
    if let Some(b) = &audio.bgm {
        routes.insert(Source::Bed, b.track.as_deref().unwrap_or("bgm").to_owned());
    }
    if let Some(n) = &audio.narration {
        routes.insert(Source::Narration, n.track.as_deref().unwrap_or("narration").to_owned());
    }
    macro_rules! route {
        ($field:ident, $kind:ident) => {
            for (i, source) in audio.$field.iter().enumerate() {
                routes.insert(Source::$kind(i), source.track.as_deref().unwrap_or(stringify!($field)).to_owned());
            }
        };
    }
    route!(notes, Note);
    route!(phrases, Phrase);
    route!(sfx, Effect);
    route!(voice, Song);
    route!(patterns, Pattern);
    route!(clips, Clip);
    let mut index = audio.clips.len();
    for scene in &project.scenes {
        for node in &scene.items {
            if let Item::Video { at, dur, audio: Some(sound), .. } = &node.item {
                if *dur > 0 && *at < scene.duration {
                    routes.insert(Source::Clip(index), sound.track.as_deref().unwrap_or("video").to_owned());
                    index += 1;
                }
            }
        }
    }
    let samples = |points: &[(u32, f32)]| {
        points.iter().map(|&(frame, value)| (project.time_base().to_samples(frame, media_types::SAMPLE_RATE), value)).collect()
    };
    let strips = mix
        .tracks
        .iter()
        .map(|s| Strip {
            name: s.track.clone(),
            gain: s.gain,
            pan: s.pan,
            gain_points: samples(&s.gain_points),
            pan_points: samples(&s.pan_points),
            send: s.send,
            pre_fader: s.pre_fader,
            duck: s.duck.clone(),
            bus: s.bus.clone(),
            eq: s.eq,
            delay_ms: s.delay_ms,
        })
        .collect();
    let buses = mix
        .buses
        .iter()
        .map(|b| media_audio::bus::Bus {
            name: b.name.clone(),
            parent: b.parent.clone(),
            gain: b.gain,
            send: b.send,
            size: b.size,
            tail: b.tail,
        })
        .collect();
    Some(Console { routes, strips, size: mix.size, tail: mix.tail, buses })
}

/// Lowers the scene's `AudioSpec` into the mixer's neutral track plan.
///
/// The plan carries the project default sample rate; `media.audio` never sees
/// the scene IR, so the audio crate stays free of scene semantics. This is
/// the authoritative lowering: hosts and tests reuse it instead of building
/// plans by hand. Voice songs are rendered here — the production side owns the
/// `media.voice` contract and hands the mixer finished samples only.
///
/// # Errors
/// An invalid voice spec fails the lowering through `media.voice`'s contract.
pub fn lower_audio(project: &Project) -> Result<AudioPlan, Error> {
    let spec = project.audio.as_ref();
    let mut clips = spec
        .map(|a| {
            a.clips
                .iter()
                .map(|c| ClipPlacement {
                    src: c.src.clone(),
                    at_frames: c.at,
                    duration_frames: c.dur,
                    offset_frames: c.offset_frames,
                    speed: 1.0,
                    volume: c.volume,
                    fade_in_frames: c.fade_in,
                    fade_out_frames: c.fade_out,
                    // Imported audio is a required input unless declared optional.
                    required: c.required,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for scene in &project.scenes {
        for node in &scene.items {
            collect_video_audio(scene, node, &mut clips);
        }
    }
    // Both scene inputs store fades in picture frames. The mixer's ramp
    // lengths count stereo sample frames, independently of playback speed.
    let fade_samples = |frames| project.time_base().to_samples(frames, media_types::SAMPLE_RATE).min(u32::MAX as usize) as u32;
    for clip in &mut clips {
        clip.fade_in_frames = fade_samples(clip.fade_in_frames);
        clip.fade_out_frames = fade_samples(clip.fade_out_frames);
    }
    Ok(AudioPlan {
        sample_rate: media_types::SAMPLE_RATE,
        channels: 2,
        time_base: project.time_base(),
        duration_frames: project.duration_frames,
        bgm: spec.and_then(|a| a.bgm.as_ref()).map(|b| BgmPlan { volume: b.volume, mood: b.mood.clone() }),
        narration: spec.and_then(|a| a.narration.as_ref()).map(|n| NarrationPlacement {
            wav: n.wav.clone(),
            delay_frames: n.delay_frames,
            volume: n.volume,
        }),
        sfx: spec
            .map(|a| {
                a.sfx
                    .iter()
                    .map(|s| SfxPlacement {
                        onset: s.onset,
                        request: SfxRequest {
                            path: s.path.iter().map(|p| media_audio::SoundPosition { at: p.at, pan: p.pan, distance: p.distance }).collect(),
                            room: s.room.map(|r| media_audio::RoomSpec { size: r.size, damp: r.damp }),
                            layers: s.layers.as_ref().map(|l| media_audio::StylusLayers {
                                contact: l.contact,
                                rebound: l.rebound,
                                surface: l.surface,
                            }),
                            material: s.material.clone(),
                            family: s.kind.clone(),
                            preset: s.preset.clone(),
                            duration: s.duration,
                            pitch: s.pitch,
                            brightness: s.brightness,
                            intensity: s.intensity,
                            pan: s.pan,
                            seed: s.seed,
                        },
                        at_frames: s.at,
                        volume: s.volume,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        voice: spec
            .map(|a| {
                a.voice
                    .iter()
                    .map(|v| {
                        Ok(VoicePlacement {
                            samples: media_voice::render(&v.song, media_types::SAMPLE_RATE as f32)?,
                            at_frames: v.at,
                            volume: v.volume,
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()
            })
            .transpose()?
            .unwrap_or_default(),
        notes: spec
            .map(|a| {
                a.notes
                    .iter()
                    .map(|n| NotePlacement {
                        onset: n.onset,
                        request: InstrumentRequest {
                            expression: n
                                .expression
                                .iter()
                                .map(|p| media_audio::ExpressionPoint { at: p.at, note: p.note, pressure: p.pressure })
                                .collect(),
                            instrument: n.instrument.clone(),
                            note: n.note,
                            duration: n.duration,
                            velocity: n.velocity,
                            tone: n.tone,
                            decay: n.decay,
                            pan: n.pan,
                            seed: n.seed,
                        },
                        at_frames: n.at,
                        // `velocity` is the instrument gain in the request. Do
                        // not apply it a second time as placement volume.
                        volume: 1.0,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        phrases: spec
            .map(|a| {
                a.phrases
                    .iter()
                    .map(|p| PhrasePlacement {
                        request: PhraseRequest {
                            instrument: p.instrument.clone(),
                            seed: p.seed,
                            notes: p
                                .notes
                                .iter()
                                .map(|n| PhraseNoteRequest {
                                    at: n.at,
                                    duration: n.duration,
                                    note: n.note,
                                    velocity: n.velocity,
                                    articulation: n.articulation.clone(),
                                    glide: n.glide,
                                })
                                .collect(),
                        },
                        at_frames: p.at,
                        volume: p.volume,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        patterns: spec
            .map(|a| {
                a.patterns
                    .iter()
                    .map(|p| PatternPlacement {
                        request: PatternRequest {
                            preset: p.preset.clone(),
                            bpm: p.bpm,
                            bars: p.bars,
                            tracks: p
                                .tracks
                                .iter()
                                .map(|t| PatternTrackRequest {
                                    instrument: t.instrument.clone(),
                                    note: t.note,
                                    steps: t.steps.clone(),
                                    tone: t.tone,
                                    decay: t.decay,
                                    pan: t.pan,
                                })
                                .collect(),
                        },
                        at_frames: p.at,
                        volume: p.volume,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        clips,
    })
}

/// Adds the embedded track of one top-level scene video to the audio plan.
/// `scene.start` converts the node's scene-local `at` to the global timeline
/// used by the mixer. Nested layer audio is rejected by validation and has no
/// independent timeline placement, so this deliberately does not recurse.
fn collect_video_audio(scene: &Scene, node: &Node, clips: &mut Vec<ClipPlacement>) {
    if let Item::Video { at, dur, src, src_in, speed, audio, required, .. } = &node.item {
        if let Some(audio) = audio {
            // The painter clips an item to its scene. Match that visible
            // interval so sound does not continue into the next scene when an
            // item's authored `dur` runs past the scene boundary.
            let visible_frames = (*dur).min(scene.duration.saturating_sub(*at));
            if visible_frames == 0 {
                return;
            }
            clips.push(ClipPlacement {
                src: src.clone(),
                at_frames: scene.start.saturating_add(*at),
                duration_frames: Some(visible_frames),
                offset_frames: *src_in,
                speed: *speed,
                volume: audio.volume,
                fade_in_frames: audio.fade_in.min(visible_frames),
                fade_out_frames: audio.fade_out.min(visible_frames),
                required: *required,
            });
        }
    }
}

fn active_karaoke_spans(spec: &KaraokeSpec, frame: u32, alpha: f32) -> Vec<media_scene::TextSpan> {
    spec.segments
        .iter()
        .filter(|segment| frame >= segment.at_frame)
        .map(|segment| media_scene::TextSpan {
            start: segment.start,
            end: segment.end,
            color: Some(apply_alpha(&spec.color, alpha)),
            bold: Some(true),
        })
        .collect()
}

fn apply_alpha(color: &str, alpha: f32) -> String {
    let parsed = parse_or(Some(color), Rgba([255, 255, 255, 255]));
    let alpha = (parsed.0[3] as f32 * alpha.clamp(0.0, 1.0)).round() as u8;
    format!("#{:02x}{:02x}{:02x}{:02x}", parsed.0[0], parsed.0[1], parsed.0[2], alpha)
}

fn source_crop_at(crop: SourceCrop, motion: &Motion) -> [f32; 4] {
    let x = motion.crop_x.unwrap_or(crop.x).clamp(0.0, 1.0 - crop.w);
    let y = motion.crop_y.unwrap_or(crop.y).clamp(0.0, 1.0 - crop.h);
    [x, y, crop.w, crop.h]
}

/// Largest zoom the film asks for, clamped to a sane raster budget. The world
/// is drawn at this scale so camera pushes never invent pixels.
fn supersample(project: &Project) -> f32 {
    let mut max_zoom = project.supersample.unwrap_or(1.0).max(1.0);
    for key in &project.camera {
        max_zoom = max_zoom.max(key.zoom);
    }
    for scene in &project.scenes {
        if let Some(camera) = &scene.camera {
            if camera.keys.is_empty() {
                max_zoom = max_zoom.max(camera.zoom_from).max(camera.zoom_to);
            }
            else {
                for key in &camera.keys {
                    max_zoom = max_zoom.max(key.zoom);
                }
            }
        }
    }
    max_zoom.clamp(1.0, 2.0)
}

fn validate(project: &Project) -> Result<(), Error> {
    if project.width % 2 == 1 || project.height % 2 == 1 {
        return Err(Error::invalid("width and height must be even for H.264"));
    }
    if project.width < 16 || project.height < 16 {
        return Err(Error::invalid("frame is too small"));
    }
    if let Some(r) = project.rational_fps {
        if r.numerator == 0 || r.denominator == 0 {
            return Err(Error::invalid("rational fps needs positive parts"));
        }
        let fps = f64::from(r.numerator) / f64::from(r.denominator);
        if !(1.0..=240.0).contains(&fps) {
            return Err(Error::invalid("rational fps must evaluate within 1..=240"));
        }
        // 整数 fps 是兼容回退，声明有理帧率时必须与它舍入一致。
        if project.fps != 0 && (project.fps as f64 - fps).abs() > 0.5 {
            return Err(Error::invalid("integer fps disagrees with the rational time base"));
        }
    }
    else if project.fps == 0 || project.fps > 240 {
        return Err(Error::invalid("fps must be within 1..=240"));
    }
    if project.duration_frames == 0 {
        return Err(Error::invalid("duration_frames must be positive"));
    }
    if let Some(bgm) = &project.audio.as_ref().and_then(|audio| audio.bgm.as_ref()) {
        if bgm.mood != "pad" {
            return Err(Error::invalid_input(format!(
                "audio.bgm.mood `{}` is not supported; the built-in bed currently implements only `pad`",
                bgm.mood
            )));
        }
    }
    for (index, pattern) in project.audio.iter().flat_map(|audio| audio.patterns.iter()).enumerate() {
        if let Some(bars) = pattern.bars {
            if !(1..=32).contains(&bars) {
                return Err(Error::invalid_input(format!("audio.patterns[{index}].bars must be within 1..=32, got {bars}")));
            }
        }
    }
    if let Some(vignette) = project.post.vignette {
        if !vignette.is_finite() || !(0.0..=1.0).contains(&vignette) {
            return Err(Error::invalid(format!("post.vignette must be within 0..=1, got {vignette}")));
        }
    }
    if let Some(grade) = &project.post.grade {
        if !grade.mix.is_finite() || !(0.0..=1.0).contains(&grade.mix) {
            return Err(Error::invalid(format!("post.grade.mix must be within 0..=1, got {}", grade.mix)));
        }
        if let Some(GradeMapSpec::Stops { stops }) = &grade.map {
            if stops.is_empty() {
                return Err(Error::invalid("post.grade.map stops must not be empty".to_string()));
            }
            for pair in stops.windows(2) {
                if pair[1].at <= pair[0].at {
                    return Err(Error::invalid(format!(
                        "post.grade.map stops must be in ascending order, but {} follows {}",
                        pair[1].at, pair[0].at
                    )));
                }
            }
            for stop in stops {
                if !stop.at.is_finite() || !(0.0..=1.0).contains(&stop.at) {
                    return Err(Error::invalid(format!("post.grade.map stop position must be within 0..=1, got {}", stop.at)));
                }
            }
        }
    }
    if let Some(ss) = project.supersample {
        if !ss.is_finite() || !(1.0..=2.0).contains(&ss) {
            return Err(Error::invalid(format!("supersample must be within 1..=2, got {ss}")));
        }
    }
    let mut problems = Vec::new();
    // Scene ids are the stable handle a storyboard or revision refers to, so a
    // blank or repeated id is rejected instead of silently pointing at the
    // wrong block.
    let mut scene_ids = std::collections::BTreeSet::new();
    for (index, scene) in project.scenes.iter().enumerate() {
        if scene.duration == 0 {
            return Err(Error::invalid("scene duration must be positive"));
        }
        if let Some(camera) = &scene.camera {
            let mut previous = None;
            for (key_index, key) in camera.keys.iter().enumerate() {
                let path = || format!("scene {index} camera.keys[{key_index}]");
                if key.at >= scene.duration || previous.is_some_and(|at| key.at <= at) {
                    return Err(Error::invalid(format!("{} must be in the shot and strictly after the previous key", path())));
                }
                if !key.zoom.is_finite() || key.zoom <= 0.0 || !key.rotate.is_finite() || !key.focus.iter().all(|v| v.is_finite()) {
                    return Err(Error::invalid(format!("{} needs positive zoom and a finite pose", path())));
                }
                previous = Some(key.at);
            }
        }
        if let Some(id) = &scene.id {
            if id.trim().is_empty() {
                return Err(Error::invalid(format!("scene {index} id must not be empty")));
            }
            if !scene_ids.insert(id.clone()) {
                return Err(Error::invalid(format!("duplicate scene id `{id}`")));
            }
        }
        if scene.start.checked_add(scene.duration).is_none_or(|end| end > project.duration_frames) {
            return Err(Error::invalid(format!("scene at {} exceeds duration {}", scene.start, project.duration_frames)));
        }
        if index > 0 && scene.transition.is_none() {
            let previous = &project.scenes[index - 1];
            let hard_cut = previous.start + previous.duration;
            if scene.start != hard_cut {
                return Err(Error::invalid(format!(
                    "scene {index} starts at {} but without a transition it must begin at the previous scene's end {hard_cut}",
                    scene.start
                )));
            }
        }
        if let Some(transition) = &scene.transition {
            if transition.frames == 0 {
                return Err(Error::invalid(format!("scene {index} transition must span at least one frame")));
            }
            if transition.frames > scene.duration {
                return Err(Error::invalid(format!(
                    "scene {index} transition spans {} frames but the scene is only {} frames long",
                    transition.frames, scene.duration
                )));
            }
            if index > 0 && transition.frames > project.scenes[index - 1].duration {
                return Err(Error::invalid(format!(
                    "scene {index} transition spans {} frames but the outgoing scene is only {} frames long",
                    transition.frames,
                    project.scenes[index - 1].duration
                )));
            }
            if index == 0 {
                return Err(Error::invalid(format!("scene {index} declares a transition but has no preceding scene to arrive over")));
            }
            let previous = &project.scenes[index - 1];
            let hard_cut = previous.start.saturating_add(previous.duration);
            if scene.start != hard_cut - transition.frames {
                return Err(Error::invalid(format!(
                    "scene {index} starts at {} but its {} frame transition requires start {} (the previous scene ends at {hard_cut})",
                    scene.start,
                    transition.frames,
                    hard_cut - transition.frames
                )));
            }
            // The compositor supports one outgoing and one incoming scene per frame.
            if index >= 2 {
                let earlier = &project.scenes[index - 2];
                let earlier_end = earlier.start + earlier.duration;
                if scene.start < earlier_end {
                    return Err(Error::invalid(format!(
                        "scene {index} transition starts at {} before the preceding transition ends at {earlier_end}",
                        scene.start
                    )));
                }
            }
        }
        check_background(index, &scene.background, &mut problems);
        for (slot, node) in scene.items.iter().enumerate() {
            let where_ = format!("scene {index} item {slot}");
            check_node(project, &where_, node, &mut problems, 0);
        }
    }
    for (index, component) in project.components.iter().enumerate() {
        let where_ = format!("component {index} `{}`", component.id);
        for (slot, node) in component.items.iter().enumerate() {
            check_node(project, &format!("{where_} item {slot}"), node, &mut problems, 1);
        }
    }
    for problem in component_graph_problems(project) {
        problems.push(problem);
    }
    if problems.is_empty() { Ok(()) } else { Err(Error::invalid(format!("scene contract: {}", problems.join("; ")))) }
}

/// Validates one node: its identity, its motion contract and its item.
fn check_node(project: &Project, where_: &str, node: &Node, problems: &mut Vec<String>, depth: usize) {
    check_item_colors(where_, &node.item, problems);
    if let Some(crop) = match &node.item {
        Item::Image { crop, .. } | Item::Video { crop, .. } => crop.as_ref(),
        _ => None,
    } {
        let values = [crop.x, crop.y, crop.w, crop.h];
        if values.iter().any(|value| !value.is_finite())
            || !(0.0..=1.0).contains(&crop.x)
            || !(0.0..=1.0).contains(&crop.y)
            || !(0.0..=1.0).contains(&crop.w)
            || !(0.0..=1.0).contains(&crop.h)
            || crop.w <= 0.0
            || crop.h <= 0.0
            || crop.x + crop.w > 1.0
            || crop.y + crop.h > 1.0
        {
            problems.push(format!("{where_}: crop must stay inside the source with 0 <= x,y and positive w,h, and x+w <= 1, y+h <= 1"));
        }
    }
    node.anim.validate(where_, problems);
    // Motion properties are part of the node contract, so a property the item
    // cannot express is a located error instead of a silently ignored track.
    // The capability table is the single source both here and the painter read,
    // so a kind can never accept a track in validation and drop it at paint.
    let capabilities = node.item.capabilities();
    if !capabilities.position && (node.anim.x.is_some() || node.anim.y.is_some()) {
        problems.push(format!("{where_}: this item has no position, so `x`/`y` motion does not apply"));
    }
    if !capabilities.progress && node.anim.progress.is_some() {
        problems.push(format!("{where_}: this item has no progress, so `progress` motion does not apply"));
    }
    if !capabilities.position && node.anim.follow.is_some() {
        problems.push(format!("{where_}: this item has no anchor that can follow a path"));
    }
    if !capabilities.transform && (node.anim.scale.is_some() || node.anim.rotate.is_some()) {
        problems.push(format!("{where_}: this item takes no object transform, so `scale`/`rotate` motion does not apply"));
    }
    if !capabilities.blur && node.anim.blur.is_some() {
        problems.push(format!("{where_}: this item takes no blur, so `blur` motion does not apply"));
    }
    if !capabilities.crop && (node.anim.crop_x.is_some() || node.anim.crop_y.is_some()) {
        problems.push(format!("{where_}: crop motion applies only to image and video items"));
    }
    if capabilities.crop
        && (node.anim.crop_x.is_some() || node.anim.crop_y.is_some())
        && !matches!(node.item, Item::Image { crop: Some(_), .. } | Item::Video { crop: Some(_), .. })
    {
        problems.push(format!("{where_}: crop motion requires a static `crop` rectangle with w and h"));
    }
    if let Some(crop) = match &node.item {
        Item::Image { crop: Some(crop), .. } | Item::Video { crop: Some(crop), .. } => Some(crop),
        _ => None,
    } {
        for (name, track, maximum) in [("crop_x", node.anim.crop_x.as_ref(), 1.0 - crop.w), ("crop_y", node.anim.crop_y.as_ref(), 1.0 - crop.h)]
        {
            if let Some(track) = track {
                for key in &track.keys {
                    if !key.value.is_finite() || key.value < 0.0 || key.value > maximum {
                        problems.push(format!("{where_}: `{name}` key must be within 0..={maximum} for this crop size, got {}", key.value));
                    }
                }
            }
        }
    }
    if matches!(node.item, Item::Counter { .. }) && node.anim.progress.is_some() {
        problems.push(format!("{where_}: a counter counts over its own window; use `count_dur` instead of a `progress` track"));
    }
    if let Item::Text { content, tracking, spans, karaoke, .. } = &node.item {
        if !tracking.is_finite() || *tracking < 0.0 {
            problems.push(format!("{where_}: text `tracking` must be finite and non-negative"));
        }
        let length = content.chars().count();
        for (index, span) in spans.iter().enumerate() {
            if span.start >= span.end || span.end > length {
                problems.push(format!("{where_}: text span {index} [{}, {}) must be non-empty and inside 0..{length}", span.start, span.end));
            }
            if let Some(color) = span.color.as_deref() {
                check_color(&format!("{where_} text span {index}"), Some(color), problems);
            }
        }
        if let Some(karaoke) = karaoke {
            check_color(&format!("{where_} karaoke color"), Some(&karaoke.color), problems);
            if karaoke.segments.is_empty() {
                problems.push(format!("{where_}: karaoke needs at least one segment"));
            }
            for (index, segment) in karaoke.segments.iter().enumerate() {
                if segment.start >= segment.end || segment.end > length {
                    problems.push(format!(
                        "{where_}: karaoke segment {index} [{}, {}) must be non-empty and inside 0..{length}",
                        segment.start, segment.end
                    ));
                }
                if index > 0 && segment.at_frame < karaoke.segments[index - 1].at_frame {
                    problems.push(format!("{where_}: karaoke segment activation frames must be ascending"));
                }
            }
        }
    }
    if let Item::Shape { opacity, .. } = &node.item {
        if !opacity.is_finite() || !(0.0..=1.0).contains(opacity) {
            problems.push(format!("{where_}: shape `opacity` must be within 0..=1"));
        }
    }
    if let Item::Video { audio: Some(audio), dur, .. } = &node.item {
        if !audio.volume.is_finite() || !(0.0..=1.0).contains(&audio.volume) {
            problems.push(format!("{where_}: video audio volume must be within 0..=1, got {}", audio.volume));
        }
        if audio.fade_in > *dur || audio.fade_out > *dur {
            problems.push(format!("{where_}: video audio fades cannot exceed the clip duration"));
        }
        if depth > 0 {
            problems.push(format!(
                "{where_}: embedded video audio is currently supported only on top-level scene video, not inside layers or components"
            ));
        }
    }
    if let Item::Counter { count_dur: Some(count_dur), dur, .. } = &node.item {
        if *count_dur == 0 || *count_dur > *dur {
            problems.push(format!("{where_}: counter `count_dur` must be within 1..={dur}"));
        }
    }
    for (slot, child) in node.item.children().enumerate() {
        check_node(project, &format!("{where_} child {slot}"), child, problems, depth + 1);
    }
    if let Item::Instance { component, required, overrides, .. } = &node.item {
        match find_component(project, component) {
            None if *required => {
                problems.push(format!("{where_}: instance references unknown component `{component}`"));
            }
            Some(definition) if !overrides.is_empty() => {
                if let Err(error) = definition.instantiate(&project.components, overrides) {
                    problems.push(format!("{where_}: {error}"));
                }
            }
            _ => {}
        }
    }
}

/// The component definition `id` names, if it exists.
fn find_component<'a>(project: &'a Project, id: &media_scene::NodeId) -> Option<&'a Component> {
    project.components.iter().find(|component| &component.id == id)
}

/// Validates component references and the scene's structural isolation budget.
fn component_graph_problems(project: &Project) -> Vec<String> {
    use boost_collection::GraphView;
    use boost_math::graph_theory::{cycle_path, topological_order};
    use std::collections::{HashMap, HashSet};

    fn add_edges<'a>(
        node: &'a Node,
        from: &'a media_scene::NodeId,
        ids: &HashSet<&media_scene::NodeId>,
        graph: &mut GraphView<'a, media_scene::NodeId>,
    ) {
        if let Item::Instance { component, .. } = &node.item {
            if ids.contains(component) {
                graph.add_edge(from, component);
            }
        }
        else {
            for child in node.item.children() {
                add_edges(child, from, ids, graph);
            }
        }
    }

    let mut problems = Vec::new();
    let mut ids = HashSet::new();
    let mut graph = GraphView::new(true);
    for component in &project.components {
        if ids.insert(&component.id) {
            graph.add_vertex(&component.id);
        }
        else {
            problems.push(format!("component id `{}` is declared twice", component.id));
        }
    }
    if !problems.is_empty() {
        return problems;
    }
    for component in &project.components {
        for node in &component.items {
            add_edges(node, &component.id, &ids, &mut graph);
        }
    }
    let order = match topological_order(&graph) {
        Ok(order) => order,
        Err(error) => {
            return vec![match cycle_path(&graph) {
                Ok(Some(cycle)) => {
                    let chain: Vec<_> = cycle.into_iter().map(ToString::to_string).collect();
                    format!("component cycle: {}", chain.join(" -> "))
                }
                _ => format!("component graph: {error}"),
            }];
        }
    };

    fn isolation_depth(node: &Node, depths: &HashMap<&media_scene::NodeId, usize>) -> usize {
        match &node.item {
            Item::Instance { component, .. } => depths.get(component).map_or(0, |depth| 1 + depth),
            Item::Layer { .. } => node.item.children().map(|child| isolation_depth(child, depths)).max().unwrap_or(0),
            Item::Matte { .. } => 1 + node.item.children().map(|child| isolation_depth(child, depths)).max().unwrap_or(0),
            _ => 0,
        }
    }

    // References point from caller to definition. Resolve each definition once,
    // then check the actual scene roots rather than rejecting unused definitions.
    let definitions: HashMap<_, _> = project.components.iter().map(|component| (&component.id, component)).collect();
    let mut depths = HashMap::with_capacity(definitions.len());
    for id in order.into_iter().rev() {
        let depth = definitions[id].items.iter().map(|node| isolation_depth(node, &depths)).max().unwrap_or(0);
        depths.insert(id, depth);
    }
    for (scene_index, scene) in project.scenes.iter().enumerate() {
        for (slot, node) in scene.items.iter().enumerate() {
            let depth = isolation_depth(node, &depths);
            if depth > MAX_ISOLATION_DEPTH {
                problems.push(format!("scene {scene_index} item {slot} nests {depth} isolated render groups (limit {MAX_ISOLATION_DEPTH})"));
            }
        }
    }
    problems
}

/// Every declared color must parse. A silent fallback would repaint the film
/// in a color the author never wrote.
fn check_color(where_: &str, value: Option<&str>, problems: &mut Vec<String>) {
    if let Some(value) = value {
        if parse(value).is_none() {
            problems.push(format!("{where_}: `{value}` is not a #rgb/#rrggbb/#rrggbbaa color"));
        }
    }
}

fn check_background(index: usize, background: &Background, problems: &mut Vec<String>) {
    let where_ = format!("scene {index} background");
    match background {
        Background::Solid { color } => check_color(&where_, Some(color), problems),
        Background::VGradient { colors } => {
            if colors.is_empty() {
                problems.push(format!("{where_}: a vertical gradient needs at least one stop"));
            }
            for color in colors {
                check_color(&where_, Some(color), problems);
            }
        }
        Background::Radial { center, edge } => {
            check_color(&where_, Some(center), problems);
            check_color(&where_, Some(edge), problems);
        }
        Background::Starfield { base, tint, .. } => {
            if base.is_empty() {
                problems.push(format!("{where_}: a starfield needs at least one base color"));
            }
            for color in base {
                check_color(&where_, Some(color), problems);
            }
            check_color(&where_, tint.as_deref(), problems);
        }
    }
}

fn check_item_colors(where_: &str, item: &Item, problems: &mut Vec<String>) {
    match item {
        Item::Text { dur, color, sub_color, glow, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, Some(color), problems);
            check_color(where_, sub_color.as_deref(), problems);
            check_color(where_, glow.as_deref(), problems);
        }
        Item::Code { dur, theme, .. } => {
            check_dur(where_, *dur, problems);
            for field in [&theme.plain, &theme.keyword, &theme.string, &theme.comment, &theme.number, &theme.function] {
                check_color(where_, Some(field), problems);
            }
            check_color(where_, theme.panel.as_deref(), problems);
        }
        Item::Counter { dur, color, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, Some(color), problems);
        }
        Item::Card { dur, accent, panel, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, accent.as_deref(), problems);
            check_color(where_, panel.as_deref(), problems);
        }
        Item::Image { dur, .. } | Item::Instance { dur, .. } => check_dur(where_, *dur, problems),
        Item::Video { dur, speed, .. } => {
            if !speed.is_finite() || *speed <= 0.0 {
                problems.push(format!("{where_}: video speed must be finite and greater than zero, got {speed}"));
            }
            check_dur(where_, *dur, problems);
        }
        Item::Shape { dur, color, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, Some(color), problems);
        }
        Item::Bands { dur, color, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, Some(color), problems);
        }
        Item::Grain { dur, .. } => check_dur(where_, *dur, problems),
        Item::Path { dur, fill, color, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, fill.as_deref(), problems);
            check_color(where_, Some(color), problems);
        }
        Item::Morph { dur, from, to, fill, color, progress, rotate, scale, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, fill.as_deref(), problems);
            check_color(where_, Some(color), problems);
            if from.len() < 2 || to.len() < 2 {
                problems.push(format!("{where_}: a morph needs at least two points on each side"));
            }
            if from.iter().chain(to.iter()).any(|point| !point[0].is_finite() || !point[1].is_finite()) {
                problems.push(format!("{where_}: morph points must be finite"));
            }
            if !progress.is_finite() || !rotate.is_finite() || !scale.is_finite() || *scale <= 0.0 {
                problems.push(format!("{where_}: morph progress and rotate must be finite and scale must be positive"));
            }
        }
        Item::Glow { dur, color, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, Some(color), problems);
        }
        Item::Layer { dur, .. } | Item::Matte { dur, .. } => check_dur(where_, *dur, problems),
        Item::Footnote { dur, color, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, Some(color), problems);
        }
        Item::Progress { dur, track, fill, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, track.as_deref(), problems);
            check_color(where_, fill.as_deref(), problems);
        }
        Item::Chart { dur, bars, lines, axis, grid, .. } => {
            check_dur(where_, *dur, problems);
            for series in bars {
                check_color(where_, Some(&series.color), problems);
            }
            for series in lines {
                check_color(where_, Some(&series.color), problems);
            }
            check_color(where_, axis.as_deref(), problems);
            check_color(where_, grid.as_deref(), problems);
        }
        Item::Callout { dur, color, text_color, panel, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, color.as_deref(), problems);
            check_color(where_, text_color.as_deref(), problems);
            check_color(where_, panel.as_deref(), problems);
        }
    }
}

fn check_dur(where_: &str, dur: u32, problems: &mut Vec<String>) {
    if dur == 0 {
        problems.push(format!("{where_}: dur must be at least one frame"));
    }
}

/// Preflights every imported resource before a frame is encoded.
///
/// Required resources must exist and decode; optional ones are recorded by name
/// so the finished stats state exactly which declared slots stayed silent.
/// Text is checked against the loaded faces, so a missing glyph fails here
/// instead of rendering as a blank box.
fn preflight(
    project: &Project,
    fonts: &mut Fonts,
    media: &mut MediaLibrary,
    limits: DecodeLimits,
    plan: &AudioPlan,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<String>, Error> {
    let mut failures: Vec<String> = Vec::new();
    let mut optional_missing: Vec<String> = Vec::new();
    let mut decode_failed = false;
    let mut checked_components = std::collections::BTreeSet::new();
    for (index, scene) in project.scenes.iter().enumerate() {
        // Preflight can be long: a film that imports many clips must still stop
        // promptly when the host cancels, not only between rendered frames.
        if cancelled() {
            return Err(Error::cancelled(format!("preflight cancelled at scene {index}")));
        }
        for (slot, item) in scene.items.iter().enumerate() {
            if cancelled() {
                return Err(Error::cancelled(format!("preflight cancelled at scene {index} item {slot}")));
            }
            let where_ = format!("scene {index} item {slot}");
            preflight_item(
                project,
                &where_,
                item,
                fonts,
                media,
                limits,
                &mut checked_components,
                &mut failures,
                &mut optional_missing,
                &mut decode_failed,
                cancelled,
            )?;
        }
    }
    // The narration slot is a contract: it was lowered, so it must exist.
    if let Some(narration) = &plan.narration {
        if cancelled() {
            return Err(Error::cancelled("preflight cancelled before the narration check"));
        }
        match data_binary_wav::WavPcm16Reader::open(&narration.wav) {
            Ok(wav) if wav.sample_rate() == plan.sample_rate => {}
            Ok(wav) => {
                failures.push(format!("narration `{}` is {} Hz but the film is {} Hz", narration.wav, wav.sample_rate(), plan.sample_rate))
            }
            Err(_) => {
                decode_failed = true;
                failures.push(format!("narration `{}` is missing or not a PCM16 WAV", narration.wav));
            }
        }
    }
    for clip in &plan.clips {
        if cancelled() {
            return Err(Error::cancelled(format!("preflight cancelled before decoding clip `{}`", clip.src)));
        }
        match media.open_audio_with_cancel(&clip.src, plan.sample_rate, limits, cancelled) {
            Ok(_) => {}
            Err(error) if error.code() == "cancelled" => return Err(error),
            Err(error) if clip.required => {
                decode_failed = true;
                failures.push(format!("required audio clip `{}`: {error}", clip.src));
            }
            Err(_) => optional_missing.push(clip.src.clone()),
        }
    }
    if failures.is_empty() {
        Ok(optional_missing)
    }
    else {
        let message = format!("resource preflight failed: {}", failures.join("; "));
        Err(if decode_failed { Error::media(message) } else { Error::invalid(message) })
    }
}

/// Maps every declared scene into project frames.
///
/// The id is the scene's declared identity, or `scene-{index}` for legacy wire
/// data. `rendered` marks the scenes the written frame interval touches, so an
/// interval export states exactly which blocks it re-rendered.
fn scene_spans(project: &Project, first: u32, last: u32) -> Vec<SceneSpan> {
    project
        .scenes
        .iter()
        .enumerate()
        .map(|(index, scene)| {
            let start = scene.start;
            let end = scene.start.saturating_add(scene.duration);
            SceneSpan {
                id: scene.id.clone().unwrap_or_else(|| format!("scene-{index}")),
                range: [start, end],
                rendered: start < last && end > first,
            }
        })
        .collect()
}

/// Fingerprints the external files the render actually loaded.
///
/// Preflight has already proved each required file decodes, so this pass only
/// reads those files. Declared optional slots that stayed empty are excluded:
/// they are documented silence, not inputs.
fn fingerprint_assets(project: &Project, plan: &AudioPlan, optional_missing: &[String]) -> Vec<AssetFingerprint> {
    let mut declared: Vec<(String, String)> = Vec::new();
    for scene in &project.scenes {
        for node in &scene.items {
            collect_declared(node, &mut declared);
        }
    }
    // Component definitions are declared once and may be instantiated many
    // times; dedup below keeps each file in the report exactly once.
    for component in &project.components {
        for node in &component.items {
            collect_declared(node, &mut declared);
        }
    }
    for clip in &plan.clips {
        declared.push(("audio".to_string(), clip.src.clone()));
    }
    if let Some(GradeMapSpec::Strip { src }) = project.post.grade.as_ref().and_then(|grade| grade.map.as_ref()) {
        declared.push(("grade-strip".to_string(), src.clone()));
    }
    if let Some(narration) = &plan.narration {
        declared.push(("narration".to_string(), narration.wav.clone()));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for (kind, path) in declared {
        if optional_missing.iter().any(|missing| *missing == path) || !seen.insert(path.clone()) {
            continue;
        }
        let Ok((bytes, hash)) = fingerprint_file(&path)
        else {
            continue;
        };
        out.push(AssetFingerprint { kind, path, bytes, hash });
    }
    out
}

fn fingerprint_file(path: &str) -> std::io::Result<(u64, String)> {
    media_types::digest_reader(std::fs::File::open(path)?)
}

/// Collects the file-backed items a node declares, including nested layers.
fn collect_declared(node: &Node, declared: &mut Vec<(String, String)>) {
    match &node.item {
        Item::Image { src, .. } => declared.push(("image".to_string(), src.clone())),
        Item::Video { src, .. } => declared.push(("video".to_string(), src.clone())),
        _ => {
            for child in node.item.children() {
                collect_declared(child, declared);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn preflight_item(
    project: &Project,
    where_: &str,
    node: &Node,
    fonts: &mut Fonts,
    media: &mut MediaLibrary,
    limits: DecodeLimits,
    checked_components: &mut std::collections::BTreeSet<media_scene::NodeId>,
    failures: &mut Vec<String>,
    optional_missing: &mut Vec<String>,
    decode_failed: &mut bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Error> {
    // Layers and component instances recurse: a project whose top-level scene
    // is small can still expand into many decodes, so every nested item polls
    // the host's stop request instead of only the outer scene loop.
    if cancelled() {
        return Err(Error::cancelled(format!("preflight cancelled at {where_}")));
    }
    match &node.item {
        Item::Image { src, required, .. } => match media.image(src, limits) {
            Ok(_) => {}
            Err(error) if *required => {
                *decode_failed = true;
                failures.push(format!("{where_} image `{src}`: {error}"));
            }
            Err(_) => optional_missing.push(src.clone()),
        },
        Item::Video { src, src_in, required, .. } => {
            let seconds = project.time_base().to_seconds(*src_in);
            match media.video_frame(src, seconds, limits) {
                Ok(_) => {}
                Err(error) if *required => {
                    *decode_failed = true;
                    failures.push(format!("{where_} video `{src}`: {error}"));
                }
                Err(_) => optional_missing.push(src.clone()),
            }
        }
        Item::Instance { component, required, overrides, .. } => match find_component(project, component) {
            Some(definition) => {
                // An overridden instance has its own effective content, so it
                // cannot share the once-per-definition preflight record.
                let instantiated = (!overrides.is_empty()).then(|| definition.instantiate(&project.components, overrides)).transpose()?;
                let items: &[Node] = instantiated.as_deref().unwrap_or(&definition.items);
                if overrides.is_empty() && !checked_components.insert(component.clone()) {
                    return Ok(());
                }
                for (slot, child) in items.iter().enumerate() {
                    preflight_item(
                        project,
                        &format!("{where_} component `{component}` item {slot}"),
                        child,
                        fonts,
                        media,
                        limits,
                        checked_components,
                        failures,
                        optional_missing,
                        decode_failed,
                        cancelled,
                    )?;
                }
            }
            None if *required => {
                *decode_failed = true;
                failures.push(format!("{where_} instance references unknown component `{component}`"));
            }
            None => {}
        },
        Item::Layer { .. } | Item::Matte { .. } => {
            for (slot, child) in node.item.children().enumerate() {
                preflight_item(
                    project,
                    &format!("{where_} layer item {slot}"),
                    child,
                    fonts,
                    media,
                    limits,
                    checked_components,
                    failures,
                    optional_missing,
                    decode_failed,
                    cancelled,
                )?;
            }
        }
        _ => {}
    }
    for (mono, text) in item_texts(&node.item) {
        let missing: Vec<char> = text.chars().filter(|ch| !ch.is_whitespace() && !fonts.covers(*ch, mono)).collect();
        if !missing.is_empty() {
            let listed: String = missing.iter().take(12).collect();
            failures.push(format!("{where_}: no glyph for `{listed}` in the loaded fonts"));
        }
    }
    Ok(())
}

/// Every string the item draws, tagged with whether it uses the code face.
fn item_texts(item: &Item) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    match item {
        Item::Text { content, sub, .. } => {
            out.push((false, content.clone()));
            if let Some(sub) = sub {
                out.push((false, sub.clone()));
            }
        }
        Item::Code { lines, .. } => out.extend(lines.iter().map(|line| (true, line.clone()))),
        Item::Counter { prefix, suffix, .. } => {
            for part in [prefix, suffix].into_iter().flatten() {
                out.push((false, part.clone()));
            }
        }
        Item::Card { title, body, .. } => {
            out.push((false, title.clone()));
            if let Some(body) = body {
                out.push((false, body.clone()));
            }
        }
        Item::Footnote { text, .. } => out.push((false, text.clone())),
        Item::Chart { y_ticks, x_labels, .. } => {
            out.extend(y_ticks.iter().map(|tick| (false, tick.label.clone())));
            out.extend(x_labels.iter().map(|label| (false, label.clone())));
        }
        Item::Callout { text, note, .. } => {
            out.push((false, text.clone()));
            if let Some(note) = note {
                out.push((false, note.clone()));
            }
        }
        _ => {
            for child in item.children() {
                out.extend(item_texts(&child.item));
            }
        }
    }
    out
}

/// Reusable off-screen buffers for one render.
///
/// The world buffer (camera) and each component instance need their own frame at
/// the same time, so buffers are taken by value and returned; nothing borrows
/// the pool while painting into a buffer.
struct FramePool {
    width: u32,
    height: u32,
    free: Vec<Frame>,
    allocated_bytes: usize,
    max_bytes: usize,
}

// Includes checked-out and retained RGBA buffers, not output or codec storage.
const SCRATCH_FRAME_BYTES: usize = 512 * 1024 * 1024;

impl FramePool {
    fn new(width: u32, height: u32) -> Self {
        Self { width, height, free: Vec::new(), allocated_bytes: 0, max_bytes: SCRATCH_FRAME_BYTES }
    }

    fn take(&mut self) -> Result<Frame, Error> {
        self.take_sized(self.width, self.height)
    }

    fn take_sized(&mut self, width: u32, height: u32) -> Result<Frame, Error> {
        if let Some(index) = self.free.iter().rposition(|frame| (frame.width, frame.height) == (width, height)) {
            let mut frame = self.free.swap_remove(index);
            frame.clear_clip();
            return Ok(frame);
        }
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| Error::invalid_input(format!("scratch frame dimensions overflow: {width}x{height}")))?;
        let free_bytes: usize = self.free.iter().map(|frame| frame.pixels.len()).sum();
        let active_bytes = self.allocated_bytes - free_bytes;
        if bytes > self.max_bytes - active_bytes {
            return Err(Error::invalid_input(format!(
                "scratch frame budget exceeded: {width}x{height} requires {bytes} bytes with {active_bytes} active and a {} byte limit",
                self.max_bytes
            )));
        }
        while bytes > self.max_bytes - self.allocated_bytes {
            self.allocated_bytes -= self.free.pop().expect("budget check includes all reclaimable frames").pixels.len();
        }
        let frame = Frame::new(width, height);
        self.allocated_bytes += bytes;
        Ok(frame)
    }

    fn put(&mut self, frame: Frame) {
        self.free.push(frame);
    }
}

/// Maximum nested off-screen groups, including instances and mattes.
const MAX_ISOLATION_DEPTH: usize = 8;

#[cfg(test)]
mod continuity_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn forced_gpu_fails_hard_and_auto_names_degrade_reason() {
        unsafe { std::env::set_var("MEDIA_FORCE_NO_GPU", "1") };
        let forced = resolve_compositor(Some("gpu"));
        match forced {
            Err(error) => assert!(error.to_string().contains("unavailable"), "{}", error),
            Ok(_) => panic!("explicit gpu must be a hard error when suppressed"),
        }

        let auto = resolve_compositor(Some("auto")).expect("auto degrades to CPU");
        assert!(auto.label.starts_with("cpu (degraded: "), "{}", auto.label);
        assert!(auto.degraded.is_some(), "degrade reason must be recorded, not silent");
        unsafe { std::env::remove_var("MEDIA_FORCE_NO_GPU") };
    }

    #[test]
    fn linear_export_audio_matches_whole_mix_at_nonzero_origin() {
        let project: Project = serde_json::from_value(json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 48,
            "scenes": [{"start": 0, "duration": 48}],
            "audio": {"sfx": [{"at": 11, "kind": "impact"}]}
        }))
        .unwrap();
        let plan = lower_audio(&project).unwrap();
        let mut media = MediaLibrary::new();
        let limits = DecodeLimits::project_default();
        let options = RenderOptions::default();
        let range = FrameRange { start: 12, end: 18 };
        let (whole, _, _) = mix_project(&project, &plan, &mut media, limits, &options).unwrap();
        let (pcm, origin, _, _) = mix_export_audio(&project, &plan, &mut media, limits, &options, range, true).unwrap();
        let end = plan.time_base.to_samples(18, plan.sample_rate);
        assert_eq!(origin, plan.time_base.to_samples(12, plan.sample_rate));
        assert!(pcm.iter().any(|sample| *sample != 0.0));
        assert_eq!(pcm, whole[2 * origin..2 * end]);
    }

    #[test]
    fn console_range_export_matches_whole_mix_across_replay_blocks() {
        let project: Project = serde_json::from_value(json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 144,
            "scenes": [{"start": 0, "duration": 144}],
            "audio": {
                "sfx": [{"at": 92, "kind": "impact", "track": "room"}],
                "mix": {"size": 0.5, "tail": 0.6, "tracks": [
                    {"track": "room", "gain_points": [[90, 0.8], [100, 1.2]], "send": 0.7}
                ]}
            }
        }))
        .unwrap();
        let plan = lower_audio(&project).unwrap();
        let mut media = MediaLibrary::new();
        let limits = DecodeLimits::project_default();
        let options = RenderOptions::default();
        let range = FrameRange { start: 97, end: 106 };
        let (whole, _, _) = mix_project(&project, &plan, &mut media, limits, &options).unwrap();
        let (pcm, origin, _, _) = mix_export_audio(&project, &plan, &mut media, limits, &options, range, true).unwrap();
        let end = plan.time_base.to_samples(range.end, plan.sample_rate);
        assert_eq!(origin, plan.time_base.to_samples(range.start, plan.sample_rate));
        assert!(pcm.iter().any(|sample| *sample != 0.0));
        assert_eq!(pcm, whole[2 * origin..2 * end]);
    }

    #[test]
    fn scratch_budget_reclaims_idle_buffers_but_counts_active_buffers() {
        let mut pool = FramePool::new(8, 8);
        pool.max_bytes = 320;
        let active = pool.take_sized(4, 4).unwrap();
        let idle = pool.take_sized(4, 4).unwrap();
        pool.put(idle);
        let full = pool.take().unwrap();
        assert!(pool.free.is_empty());
        assert_eq!(pool.allocated_bytes, 320);
        let error = pool.take_sized(4, 4).err().unwrap().to_string();
        assert!(error.contains("64 bytes with 320 active"), "{error}");
        pool.put(full);
        pool.put(active);
        assert!(pool.take_sized(u32::MAX, u32::MAX).is_err());
        assert_eq!(pool.allocated_bytes, 320);
        assert_eq!(pool.take().unwrap().pixels.len(), 256);
    }

    #[cfg(target_os = "windows")]
    struct RemoveOutput(std::path::PathBuf);

    #[cfg(target_os = "windows")]
    impl Drop for RemoveOutput {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn encoded_audio_range_rebases_two_audio_blocks() {
        check_encoded_audio_range(None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "requires Windows native FLAC encoding in MP4"]
    fn encoded_flac_range_rebases_two_audio_blocks() {
        check_encoded_audio_range(Some("flac"));
    }

    #[cfg(target_os = "windows")]
    fn check_encoded_audio_range(codec: Option<&str>) {
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 60,
            "scenes": [{"start": 0, "duration": 60}],
            "audio": {"sfx": [{"at": 24, "kind": "tick"}, {"at": 42, "kind": "tick"}]}
        })
        .to_string();
        let file = RemoveOutput(std::env::temp_dir().join(format!("media-audio-range-{}-{}.mp4", codec.unwrap_or("auto"), std::process::id())));
        let path = &file.0;
        let result = (|| {
            let options = RenderOptions {
                compositor: Some("cpu"),
                range: Some(FrameRange { start: 12, end: 48 }),
                audio_codec: codec,
                ..Default::default()
            };
            let stats = render_project_with(&project, path, &options, &mut |_, _| {})?;
            let probe = std::env::var_os("OPENX_TEST_FFPROBE");
            if codec == Some("flac") {
                assert!(probe.is_some(), "set OPENX_TEST_FFPROBE for independent FLAC verification");
            }
            if let Some(probe) = probe {
                let output = std::process::Command::new(&probe)
                    .args([
                        "-v",
                        "error",
                        "-count_frames",
                        "-show_entries",
                        "stream=codec_type,codec_name,start_time,duration,nb_read_frames",
                        "-of",
                        "json",
                    ])
                    .arg(path)
                    .output()
                    .map_err(|error| Error::io(error.to_string()))?;
                assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                eprintln!("range stream timing: {report}");
                let streams = report["streams"].as_array().unwrap();
                assert_eq!(streams.len(), 2);
                for kind in ["video", "audio"] {
                    let stream = streams.iter().find(|stream| stream["codec_type"] == kind).unwrap();
                    let seconds = |key: &str| stream[key].as_str().unwrap().parse::<f64>().unwrap();
                    // Allow sub-millisecond muxer rounding for video and
                    // up to two AAC frames for audio padding.
                    let tolerance = if kind == "video" || codec == Some("flac") { 0.000_1 } else { 2048.0 / 44_100.0 };
                    assert!(seconds("start_time").abs() < tolerance, "{kind}: {stream}");
                    assert!((seconds("duration") - 1.5).abs() < tolerance, "{kind}: {stream}");
                    if kind == "video" {
                        assert_eq!(stream["nb_read_frames"], "36");
                    }
                    else if let Some(codec) = codec {
                        assert_eq!(stream["codec_name"], codec);
                    }
                }
                if codec == Some("flac") {
                    let output = std::process::Command::new(probe)
                        .args([
                            "-v",
                            "error",
                            "-select_streams",
                            "a:0",
                            "-show_frames",
                            "-show_streams",
                            "-show_entries",
                            "frame=pts,nb_samples:stream=time_base",
                            "-of",
                            "json",
                        ])
                        .arg(path)
                        .output()
                        .map_err(|error| Error::io(error.to_string()))?;
                    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
                    let decoded: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                    assert_eq!(decoded["streams"][0]["time_base"], "1/44100");
                    let mut next = 0_u64;
                    for frame in decoded["frames"].as_array().unwrap() {
                        assert!(frame["pts"].as_u64().unwrap().abs_diff(next) <= 1, "expected PTS {next}: {frame}");
                        next += frame["nb_samples"].as_u64().unwrap();
                    }
                    assert_eq!(next, 66_150);
                }
            }
            let mut media = MediaLibrary::new();
            let pcm = media.audio_pcm(path.to_str().unwrap(), 44_100, DecodeLimits::project_default())?;
            Ok::<_, Error>((stats, pcm))
        })();
        let (stats, pcm) = result.unwrap();
        assert!(stats.audio);
        if let Some(codec) = codec {
            assert!(stats.backend.ends_with(codec), "{}", stats.backend);
        }
        assert_eq!(stats.frames, 36);
        assert!(pcm.len().abs_diff(66_150) <= 2048, "decoded frames: {}", pcm.len());
        let hits: Vec<_> = pcm.iter().enumerate().filter(|(_, stereo)| stereo[0].abs() > 0.02).map(|(i, _)| i).collect();
        for expected in [22_050, 55_125] {
            assert!(hits.iter().any(|i| i.abs_diff(expected) <= 2048), "missing decoded tick near {expected}");
        }
        assert!(
            hits.iter().all(|&i| (20_002..26_744).contains(&i) || (53_077..59_819).contains(&i)),
            "unexpected decoded sound outside the two tick windows"
        );
        if codec == Some("flac") {
            assert!(pcm[60_000..].iter().flatten().all(|sample| sample.abs() < 0.0001), "non-silent FLAC tail");
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn encoded_matte_retains_local_window_and_coverage() {
        check_encoded_matte("cpu", "screen");
    }

    #[cfg(all(target_os = "windows", feature = "gpu-compositor"))]
    #[test]
    #[ignore = "requires a hardware compositor and native MP4 codecs"]
    fn gpu_export_resamples_world_matte_before_encoding() {
        check_encoded_matte("gpu", "world");
    }

    #[cfg(target_os = "windows")]
    fn check_encoded_matte(compositor: &str, space: &str) {
        let rect = |x: f32, w: f32, opacity: f32| {
            json!({
                "kind": "shape", "shape": "rect", "at": 0, "dur": 2,
                "fade_in": 0, "fade_out": 0, "color": "#ffffff",
                "x": x, "y": 0.5, "w": w, "h": 1.0, "opacity": opacity
            })
        };
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 6, "supersample": 2.0,
            "scenes": [{"start": 0, "duration": 6, "items": [{
                "kind": "matte", "space": space, "at": 2, "dur": 2,
                "items": [rect(0.5, 1.0, 1.0)], "matte": rect(0.25, 0.5, 0.5)
            }]}]
        })
        .to_string();
        let path = std::env::temp_dir().join(format!("media-matte-encode-{compositor}-{space}-{}.mp4", std::process::id()));
        let output = RemoveOutput(path);
        let options = RenderOptions { compositor: Some(compositor), range: Some(FrameRange { start: 1, end: 5 }), ..Default::default() };
        let stats = render_project_with(&project, &output.0, &options, &mut |_, _| {}).unwrap();
        if compositor == "gpu" {
            assert!(!stats.compositor.starts_with("cpu"), "{}", stats.compositor);
            eprintln!("matte export compositor: {}", stats.compositor);
        }
        assert_eq!(stats.range, [1, 5]);
        assert_eq!(stats.frames, 4);
        assert!((stats.seconds - 4.0 / 24.0).abs() < 1e-6);
        let mut media = MediaLibrary::new();
        for (index, expected) in [0_u8, 128, 128, 0].into_iter().enumerate() {
            let decoded = media.video_frame(output.0.to_str().unwrap(), index as f64 / 24.0, DecodeLimits::project_default()).unwrap();
            assert_eq!((decoded.width, decoded.height), (64, 64));
            for (x, expected) in [(16, expected), (48, 0)] {
                let pixel = (32 * 64 + x) * 4;
                assert!(decoded.rgba[pixel].abs_diff(expected) <= 12, "frame {index}, x {x}: expected {expected}, got {}", decoded.rgba[pixel]);
            }
        }
    }

    #[test]
    fn scene_matte_uses_local_time_and_tracks_component_changes() {
        let rect = |color: &str, x: f32, w: f32, opacity: f32| {
            json!({
                "kind": "shape", "shape": "rect", "at": 0, "dur": 2,
                "fade_in": 0, "fade_out": 0,
                "x": x, "y": 0.5, "w": w, "h": 1.0, "color": color, "opacity": opacity
            })
        };
        let mut project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 6, "supersample": 2.0,
            "components": [{"id": "coverage", "items": [rect("#ffffff", 0.25, 0.5, 0.5)]}],
            "scenes": [{"start": 0, "duration": 4, "items": [{
                "kind": "matte", "space": "screen", "at": 1, "dur": 2,
                "items": [rect("#ff0000", 0.5, 1.0, 1.0)],
                "matte": {"kind": "instance", "at": 0, "dur": 2, "component": "coverage",
                    "fade_in": 0, "fade_out": 0,
                    "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0}
            }]}, {"start": 4, "duration": 2}]
        });
        let sample = |p: &serde_json::Value, frame, x: usize| {
            let rendered = render_frame_at(&p.to_string(), frame).unwrap();
            let i = (32 * 64 + x) * 4;
            rendered.pixels[i..i + 4].to_vec()
        };
        let parsed: Project = serde_json::from_value(project.clone()).unwrap();
        validate(&parsed).unwrap();
        let (mut fonts, _, _) = resolve_fonts(&parsed).unwrap();
        let limits = DecodeLimits::project_default();
        let mut media = MediaLibrary::new();
        let post = PostChain::compile(&parsed, &mut media, limits).unwrap();
        let mut compositor = RunCompositor::Cpu;
        let mut pool = FramePool::new(128, 128);
        let mut out = Frame::new(64, 64);
        let mut timings = FrameTimings::default();
        let mut retained = Vec::new();
        for frame in 0..4 {
            paint_frame(&parsed, &mut fonts, &mut media, &post, &mut compositor, &mut pool, frame, &mut out, limits, &mut timings).unwrap();
            assert_eq!(out.pixels, render_frame_at(&project.to_string(), frame).unwrap().pixels);
            let mut buffers: Vec<_> = pool.free.iter().map(|frame| (frame.width, frame.height, frame.pixels.as_ptr() as usize)).collect();
            buffers.sort_unstable();
            if frame == 1 {
                assert_eq!(buffers.iter().filter(|buffer| buffer.0 == 64 && buffer.1 == 64).count(), 3);
                retained = buffers;
            }
            else if frame == 2 {
                assert_eq!(buffers, retained);
            }
        }
        for frame in [3, 2, 0, 1] {
            let red = if (1..3).contains(&frame) { 128 } else { 0 };
            assert_eq!(sample(&project, frame, 16), [red, 0, 0, 255]);
            assert_eq!(sample(&project, frame, 48), [0, 0, 0, 255]);
        }
        let key = |p: &serde_json::Value, start, end| preview_dependency_digest(&p.to_string(), FrameRange { start, end }).unwrap();
        let before = [key(&project, 1, 3), key(&project, 4, 6)];
        project["components"][0]["items"][0]["x"] = json!(0.75);
        assert_ne!(before[0], key(&project, 1, 3));
        assert_eq!(before[1], key(&project, 4, 6));
        project["scenes"][0]["items"][0]["matte"]["component"] = json!("missing");
        assert!(render_frame_at(&project.to_string(), 1).err().unwrap().to_string().contains("unknown component"));
    }

    #[test]
    fn component_validation_handles_shared_graphs_and_reports_closed_cycles() {
        let instance = |component: String| {
            json!({"kind": "instance", "at": 0, "dur": 1, "component": component,
            "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0})
        };
        // Two parallel references per level used to expand over a billion paths.
        let mut components: Vec<_> = (0..32)
            .map(|i| {
                let items = if i == 31 { Vec::new() } else { vec![instance(format!("c{}", i + 1)); 2] };
                json!({"id": format!("c{i}"), "items": items})
            })
            .collect();
        let mut wire = json!({"width": 64, "height": 64, "fps": 24, "duration_frames": 1,
            "scenes": [{"start": 0, "duration": 1}], "components": components});
        let check = |wire: &serde_json::Value| validate(&serde_json::from_value(wire.clone()).unwrap());
        check(&wire).unwrap();
        components[31]["items"] = json!([instance("c29".into())]);
        wire["components"] = json!(components);
        let error = check(&wire).unwrap_err().to_string();
        assert!(error.contains("component cycle: c29 -> c30 -> c31 -> c29"), "{error}");
    }

    #[test]
    fn rational_ntsc_time_base_maps_frames_exactly() {
        // 30000/1001：帧 1800 = 60.06 s = 2 882 880 样本 @48 kHz，全程整数算术。
        let base = media_types::TimeBase::rational(30_000, 1001).unwrap();
        assert_eq!(base.to_samples(1800, 48_000), 2_882_880);
        assert_eq!(base.to_samples_ceil(1, 48_000), ((48_000u64 * 1001 + 29_999) / 30_000) as usize);
        // 长片不漂移：108000 帧（恰好 1 小时的名义 NTSC）落在整数样本上。
        assert_eq!(base.to_samples(108_000, 48_000), 108_000 * 1001 * 48_000 / 30_000);
        // 工程链路：舍入一致的整数回退可渲染，冲突声明被拒绝。
        let ntsc = json!({"width": 32, "height": 32, "fps": 30, "rational_fps": {"numerator": 30000, "denominator": 1001},
            "duration_frames": 60, "scenes": [{"start": 0, "duration": 60}]});
        let wire = ntsc.to_string();
        assert!(render_frame_at(&wire, 0).is_ok());
        assert!(render_frame_at(&wire, 59).is_ok());
        assert!(render_frame_at(&wire, 60).is_err(), "the rational base still bounds the film");
        let conflict = json!({"width": 32, "height": 32, "fps": 24, "rational_fps": {"numerator": 30000, "denominator": 1001},
            "duration_frames": 2, "scenes": [{"start": 0, "duration": 2}]});
        assert!(render_frame_at(&conflict.to_string(), 0).is_err(), "24 vs 29.97 must be reported, not guessed");
        let zero_part = json!({"width": 32, "height": 32, "fps": 30, "rational_fps": {"numerator": 30000, "denominator": 0},
            "duration_frames": 2, "scenes": [{"start": 0, "duration": 2}]});
        assert!(render_frame_at(&zero_part.to_string(), 0).is_err(), "a zero denominator must be rejected");
    }

    /// The written file must carry the clock the report claims: an NTSC render
    /// opens the encoder on the rational base, so the container's own frame
    /// rate and duration are 30000/1001 and 10.01 s, not a rounded 30 and 10.00.
    #[cfg(target_os = "windows")]
    #[test]
    fn encoded_ntsc_delivery_carries_the_rational_clock() {
        let project = json!({
            "width": 64, "height": 64, "fps": 30, "duration_frames": 300,
            "rational_fps": {"numerator": 30000, "denominator": 1001},
            "scenes": [{"start": 0, "duration": 300}],
            "audio": {"sfx": [{"at": 10, "kind": "tick"}, {"at": 200, "kind": "tick"}]}
        })
        .to_string();
        let file = RemoveOutput(std::env::temp_dir().join(format!("media-ntsc-encode-{}.mp4", std::process::id())));
        let options = RenderOptions { compositor: Some("cpu"), ..Default::default() };
        let stats = render_project_with(&project, &file.0, &options, &mut |_, _| {}).unwrap();
        assert_eq!(stats.time_base, [30_000, 1_001], "the report names the rational clock");
        assert_eq!(stats.fps, 30, "the rounded fps stays a compatibility hint");
        assert!((stats.seconds - 10.01).abs() < 1e-9, "{}", stats.seconds);
        // A non-zero start range re-bases to the same rational clock.
        let range_file = RemoveOutput(std::env::temp_dir().join(format!("media-ntsc-range-{}.mp4", std::process::id())));
        let range_options = RenderOptions { compositor: Some("cpu"), range: Some(FrameRange { start: 100, end: 250 }), ..Default::default() };
        let range_stats = render_project_with(&project, &range_file.0, &range_options, &mut |_, _| {}).unwrap();
        assert_eq!(range_stats.frames, 150);
        assert_eq!(range_stats.range, [100, 250]);
        assert!((range_stats.seconds - 150.0 * 1001.0 / 30000.0).abs() < 1e-9, "{}", range_stats.seconds);
        if let Some(probe) = std::env::var_os("OPENX_TEST_FFPROBE") {
            let output = std::process::Command::new(&probe)
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "stream=r_frame_rate,avg_frame_rate,duration,nb_frames",
                    "-of",
                    "json",
                ])
                .arg(&file.0)
                .output()
                .expect("ffprobe");
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let stream = &report["streams"][0];
            eprintln!("ntsc stream: {stream}");
            // Media Foundation quantizes the container timescale to three decimal
            // places of the frame rate (30000/1001 lands on 2997/100), but every
            // sample time is rounded from the exact clock, so the error never
            // accumulates. The old bug — an integer 30 fps clock — is what this
            // check exists to catch: it put the file 10 ms off by frame 300.
            let (a, b) = stream["avg_frame_rate"].as_str().unwrap_or("0/1").split_once('/').unwrap();
            let declared = a.parse::<f64>().unwrap() / b.parse::<f64>().unwrap().max(1.0);
            let exact = 30_000.0 / 1_001.0;
            assert!((declared - exact).abs() < 0.001, "{stream}");
            let duration = stream["duration"].as_str().unwrap_or("0").parse::<f64>().unwrap();
            assert!((duration - 10.01).abs() < 0.001, "{stream}");
            assert_eq!(stream["nb_frames"], "300", "{stream}");
            // Per-frame PTS must advance on the exact grid, never drifting.
            let frames = std::process::Command::new(&probe)
                .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "frame=pts_time", "-of", "csv=p=0"])
                .arg(&file.0)
                .output()
                .expect("ffprobe frames");
            assert!(frames.status.success(), "{}", String::from_utf8_lossy(&frames.stderr));
            let pts: Vec<f64> = std::str::from_utf8(&frames.stdout).unwrap().lines().filter_map(|l| l.trim().parse().ok()).collect();
            assert!(pts.len() >= 299, "every frame carries a PTS, got {}", pts.len());
            let frame_seconds = 1001.0 / 30000.0;
            for window in pts.windows(2) {
                let delta = window[1] - window[0];
                assert!((delta - frame_seconds).abs() < 0.000_5, "PTS jump {delta} between frames");
            }
            assert!(pts.first().copied().unwrap_or(1.0) < frame_seconds * 1.5, "first PTS {}", pts[0]);
            // The audio stream must span the same rational seconds.
            let audio = std::process::Command::new(&probe)
                .args(["-v", "error", "-select_streams", "a:0", "-show_entries", "stream=duration,sample_rate", "-of", "json"])
                .arg(&file.0)
                .output()
                .expect("ffprobe audio");
            let audio_report: serde_json::Value = serde_json::from_slice(&audio.stdout).unwrap();
            let audio_stream = &audio_report["streams"][0];
            let audio_seconds = audio_stream["duration"].as_str().unwrap_or("0").parse::<f64>().unwrap();
            assert!((audio_seconds - 10.01).abs() < 0.05, "audio bed {audio_stream}");
            // The non-zero range export re-bases to zero and keeps its length.
            let range_probe = std::process::Command::new(&probe)
                .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=duration,nb_frames", "-of", "json"])
                .arg(&range_file.0)
                .output()
                .expect("ffprobe range");
            let range_report: serde_json::Value = serde_json::from_slice(&range_probe.stdout).unwrap();
            let range_stream = &range_report["streams"][0];
            assert_eq!(range_stream["nb_frames"], "150", "{range_stream}");
            let range_seconds = range_stream["duration"].as_str().unwrap_or("0").parse::<f64>().unwrap();
            assert!((range_seconds - 5.005).abs() < 0.001, "{range_stream}");
        }
    }

    #[test]
    fn project_light_and_material_shade_the_surface() {
        let film = |light: bool| {
            json!({
                "width": 64, "height": 64, "fps": 24, "duration_frames": 2,
                "light": if light { json!({"elevation": 0.5, "intensity": 1.0}) } else { json!(null) },
                "scenes": [{"start": 0, "duration": 2, "background": {"kind": "solid", "color": "#101010"}, "items": [{
                    "kind": "shape", "shape": "rect", "at": 0, "dur": 2, "fade_in": 0, "fade_out": 0,
                    "x": 0.5, "y": 0.5, "w": 0.8, "h": 0.8, "color": "#c06030", "opacity": 1.0,
                    "material": {"roughness": 0.9, "grain": 0.0}
                }]}]
            })
            .to_string()
        };
        let at = |frame: &media_image::Frame, x: usize, y: usize| {
            let i = (y * 64 + x) * 4;
            [frame.pixels[i], frame.pixels[i + 1], frame.pixels[i + 2]]
        };
        let lit = render_frame_at(&film(true), 0).unwrap();
        let unlit = render_frame_at(&film(false), 0).unwrap();
        // 无光源时材质不生效：保持 authored 原色。
        assert_eq!(at(&unlit, 32, 32), [0xc0, 0x60, 0x30]);
        // 掠射光下表面变暗（lit < 1），且不再是原色。
        let shaded = at(&lit, 32, 32);
        assert!(shaded[0] < 0xc0 && shaded != at(&unlit, 32, 32), "shaded landed on {shaded:?}");
    }

    #[test]
    fn linear_compositing_project_blends_the_matte_edge_in_light() {
        // 半透明遮罩边缘：存储空间混出 128 的暗灰，线性光混出 ≈188 的中间亮度。
        let film = |compositing: &str| {
            json!({"width": 64, "height": 64, "fps": 24, "duration_frames": 2, "compositing": compositing,
            "scenes": [{"start": 0, "duration": 2, "background": {"kind": "solid", "color": "#000000"}, "items": [{
                "kind": "matte", "at": 0, "dur": 2,
                "items": [{"kind": "shape", "shape": "rect", "at": 0, "dur": 2, "fade_in": 0, "fade_out": 0,
                    "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "color": "#ffffff", "opacity": 1.0}],
                "matte": {"kind": "shape", "shape": "rect", "at": 0, "dur": 2, "fade_in": 0, "fade_out": 0,
                    "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "color": "#ffffff", "opacity": 0.5}
            }]}]})
            .to_string()
        };
        let center = |wire: &str| {
            let frame = render_frame_at(wire, 0).unwrap();
            frame.pixels[(32 * 64 + 32) * 4]
        };
        assert_eq!(center(&film("stored")), 128);
        let linear = center(&film("linear-srgb"));
        assert!(linear > 185 && linear < 191, "linear matte edge landed on {linear}");
    }

    #[test]
    fn isolation_depth_budget_bounds_mattes_layers_and_instances() {
        let rect = |color: &str| {
            json!({
                "kind": "shape", "shape": "rect", "at": 0, "dur": 2,
                "fade_in": 0, "fade_out": 0,
                "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "color": color, "opacity": 1.0
            })
        };
        // 每层遮罩计 1 个隔离组，内容支与遮罩支取最大值。
        let matte = |inner: serde_json::Value| {
            json!({
                "kind": "matte", "at": 0, "dur": 2, "items": [inner], "matte": rect("#ffffff")
            })
        };
        let nest = |levels: usize, leaf: serde_json::Value| (0..levels).fold(leaf, |acc, _| matte(acc));
        let layer = |items: serde_json::Value| json!({"kind": "layer", "at": 0, "dur": 2, "zoom_from": 0.5, "zoom_to": 2.0, "items": items});
        let instance = |component: &str, required: bool| {
            json!({
                "kind": "instance", "at": 0, "dur": 2, "component": component, "required": required,
                "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0
            })
        };
        let wire = |items: serde_json::Value, components: serde_json::Value| {
            json!({
                "width": 64, "height": 64, "fps": 24, "duration_frames": 2,
                "scenes": [{"start": 0, "duration": 2, "items": items}], "components": components
            })
        };
        let check = |wire: &serde_json::Value| validate(&serde_json::from_value::<Project>(wire.clone()).unwrap());

        // 8 层可绘制：校验与公开取帧都放行。
        let ok = wire(json!([nest(8, rect("#ff0000"))]), json!([]));
        check(&ok).unwrap();
        assert!(render_frame_at(&ok.to_string(), 0).is_ok());
        // 9 层提前报错：校验阶段即拒绝，不必进入绘制。
        let over = wire(json!([nest(9, rect("#ff0000"))]), json!([]));
        let error = check(&over).unwrap_err().to_string();
        assert!(error.contains("nests 9 isolated render groups (limit 8)"), "{error}");

        // 普通图层不计深度，但会把子树深度原样传上来。
        let mut wrapped = json!([nest(8, rect("#ff0000"))]);
        for _ in 0..12 {
            wrapped = json!([layer(wrapped)]);
        }
        check(&wire(wrapped.clone(), json!([]))).unwrap();
        let wrapped_over = json!([layer(json!([layer(json!([nest(9, rect("#ff0000"))]))]))]);
        assert!(check(&wire(wrapped_over, json!([]))).is_err());

        // 遮罩两支共用预算：内容支浅、遮罩支深时按最大值计。
        let branch = json!([{
            "kind": "matte", "at": 0, "dur": 2,
            "items": [nest(3, rect("#ff0000"))], "matte": nest(7, rect("#ffffff"))
        }]);
        check(&wire(branch, json!([]))).unwrap();
        let branch_over = json!([{
            "kind": "matte", "at": 0, "dur": 2,
            "items": [nest(3, rect("#ff0000"))], "matte": nest(8, rect("#ffffff"))
        }]);
        assert!(check(&wire(branch_over, json!([]))).is_err());

        // 实例与元件共用预算：实例计 1 层并叠上被引用定义自身的深度。
        let shared = wire(json!([instance("deep", true)]), json!([{"id": "deep", "items": [nest(7, rect("#00ff00"))]}]));
        check(&shared).unwrap();
        assert!(render_frame_at(&shared.to_string(), 0).is_ok());
        let shared_over = wire(json!([instance("deep", true)]), json!([{"id": "deep", "items": [nest(8, rect("#00ff00"))]}]));
        let error = check(&shared_over).unwrap_err().to_string();
        assert!(error.contains("nests 9 isolated render groups (limit 8)"), "{error}");
        // 同一深层定义被两个根实例各算一次，不共享、不豁免。
        let twin = wire(json!([instance("deep", true), instance("deep", true)]), json!([{"id": "deep", "items": [nest(8, rect("#00ff00"))]}]));
        let error = check(&twin).unwrap_err().to_string();
        assert_eq!(error.matches("nests 9 isolated render groups").count(), 2, "{error}");

        // 未被任何场景引用的深链不拒绝：深度只对实际取帧路径生效。
        let unreferenced = wire(json!([]), json!([{"id": "abyss", "items": [nest(20, rect("#0000ff"))]}]));
        check(&unreferenced).unwrap();

        // 可选缺失元件照常渲染，必需缺失在预检就报错。
        let optional = wire(json!([instance("ghost", false)]), json!([]));
        check(&optional).unwrap();
        assert!(render_frame_at(&optional.to_string(), 0).is_ok());
        let required = wire(json!([instance("ghost", true)]), json!([]));
        let error = check(&required).unwrap_err().to_string();
        assert!(error.contains("ghost"), "{error}");
    }

    #[test]
    fn preflight_checks_shared_nested_components_once_across_shots() {
        let instance = |component: &str| {
            json!({"kind": "instance", "at": 0, "dur": 4,
            "component": component, "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0})
        };
        let missing = std::env::temp_dir().join(format!("openx-preflight-missing-{}.png", std::process::id()));
        assert!(!missing.exists());
        let mut wire = json!({"width": 64, "height": 64, "fps": 24, "duration_frames": 8,
            "scenes": [{"start": 0, "duration": 4, "items": [instance("outer"), instance("leaf")]},
                       {"start": 4, "duration": 4, "items": [instance("outer")]}],
            "components": [{"id": "outer", "items": [instance("leaf"), instance("leaf")]},
                {"id": "leaf", "items": [{"kind": "image", "at": 0, "dur": 4, "src": missing,
                    "required": false, "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0}]}]
        });
        let check = |wire: &serde_json::Value| {
            let project = serde_json::from_value(wire.clone()).unwrap();
            validate(&project).unwrap();
            let (mut fonts, _, _) = resolve_fonts(&project).unwrap();
            preflight(&project, &mut fonts, &mut MediaLibrary::new(), DecodeLimits::project_default(), &lower_audio(&project).unwrap(), &|| false)
        };
        assert_eq!(check(&wire).unwrap(), [missing.to_string_lossy().into_owned()]);
        wire["components"][1]["items"][0]["required"] = json!(true);
        let error = check(&wire).unwrap_err().to_string();
        assert_eq!(error.matches(" image `").count(), 1, "{error}");
        assert!(error.contains("scene 0 item 0 component `outer` item 0 component `leaf` item 0"), "{error}");
    }

    #[test]
    fn preview_dependencies_track_same_path_bytes_and_optional_arrival() {
        let dir = std::env::temp_dir().join(format!("media-preview-deps-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let font = dir.join("face.ttf");
        let image = dir.join("plate.png");
        std::fs::write(&font, b"face A").unwrap();
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 8,
            "fonts": {"regular": font, "bold": font, "mono": font},
            "scenes": [{"start": 0, "duration": 4}, {"start": 4, "duration": 4, "items": [{
                "kind": "image", "at": 0, "dur": 4, "required": false, "src": image,
                "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0
            }]}]
        })
        .to_string();
        let digest = || preview_dependency_digest(&project, FrameRange { start: 0, end: 4 }).unwrap();
        let absent = digest();
        std::fs::write(&image, b"plate A").unwrap();
        let first = digest();
        std::fs::write(&image, b"plate B").unwrap();
        let second = digest();
        std::fs::write(&font, b"face B").unwrap();
        let new_font = digest();
        assert_eq!(new_font, digest());
        std::fs::remove_file(&image).unwrap();
        std::fs::remove_file(&font).unwrap();
        let missing_font = preview_dependency_digest(&project, FrameRange { start: 0, end: 4 });
        std::fs::remove_dir(&dir).unwrap();
        assert_ne!(absent, first);
        assert_ne!(first, second);
        assert_ne!(second, new_font);
        assert!(missing_font.is_err());
    }

    #[test]
    fn preview_dependencies_follow_nested_instances_and_transition_windows() {
        let instance = |component: &str| {
            json!({
                "kind": "instance", "at": 0, "dur": 4, "component": component,
                "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0
            })
        };
        let mut project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 11,
            "components": [
                {"id": "artwork", "items": [{
                    "kind": "shape", "shape": "rect", "at": 0, "dur": 8,
                    "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "color": "#ff0000"
                }]},
                {"id": "subject", "items": [instance("artwork")]}
            ],
            "scenes": [
                {"start": 0, "duration": 4, "items": [instance("subject")]},
                {"start": 3, "duration": 4, "transition": {"kind": "crossfade", "frames": 1}},
                {"start": 7, "duration": 4, "items": [instance("subject")]}
            ]
        });
        let ranges = [(0, 3), (3, 4), (4, 7), (7, 11)];
        let keys =
            |p: &serde_json::Value| ranges.map(|(start, end)| preview_dependency_digest(&p.to_string(), FrameRange { start, end }).unwrap());
        let before = keys(&project);
        project["components"][0]["items"][0]["color"] = json!("#0000ff");
        let after = keys(&project);
        assert_eq!(before[2], after[2]);
        for index in [0, 1, 3] {
            assert_ne!(before[index], after[index]);
        }
        project["components"][0]["items"][0]["color"] = json!("not a color");
        assert!(preview_dependency_digest(&project.to_string(), FrameRange { start: 4, end: 7 }).is_err());
    }

    #[test]
    fn preview_dependencies_scope_visual_edits_to_shot_windows() {
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 11,
            "scenes": [
                {"start": 0, "duration": 5,
                 "background": {"kind": "solid", "color": "#ff0000"},
                 "camera": {"keys": [{"at": 0, "zoom": 1.0}]},
                 "items": [{"kind": "shape", "shape": "rect", "at": 0, "dur": 5,
                            "x": 0.5, "y": 0.5, "w": 0.25, "h": 0.25,
                            "color": "#ffffff", "fade_in": 0, "fade_out": 0}]},
                {"start": 3, "duration": 4, "transition": {"kind": "crossfade", "frames": 2}},
                {"start": 7, "duration": 4}
            ]
        });
        let original = project.to_string();
        let color = "/scenes/0/background/color";
        let zoom = "/scenes/0/camera/keys/0/zoom";
        let shape = "/scenes/0/items/0/color";
        for (field, value, invalid) in
            [(color, json!("#00ff00"), json!("invalid")), (zoom, json!(2.0), json!(0.0)), (shape, json!("#0000ff"), json!("invalid"))]
        {
            let mut edited = project.clone();
            *edited.pointer_mut(field).unwrap() = value;
            let changed = edited.to_string();
            for (start, end, affected) in [(0, 3, true), (3, 5, true), (5, 7, false), (7, 11, false)] {
                let range = FrameRange { start, end };
                let before = preview_dependency_digest(&original, range).unwrap();
                let after = preview_dependency_digest(&changed, range).unwrap();
                assert_eq!(before != after, affected, "{field}: {start}..{end}");
                for frame in start..end {
                    let before = render_frame_at(&original, frame).unwrap();
                    let after = render_frame_at(&changed, frame).unwrap();
                    // The last overlap frame is fully owned by the incoming shot.
                    assert_eq!(before.pixels != after.pixels, affected && frame != 4, "{field}: frame {frame}");
                }
            }
            *edited.pointer_mut(field).unwrap() = invalid;
            let invalid = edited.to_string();
            let digest_error = preview_dependency_digest(&invalid, FrameRange { start: 5, end: 7 }).unwrap_err();
            let frame_error = render_frame_at(&invalid, 5).err().expect("invalid out-of-range shot");
            assert_eq!(digest_error.to_string(), frame_error.to_string());
        }
    }

    #[test]
    fn preview_dependencies_keep_text_in_both_branches_of_mixed_mattes() {
        let shape = json!({"kind": "shape", "shape": "rect", "at": 0, "dur": 4,
            "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "color": "#ffffff"});
        let label = json!({"kind": "text", "at": 0, "dur": 4, "content": "A", "size": 0.2,
            "x": 0.5, "y": 0.5, "color": "#ffffff"});
        let layer = json!({"kind": "layer", "at": 0, "dur": 4, "zoom_from": 0.5, "zoom_to": 2.0,
            "items": [shape, label]});
        let base = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 8,
            "scenes": [{"start": 0, "duration": 4, "items": [{
                "kind": "matte", "at": 0, "dur": 4, "items": [layer], "matte": layer
            }, {"kind": "matte", "at": 0, "dur": 4, "items": [label], "matte": shape}]},
            {"start": 4, "duration": 4}]
        });
        let keys = |p: &serde_json::Value| {
            [FrameRange { start: 0, end: 4 }, FrameRange { start: 4, end: 8 }]
                .map(|range| preview_dependency_digest(&p.to_string(), range).unwrap())
        };
        let original = keys(&base);
        for (path, value, changes_other_shot) in [
            ("/scenes/0/items/0/items/0/items/0/color", "#ff0000", false),
            ("/scenes/0/items/0/matte/items/0/color", "#ff0000", false),
            ("/scenes/0/items/1/matte/color", "#ff0000", false),
            ("/scenes/0/items/0/items/0/items/1/content", "B", true),
            ("/scenes/0/items/0/matte/items/1/content", "B", true),
        ] {
            let mut edit = base.clone();
            *edit.pointer_mut(path).unwrap() = json!(value);
            let edited = keys(&edit);
            assert_ne!(edited[0], original[0], "{path}");
            assert_eq!(edited[1] != original[1], changes_other_shot, "{path}");
        }
    }

    #[test]
    fn preview_dependencies_scope_audio_edits_to_their_windows() {
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 48,
            "scenes": [{"start": 0, "duration": 48}],
            "audio": {
                "sfx": [{"at": 6, "kind": "tick"}],
                "notes": [{"at": 16, "instrument": "kick"}],
                "voice": [{"at": 40, "song": {"syllables": [{"vowel": "a", "pitch": 220, "beats": 0.5}]}}]
            }
        });
        // sfx、拍、词各占一个区间；空白区间用来证明无关部分不变。
        let ranges = [(0, 8), (14, 18), (38, 42), (24, 30)];
        let keys =
            |p: &serde_json::Value| ranges.map(|(start, end)| preview_dependency_digest(&p.to_string(), FrameRange { start, end }).unwrap());
        let before = keys(&project);

        let mut beat = project.clone();
        beat["audio"]["notes"][0]["at"] = json!(34);
        let after_beat = keys(&beat);
        assert_eq!(before[0], after_beat[0]);
        assert_ne!(before[1], after_beat[1]);
        assert_eq!(before[2], after_beat[2]);
        assert_eq!(before[3], after_beat[3]);

        let mut effect = project.clone();
        effect["audio"]["sfx"][0]["seed"] = json!(9);
        let after_effect = keys(&effect);
        assert_ne!(before[0], after_effect[0]);
        for index in 1..ranges.len() {
            assert_eq!(before[index], after_effect[index]);
        }

        let mut word = project.clone();
        word["audio"]["voice"][0]["song"]["syllables"][0]["pitch"] = json!(247.0);
        let after_word = keys(&word);
        assert_ne!(before[2], after_word[2]);
        for index in [0, 1, 3] {
            assert_eq!(before[index], after_word[index]);
        }
    }

    #[test]
    fn preview_dependencies_scope_shot_anchor_moves() {
        let instance = |component: &str| {
            json!({
                "kind": "instance", "at": 0, "dur": 8, "component": component,
                "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0
            })
        };
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 40,
            "components": [{"id": "subject", "items": [{
                "kind": "shape", "shape": "rect", "at": 0, "dur": 12,
                "x": 0.5, "y": 0.5, "w": 0.25, "h": 0.25, "color": "#ff0000"
            }]}],
            "scenes": [
                {"id": "a", "start": 0, "duration": 10, "items": [instance("subject")]},
                {"id": "b", "start": 8, "duration": 10, "transition": {"kind": "crossfade", "frames": 2},
                 "items": [instance("subject")]},
                {"id": "c", "start": 18, "duration": 10, "items": [instance("subject")]},
                {"id": "d", "start": 28, "duration": 12, "items": [instance("subject")]}
            ]
        });
        let ranges = [(9, 11), (30, 38)];
        let keys =
            |p: &serde_json::Value| ranges.map(|(start, end)| preview_dependency_digest(&p.to_string(), FrameRange { start, end }).unwrap());
        let before = keys(&project);
        // 镜头锚点后移一帧：转场窗口换摘要，镜头 d 的画面与摘要都不受影响。
        let mut moved = project.clone();
        moved["scenes"][0]["duration"] = json!(11);
        moved["scenes"][1]["start"] = json!(9);
        moved["scenes"][2]["start"] = json!(19);
        moved["scenes"][2]["duration"] = json!(9);
        let after = keys(&moved);
        assert_ne!(before[0], after[0]);
        assert_eq!(before[1], after[1]);
        let frame = |p: &serde_json::Value| render_frame_at(&p.to_string(), 30).unwrap().pixels;
        assert_eq!(frame(&project), frame(&moved));
    }

    #[test]
    fn joint_revision_keeps_unrelated_frames_and_pcm() {
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 48,
            "scenes": [
                {"start": 0, "duration": 24, "items": [{
                    "kind": "shape", "shape": "rect", "at": 0, "dur": 24,
                    "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5, "color": "#ff0000"
                }]},
                {"start": 24, "duration": 24, "items": [{
                    "kind": "shape", "shape": "rect", "at": 0, "dur": 24,
                    "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5, "color": "#0000ff"
                }]}
            ],
            "audio": {"phrases": [{"at": 8, "instrument": "bass",
                "notes": [{"at": 0.0, "duration": 0.5, "note": 40}]}]}
        });
        let mut moved = project.clone();
        moved["audio"]["phrases"][0]["at"] = json!(16);
        let frame = |p: &serde_json::Value| render_frame_at(&p.to_string(), 30).unwrap().pixels;
        assert_eq!(frame(&project), frame(&moved));
        let object = |p: &serde_json::Value| serde_json::from_value::<Project>(p.clone()).unwrap();
        let whole = |p: &serde_json::Value| {
            let project = object(p);
            let plan = lower_audio(&project).unwrap();
            let mut media = MediaLibrary::new();
            mix_project(&project, &plan, &mut media, DecodeLimits::project_default(), &RenderOptions::default()).unwrap().0
        };
        let before = whole(&project);
        let after = whole(&moved);
        let span = |p: &serde_json::Value, start: u32, end: u32| {
            let plan = lower_audio(&object(p)).unwrap();
            let start = plan.time_base.to_samples(start, plan.sample_rate);
            let end = plan.time_base.to_samples(end, plan.sample_rate);
            2 * start..2 * end
        };
        // 移动一次演奏只改变它所在区间；其余音床逐样本一致。
        assert_ne!(before[span(&project, 12, 20)], after[span(&moved, 12, 20)]);
        assert_eq!(before[span(&project, 32, 40)], after[span(&moved, 32, 40)]);

        // 保存重开：同一份文本重新解析后，画面与整片音床逐字节一致。
        let reopened = object(&serde_json::from_str(&moved.to_string()).unwrap());
        let plan = lower_audio(&reopened).unwrap();
        let mut media = MediaLibrary::new();
        let limits = DecodeLimits::project_default();
        let options = RenderOptions::default();
        let (replayed, _, _) = mix_project(&reopened, &plan, &mut media, limits, &options).unwrap();
        assert_eq!(replayed, after);
        let range = FrameRange { start: 12, end: 20 };
        let (pcm, origin, _, _) = mix_export_audio(&reopened, &plan, &mut media, limits, &options, range, true).unwrap();
        let samples = |frame: u32| plan.time_base.to_samples(frame, plan.sample_rate);
        assert_eq!(origin, samples(12));
        assert_eq!(pcm, replayed[2 * origin..2 * samples(20)]);
    }

    #[test]
    fn burned_cue_follows_its_vertical_anchor() {
        let project: Project = serde_json::from_value(json!({
            "width": 128, "height": 128, "fps": 24, "duration_frames": 4,
            "scenes": [{"start": 0, "duration": 4}]
        }))
        .unwrap();
        let (mut fonts, _, _) = resolve_fonts(&project).unwrap();
        let mut paint = |anchor| {
            let mut frame = Frame::new(128, 128);
            let cue = BurnInCue { range: [0, 4], lines: vec!["SUBTITLE".to_string()], anchor };
            paint_burned_subtitles(&mut fonts, &mut frame, 0, std::slice::from_ref(&cue));
            frame
        };
        let ink = |frame: &Frame, rows: std::ops::Range<usize>| {
            frame.pixels[rows.start * 128 * 4..rows.end * 128 * 4].iter().filter(|byte| **byte != 0).count()
        };
        let bottom = paint(media_scene::CueAnchor::Bottom);
        let top = paint(media_scene::CueAnchor::Top);
        assert!(ink(&bottom, 100..128) > 0, "the bottom anchor paints the lower band");
        assert_eq!(ink(&bottom, 0..40), 0, "the bottom anchor leaves the upper band empty");
        assert!(ink(&top, 0..40) > 0, "the top anchor paints the upper band");
        assert_eq!(ink(&top, 100..128), 0, "the top anchor leaves the lower band empty");
    }

    #[test]
    fn morph_interpolates_between_two_outlines() {
        let morph = |progress: f32| {
            json!({
                "width": 64, "height": 64, "fps": 24, "duration_frames": 4,
                "scenes": [{"start": 0, "duration": 4, "items": [{
                    "kind": "morph", "at": 0, "dur": 4,
                    "from": [[0.2, 0.3], [0.8, 0.3], [0.8, 0.7]],
                    "to": [[0.2, 0.3], [0.8, 0.3], [0.8, 0.7], [0.2, 0.7]],
                    "closed": true, "fill": "#ff0000", "color": "#ffffff", "progress": progress
                }]}]
            })
        };
        let path = |points: serde_json::Value| {
            json!({
                "width": 64, "height": 64, "fps": 24, "duration_frames": 4,
                "scenes": [{"start": 0, "duration": 4, "items": [{
                    "kind": "path", "at": 0, "dur": 4, "points": points,
                    "closed": true, "fill": "#ff0000", "color": "#ffffff"
                }]}]
            })
        };
        let frame = |value: &serde_json::Value| render_frame_at(&value.to_string(), 1).unwrap().pixels;
        let start = frame(&morph(0.0));
        let middle = frame(&morph(0.5));
        let end = frame(&morph(1.0));
        assert_ne!(start, end, "the two outlines differ");
        assert_ne!(middle, start, "the middle frame is between the outlines");
        assert_ne!(middle, end, "the middle frame is between the outlines");
        // 两端与同点集路径一致：形变不改变几何含义，重采样是唯一差异。
        let resample = |points: &[[f32; 2]]| -> Vec<serde_json::Value> {
            geometry::resample_polyline(points, 4).iter().map(|point| json!([point[0], point[1]])).collect()
        };
        let triangle = [[0.2, 0.3], [0.8, 0.3], [0.8, 0.7]];
        let square = [[0.2, 0.3], [0.8, 0.3], [0.8, 0.7], [0.2, 0.7]];
        assert_eq!(start, frame(&path(json!(resample(&triangle)))));
        assert_eq!(end, frame(&path(json!(resample(&square)))));

        // 动画轨驱动 progress：第三帧必须与静态 progress=1 完全一致。
        let mut animated = morph(0.0);
        animated["scenes"][0]["items"][0]["anim"] = json!({"progress": {"keys": [{"at": 0, "value": 0.0}, {"at": 3, "value": 1.0}]}});
        assert_eq!(render_frame_at(&animated.to_string(), 3).unwrap().pixels, end);

        let mut invalid = morph(0.0);
        invalid["scenes"][0]["items"][0]["from"] = json!([[0.2, 0.3]]);
        let error = render_frame_at(&invalid.to_string(), 1).err().expect("invalid morph");
        assert!(error.to_string().contains("morph"), "{error}");
    }

    #[test]
    fn instance_overrides_hide_a_node_per_placement() {
        let project = |overrides: serde_json::Value| {
            json!({
                "width": 64, "height": 64, "fps": 24, "duration_frames": 4,
                "components": [{"id": "chip", "items": [{
                    "id": "plate", "kind": "shape", "shape": "rect", "at": 0, "dur": 4,
                    "x": 0.5, "y": 0.5, "w": 0.4, "h": 0.4, "color": "#ff0000",
                    "fade_in": 0, "fade_out": 0
                }]}],
                "scenes": [{"start": 0, "duration": 4,
                    "background": {"kind": "solid", "color": "#000000"},
                    "items": [
                        {"kind": "instance", "at": 0, "dur": 4, "component": "chip",
                         "x": 0.3, "y": 0.5, "w": 0.4, "h": 0.4,
                         "fade_in": 0, "fade_out": 0, "overrides": overrides},
                        {"kind": "instance", "at": 0, "dur": 4, "component": "chip",
                         "x": 0.7, "y": 0.5, "w": 0.4, "h": 0.4, "fade_in": 0, "fade_out": 0}
                    ]}]
            })
        };
        // 两个实例共用同一份定义：覆盖只改左半，右半必须逐像素不变。
        let split = |overrides: serde_json::Value| {
            let frame = render_frame_at(&project(overrides).to_string(), 1).unwrap();
            let at = |x: u32, y: u32| {
                let index = ((y * frame.width + x) * 4) as usize;
                (frame.pixels[index], frame.pixels[index + 1], frame.pixels[index + 2])
            };
            (at(19, 32), at(45, 32))
        };
        let (left, right) = split(json!([]));
        assert!(left.0 > 200 && left.1 < 60, "the default instance paints its plate: {left:?}");
        assert!(right.0 > 200 && right.1 < 60, "the default instance paints its plate: {right:?}");
        let (hidden, kept) = split(json!([{"node": "plate", "hidden": true}]));
        assert_eq!(hidden, (0, 0, 0), "the hidden plate leaves the background");
        assert_eq!(kept, right, "the other placement keeps the definition's plate");
    }

    #[test]
    fn instance_overrides_recolour_one_placement() {
        let project = |overrides: serde_json::Value| {
            json!({
                "width": 64, "height": 64, "fps": 24, "duration_frames": 4,
                "components": [{"id": "chip", "items": [{
                    "id": "plate", "kind": "shape", "shape": "rect", "at": 0, "dur": 4,
                    "x": 0.5, "y": 0.5, "w": 0.4, "h": 0.4, "color": "#ff0000",
                    "fade_in": 0, "fade_out": 0
                }]}],
                "scenes": [{"start": 0, "duration": 4,
                    "background": {"kind": "solid", "color": "#000000"},
                    "items": [
                        {"kind": "instance", "at": 0, "dur": 4, "component": "chip",
                         "x": 0.3, "y": 0.5, "w": 0.4, "h": 0.4, "fade_in": 0, "fade_out": 0,
                         "overrides": overrides},
                        {"kind": "instance", "at": 0, "dur": 4, "component": "chip",
                         "x": 0.7, "y": 0.5, "w": 0.4, "h": 0.4, "fade_in": 0, "fade_out": 0}
                    ]}]
            })
        };
        let split = |overrides: serde_json::Value| {
            let frame = render_frame_at(&project(overrides).to_string(), 1).unwrap();
            let at = |x: u32, y: u32| {
                let index = ((y * frame.width + x) * 4) as usize;
                (frame.pixels[index], frame.pixels[index + 1], frame.pixels[index + 2])
            };
            (at(19, 32), at(45, 32))
        };
        let (red, right) = split(json!([]));
        assert!(red.0 > 200 && red.1 < 60, "the default plate is red: {red:?}");
        assert!(right.0 > 200 && right.1 < 60, "the default plate is red: {right:?}");
        let (green, kept) = split(json!([{"node": "plate", "color": "#00ff00"}]));
        assert!(green.1 > 200 && green.0 < 60, "the override paints this placement green: {green:?}");
        assert_eq!(kept, right, "the other placement keeps the definition's colour");
    }

    #[test]
    fn instance_overrides_rewrite_text_per_placement() {
        let project = |content: &str| {
            json!({
                "width": 128, "height": 48, "fps": 24, "duration_frames": 4,
                "components": [{"id": "label", "items": [{
                    "id": "tag", "kind": "text", "at": 0, "dur": 4, "content": "A",
                    "size": 0.5, "x": 0.5, "y": 0.5, "color": "#ffffff",
                    "fade_in": 0, "fade_out": 0
                }]}],
                "scenes": [{"start": 0, "duration": 4,
                    "background": {"kind": "solid", "color": "#000000"},
                    "items": [{"kind": "instance", "at": 0, "dur": 4, "component": "label",
                        "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0,
                        "overrides": [{"node": "tag", "content": content}]}]}]
            })
        };
        let frame = |content: &str| render_frame_at(&project(content).to_string(), 1).unwrap().pixels;
        assert_ne!(frame("WW"), frame("ii"), "the override reaches the painter");
        assert_eq!(frame("WW"), frame("WW"), "an unchanged override repaints identically");
    }

    #[test]
    fn instance_overrides_report_bad_targets_before_painting() {
        let wire = |overrides: serde_json::Value| {
            json!({
                "width": 64, "height": 64, "fps": 24, "duration_frames": 4,
                "components": [{"id": "chip", "items": [
                    {"id": "plate", "kind": "shape", "shape": "rect", "at": 0, "dur": 4,
                     "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5, "color": "#ff0000"},
                    {"id": "tag", "kind": "text", "at": 0, "dur": 4, "content": "A",
                     "size": 0.2, "x": 0.5, "y": 0.5, "color": "#ffffff"}
                ]}],
                "scenes": [{"start": 0, "duration": 4, "items": [{
                    "kind": "instance", "at": 0, "dur": 4, "component": "chip",
                    "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "overrides": overrides
                }]}]
            })
            .to_string()
        };
        let unknown = render_frame_at(&wire(json!([{"node": "ghost"}])), 1).err().expect("unknown node").to_string();
        assert!(unknown.contains("does not declare"), "{unknown}");
        let wrong_kind = render_frame_at(&wire(json!([{"node": "plate", "content": "B"}])), 1).err().expect("wrong node kind").to_string();
        assert!(wrong_kind.contains("not a text node"), "{wrong_kind}");
        let twice = render_frame_at(&wire(json!([{"node": "tag", "hidden": true}, {"node": "tag", "hidden": true}])), 1)
            .err()
            .expect("duplicate targets")
            .to_string();
        assert!(twice.contains("more than once"), "{twice}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn delivery_flags_a_single_frame_flash() {
        let dir = std::env::temp_dir().join(format!("media-flash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("flash.mp4");
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 30,
            "scenes": [{"start": 0, "duration": 30,
                "background": {"kind": "solid", "color": "#000000"},
                "items": [{"kind": "shape", "shape": "rect", "at": 12, "dur": 1,
                    "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "color": "#ffffff",
                    "fade_in": 0, "fade_out": 0}]}],
            "audio": {"bgm": {"volume": 0.1}}
        });
        let options = RenderOptions { compositor: Some("cpu"), ..Default::default() };
        render_project_with(&project.to_string(), &path, &options, &mut |_, _| {}).unwrap();
        let report = crate::delivery::inspect_delivery(&path, 30, 44_100, None).unwrap();
        assert!(report.samples.iter().any(|sample| sample.delta > 0.3), "the flash sample is brighter: {:?}", report.samples);
        assert!(report.suspects.iter().any(|suspect| suspect.contains("flashes")), "{:?}", report.suspects);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn mastered_interval_export_matches_the_whole_bed_slice() {
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 48,
            "scenes": [{"start": 0, "duration": 48}],
            "audio": {
                "notes": [
                    {"at": 4, "instrument": "kick", "track": "drums"},
                    {"at": 20, "instrument": "snare", "track": "drums"}
                ],
                "sfx": [{"at": 8, "kind": "impact", "track": "fx"}],
                "mix": {"size": 0.5, "tail": 0.6, "tracks": [
                    {"track": "drums", "gain": 0.9},
                    {"track": "fx", "send": 0.6, "duck": ["drums", 4.0]}
                ]}
            }
        })
        .to_string();
        let dir = std::env::temp_dir().join(format!("media-master-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let whole = dir.join("whole.wav");
        let part = dir.join("part.wav");
        let mastering =
            |range| RenderOptions { range, loudness_target_lufs: Some(-16.0), limiter_ceiling_db: Some(-1.0), ..Default::default() };
        let full = render_audio_with(&project, &whole, &mastering(None)).unwrap();
        let range = FrameRange { start: 12, end: 36 };
        let partial = render_audio_with(&project, &part, &mastering(Some(range))).unwrap();
        assert_eq!(full, 88_200, "48 frames at 24 fps");
        assert_eq!(partial, 44_100, "24 frames at 24 fps");

        let mut library = MediaLibrary::new();
        let limits = DecodeLimits::unbounded();
        let mut decoded = |path: &Path| library.audio_pcm(path.to_str().unwrap(), 44_100, limits).unwrap();
        let whole_pcm = decoded(&whole);
        let part_pcm = decoded(&part);
        let start = 22_050;
        let end = 66_150;
        assert_eq!(whole_pcm.len(), 88_200);
        assert_eq!(part_pcm.len(), 44_100);
        assert!(whole_pcm.iter().flatten().any(|sample| *sample != 0.0));
        // 母带在全片求值，区间导出必须等于整片对应切片（无损浮点 WAV）。
        assert_eq!(part_pcm.as_slice(), &whole_pcm[start..end]);
        let peak = media_digital_signal_processing::true_peak_db(&whole_pcm.iter().flatten().copied().collect::<Vec<_>>(), 2);
        assert!(peak <= -1.0 + 0.5, "true peak {peak:.2} dBFS above the ceiling tolerance");
        std::fs::remove_file(&whole).unwrap();
        std::fs::remove_file(&part).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[cfg(all(target_os = "windows", feature = "gpu-compositor"))]
    #[test]
    #[ignore = "requires a hardware compositor"]
    fn gpu_and_cpu_agree_on_a_supersampled_translucent_world_layer() {
        let project: Project = serde_json::from_value(json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 1, "supersample": 2.0,
            "camera": [{"at": 0, "zoom": 1.5}],
            "scenes": [{"start": 0, "duration": 1,
                "background": {"kind": "solid", "color": "#102030"},
                "items": [
                    {"kind": "shape", "shape": "rect", "at": 0, "dur": 1,
                     "x": 0.5, "y": 0.5, "w": 0.7, "h": 0.5, "color": "#ff8000",
                     "opacity": 0.5, "fade_in": 0, "fade_out": 0},
                    {"kind": "shape", "shape": "circle", "at": 0, "dur": 1,
                     "x": 0.3, "y": 0.3, "w": 0.3, "h": 0.3, "color": "#40c0ff",
                     "fade_in": 0, "fade_out": 0}
                ]}]
        }))
        .unwrap();
        validate(&project).unwrap();
        let (mut fonts, _, _) = resolve_fonts(&project).unwrap();
        let limits = DecodeLimits::project_default();
        let mut media = MediaLibrary::new();
        let post = PostChain::compile(&project, &mut media, limits).unwrap();
        let mut paint = |compositor: RunCompositor| {
            let mut pool = FramePool::new(64, 64);
            let mut out = Frame::new(64, 64);
            let mut timings = FrameTimings::default();
            let mut compositor = compositor;
            paint_frame(&project, &mut fonts, &mut media, &post, &mut compositor, &mut pool, 0, &mut out, limits, &mut timings).unwrap();
            out.pixels
        };
        let cpu = paint(resolve_compositor(Some("cpu")).unwrap().compositor);
        let gpu = paint(resolve_compositor(Some("gpu")).unwrap().compositor);
        let mut total = 0u64;
        let mut worst = 0u8;
        for (left, right) in cpu.chunks_exact(4).zip(gpu.chunks_exact(4)) {
            for channel in 0..4 {
                let diff = left[channel].abs_diff(right[channel]);
                total += u64::from(diff);
                worst = worst.max(diff);
            }
        }
        let mean = total as f64 / (cpu.len() as f64);
        eprintln!("cpu/gpu parity: mean channel difference {mean:.3}, worst {worst}");
        assert!(mean < 0.1, "mean channel difference {mean:.3}");
        assert!(worst <= 2, "worst channel difference {worst}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "renders five minutes of frames to measure the long-film working set"]
    fn long_film_compositing_stays_within_the_scratch_budget() {
        use windows::Win32::System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::GetCurrentProcess,
        };
        let project: Project = serde_json::from_value(json!({
            "width": 256, "height": 144, "fps": 24, "duration_frames": 7200, "supersample": 1.5,
            "camera": [{"at": 0, "zoom": 1.0}, {"at": 7200, "zoom": 1.4}],
            "components": [{"id": "badge", "items": [
                {"kind": "shape", "shape": "circle", "at": 0, "dur": 7200,
                 "x": 0.5, "y": 0.5, "w": 0.2, "h": 0.2, "color": "#ffb000"}
            ]}],
            "scenes": [{"start": 0, "duration": 7200,
                "background": {"kind": "solid", "color": "#101820"},
                "items": [
                    {"kind": "shape", "shape": "rect", "at": 0, "dur": 7200,
                     "x": 0.5, "y": 0.5, "w": 0.7, "h": 0.5, "color": "#3060c0"},
                    {"kind": "matte", "at": 0, "dur": 7200,
                     "items": [{"kind": "instance", "at": 0, "dur": 7200, "component": "badge",
                                "x": 0.5, "y": 0.5, "w": 0.3, "h": 0.3}],
                     "matte": {"kind": "shape", "shape": "circle", "at": 0, "dur": 7200,
                               "x": 0.5, "y": 0.5, "w": 0.6, "h": 0.6, "color": "#ffffff"}}
                ]}]
        }))
        .unwrap();
        validate(&project).unwrap();
        let (mut fonts, _, _) = resolve_fonts(&project).unwrap();
        let limits = DecodeLimits::project_default();
        let mut media = MediaLibrary::new();
        let post = PostChain::compile(&project, &mut media, limits).unwrap();
        let mut pool = FramePool::new(256, 144);
        let mut out = Frame::new(256, 144);
        let mut timings = FrameTimings::default();
        let mut compositor = RunCompositor::Cpu;
        let started = Instant::now();
        for frame in 0..project.duration_frames {
            paint_frame(&project, &mut fonts, &mut media, &post, &mut compositor, &mut pool, frame, &mut out, limits, &mut timings).unwrap();
        }
        let elapsed = started.elapsed();
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut counters = PROCESS_MEMORY_COUNTERS { cb: size, ..Default::default() };
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) }.unwrap();
        let peak_kib = counters.PeakWorkingSetSize / 1024;
        eprintln!(
            "long film: {} frames in {:.2}s ({:.1} fps), peak working set {peak_kib} KiB, scratch {:.1} MiB",
            project.duration_frames,
            elapsed.as_secs_f64(),
            project.duration_frames as f64 / elapsed.as_secs_f64(),
            pool.allocated_bytes as f64 / (1024.0 * 1024.0)
        );
        assert!(peak_kib < 256 * 1024, "peak working set {peak_kib} KiB");
    }

    #[test]
    fn a_theme_switch_repaints_without_moving_identity_or_time() {
        let themed = |color: &str| {
            json!({
                "width": 64, "height": 64, "fps": 24, "duration_frames": 8,
                "design": {"colors": [{"role": "accent", "value": color}]},
                "scenes": [
                    {"id": "a", "start": 0, "duration": 4, "items": [{
                        "kind": "shape", "id": "box", "shape": "rect", "at": 1, "dur": 2,
                        "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5, "color": "$accent",
                        "fade_in": 0, "fade_out": 0}]},
                    {"id": "b", "start": 4, "duration": 4}
                ]
            })
        };
        let mut blue: Project = serde_json::from_value(themed("#2050ff")).unwrap();
        let mut amber: Project = serde_json::from_value(themed("#ff9a20")).unwrap();
        resolve_design(&mut blue).unwrap();
        resolve_design(&mut amber).unwrap();
        assert_eq!(blue.scenes[0].items[0].id, amber.scenes[0].items[0].id);
        assert_eq!(blue.scenes[0].items[0].item.window(), amber.scenes[0].items[0].item.window());
        assert_eq!(blue.scenes[0].start, amber.scenes[0].start);
        assert_eq!(blue.duration_frames, amber.duration_frames);
        assert_ne!(
            render_frame_at(&themed("#2050ff").to_string(), 2).unwrap().pixels,
            render_frame_at(&themed("#ff9a20").to_string(), 2).unwrap().pixels
        );
        // 主题是画面输入：区间摘要改变，但上面的身份与时间字段保持原样。
        let key = |value: &serde_json::Value| preview_dependency_digest(&value.to_string(), FrameRange { start: 0, end: 4 }).unwrap();
        assert_ne!(key(&themed("#2050ff")), key(&themed("#ff9a20")));
    }

    #[test]
    fn keyed_shot_camera_uses_local_time_during_transition() {
        let wire = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 8, "supersample": 2.0,
            "camera": [{"at": 0, "zoom": 1.25}],
            "scenes": [
                {"start": 0, "duration": 5},
                {"start": 3, "duration": 5, "transition": {"kind": "crossfade", "frames": 2},
                 "camera": {"keys": [
                     {"at": 0, "zoom": 1.0, "focus": [0.25, 0.5]},
                     {"at": 2, "zoom": 2.0, "focus": [0.5, 0.5]},
                     {"at": 3, "zoom": 1.0, "focus": [0.75, 0.5]}
                 ]},
                 "items": [{"kind": "shape", "shape": "rect", "at": 0, "dur": 5, "color": "#FF0000",
                            "x": 0.5, "y": 0.5, "w": 0.25, "h": 0.25, "fade_in": 0, "fade_out": 0}]}
            ]
        });
        let keyed = wire.to_string();
        let mut observed = Vec::new();
        for (frame, zoom, x) in [(7, 1.0, 0.75), (3, 1.0, 0.25), (5, 2.0, 0.5), (4, 1.5, 0.375)] {
            let mut reference = wire.clone();
            reference["scenes"][1]["camera"] = json!({
                "zoom_from": zoom, "zoom_to": zoom, "focus_from": [x, 0.5], "focus_to": [x, 0.5]
            });
            let actual = render_frame_at(&keyed, frame).unwrap();
            assert_eq!(actual.pixels, render_frame_at(&reference.to_string(), frame).unwrap().pixels, "frame {frame}");
            observed.push(actual.pixels);
        }
        assert_ne!(observed[0], observed[2], "the shot must actually change its framing");

        for (field, value) in [("at", json!(0)), ("at", json!(5)), ("zoom", json!(0.0))] {
            let mut invalid = wire.clone();
            invalid["scenes"][1]["camera"]["keys"][1][field] = value;
            let error = render_frame_at(&invalid.to_string(), 4).err().expect("invalid camera key");
            assert!(error.to_string().contains("scene 1 camera.keys[1]"));
        }
    }

    #[test]
    fn consecutive_transitions_may_touch_but_not_overlap() {
        let mut wire = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 10,
            "scenes": [
                {"start": 0, "duration": 6, "background": {"kind": "solid", "color": "#FF0000"}},
                {"start": 4, "duration": 4, "background": {"kind": "solid", "color": "#00FF00"},
                 "transition": {"kind": "crossfade", "frames": 2}},
                {"start": 6, "duration": 4, "background": {"kind": "solid", "color": "#0000FF"},
                 "transition": {"kind": "crossfade", "frames": 2}}
            ]
        });
        let valid = wire.to_string();
        for (frame, rgb) in [(7, [0, 0, 255]), (5, [0, 255, 0]), (6, [0, 128, 128])] {
            assert_eq!(render_frame_at(&valid, frame).unwrap().pixels[..3], rgb, "frame {frame}");
        }
        wire["scenes"][2]["start"] = json!(5);
        wire["scenes"][2]["transition"]["frames"] = json!(3);
        let invalid = wire.to_string();
        let frame_error = render_frame_at(&invalid, 5).err().expect("overlapping transitions");
        let digest_error = preview_dependency_digest(&invalid, FrameRange { start: 5, end: 6 }).unwrap_err();
        assert!(frame_error.to_string().contains("preceding transition ends at 6"));
        assert_eq!(frame_error.to_string(), digest_error.to_string());
    }

    #[test]
    fn scene_window_rejects_overflow_and_preserves_the_exclusive_end() {
        let mut wire = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 4,
            "scenes": [{"start": 2, "duration": 2,
                        "background": {"kind": "solid", "color": "#FF0000"}}]
        });
        assert_eq!(&render_frame_at(&wire.to_string(), 1).unwrap().pixels[..4], &[0, 0, 0, 255]);
        assert_eq!(&render_frame_at(&wire.to_string(), 3).unwrap().pixels[..4], &[255, 0, 0, 255]);
        assert!(render_frame_at(&wire.to_string(), 4).is_err());
        for duration in [3, u32::MAX] {
            wire["scenes"][0]["duration"] = json!(duration);
            let error = render_frame_at(&wire.to_string(), 3).err().expect("invalid scene window");
            assert!(error.to_string().contains("scene at 2 exceeds duration 4"));
        }
    }

    #[test]
    fn project_clock_survives_occlusion_and_seeking() {
        let shape = |at: u32, dur: u32, color: &str| {
            json!({
                "kind": "shape", "shape": "rect", "at": at, "dur": dur, "color": color,
                "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5, "fade_in": 0, "fade_out": 0
            })
        };
        let instance = json!({
            "kind": "instance", "id": "subject", "component": "subject-art", "project_origin": 1,
            "at": 0, "dur": 3, "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "fade_in": 0, "fade_out": 0
        });
        let scene = |start: u32, items: Vec<serde_json::Value>| {
            json!({
                "start": start, "duration": 3, "items": items,
                "background": {"kind": "solid", "color": "#000000"}
            })
        };
        let mut wire = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 9,
            "components": [{"id": "subject-art", "items": [
                shape(0, 3, "#FF0000"), shape(3, 2, "#00FF00"), shape(5, 3, "#0000FF")
            ]}],
            "scenes": [scene(0, vec![instance.clone()]),
                         scene(3, vec![instance.clone(), shape(0, 2, "#FFFFFF")]),
                         scene(6, vec![instance])]
        });
        let project: Project = serde_json::from_value(wire.clone()).unwrap();
        let paint = |project: &Project, frames: &[u32]| {
            validate(project).unwrap();
            let (mut fonts, _, _) = resolve_fonts(project).unwrap();
            let limits = DecodeLimits::project_default();
            let mut media = MediaLibrary::new();
            let post = PostChain::compile(project, &mut media, limits).unwrap();
            let mut pool = FramePool::new(64, 64);
            let mut out = Frame::new(64, 64);
            let mut timings = FrameTimings::default();
            let mut compositor = RunCompositor::Cpu;
            frames
                .iter()
                .map(|&frame| {
                    paint_frame(project, &mut fonts, &mut media, &post, &mut compositor, &mut pool, frame, &mut out, limits, &mut timings)
                        .unwrap();
                    out.pixels.clone()
                })
                .collect::<Vec<_>>()
        };
        let sequential = paint(&project, &[0, 1, 2, 3, 4, 5, 6, 7, 8]);
        let seek = paint(&project, &[6, 3, 5, 6]);
        for (pixels, frame) in seek.iter().zip([6, 3, 5, 6]) {
            assert_eq!(pixels, &sequential[frame], "seek at frame {frame}");
        }
        let center = (32 * 64 + 32) * 4;
        for (frame, rgb) in [(0, [0, 0, 0]), (2, [255, 0, 0]), (3, [255, 255, 255]), (5, [0, 255, 0]), (6, [0, 0, 255])] {
            assert_eq!(sequential[frame][center..center + 3], rgb, "frame {frame}");
        }
        wire["scenes"][2]["items"][0].as_object_mut().unwrap().remove("project_origin");
        let legacy: Project = serde_json::from_value(wire).unwrap();
        assert_eq!(paint(&legacy, &[6])[0][center..center + 3], [255, 0, 0]);
    }
}

/// Evaluates one node's motion and paints its item.
#[allow(clippy::too_many_arguments)]
fn paint_node(
    project: &Project,
    fonts: &mut Fonts,
    media: &mut MediaLibrary,
    compositor: &mut RunCompositor,
    frame: &mut Frame,
    node: &Node,
    local: u32,
    frame_index: u32,
    seconds: f32,
    zoom: f32,
    alpha_mul: f32,
    limits: DecodeLimits,
    pool: &mut FramePool,
    depth: usize,
) -> Result<(), Error> {
    let motion = node.anim.sample(local as f32);
    // An unclamped track is the authored statement "this node is only here
    // between these keys"; outside that range the node does not exist.
    if !motion.present {
        return Ok(());
    }
    // Direct transformed bitmap: an image/video without blur renders straight
    // onto the destination through the node transform. This runs before the
    // `!has_transform()` early return so plain (unanimated) images and videos
    // also take the GPU texture-quad path; non-bitmap items return `None`.
    if paint_transformed_bitmap(project, media, compositor, frame, &node.item, local, &motion, alpha_mul, limits)?.is_some() {
        return Ok(());
    }
    if !node.anim.has_transform() {
        // Direct CPU island on the shared frame: bring the resident GPU result
        // back before the CPU item reads the host pixels, then mark the frame
        // dirty for the next GPU pass.
        compositor.sync_to_host(frame)?;
        let gpu_before = compositor.gpu_pass_count();
        let painted = paint_item(
            project,
            fonts,
            media,
            compositor,
            frame,
            &node.item,
            local,
            frame_index,
            seconds,
            zoom,
            alpha_mul,
            limits,
            &motion,
            pool,
            depth,
        );
        // A GPU-quad child can be intercepted inside this CPU island and leave
        // its result resident on the device; only when one actually ran do we
        // pull it back onto the host frame. A pure-CPU island already owns the
        // host pixels and must not be overwritten by a stale device copy.
        if compositor.gpu_pass_count() != gpu_before {
            compositor.sync_to_host(frame)?;
        }
        compositor.mark_host_dirty(frame);
        return painted;
    }
    // Direct transformed bitmap: an image or video without a blur renders
    // straight onto the destination through the node transform. The authored
    // source rectangle is transformed first, the final quad is clipped to the
    // frame, and each surviving target pixel is inverse-mapped back to its
    // source texel. Nothing is rasterized into a frame-sized intermediate, so
    // pixels that start off-frame are not lost before the item lands.
    if motion.blur.is_none() {
        if paint_transformed_bitmap(project, media, compositor, frame, &node.item, local, &motion, alpha_mul, limits)?.is_some() {
            return Ok(());
        }
    }
    // The transformed composite owns placement. Strip position while painting
    // the isolated item so x/y/follow are not applied once inside the item and
    // again when its buffer is composited at `moved`.
    let local_motion = Motion { x: None, y: None, follow: None, ..motion };
    let mut buffer = pool.take_sized(frame.width, frame.height)?;
    buffer.fill(Rgba([0, 0, 0, 0]));
    // The resident surface is about to move onto the isolated pooled buffer;
    // bring the shared frame's GPU result back to the host first so it is not
    // lost when DST/backdrop are rebound to the buffer.
    compositor.sync_to_host(frame)?;
    paint_item(
        project,
        fonts,
        media,
        compositor,
        &mut buffer,
        &node.item,
        local,
        frame_index,
        seconds,
        zoom,
        alpha_mul,
        limits,
        &local_motion,
        pool,
        depth,
    )?;
    // The isolated item may have been painted on the GPU; the CPU blur and the
    // CPU composite read host pixels, so sync the buffer back before them.
    compositor.sync_to_host(&mut buffer)?;
    if let Some(amount) = motion.blur {
        if amount > 0.0 {
            media_post_processing::Effect::apply(
                &media_post_processing::Blur::new(amount),
                &mut buffer,
                &media_post_processing::EffectContext::new(frame_index, project.time_base()),
            );
        }
    }
    let anchor = node.item.anchor().map(|(x, y)| [x, y]).unwrap_or([0.5, 0.5]);
    let position = [
        motion.follow.map(|point| point[0]).or(motion.x).unwrap_or(anchor[0]),
        motion.follow.map(|point| point[1]).or(motion.y).unwrap_or(anchor[1]),
    ];
    frame.composite_transformed(&buffer, motion.scale.unwrap_or(1.0), motion.rotate.unwrap_or(0.0), anchor, position, 1.0);
    // The CPU composite wrote the shared host frame; the resident GPU surface
    // is stale until re-uploaded.
    compositor.mark_host_dirty(frame);
    pool.put(buffer);
    Ok(())
}

/// Renders an image or video node straight through its object transform.
///
/// Returns `Ok(Some(()))` when the item is a bitmap kind handled here, and
/// `Ok(None)` for every other kind so the caller can fall back to the
/// isolated-layer buffer. The transform separates the authored source
/// rectangle, its local crop, the anchor, the parent position and the frame
/// clip: the final coverage is computed first, then target pixels are mapped
/// back to source texels, and truly invisible regions are skipped.
#[allow(clippy::too_many_arguments)]
fn paint_transformed_bitmap(
    project: &Project,
    media: &mut MediaLibrary,
    compositor: &mut RunCompositor,
    frame: &mut Frame,
    item: &Item,
    local: u32,
    motion: &Motion,
    alpha_mul: f32,
    limits: DecodeLimits,
) -> Result<Option<()>, Error> {
    let (at, dur, src, x, y, w, h, fit, opacity, radius, fade_in, fade_out, required, crop, video) = match item {
        Item::Image { at, dur, src, x, y, w, h, fit, opacity, radius, fade_in, fade_out, required, crop } => {
            (*at, *dur, src.as_str(), *x, *y, *w, *h, *fit, *opacity, *radius, *fade_in, *fade_out, *required, *crop, None)
        }
        Item::Video { at, dur, src, src_in, speed, x, y, w, h, fit, opacity, radius, fade_in, fade_out, required, audio: _, crop } => {
            (*at, *dur, src.as_str(), *x, *y, *w, *h, *fit, *opacity, *radius, *fade_in, *fade_out, *required, *crop, Some((*src_in, *speed)))
        }
        _ => return Ok(None),
    };
    if local < at || local >= at + dur {
        return Ok(Some(()));
    }
    let life = local - at;
    let alpha = fade(life, dur, fade_in, fade_out) * opacity * alpha_mul * motion.opacity;
    if alpha <= 0.001 {
        return Ok(Some(()));
    }
    let bitmap = match video {
        Some((src_in, speed)) => {
            let source_seconds = project.time_base().to_seconds(src_in) + project.time_base().to_seconds(life) * speed as f64;
            match media.video_frame(src, source_seconds, limits) {
                Ok(bitmap) => bitmap,
                Err(error) if required => {
                    return Err(Error::media(format!("required video `{src}` cannot be decoded at {source_seconds:.3}s: {error}")));
                }
                Err(_) => return Ok(Some(())),
            }
        }
        None => match media.image(src, limits) {
            Ok(bitmap) => bitmap,
            Err(error) if required => {
                return Err(Error::media(format!("required image `{src}` cannot be decoded: {error}")));
            }
            Err(_) => return Ok(Some(())),
        },
    };
    let fw = frame.width as f32;
    let fh = frame.height as f32;
    let s = fw / project.width as f32;
    let bw = px(w, fw as u32);
    let bh = px(h, fh as u32);
    // Authored box is centered on the authored anchor, as in the static path.
    let box_x = px(x, fw as u32) - bw / 2.0;
    let box_y = px(y, fh as u32) - bh / 2.0;
    let position = [
        motion.follow.map(|point| point[0]).or(motion.x).unwrap_or(x),
        motion.follow.map(|point| point[1]).or(motion.y).unwrap_or(y),
    ];
    let crop = crop.map(|crop| source_crop_at(crop, motion));
    let quad_fit = match fit {
        Fit::Stretch => media_gpu_compositor::QuadFit::Stretch,
        Fit::Contain => media_gpu_compositor::QuadFit::Contain,
        Fit::Cover => media_gpu_compositor::QuadFit::Cover,
    };
    let scale = motion.scale.unwrap_or(1.0);
    let rotate = motion.rotate.unwrap_or(0.0);
    #[cfg(feature = "gpu-compositor")]
    if compositor.is_gpu() {
        let placement = media_gpu_compositor::QuadPlacement {
            box_x,
            box_y,
            box_w: bw,
            box_h: bh,
            anchor: [0.5, 0.5],
            position,
            scale,
            rotate_deg: rotate,
            crop,
            fit: quad_fit,
            alpha,
            radius: radius * s,
        };
        compositor.composite_quad(frame, &bitmap, &placement)?;
        return Ok(Some(()));
    }
    frame.draw_bitmap_transformed(
        &bitmap,
        box_x,
        box_y,
        bw,
        bh,
        fit,
        alpha,
        radius * s,
        crop,
        [0.5, 0.5],
        scale,
        rotate,
        position,
    );
    Ok(Some(()))
}

#[allow(clippy::too_many_arguments)]
fn paint_frame(
    project: &Project,
    fonts: &mut Fonts,
    media: &mut MediaLibrary,
    post: &PostChain,
    compositor: &mut RunCompositor,
    pool: &mut FramePool,
    frame_index: u32,
    out: &mut Frame,
    limits: DecodeLimits,
    timings: &mut FrameTimings,
) -> Result<(), Error> {
    out.fill(Rgba([0, 0, 0, 255]));
    // The CPU clear diverges the host frame from any resident GPU surface;
    // the next GPU pass re-uploads it.
    compositor.mark_host_dirty(out);
    let Some(index) = project.scenes.iter().rposition(|s| frame_index >= s.start && frame_index < s.start + s.duration)
    else {
        return Ok(());
    };
    let scene = &project.scenes[index];
    let transition = scene.transition.as_ref().filter(|t| frame_index < scene.start + t.frames && index > 0);
    // During an overlap both scenes are active. `rposition` selects the
    // incoming scene for ordinary frames; the outgoing scene remains alive
    // through its declared end instead of being extended after a hard cut.
    paint_world(project, fonts, media, compositor, pool, frame_index, out, limits, index)?;
    let mut overlays: Vec<(usize, f32)> = vec![(index, 1.0)];
    if let Some(transition) = transition {
        // The transition block below paints a second world into a pooled frame
        // and the CPU transition mixes both host frames; bring this world back
        // before the resident surface moves onto the pooled frame. A plain
        // frame keeps its GPU result resident until the post/encode boundary.
        compositor.sync_to_host(out)?;
        // Both scenes are active inside their declared windows; their local
        // clocks therefore remain valid throughout the overlap.
        let from_index = index.checked_sub(1).ok_or_else(|| Error::invalid("a transition needs a preceding scene"))?;
        let from_scene = &project.scenes[from_index];
        if frame_index < from_scene.start || frame_index >= from_scene.start + from_scene.duration {
            return Err(Error::invalid(format!(
                "frame {frame_index} is outside the outgoing scene `{}` during its transition",
                from_scene.id.as_deref().unwrap_or("unnamed")
            )));
        }
        // Transition inputs live at output size. A pooled world buffer may be
        // supersampled, and mixing frames with different row strides repeats
        // and skews the image even when both buffers are internally valid.
        let mut from = pool.take_sized(out.width, out.height)?;
        paint_world(project, fonts, media, compositor, pool, frame_index, &mut from, limits, from_index)?;
        // The pooled outgoing-world frame may still be resident on the GPU; the
        // CPU transition mixes host pixels, so sync it back before reading.
        compositor.sync_to_host(&mut from)?;
        let offset = frame_index - scene.start;
        let mix = apply(transition.ease, ((offset as f32 + 1.0) / transition.frames as f32).clamp(0.0, 1.0));
        match transition.kind {
            TransitionKind::Crossfade => media_post_processing::crossfade_in_place(&from, out, mix),
            TransitionKind::IrisWipe => media_post_processing::iris_wipe_in_place(&from, out, mix),
            TransitionKind::SlicesWipe => media_post_processing::slices_wipe_in_place(&from, out, mix),
            TransitionKind::Flash => {
                media_post_processing::crossfade_in_place(&from, out, mix);
                media_post_processing::flash(out, 4.0 * mix * (1.0 - mix));
            }
        };
        // The CPU transition wrote the host frame; the resident GPU surface is
        // stale until re-uploaded.
        compositor.mark_host_dirty(out);
        pool.put(from);
        overlays = vec![(from_index, 1.0 - mix), (index, mix)];
    }
    // Corner darkening belongs to the world frame, so screen-space elements do
    // not get darker edges; the effect chain and colour work follow it. When the
    // scope is `world` the screen nodes are drawn after the look, so a HUD keeps
    // its authored colour; when it is `output` they are drawn first and graded
    // along with everything else.
    let post_started = Instant::now();
    if let Some(vignette) = &post.vignette {
        compositor.vignette(out, vignette.strength)?;
    }
    if post.scope == PostScope::Output {
        draw_screen_nodes(project, fonts, media, compositor, pool, frame_index, out, limits, &overlays)?;
    }
    // The CPU effect chain reads and rewrites the host frame; bring the GPU
    // surface back to the host before it, then mark the frame dirty so the
    // next GPU pass re-uploads the graded result.
    compositor.sync_to_host(out)?;
    post.apply(out, frame_index, project);
    compositor.mark_host_dirty(out);
    if post.scope == PostScope::World {
        draw_screen_nodes(project, fonts, media, compositor, pool, frame_index, out, limits, &overlays)?;
    }
    timings.post_micros += post_started.elapsed().as_micros() as u64;
    Ok(())
}

/// Paints one scene's world frame for `frame_index`: background, world nodes
/// and the composed lens. Screen-space nodes are not part of the world; they
/// are composited on top of the finished frame afterwards.
#[allow(clippy::too_many_arguments)]
fn paint_world(
    project: &Project,
    fonts: &mut Fonts,
    media: &mut MediaLibrary,
    compositor: &mut RunCompositor,
    pool: &mut FramePool,
    frame_index: u32,
    out: &mut Frame,
    limits: DecodeLimits,
    scene_index: usize,
) -> Result<(), Error> {
    let scene = &project.scenes[scene_index];
    let seconds = project.time_base().to_seconds(frame_index) as f32;
    let local = frame_index - scene.start;
    // A project curve is the film's own move; a scene camera is the shot's own
    // move. They compose rather than compete, so a shot can push inside a film
    // that is already drifting — and a transition can hand over between two
    // shots that each have their own camera.
    let pose = camera_at(&project.camera, frame_index);
    let (mut zoom, mut focus, mut rotate) = (pose.zoom, pose.focus, pose.rotate);
    if let Some(camera) = scene.camera.as_ref() {
        let shot = camera.pose_at(local, scene.duration);
        // The shot's focus is expressed in its own frame, so it is carried
        // through the film's zoom before being added to the film's focus.
        focus = [focus[0] + (shot.focus[0] - 0.5) / zoom.max(0.01), focus[1] + (shot.focus[1] - 0.5) / zoom.max(0.01)];
        zoom *= shot.zoom;
        rotate += shot.rotate;
    }
    let lens = !project.camera.is_empty() || scene.camera.is_some();
    // A camera move always renders off-screen. An explicit supersample does the
    // same even without a camera, so the extra resolution is downsampled instead
    // of being thrown away.
    let offscreen = lens || supersample(project) > 1.0001;
    let mut scratch = if offscreen { Some(pool.take()?) } else { None };
    let target: &mut Frame = match scratch.as_mut() {
        Some(buffer) => {
            buffer.fill(Rgba([0, 0, 0, 255]));
            buffer
        }
        None => out,
    };
    compositor.paint_background(target, &scene.background, seconds)?;
    for node in &scene.items {
        if node.space == Space::Screen {
            continue;
        }
        paint_node(project, fonts, media, compositor, target, node, local, frame_index, seconds, zoom, 1.0, limits, pool, 0)?;
    }
    if lens {
        let buffer = scratch.as_mut().expect("a camera renders off-screen");
        // The off-screen world may live only on the GPU; resample uploads the
        // source host pixels, so bring the scratch buffer back first.
        compositor.sync_to_host(buffer)?;
        compositor.resample(out, buffer, zoom, focus, rotate)?;
    }
    else if let Some(buffer) = scratch.as_mut() {
        compositor.sync_to_host(buffer)?;
        compositor.resample(out, buffer, 1.0, [0.5, 0.5], 0.0)?;
    }
    if let Some(buffer) = scratch.take() {
        pool.put(buffer);
    }
    Ok(())
}

/// Paints screen-space nodes for the listed scenes, each with its own alpha.
#[allow(clippy::too_many_arguments)]
fn draw_screen_nodes(
    project: &Project,
    fonts: &mut Fonts,
    media: &mut MediaLibrary,
    compositor: &mut RunCompositor,
    pool: &mut FramePool,
    frame_index: u32,
    out: &mut Frame,
    limits: DecodeLimits,
    overlays: &[(usize, f32)],
) -> Result<(), Error> {
    let seconds = project.time_base().to_seconds(frame_index) as f32;
    for (scene_index, alpha) in overlays {
        if *alpha <= 0.001 {
            continue;
        }
        let scene = &project.scenes[*scene_index];
        let local = frame_index - scene.start;
        for node in &scene.items {
            if node.space == Space::Screen {
                paint_node(project, fonts, media, compositor, out, node, local, frame_index, seconds, 1.0, *alpha, limits, pool, 0)?;
            }
        }
    }
    Ok(())
}

fn px(x: f32, w: u32) -> f32 {
    x * w as f32
}

/// One filled and/or stroked outline, in normalized frame coordinates.
struct OutlineSpec<'a> {
    points: &'a [[f32; 2]],
    smooth: bool,
    closed: bool,
    fill: Option<&'a str>,
    color: &'a str,
    stroke: Option<f32>,
    /// Fraction of the outline drawn; `1.0` draws all of it.
    draw: f32,
    rotate: f32,
    scale: f32,
    blend: Blend,
    alpha: f32,
    anchor: Option<(f32, f32)>,
    position: (Option<f32>, Option<f32>),
}

/// Paints one outline; paths and morphs share this so their geometry,
/// transform order and stroke tip cannot drift apart.
fn paint_outline(frame: &mut Frame, spec: OutlineSpec<'_>, fw: f32, fh: f32, s: f32) {
    let to_pixels = |list: &[[f32; 2]]| -> Vec<[f32; 2]> { list.iter().map(|p| [p[0] * fw, p[1] * fh]).collect() };
    // A position override moves the whole outline so its authored centroid
    // lands on the track, which is what makes `follow` behave on a path the
    // way it behaves on every other item.
    let mut moved = spec.points.to_vec();
    if let Some((cx, cy)) = spec.anchor {
        let dx = spec.position.0.unwrap_or(cx) - cx;
        let dy = spec.position.1.unwrap_or(cy) - cy;
        if dx != 0.0 || dy != 0.0 {
            for point in &mut moved {
                point[0] += dx;
                point[1] += dy;
            }
        }
    }
    let mut shape = if spec.smooth { smooth_polyline(&moved, spec.closed, 12) } else { moved };
    if spec.closed && !spec.smooth && !shape.is_empty() {
        shape.push(shape[0]);
    }
    // Per-item transform: scale, then rotate, around the centroid.
    if (spec.scale - 1.0).abs() > 0.001 || spec.rotate.abs() > 0.001 {
        let mut px_points = to_pixels(&shape);
        let count = px_points.len().max(1) as f32;
        let cx = px_points.iter().map(|p| p[0]).sum::<f32>() / count;
        let cy = px_points.iter().map(|p| p[1]).sum::<f32>() / count;
        let (sin, cos) = spec.rotate.to_radians().sin_cos();
        for point in &mut px_points {
            let dx = (point[0] - cx) * spec.scale;
            let dy = (point[1] - cy) * spec.scale;
            point[0] = cx + dx * cos - dy * sin;
            point[1] = cy + dx * sin + dy * cos;
        }
        shape = px_points.iter().map(|p| [p[0] / fw, p[1] / fh]).collect();
    }
    let pixels = to_pixels(&shape);
    let additive = spec.blend == Blend::Add;
    if let Some(fill_color) = spec.fill {
        let c = parse_or(Some(fill_color), Rgba([20, 40, 90, 255])).with_alpha(spec.alpha);
        frame.fill_polygon(&pixels, c, additive);
    }
    if let Some(width) = spec.stroke {
        let c = parse_or(Some(spec.color), Rgba([110, 160, 255, 255])).with_alpha(spec.alpha);
        let drawn = spec.draw.clamp(0.0, 1.0);
        frame.stroke_polyline(&pixels, width * s, c, drawn, additive);
        // A moving tip reads as a pen rather than a static outline.
        if drawn > 0.01 && drawn < 0.999 {
            if let Some(tip) = pixels.get((pixels.len() as f32 * drawn) as usize) {
                frame.glow(tip[0], tip[1], width * 4.0 * s, c);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_item(
    project: &Project,
    fonts: &mut Fonts,
    media: &mut MediaLibrary,
    compositor: &mut RunCompositor,
    frame: &mut Frame,
    item: &Item,
    local: u32,
    frame_index: u32,
    _seconds: f32,
    zoom: f32,
    alpha_mul: f32,
    limits: DecodeLimits,
    motion: &Motion,
    pool: &mut FramePool,
    depth: usize,
) -> Result<(), Error> {
    // Layout lives in output-relative units. When the world is rasterized
    // supersampled for a camera push, every pixel measure scales with it.
    let (fw, fh) = (frame.width as f32, frame.height as f32);
    let s = fw / project.width as f32;
    // Motion is evaluated once per node and then applied uniformly: position,
    // an opacity multiplier and progress. A property the item cannot express is
    // rejected during validation, never silently dropped here.
    let alpha_mul = alpha_mul * motion.opacity;
    // A follow path owns the position; an explicit track is the fallback.
    let mx = motion.follow.map(|point| point[0]).or(motion.x);
    let my = motion.follow.map(|point| point[1]).or(motion.y);
    let mprogress = motion.progress;
    // Position overrides apply to every item kind through one pair of helpers,
    // so no arm can forget them or invent its own precedence.
    let x_of = |x: f32| mx.unwrap_or(x);
    let y_of = |y: f32| my.unwrap_or(y);
    let progress_of = |progress: f32| mprogress.unwrap_or(progress);
    match item {
        Item::Text {
            at,
            dur,
            content,
            sub,
            size,
            bold,
            color,
            sub_color,
            sub_size,
            x,
            y,
            align,
            fade_in,
            fade_out,
            drift_y,
            max_width,
            line_height,
            typing,
            glow,
            tracking,
            spans,
            stagger,
            rise,
            clip,
            karaoke,
        } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let drift = *drift_y * s * (1.0 - alpha);
            let size = *size * s;
            let mut visible = content.as_str();
            if let Some(speed) = typing {
                let count = ((life as f32 * speed).floor() as usize).min(content.chars().count());
                visible = &content[..content.char_indices().nth(count).map(|(i, _)| i).unwrap_or(content.len())];
            }
            let color = parse_or(Some(color), Rgba([230, 238, 250, 255])).with_alpha(alpha);
            let limit = max_width.map(|m| m * fw);
            let lh = line_height.unwrap_or(1.25);
            let top = px(y_of(*y), fh as u32) - drift;
            // A reveal rectangle lets text grow out of a shape.
            if let Some(rect) = clip {
                frame.set_clip([rect[0] * fw, rect[1] * fh, (rect[0] + rect[2]) * fw, (rect[1] + rect[3]) * fh]);
            }
            let karaoke_spans = karaoke.as_ref().map(|spec| active_karaoke_spans(spec, frame_index, alpha)).unwrap_or_default();
            let rich_spans = if karaoke_spans.is_empty() { spans.as_slice() } else { &karaoke_spans };
            let drawn = if *rise > 0.0 && tracking == &0.0 && spans.is_empty() && karaoke_spans.is_empty() {
                // Character-by-character entrance reads as motion, not as a
                // block of text fading in.
                fonts.draw_staggered(frame, visible, px(x_of(*x), fw as u32), top, size, *bold, color, *align, *stagger, *rise * s, life)
            }
            else {
                fonts.draw_rich_block(
                    frame,
                    visible,
                    px(x_of(*x), fw as u32),
                    top,
                    size,
                    *bold,
                    color,
                    *align,
                    limit,
                    lh,
                    *tracking * s,
                    rich_spans,
                )
            };
            if let Some(glow_color) = glow {
                let gc = parse(glow_color);
                if let Some(gc) = gc {
                    frame.glow(px(x_of(*x), fw as u32), px(y_of(*y), fh as u32) - drift + drawn / 2.0, size * 2.2, gc.with_alpha(alpha * 0.10));
                }
            }
            if let Some(sub_text) = sub {
                let sub_color = parse_or(sub_color.as_deref(), Rgba([140, 160, 195, 255])).with_alpha(alpha * 0.9);
                let sub_size = sub_size.map(|v| v * s).unwrap_or(size * 0.42);
                fonts.draw_block(
                    frame,
                    sub_text,
                    px(x_of(*x), fw as u32),
                    px(y_of(*y), fh as u32) - drift + drawn + sub_size * 0.5,
                    sub_size,
                    false,
                    sub_color,
                    *align,
                    max_width.map(|m| m * fw),
                    1.2,
                );
            }
            if clip.is_some() {
                frame.clear_clip();
            }
        }
        Item::Code { at, dur, lines, x, y, size, theme, fade_in, fade_out, typing, line_height } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let lh = line_height.unwrap_or(1.5);
            let size = *size * s;
            let panel_pad = size * 0.9;
            let total_chars: usize = lines.iter().map(|l| l.chars().count()).sum();
            let visible_total = match typing {
                Some(speed) => (life as f32 * speed).floor() as usize,
                None => total_chars,
            };
            // The panel grows with the typewriter so it never looks pre-filled.
            let mut revealed = 0usize;
            let mut budget = visible_total;
            for line in lines {
                if budget == 0 {
                    break;
                }
                budget = budget.saturating_sub(line.chars().count());
                revealed += 1;
            }
            let revealed = revealed.max(1);
            let block_h = revealed as f32 * size * lh + panel_pad * 2.0;
            let widest = lines.iter().map(|l| fonts.measure(l, size, false, true)).fold(0.0f32, f32::max);
            let block_w = widest + panel_pad * 2.0;
            let ox = px(x_of(*x), fw as u32);
            let oy = px(y_of(*y), fh as u32);
            if let Some(pc) = theme.panel.as_deref().and_then(parse) {
                frame.round_rect(ox, oy, block_w, block_h, size * 0.6, pc.with_alpha(alpha));
            }
            let total_chars: usize = lines.iter().map(|l| l.chars().count()).sum();
            let visible_total = match typing {
                Some(speed) => (life as f32 * speed).floor() as usize,
                None => total_chars,
            };
            let mut used = 0usize;
            for (i, line) in lines.iter().enumerate() {
                if used >= visible_total && typing.is_some() {
                    break;
                }
                let baseline = oy + panel_pad + size * 0.82 + i as f32 * size * lh;
                let remain = visible_total.saturating_sub(used);
                let visible = if remain >= line.chars().count() { None } else { Some(remain) };
                let mut themed = theme.clone();
                for field in
                    [&mut themed.plain, &mut themed.keyword, &mut themed.string, &mut themed.comment, &mut themed.number, &mut themed.function]
                {
                    if let Some(mut c) = parse(field) {
                        c.0[3] = (c.0[3] as f32 * alpha) as u8;
                        *field = format!("#{:02x}{:02x}{:02x}{:02x}", c.0[0], c.0[1], c.0[2], c.0[3]);
                    }
                }
                fonts.draw_code_line(frame, line, ox + panel_pad, baseline, size, &themed, visible);
                used += line.chars().count();
            }
        }
        Item::Counter { at, dur, from, to, x, y, size, color, prefix, suffix, decimals, ease, count_dur, fade_in, fade_out } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            // An explicit count window lets a number roll fast and then hold
            // for the rest of its visible life; without it the count has to
            // share the window with the fades.
            let span = count_dur.unwrap_or(*dur - (*dur).min(*fade_in + *fade_out)).max(1);
            let t = apply(*ease, life as f32 / span as f32).clamp(0.0, 1.0);
            let value = from + (to - from) * t as f64;
            let mut text = media_text::format_number(value, *decimals);
            if let Some(p) = prefix {
                text = format!("{p}{text}");
            }
            if let Some(s) = suffix {
                text = format!("{text}{s}");
            }
            let color = parse_or(Some(color), Rgba([240, 246, 255, 255])).with_alpha(alpha);
            fonts.draw_block(frame, &text, px(x_of(*x), fw as u32), px(y_of(*y), fh as u32), *size * s, true, color, Align::Center, None, 1.2);
        }
        Item::Card { at, dur, x, y, w, h, title, body, accent, panel, fade_in, fade_out, drift_y } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let drift = drift_y * s * (1.0 - alpha);
            let cx = px(x_of(*x), fw as u32) - px(*w, fw as u32) / 2.0;
            let cy = px(y_of(*y), fh as u32) - drift - px(*h, fh as u32) / 2.0;
            let cw = px(*w, fw as u32);
            let ch = px(*h, fh as u32);
            let panel_color = parse_or(panel.as_deref(), Rgba([16, 24, 44, 255])).with_alpha(alpha * 0.85);
            frame.round_rect(cx, cy, cw, ch, 18.0 * s, panel_color);
            let accent_color = parse_or(accent.as_deref(), Rgba([110, 160, 255, 255])).with_alpha(alpha);
            frame.round_rect(cx, cy, 6.0 * s, ch, 3.0 * s, accent_color);
            let title_size = ch * 0.22;
            fonts.draw_block(
                frame,
                title,
                cx + 28.0 * s,
                cy + ch * 0.16,
                title_size,
                true,
                Rgba([235, 242, 252, (alpha * 255.0) as u8]),
                Align::Left,
                Some(cw - 56.0 * s),
                1.15,
            );
            if let Some(body) = body {
                let body_size = ch * 0.14;
                fonts.draw_block(
                    frame,
                    body,
                    cx + 28.0 * s,
                    cy + ch * 0.44,
                    body_size,
                    false,
                    Rgba([150, 170, 200, (alpha * 255.0) as u8]),
                    Align::Left,
                    Some(cw - 56.0 * s),
                    1.3,
                );
            }
        }
        Item::Image { at, dur, src, x, y, w, h, fit, opacity, radius, fade_in, fade_out, required, crop } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * opacity * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            // A required import that fails here aborts the render: preflight
            // already proved it decodes, so this is a real mid-run failure.
            let bitmap = match media.image(src, limits) {
                Ok(bitmap) => bitmap,
                Err(error) if *required => {
                    return Err(Error::media(format!("required image `{src}` cannot be decoded: {error}")));
                }
                Err(_) => return Ok(()),
            };
            let (bw, bh) = (px(*w, fw as u32), px(*h, fh as u32));
            frame.draw_bitmap_cropped(
                &bitmap,
                px(x_of(*x), fw as u32) - bw / 2.0,
                px(y_of(*y), fh as u32) - bh / 2.0,
                bw,
                bh,
                *fit,
                alpha,
                *radius * s,
                crop.map(|crop| source_crop_at(crop, motion)),
            );
        }
        Item::Video { at, dur, src, src_in, speed, x, y, w, h, fit, opacity, radius, fade_in, fade_out, required, audio: _, crop } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * opacity * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let source_seconds = project.time_base().to_seconds(*src_in) + project.time_base().to_seconds(life) * *speed as f64;
            // Same contract as images: required clips fail loudly, optional
            // ones are documented silence.
            let bitmap = match media.video_frame(src, source_seconds, limits) {
                Ok(bitmap) => bitmap,
                Err(error) if *required => {
                    return Err(Error::media(format!("required video `{src}` cannot be decoded at {source_seconds:.3}s: {error}")));
                }
                Err(_) => return Ok(()),
            };
            let (bw, bh) = (px(*w, fw as u32), px(*h, fh as u32));
            frame.draw_bitmap_cropped(
                &bitmap,
                px(x_of(*x), fw as u32) - bw / 2.0,
                px(y_of(*y), fh as u32) - bh / 2.0,
                bw,
                bh,
                *fit,
                alpha,
                *radius * s,
                crop.map(|crop| source_crop_at(crop, motion)),
            );
        }
        Item::Shape { at, dur, shape, x, y, w, h, color, opacity, radius, stroke, progress, blend, fade_in, fade_out, material } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul * opacity;
            if alpha <= 0.001 {
                return Ok(());
            }
            let c = parse_or(Some(color), Rgba([110, 160, 255, 255])).with_alpha(alpha);
            let cx = px(x_of(*x), fw as u32);
            let cy = px(y_of(*y), fh as u32);
            match shape {
                // Every shape anchors at its centre. A block placed by its edge
                // has to be a position thing, not a per-kind exception.
                ShapeKind::Rect => {
                    let width = px(*w, fw as u32);
                    let height = px(*h, fh as u32);
                    frame.round_rect(cx - width / 2.0, cy - height / 2.0, width, height, *radius * s, c);
                }
                // Radial shapes fill their `w` × `h` box just like `rect`, so a
                // non-square box is an ellipse instead of a circle that silently
                // drops `h`.
                ShapeKind::Circle => frame.ellipse(cx, cy, px(*w, fw as u32) / 2.0, px(*h, fh as u32) / 2.0, c, None),
                ShapeKind::Ring => {
                    frame.ellipse(cx, cy, px(*w, fw as u32) / 2.0, px(*h, fh as u32) / 2.0, c, stroke.map(|v| v * s).or(Some(3.0 * s)))
                }
                ShapeKind::Line => {
                    // `progress` lets a line draw itself, which is how motion
                    // reads as intent rather than as a slideshow.
                    let p = progress_of(*progress).clamp(0.0, 1.0);
                    let ex = cx + px(*w, fw as u32) * p;
                    let ey = cy + px(*h, fh as u32) * p;
                    let thickness = stroke.unwrap_or(2.0) * s;
                    match blend {
                        Blend::Normal => frame.line(cx, cy, ex, ey, thickness, c),
                        // Additive light gets the same coverage rasterizer as a
                        // normal stroke, so a glow line is not a pixel staircase.
                        Blend::Add => frame.stroke_polyline(&[[cx, cy], [ex, ey]], thickness, c, 1.0, true),
                    }
                    if p > 0.01 && p < 0.999 {
                        frame.glow(ex, ey, thickness * 5.0, c);
                    }
                }
            }
            // 材质着色：工程声明了光源、形状自带材质时，在绘制后对
            // 封闭形状的外接框做线性光着色。直线与自绘路径不着色——
            // 它们没有可解释的表面。
            if let (Some(light), Some(spec)) = (project.light, material) {
                if matches!(shape, ShapeKind::Rect | ShapeKind::Circle | ShapeKind::Ring) {
                    let bw = px(*w, fw as u32).max(1.0);
                    let bh = px(*h, fh as u32).max(1.0);
                    let rect = [(cx - bw / 2.0).max(0.0) as u32, (cy - bh / 2.0).max(0.0) as u32, bw as u32, bh as u32];
                    let surface = media_raster::Material {
                        roughness: spec.roughness,
                        metallic: spec.metallic,
                        emissive: spec.emissive,
                        grain: spec.grain,
                        scale: spec.scale,
                    };
                    let beam = media_raster::Light { azimuth: light.azimuth, elevation: light.elevation, intensity: light.intensity };
                    let seed = cx.to_bits() ^ cy.to_bits().rotate_left(7) ^ bw.to_bits().rotate_left(15) ^ bh.to_bits().rotate_left(23);
                    media_raster::shade_region(frame, rect, parse_or(Some(color), Rgba([110, 160, 255, 255])), &surface, &beam, seed)?;
                }
            }
        }
        Item::Bands { at, dur, count, angle, speed, color, alpha, thickness, fade_in, fade_out } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let opacity = fade(life, *dur, *fade_in, *fade_out) * alpha * alpha_mul;
            if opacity <= 0.001 {
                return Ok(());
            }
            let c = parse_or(Some(color), Rgba([120, 170, 255, 255])).with_alpha(opacity);
            let height = fh;
            let seconds = project.time_base().to_seconds(life) as f32;
            let count = (*count).max(1);
            for i in 0..count {
                let base = height * (i as f32 + 1.0) / (count as f32 + 1.0);
                let drift = seconds * speed * if i % 2 == 0 { 1.0 } else { -0.6 };
                frame.band(base + drift, *angle, *thickness * s, c);
            }
        }
        Item::Grain { at, dur, strength, density, fade_in, fade_out } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let opacity = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if opacity <= 0.001 {
                return Ok(());
            }
            frame.grain((*density as f32 * s * s) as u32, strength * opacity, frame_index.wrapping_add(1));
        }
        Item::Path {
            at,
            dur,
            points,
            smooth,
            closed,
            fill,
            color,
            stroke,
            // Dash geometry is declared on the scene but has no rasteriser path
            // yet, so the stroke stays solid until that lands.
            dash: _,
            gap: _,
            progress,
            rotate,
            scale,
            blend,
            fade_in,
            fade_out,
        } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            paint_outline(
                frame,
                OutlineSpec {
                    points,
                    smooth: *smooth,
                    closed: *closed,
                    fill: fill.as_deref(),
                    color,
                    stroke: *stroke,
                    draw: progress_of(*progress),
                    rotate: *rotate,
                    scale: *scale,
                    blend: *blend,
                    alpha,
                    anchor: item.anchor(),
                    position: (mx, my),
                },
                fw,
                fh,
                s,
            );
        }
        Item::Morph { at, dur, from, to, smooth, closed, fill, color, stroke, progress, rotate, scale, blend, fade_in, fade_out } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            // `progress` is the morph amount here, so the outline is drawn in
            // full: the movement the author animates is the shape itself.
            let points = geometry::morph_polyline(from, to, progress_of(*progress));
            paint_outline(
                frame,
                OutlineSpec {
                    points: &points,
                    smooth: *smooth,
                    closed: *closed,
                    fill: fill.as_deref(),
                    color,
                    stroke: *stroke,
                    draw: 1.0,
                    rotate: *rotate,
                    scale: *scale,
                    blend: *blend,
                    alpha,
                    anchor: item.anchor(),
                    position: (mx, my),
                },
                fw,
                fh,
                s,
            );
        }
        Item::Glow { at, dur, x, y, radius, color, intensity, fade_in, fade_out } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * intensity * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let c = parse_or(Some(color), Rgba([242, 201, 138, 255])).with_alpha(alpha);
            frame.glow(px(x_of(*x), fw as u32), px(y_of(*y), fh as u32), px(*radius, fw as u32) * s, c);
        }
        Item::Layer { at, dur, zoom_from, zoom_to, edge, items } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            // Layers hand off by zoom instead of by cut: while the camera keeps
            // moving, the layer that no longer owns this scale fades out and the
            // next one fades in. That is what makes a continuous take possible.
            let weight = layer_weight(zoom, *zoom_from, *zoom_to, *edge);
            if weight <= 0.001 {
                return Ok(());
            }
            let local_life = local - *at;
            for child in items {
                paint_node(
                    project,
                    fonts,
                    media,
                    compositor,
                    frame,
                    child,
                    local_life,
                    frame_index,
                    _seconds,
                    zoom,
                    alpha_mul * weight,
                    limits,
                    pool,
                    depth,
                )?;
            }
        }
        Item::Matte { at, dur, items, matte, inverted } => {
            let Some(life) = local.checked_sub(*at).filter(|life| *life < *dur)
            else {
                return Ok(());
            };
            if depth >= MAX_ISOLATION_DEPTH {
                return Err(Error::invalid("matte exceeds the isolated render group depth limit"));
            }
            let mut content = pool.take_sized(frame.width, frame.height)?;
            let mut mask = pool.take_sized(frame.width, frame.height)?;
            content.fill(Rgba([0, 0, 0, 0]));
            mask.fill(Rgba([0, 0, 0, 0]));
            for child in items {
                paint_node(project, fonts, media, compositor, &mut content, child, life, frame_index, _seconds, zoom, 1.0, limits, pool, depth + 1)?;
            }
            // The content frame may live only on the GPU. Sync it back before
            // the CPU mask work, because that island marks the compositor dirty
            // and must not poison this content readback.
            compositor.sync_to_host(&mut content)?;
            paint_node(project, fonts, media, compositor, &mut mask, matte, life, frame_index, _seconds, zoom, 1.0, limits, pool, depth + 1)?;
            compositor.sync_to_host(&mut mask)?;
            let matte = if *inverted { AlphaMatte::Inverted(&mask) } else { AlphaMatte::Direct(&mask) };
            composite_over_in(frame, &content, alpha_mul, BlendMode::Normal, Some(matte), composite_space(project))?;
            // The CPU composite wrote the shared host frame; mark it dirty.
            compositor.mark_host_dirty(frame);
            pool.put(content);
            pool.put(mask);
        }
        Item::Instance { at, dur, component, project_origin, x, y, w, h, fit, opacity, fade_in, fade_out, required, overrides } => {
            let Some(life) = local.checked_sub(*at).filter(|life| *life < *dur)
            else {
                return Ok(());
            };
            let content_frame = match project_origin {
                Some(origin) => match frame_index.checked_sub(*origin) {
                    Some(frame) => frame,
                    None => return Ok(()),
                },
                None => life,
            };
            let alpha = fade(life, *dur, *fade_in, *fade_out) * opacity * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let Some(definition) = find_component(project, component)
            else {
                if *required {
                    return Err(Error::invalid(format!("instance references unknown component `{component}`")));
                }
                return Ok(());
            };
            if depth >= MAX_ISOLATION_DEPTH {
                return Err(Error::invalid(format!("component `{component}` exceeds the isolated render group depth limit")));
            }
            // The component is painted on its own transparent buffer and then
            // placed into the box like an image, so an instance stays a reuse
            // boundary instead of a copy of the definition's pixels.
            let mut buffer = pool.take_sized(frame.width, frame.height)?;
            buffer.fill(Rgba([0, 0, 0, 0]));
            // Overrides are rare: the definition is cloned only when an
            // instance actually rewrites or hides one of its nodes.
            let instantiated;
            let items: &[Node] = if overrides.is_empty() {
                &definition.items
            }
            else {
                instantiated = definition.instantiate(&project.components, overrides)?;
                &instantiated
            };
            for child in items {
                paint_node(
                    project,
                    fonts,
                    media,
                    compositor,
                    &mut buffer,
                    child,
                    content_frame,
                    frame_index,
                    _seconds,
                    zoom,
                    1.0,
                    limits,
                    pool,
                    depth + 1,
                )?;
            }
            let bitmap = Bitmap::new(buffer.width, buffer.height, std::mem::take(&mut buffer.pixels));
            let (bw, bh) = (px(*w, fw as u32), px(*h, fh as u32));
            frame.draw_bitmap(&bitmap, px(x_of(*x), fw as u32) - bw / 2.0, px(y_of(*y), fh as u32) - bh / 2.0, bw, bh, *fit, alpha, 0.0);
            buffer.pixels = bitmap.rgba;
            pool.put(buffer);
        }
        Item::Footnote { at, dur, text, size, x, y, align, color, fade_in, fade_out } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * 0.9;
            if alpha <= 0.001 {
                return Ok(());
            }
            let c = parse_or(Some(color), Rgba([93, 111, 140, 255])).with_alpha(alpha);
            fonts.draw_block(frame, text, px(x_of(*x), fw as u32), px(y_of(*y), fh as u32), *size * s, false, c, *align, Some(0.6 * fw), 1.2);
        }
        Item::Progress { at, dur, track, fill, y } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, 6, 6) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let track = parse_or(track.as_deref(), Rgba([40, 52, 78, 255])).with_alpha(alpha * 0.7);
            let fill = parse_or(fill.as_deref(), Rgba([110, 160, 255, 255])).with_alpha(alpha);
            let bar_y = px(y.unwrap_or(0.965), fh as u32);
            let margin = 0.08 * fw;
            let full = fw - margin * 2.0;
            frame.round_rect(margin, bar_y, full, 4.0 * s, 2.0 * s, track);
            let t = frame_index as f32 / project.duration_frames as f32;
            frame.round_rect(margin, bar_y, full * t, 4.0 * s, 2.0 * s, fill);
        }
        Item::Chart {
            at,
            dur,
            x,
            y,
            w,
            h,
            fade_in,
            fade_out,
            domain,
            bars,
            lines,
            axis,
            grid,
            y_ticks,
            x_labels,
            label_size,
            progress,
            value_labels,
            value_decimals,
        } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let reveal = progress_of(*progress).clamp(0.0, 1.0);
            let box_w = px(*w, fw as u32);
            let box_h = px(*h, fh as u32);
            let box_left = px(x_of(*x), fw as u32) - box_w / 2.0;
            let box_top = px(y_of(*y), fh as u32) - box_h / 2.0;
            let (low, high) = (domain[0].min(domain[1]), domain[0].max(domain[1]));
            // Value to pixel: `low` sits at the box bottom, `high` at the top.
            let value_y = |value: f32| {
                let t = if high > low { (value - low) / (high - low) } else { 0.0 };
                box_top + box_h * (1.0 - t.clamp(0.0, 1.0))
            };
            // The domain zero line, clamped inside the box: bars grow from it
            // in both directions.
            let baseline = value_y(0.0);
            let slots = x_labels
                .len()
                .max(bars.iter().map(|series| series.values.len()).max().unwrap_or(0))
                .max(lines.iter().map(|series| series.points.len()).max().unwrap_or(0))
                .max(1);
            let slot_w = box_w / slots as f32;
            let slot_x = |slot: usize| box_left + slot_w * (slot as f32 + 0.5);
            // Categories reveal left to right: slot i owns the progress window
            // [i/slots, (i+1)/slots], so one sweep drives the whole chart.
            let slot_reveal = |slot: usize| (reveal * slots as f32 - slot as f32).clamp(0.0, 1.0);
            let label_px = label_size * s;
            let label_color = parse_or(axis.as_deref(), Rgba([150, 170, 200, 255])).with_alpha(alpha * 0.9);
            if let Some(color) = grid {
                let c = parse_or(Some(color), Rgba([70, 85, 115, 255])).with_alpha(alpha * 0.5);
                for tick in y_ticks {
                    let ty = value_y(tick.value);
                    frame.line(box_left, ty, box_left + box_w, ty, 1.0 * s, c);
                }
            }
            if let Some(color) = axis {
                let c = parse_or(Some(color), Rgba([150, 170, 200, 255])).with_alpha(alpha * 0.8);
                frame.line(box_left, box_top, box_left, box_top + box_h, 1.5 * s, c);
                frame.line(box_left, baseline, box_left + box_w, baseline, 1.5 * s, c);
            }
            // One slot groups all bar series side by side.
            let group_w = slot_w * 0.72;
            let bar_w = group_w / bars.len().max(1) as f32;
            for (series_index, series) in bars.iter().enumerate() {
                let c = parse_or(Some(&series.color), Rgba([110, 160, 255, 255])).with_alpha(alpha);
                for (slot, value) in series.values.iter().enumerate() {
                    let top = baseline + (value_y(*value) - baseline) * slot_reveal(slot);
                    let left = slot_x(slot) - group_w / 2.0 + series_index as f32 * bar_w;
                    let height = (baseline - top).abs();
                    if height > 0.5 {
                        frame.round_rect(left, top.min(baseline), bar_w * 0.9, height, (bar_w * 0.12).min(6.0 * s), c);
                    }
                    // Values print only once the bar has fully grown, so the
                    // number never floats over a half-drawn column.
                    if *value_labels && slot_reveal(slot) >= 0.999 {
                        let value_px = label_px * 0.8;
                        let formatted = match value_decimals {
                            Some(decimals) => format!("{:.*}", *decimals as usize, value),
                            None => {
                                if (*value - value.round()).abs() < 0.005 {
                                    format!("{:.0}", value)
                                }
                                else {
                                    format!("{value:.1}")
                                }
                            }
                        };
                        let label_y = if *value >= 0.0 { top - 6.0 * s - value_px } else { top + 6.0 * s };
                        fonts.draw_block(
                            frame,
                            &formatted,
                            left + bar_w * 0.45,
                            label_y,
                            value_px,
                            false,
                            label_color,
                            Align::Center,
                            None,
                            1.0,
                        );
                    }
                }
            }
            for series in lines {
                let pixels: Vec<[f32; 2]> = series.points.iter().enumerate().map(|(slot, value)| [slot_x(slot), value_y(*value)]).collect();
                if pixels.len() < 2 {
                    continue;
                }
                let c = parse_or(Some(&series.color), Rgba([232, 184, 109, 255])).with_alpha(alpha);
                let width = series.stroke * s;
                frame.stroke_polyline(&pixels, width, c, reveal, false);
                // The moving tip reads as a pen, same cue as `Item::Path`.
                if reveal > 0.01 && reveal < 0.999 {
                    if let Some(tip) = pixels.get((pixels.len() as f32 * reveal) as usize) {
                        frame.glow(tip[0], tip[1], width * 4.0, c);
                    }
                }
            }
            for tick in y_ticks {
                fonts.draw_block(
                    frame,
                    &tick.label,
                    box_left - 10.0 * s,
                    value_y(tick.value) - label_px * 0.5,
                    label_px,
                    false,
                    label_color,
                    Align::Right,
                    None,
                    1.0,
                );
            }
            for (slot, label) in x_labels.iter().enumerate() {
                fonts.draw_block(
                    frame,
                    label,
                    slot_x(slot),
                    baseline + label_px * 0.35,
                    label_px,
                    false,
                    label_color,
                    Align::Center,
                    None,
                    1.0,
                );
            }
        }
        Item::Callout { at, dur, ax, ay, x, y, text, note, size, color, text_color, panel, elbow, progress, fade_in, fade_out } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let reveal = progress_of(*progress).clamp(0.0, 1.0);
            let leader_color = parse_or(color.as_deref(), Rgba([93, 111, 140, 255]));
            let ink = parse_or(text_color.as_deref(), parse_or(color.as_deref(), Rgba([230, 238, 250, 255])));
            let anchor = [px(x_of(*ax), fw as u32), px(y_of(*ay), fh as u32)];
            let center = [px(x_of(*x), fw as u32), px(y_of(*y), fh as u32)];
            let text_px = size * s;
            let note_px = text_px * 0.8;
            let text_w = fonts.measure(text, text_px, true, false);
            let note_w = note.as_deref().map_or(0.0, |line| fonts.measure(line, note_px, false, false));
            let label_w = text_w.max(note_w);
            let line_h = text_px * 1.35;
            let label_h = if note.is_some() { line_h * 2.0 } else { line_h };
            let box_left = center[0] - label_w / 2.0;
            let box_right = center[0] + label_w / 2.0;
            let box_top = center[1] - label_h / 2.0;
            let box_bottom = center[1] + label_h / 2.0;
            // The leader never enters the label box: it stops on the edge the
            // anchor faces, with an extra gap when the routing bends.
            let leader_points: Vec<[f32; 2]> = if *elbow {
                let gap = 8.0 * s;
                let edge_x = if center[0] >= anchor[0] { box_left - gap } else { box_right + gap };
                vec![anchor, [anchor[0], center[1]], [edge_x, center[1]]]
            }
            else {
                let endpoint = if anchor[1] < box_top {
                    [center[0], box_top]
                }
                else if anchor[1] > box_bottom {
                    [center[0], box_bottom]
                }
                else if anchor[0] < center[0] {
                    [box_left, center[1]]
                }
                else {
                    [box_right, center[1]]
                };
                vec![anchor, endpoint]
            };
            let line_reveal = (reveal / 0.65).clamp(0.0, 1.0);
            frame.stroke_polyline(&leader_points, 2.0 * s, leader_color.with_alpha(alpha), line_reveal, false);
            // The anchor dot marks the exact data point, so it lands first.
            let dot_alpha = alpha * (reveal / 0.25).clamp(0.0, 1.0);
            if dot_alpha > 0.001 {
                frame.glow(anchor[0], anchor[1], 10.0 * s, leader_color.with_alpha(dot_alpha * 0.35));
                let radius = 5.0 * s;
                let dot: Vec<[f32; 2]> = (0..16)
                    .map(|step| {
                        let angle = std::f32::consts::TAU * step as f32 / 16.0;
                        [anchor[0] + angle.cos() * radius, anchor[1] + angle.sin() * radius]
                    })
                    .collect();
                frame.fill_polygon(&dot, leader_color.with_alpha(dot_alpha), false);
            }
            let label_alpha = alpha * ((reveal - 0.45) / 0.3).clamp(0.0, 1.0);
            if label_alpha <= 0.001 {
                return Ok(());
            }
            if let Some(panel_color) = panel {
                let pad_x = 10.0 * s;
                let pad_y = 8.0 * s;
                let fill = parse_or(Some(panel_color), Rgba([13, 21, 38, 255])).with_alpha(label_alpha);
                frame.round_rect(box_left - pad_x, box_top - pad_y, label_w + pad_x * 2.0, label_h + pad_y * 2.0, 8.0 * s, fill);
            }
            let text_top = center[1] - label_h / 2.0;
            let text_alpha = ink.with_alpha(label_alpha);
            fonts.draw_block(frame, text, center[0], text_top, text_px, false, text_alpha, Align::Center, None, 1.35);
            if let Some(note) = note {
                fonts.draw_block(
                    frame,
                    note,
                    center[0],
                    text_top + line_h,
                    note_px,
                    false,
                    ink.with_alpha(label_alpha * 0.8),
                    Align::Center,
                    None,
                    1.0,
                );
            }
        }
    }
    Ok(())
}

/// Opacity of a layer at a given camera zoom: 1 inside the window, easing to 0
/// across `edge` outside it. Windows that overlap cross-fade.
fn layer_weight(zoom: f32, from: f32, to: f32, edge: f32) -> f32 {
    let edge = edge.max(0.0001);
    let fade_in = ((zoom - (from - edge)) / edge).clamp(0.0, 1.0);
    let fade_out = (((to + edge) - zoom) / edge).clamp(0.0, 1.0);
    // Smoothstep on both ends avoids a visible start or stop.
    let ease = |t: f32| t * t * (3.0 - 2.0 * t);
    ease(fade_in) * ease(fade_out)
}

/// Deterministic jitter helper kept for future item kinds.
#[allow(dead_code)]
fn jitter(seed: u32) -> f32 {
    (hash(seed) as f32 / u32::MAX as f32) * 2.0 - 1.0
}
