//! Frame orchestration: compile the scene IR into pixels and push them
//! through the encoder together with the synthesized audio bed.

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use geometry::{Rgba, apply, camera_at, fade, parse, parse_or, smooth_polyline};
use media_audio::{
    AudioPlan, BgmPlan, ClipPlacement, InstrumentRequest, NarrationPlacement, NotePlacement, PatternPlacement, PatternRequest,
    PatternTrackRequest, SfxPlacement, SfxRequest, VoicePlacement, build_audio_range_with, build_audio_with,
};
use media_codec::{DecodeLimits, Encoder, MediaLibrary};
use media_image::{Bitmap, Frame};
use media_motion::Motion;
use media_post::{EffectContext, EffectStack, Vignette};
use media_raster::Paint;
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
    pub fps: u32,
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
    /// GPU failures the compositor recovered from by reopening the device.
    ///
    /// A run that finished after a silent reopen is not a clean run; this is
    /// where that shows up.
    pub recovered: Vec<RecoveredFailure>,
    /// Declared optional resources that were absent; each is documented silence.
    pub optional_missing: Vec<String>,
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
    grade: Option<(media_post::GradeMap, f32)>,
    /// Deterministic develop recipe.
    adjustments: Option<media_post::Adjustments>,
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
                    Some(GradeMapSpec::Identity) => Some((media_post::GradeMap::identity(), mix)),
                    Some(GradeMapSpec::Stops { stops }) => {
                        let mut parsed = Vec::with_capacity(stops.len());
                        for stop in stops {
                            let color = parse(&stop.color).ok_or_else(|| {
                                Error::invalid(format!("grade stop at {} has an unreadable colour `{}`", stop.at, stop.color))
                            })?;
                            parsed.push((stop.at, [color.0[0], color.0[1], color.0[2]]));
                        }
                        Some((media_post::GradeMap::from_stops(&parsed), mix))
                    }
                    Some(GradeMapSpec::Strip { src }) => {
                        let strip = media.image(src, limits).map_err(|error| Error::media(format!("grade strip `{src}`: {error}")))?;
                        Some((media_post::GradeMap::from_strip(&strip.rgba, strip.width, strip.height), mix))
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
/// absolute frame range and the final lines, so burning uses the same text
/// layout as the exported subtitle file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BurnInCue {
    /// Half-open absolute frame range.
    pub range: [u32; 2],
    /// Lines shown while the cue is on screen.
    pub lines: Vec<String>,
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
    #[cfg(feature = "gpu")]
    Gpu(media_gpu::GpuCompositor),
}

impl RunCompositor {
    /// The provenance string reported in [`RenderStats::compositor`].
    fn label(&self) -> String {
        match self {
            Self::Cpu => "cpu".to_string(),
            #[cfg(feature = "gpu")]
            Self::Gpu(compositor) => format!("gpu: {} ({})", compositor.adapter_name(), compositor.backend()),
        }
    }

    /// GPU stage timings accumulated since the last call, as
    /// `[prepare, upload, dispatch, readback]`; all zero on the CPU path.
    fn take_gpu_timings(&mut self) -> [u64; 4] {
        match self {
            #[cfg(feature = "gpu")]
            Self::Gpu(compositor) => {
                let timings = compositor.take_timings();
                [timings.prepare_micros, timings.upload_micros, timings.dispatch_micros, timings.readback_micros]
            }
            Self::Cpu => [0; 4],
        }
    }

    /// A GPU failure the compositor recovered from by reopening the device.
    fn take_recovered(&mut self) -> Vec<RecoveredFailure> {
        match self {
            #[cfg(feature = "gpu")]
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
            #[cfg(feature = "gpu")]
            Self::Gpu(compositor) => compositor.fill(frame, color.0).map_err(gpu_failure)?,
            Self::Cpu => frame.fill(color),
        }
        Ok(())
    }

    /// Vertical gradient through evenly spaced stops, mirroring `Paint::v_gradient`.
    fn v_gradient(&mut self, frame: &mut Frame, stops: &[Rgba]) -> Result<(), Error> {
        match self {
            #[cfg(feature = "gpu")]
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
            #[cfg(feature = "gpu")]
            Self::Gpu(compositor) => compositor.radial(frame, center.0, edge.0).map_err(gpu_failure)?,
            Self::Cpu => frame.radial(center, edge),
        }
        Ok(())
    }

    /// The authored vignette formula, mirroring `Vignette::apply`.
    fn vignette(&mut self, frame: &mut Frame, strength: f32) -> Result<(), Error> {
        match self {
            #[cfg(feature = "gpu")]
            Self::Gpu(compositor) => compositor.vignette(frame, strength).map_err(gpu_failure)?,
            Self::Cpu => Vignette::new(strength).apply(frame),
        }
        Ok(())
    }

    /// Camera resample, mirroring `Paint::resample_from`.
    fn resample(&mut self, dst: &mut Frame, src: &Frame, zoom: f32, focus: [f32; 2], rotate: f32) -> Result<(), Error> {
        match self {
            #[cfg(feature = "gpu")]
            Self::Gpu(compositor) => compositor.resample(dst, src, zoom, focus, rotate).map_err(gpu_failure)?,
            Self::Cpu => dst.resample_from(src, zoom, focus, rotate),
        }
        Ok(())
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
#[cfg(feature = "gpu")]
fn gpu_failure(error: media_gpu::GpuError) -> Error {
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
}

/// Resolves the explicit compositor policy, defaulting to `auto`.
///
/// `cpu` never touches the backend. `gpu` makes a missing adapter a hard
/// error. `auto` prefers GPU and names the CPU fallback in the label — a
/// silent fallback is never acceptable (ADR 0005).
fn resolve_compositor(request: Option<&str>) -> Result<CompositorSetup, Error> {
    let preference = request.unwrap_or("auto").trim().to_ascii_lowercase();
    match preference.as_str() {
        "cpu" => Ok(CompositorSetup { compositor: RunCompositor::Cpu, label: "cpu".to_string() }),
        "gpu" | "auto" => match acquire_gpu() {
            Ok(compositor) => {
                let label = compositor.label();
                Ok(CompositorSetup { compositor, label })
            }
            Err(reason) if preference == "gpu" => Err(Error::unsupported(format!("compositor `gpu` requested but unavailable: {reason}"))),
            Err(reason) => Ok(CompositorSetup { compositor: RunCompositor::Cpu, label: format!("cpu (degraded: {reason})") }),
        },
        other => Err(Error::invalid_input(format!("compositor must be `auto`, `gpu` or `cpu`, got {other:?}"))),
    }
}

/// Acquires the GPU pipeline from a hardware adapter only.
///
/// Software adapters (WARP et al.) are refused by the backend and stay on the
/// CPU path: their D3D12 compute path is best effort and crashes on some
/// hosts, so a silent software fallback is not acceptable.
#[cfg(feature = "gpu")]
fn acquire_gpu() -> Result<RunCompositor, String> {
    media_gpu::GpuCompositor::new().map(RunCompositor::Gpu).map_err(|error| error.message)
}

/// Without the backend compiled in, there is nothing to acquire.
#[cfg(not(feature = "gpu"))]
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
    for (index, line) in cue.lines.iter().enumerate() {
        let width = fonts.measure(line, size, false, false);
        let x = (frame.width as f32 - width) / 2.0;
        let baseline = frame.height as f32 - margin - (count - 1.0 - index as f32) * line_height;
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
    let (w, h, fps) = (project.width, project.height, project.fps);
    let (fonts, font_paths, font_hashes) = resolve_fonts(&project)?;
    let mut fonts = fonts;
    let mut media = MediaLibrary::new();
    // The project layer's decode budget is bounded: a huge or hostile container
    // fails explicitly instead of exhausting memory mid-render.
    let limits = options.limits.unwrap_or_else(DecodeLimits::project_default);
    let range = resolve_range(&project, options)?;
    let (first, last) = (range.start, range.end);
    let scenes = scene_spans(&project, first, last);
    // 暗角唯一正式语义：`media.post::Vignette`（G7 裁决，旧 raster 掩码已删）。
    // 强度完全来自 `project.post`；未声明就是不压暗。效果链与调色同属项目级
    // 观感，一并在这里编译一次。
    let post = PostChain::compile(&project, &mut media, limits)?;
    let plan = lower_audio(&project);
    // Embedded video audio can be the only reason this film has a sound track.
    let has_audio = project.audio.is_some() || !plan.clips.is_empty();
    let optional_missing = preflight(&project, &mut fonts, &mut media, limits, &plan, &|| options.cancelled())?;
    if options.cancelled() {
        return Err(Error::cancelled("render cancelled after resource preflight"));
    }
    let assets = fingerprint_assets(&project, &plan, &optional_missing);
    let audio_started = Instant::now();
    let (audio, loudness, limiter) = mix_project(&project, &plan, &mut media, limits, options)?;
    let audio_level = has_audio.then(|| media_harness::measure_f32(&audio));
    // Only the encoder boundary quantizes and clips. Keeping the mixer in f32
    // means a summed transient reaches the limiter with its actual headroom.
    let audio = media_audio::quantize_pcm16(&audio);
    let audio_micros = audio_started.elapsed().as_micros() as u64;
    if options.cancelled() {
        return Err(Error::cancelled("render cancelled after the audio bed was built"));
    }
    let bitrate = (w * h * fps / 2).clamp(2_000_000, 20_000_000);
    let mut partial = PartialOutput::new(out);
    if let Some(parent) = partial.path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(format!("cannot create output directory {}: {e}", parent.display())))?;
    }
    let mut encoder = Encoder::open_with_audio_codec(&partial.path, w, h, fps, bitrate, plan.sample_rate, has_audio, options.audio_codec)?;
    let backend = encoder.backend().to_string();
    let audio_codec = encoder.audio_codec().to_string();

    let mut frame = Frame::new(w, h);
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
    let mut frame_timings = FrameTimings::default();
    for f in first..last {
        if options.cancelled() {
            return Err(Error::cancelled(format!("render cancelled at frame {f} of {first}..{last}")));
        }
        let paint_started = Instant::now();
        paint_frame(&project, &mut fonts, &mut media, &post, &mut compositor, &mut pool, f, &mut frame, limits, &mut frame_timings)?;
        if let Some(cues) = options.subtitles {
            paint_burned_subtitles(&mut fonts, &mut frame, f, cues);
        }
        frame_micros += paint_started.elapsed().as_micros() as u64;
        let encode_started = Instant::now();
        encoder.write_video(&frame.to_nv12(), f - first, fps)?;
        // Interleave audio with video in one-second blocks.
        if (f + 1 - first) % fps == 0 || f + 1 == last {
            let end_samples = project.time_base().to_samples(f + 1, plan.sample_rate);
            let start_samples = project.time_base().to_samples(first, plan.sample_rate);
            let end_samples = end_samples.min(audio.len() / 2).max(start_samples);
            if end_samples > written_samples + start_samples {
                let chunk = &audio[(written_samples + start_samples) * 2..end_samples * 2];
                encoder.write_audio(chunk, written_samples as u64)?;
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
    let gpu = compositor.take_gpu_timings();
    let recovered = compositor.take_recovered();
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
    Ok(RenderStats {
        frames: total,
        width: w,
        height: h,
        fps,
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
        recovered,
        optional_missing,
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
    media_codec::write_png(out, w, h, &frame_buffer.pixels)?;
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
    let plan = lower_audio(&project);
    preflight(&project, &mut fonts, &mut media, limits, &plan, &|| false)?;
    let (w, h) = (project.width, project.height);
    let ss = supersample(&project);
    let mut pool = FramePool::new((w as f32 * ss).round() as u32, (h as f32 * ss).round() as u32);
    let mut frame_buffer = Frame::new(w, h);
    let post = PostChain::compile(&project, &mut media, limits)?;
    let mut compositor = resolve_compositor(None)?.compositor;
    let mut frame_timings = FrameTimings::default();
    paint_frame(&project, &mut fonts, &mut media, &post, &mut compositor, &mut pool, frame, &mut frame_buffer, limits, &mut frame_timings)?;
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

/// Hashes the inputs of a preview, excluding out-of-range component artwork
/// that cannot contribute assets or text to project-wide preflight.
/// The complete project is validated before any definition is elided. File
/// content and the selected font faces also contribute to the digest.
pub fn preview_dependency_digest(json: &str, range: FrameRange) -> Result<String, Error> {
    let mut project: Project = serde_json::from_str(json).map_err(|error| Error::invalid(format!("project json: {error}")))?;
    resolve_design(&mut project)?;
    validate(&project)?;
    resolve_range(&project, &RenderOptions { range: Some(range), ..Default::default() })?;

    fn collect(nodes: &[Node], pending: &mut Vec<media_scene::NodeId>) {
        for node in nodes {
            match &node.item {
                Item::Instance { component, .. } => pending.push(component.clone()),
                Item::Layer { items, .. } => collect(items, pending),
                _ => {}
            }
        }
    }
    fn is_asset_free(nodes: &[Node]) -> bool {
        nodes.iter().all(|node| match &node.item {
            Item::Shape { .. } | Item::Path { .. } | Item::Glow { .. } => true,
            Item::Layer { items, .. } => is_asset_free(items),
            _ => false,
        })
    }

    let mut pending = Vec::new();
    for scene in &project.scenes {
        if scene.start < range.end && range.start < scene.start + scene.duration {
            collect(&scene.items, &mut pending);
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
        if !visible.contains(&component.id) && is_asset_free(&component.items) {
            component.items.clear();
        }
    }
    let (font_hashes, font_paths) = read_font_sources(&project, |path| fingerprint_file(path).map(|(_, hash)| hash))?;
    // A newly readable optional file must change the key even if it was absent
    // from the previous render report. Fingerprint before decoder preflight.
    let assets = fingerprint_assets(&project, &lower_audio(&project), &[]);
    let bytes = serde_json::to_vec(&(project, font_paths, font_hashes, assets))
        .map_err(|error| Error::invalid(format!("preview dependencies: {error}")))?;
    Ok(fnv1a(&bytes))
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
    } else {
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
            let measured = media_dsp::measure_loudness(floats, channels, plan.sample_rate);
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
            let mut report = media_dsp::LimiterReport { max_reduction_db: 0.0, output_peak_db: 0.0, limited: 0 };
            let mut true_peak = 0.0f32;
            for attempt in 0..MAX_LIMITER_PASSES {
                iterations = attempt + 1;
                floats.clear();
                floats.extend_from_slice(&gained);
                report = media_dsp::limit_interleaved(floats, ceiling_db, 60.0, plan.sample_rate as f32);
                true_peak = media_dsp::true_peak_db(floats, channels);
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
            let after = media_dsp::measure_loudness(floats, channels, plan.sample_rate);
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
        &mut self, stride: std::num::NonZeroUsize, cancel: &dyn Fn() -> bool,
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
pub fn open_audio_audition(
    json: &str,
    selection: &crate::AudioSelection,
    limits: DecodeLimits,
) -> Result<AudioAuditionSession, Error> {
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
    let plan = lower_audio(&project);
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
    } else if dry_range {
        audio = build_audio_range_with(&plan, &mut media, limits, start..end, &|| options.cancelled())?;
        &audio[..]
    } else {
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
    media_codec::wav::write_wav_f32(path, pcm, sample_rate)?;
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
    let strips = mix.tracks.iter().map(|s| Strip {
        name: s.track.clone(),
        gain: s.gain,
        pan: s.pan,
        gain_points: samples(&s.gain_points),
        pan_points: samples(&s.pan_points),
        send: s.send,
        pre_fader: s.pre_fader,
        duck: s.duck.clone(),
    }).collect();
    Some(Console { routes, strips, size: mix.size, tail: mix.tail })
}

/// Lowers the scene's `AudioSpec` into the mixer's neutral track plan.
///
/// The plan carries the project default sample rate; `media.audio` never sees
/// the scene IR, so the audio crate stays free of scene semantics. This is
/// the authoritative lowering: hosts and tests reuse it instead of building
/// plans by hand.
#[must_use]
pub fn lower_audio(project: &Project) -> AudioPlan {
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
    let fade_samples = |frames| {
        project.time_base().to_samples(frames, media_types::SAMPLE_RATE).min(u32::MAX as usize) as u32
    };
    for clip in &mut clips {
        clip.fade_in_frames = fade_samples(clip.fade_in_frames);
        clip.fade_out_frames = fade_samples(clip.fade_out_frames);
    }
    AudioPlan {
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
                            path: s.path.iter().map(|p| media_audio::SoundPosition {
                                at: p.at, pan: p.pan, distance: p.distance,
                            }).collect(),
                            layers: s.layers.as_ref().map(|l| media_audio::StylusLayers {
                                contact: l.contact, rebound: l.rebound, surface: l.surface,
                            }),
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
            .map(|a| a.voice.iter().map(|v| VoicePlacement { song: v.song.clone(), at_frames: v.at, volume: v.volume }).collect())
            .unwrap_or_default(),
        notes: spec
            .map(|a| {
                a.notes
                    .iter()
                    .map(|n| NotePlacement {
                        onset: n.onset,
                        request: InstrumentRequest {
                            expression: n.expression.iter().map(|p| media_audio::ExpressionPoint {
                                at: p.at, note: p.note, pressure: p.pressure,
                            }).collect(),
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
    }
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
            max_zoom = max_zoom.max(camera.zoom_from).max(camera.zoom_to);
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
    if project.fps == 0 || project.fps > 240 {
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
        if let Some(id) = &scene.id {
            if id.trim().is_empty() {
                return Err(Error::invalid(format!("scene {index} id must not be empty")));
            }
            if !scene_ids.insert(id.clone()) {
                return Err(Error::invalid(format!("duplicate scene id `{id}`")));
            }
        }
        if scene.start + scene.duration > project.duration_frames {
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
    for problem in component_cycles(project) {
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
            problems.push(format!(
                "{where_}: crop must stay inside the source with 0 <= x,y and positive w,h, and x+w <= 1, y+h <= 1"
            ));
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
        for (name, track, maximum) in [
            ("crop_x", node.anim.crop_x.as_ref(), 1.0 - crop.w),
            ("crop_y", node.anim.crop_y.as_ref(), 1.0 - crop.h),
        ] {
            if let Some(track) = track {
                for key in &track.keys {
                    if !key.value.is_finite() || key.value < 0.0 || key.value > maximum {
                        problems.push(format!(
                            "{where_}: `{name}` key must be within 0..={maximum} for this crop size, got {}",
                            key.value
                        ));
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
    if let Item::Layer { items, .. } = &node.item {
        for (slot, child) in items.iter().enumerate() {
            check_node(project, &format!("{where_} layer item {slot}"), child, problems, depth + 1);
        }
    }
    if let Item::Instance { component, required, .. } = &node.item {
        if find_component(project, component).is_none() && *required {
            problems.push(format!("{where_}: instance references unknown component `{component}`"));
        }
    }
}

/// The component definition `id` names, if it exists.
fn find_component<'a>(project: &'a Project, id: &media_scene::NodeId) -> Option<&'a Component> {
    project.components.iter().find(|component| &component.id == id)
}

/// Reports component definitions that reference each other in a cycle.
///
/// A cycle cannot be painted, so it must be rejected while the project is still
/// data rather than discovered as a depth failure halfway through a render.
fn component_cycles(project: &Project) -> Vec<String> {
    fn references(node: &Node, out: &mut Vec<media_scene::NodeId>) {
        match &node.item {
            Item::Instance { component, .. } => out.push(component.clone()),
            Item::Layer { items, .. } => {
                for child in items {
                    references(child, out);
                }
            }
            _ => {}
        }
    }
    fn visit(project: &Project, id: &media_scene::NodeId, path: &mut Vec<media_scene::NodeId>, problems: &mut Vec<String>) {
        if path.contains(id) {
            let chain: Vec<String> = path.iter().map(ToString::to_string).chain(std::iter::once(id.to_string())).collect();
            problems.push(format!("component cycle: {}", chain.join(" -> ")));
            return;
        }
        let Some(component) = find_component(project, id)
        else {
            return;
        };
        path.push(id.clone());
        for node in &component.items {
            let mut used = Vec::new();
            references(node, &mut used);
            for next in used {
                visit(project, &next, path, problems);
            }
        }
        path.pop();
    }
    let mut problems = Vec::new();
    let mut seen = Vec::new();
    for component in &project.components {
        if seen.contains(&component.id) {
            problems.push(format!("component id `{}` is declared twice", component.id));
            continue;
        }
        seen.push(component.id.clone());
        visit(project, &component.id, &mut Vec::new(), &mut problems);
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
        Item::Glow { dur, color, .. } => {
            check_dur(where_, *dur, problems);
            check_color(where_, Some(color), problems);
        }
        Item::Layer { dur, items, .. } => {
            check_dur(where_, *dur, problems);
            for (slot, child) in items.iter().enumerate() {
                check_item_colors(&format!("{where_} layer item {slot}"), &child.item, problems);
            }
        }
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
            preflight_item(project, &where_, item, fonts, media, limits, &mut failures, &mut optional_missing, &mut decode_failed, cancelled)?;
        }
    }
    // The narration slot is a contract: it was lowered, so it must exist.
    if let Some(narration) = &plan.narration {
        if cancelled() {
            return Err(Error::cancelled("preflight cancelled before the narration check"));
        }
        match std::fs::read(&narration.wav).ok().and_then(|bytes| media_codec::parse_wav_pcm16(&bytes)) {
            Some(wav) if wav.sample_rate == plan.sample_rate => {}
            Some(wav) => {
                failures.push(format!("narration `{}` is {} Hz but the film is {} Hz", narration.wav, wav.sample_rate, plan.sample_rate))
            }
            None => {
                decode_failed = true;
                failures.push(format!("narration `{}` is missing or not a PCM16 WAV", narration.wav));
            }
        }
    }
    for clip in &plan.clips {
        if cancelled() {
            return Err(Error::cancelled(format!("preflight cancelled before decoding clip `{}`", clip.src)));
        }
        match media.audio_pcm(&clip.src, plan.sample_rate, limits) {
            Ok(_) => {}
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
        Item::Layer { items, .. } => {
            for child in items {
                collect_declared(child, declared);
            }
        }
        _ => {}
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
        Item::Instance { component, required, .. } => match find_component(project, component) {
            Some(definition) => {
                // Every instance points at the same definition, so its content is
                // preflighted once per render instead of once per placement.
                if !definition.items.is_empty() {
                    for (slot, child) in definition.items.iter().enumerate() {
                        preflight_item(
                            project,
                            &format!("{where_} component `{component}` item {slot}"),
                            child,
                            fonts,
                            media,
                            limits,
                            failures,
                            optional_missing,
                            decode_failed,
                            cancelled,
                        )?;
                    }
                }
            }
            None if *required => {
                *decode_failed = true;
                failures.push(format!("{where_} instance references unknown component `{component}`"));
            }
            None => {}
        },
        Item::Layer { items, .. } => {
            for (slot, child) in items.iter().enumerate() {
                preflight_item(
                    project,
                    &format!("{where_} layer item {slot}"),
                    child,
                    fonts,
                    media,
                    limits,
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
        Item::Layer { items, .. } => {
            for child in items {
                out.extend(item_texts(&child.item));
            }
        }
        _ => {}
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
}

impl FramePool {
    fn new(width: u32, height: u32) -> Self {
        Self { width, height, free: Vec::new() }
    }

    fn take(&mut self) -> Frame {
        self.free.pop().unwrap_or_else(|| Frame::new(self.width, self.height))
    }

    fn put(&mut self, frame: Frame) {
        self.free.push(frame);
    }
}

/// How many component instances may nest before the graph is treated as a cycle.
const MAX_INSTANCE_DEPTH: usize = 8;

#[cfg(test)]
mod continuity_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preview_dependencies_track_same_path_bytes_and_optional_arrival() {
        let dir = std::env::temp_dir().join(format!("media-preview-deps-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let font = dir.join("face.ttf");
        let image = dir.join("plate.png");
        std::fs::write(&font, b"face A").unwrap();
        let project = json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 4,
            "fonts": {"regular": font, "bold": font, "mono": font},
            "scenes": [{"start": 0, "duration": 4, "items": [{
                "kind": "image", "at": 0, "dur": 4, "required": false, "src": image,
                "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0
            }]}]
        }).to_string();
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
        let instance = |component: &str| json!({
            "kind": "instance", "at": 0, "dur": 4, "component": component,
            "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0
        });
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
        let keys = |p: &serde_json::Value| ranges.map(|(start, end)| {
            preview_dependency_digest(&p.to_string(), FrameRange { start, end }).unwrap()
        });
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
    fn project_clock_survives_occlusion_and_seeking() {
        let shape = |at: u32, dur: u32, color: &str| json!({
            "kind": "shape", "shape": "rect", "at": at, "dur": dur, "color": color,
            "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5, "fade_in": 0, "fade_out": 0
        });
        let instance = json!({
            "kind": "instance", "id": "subject", "component": "subject-art", "project_origin": 1,
            "at": 0, "dur": 3, "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "fade_in": 0, "fade_out": 0
        });
        let scene = |start: u32, items: Vec<serde_json::Value>| json!({
            "start": start, "duration": 3, "items": items,
            "background": {"kind": "solid", "color": "#000000"}
        });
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
            frames.iter().map(|&frame| {
                paint_frame(project, &mut fonts, &mut media, &post, &mut compositor,
                            &mut pool, frame, &mut out, limits, &mut timings).unwrap();
                out.pixels.clone()
            }).collect::<Vec<_>>()
        };
        let sequential = paint(&project, &[0, 1, 2, 3, 4, 5, 6, 7, 8]);
        let seek = paint(&project, &[6, 3, 5, 6]);
        for (pixels, frame) in seek.iter().zip([6, 3, 5, 6]) {
            assert_eq!(pixels, &sequential[frame], "seek at frame {frame}");
        }
        let center = (32 * 64 + 32) * 4;
        for (frame, rgb) in [(0, [0, 0, 0]), (2, [255, 0, 0]), (3, [255, 255, 255]),
                             (5, [0, 255, 0]), (6, [0, 0, 255])] {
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
    if !node.anim.has_transform() {
        return paint_item(
            project,
            fonts,
            media,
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
    }
    // The transformed composite owns placement. Strip position while painting
    // the isolated item so x/y/follow are not applied once inside the item and
    // again when its buffer is composited at `moved`.
    let local_motion = Motion { x: None, y: None, follow: None, ..motion };
    let mut buffer = pool.take();
    buffer.fill(Rgba([0, 0, 0, 0]));
    paint_item(
        project,
        fonts,
        media,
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
    if let Some(amount) = motion.blur {
        if amount > 0.0 {
            media_post::Effect::apply(
                &media_post::Blur::new(amount),
                &mut buffer,
                &media_post::EffectContext::new(frame_index, project.time_base()),
            );
        }
    }
    let anchor = node.item.anchor().map(|(x, y)| [x, y]).unwrap_or([0.5, 0.5]);
    let position = [
        motion.follow.map(|point| point[0]).or(motion.x).unwrap_or(anchor[0]),
        motion.follow.map(|point| point[1]).or(motion.y).unwrap_or(anchor[1]),
    ];
    frame.composite_transformed(&buffer, motion.scale.unwrap_or(1.0), motion.rotate.unwrap_or(0.0), anchor, position, 1.0);
    pool.put(buffer);
    Ok(())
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
        let mut from = Frame::new(out.width, out.height);
        paint_world(project, fonts, media, compositor, pool, frame_index, &mut from, limits, from_index)?;
        let offset = frame_index - scene.start;
        let mix = apply(transition.ease, ((offset as f32 + 1.0) / transition.frames as f32).clamp(0.0, 1.0));
        let blended = match transition.kind {
            TransitionKind::Crossfade => media_post::crossfade(&from, out, mix),
            TransitionKind::IrisWipe => media_post::iris_wipe(&from, out, mix),
            TransitionKind::SlicesWipe => media_post::slices_wipe(&from, out, mix),
            TransitionKind::Flash => {
                let mut blended = media_post::crossfade(&from, out, mix);
                media_post::flash(&mut blended, 4.0 * mix * (1.0 - mix));
                blended
            }
        };
        *out = blended;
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
        draw_screen_nodes(project, fonts, media, pool, frame_index, out, limits, &overlays)?;
    }
    post.apply(out, frame_index, project);
    if post.scope == PostScope::World {
        draw_screen_nodes(project, fonts, media, pool, frame_index, out, limits, &overlays)?;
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
        let t = if scene.duration > 1 { (local as f32 / (scene.duration - 1) as f32).clamp(0.0, 1.0) } else { 1.0 };
        let eased = apply(camera.ease, t);
        let scene_zoom = camera.zoom_from + (camera.zoom_to - camera.zoom_from) * eased;
        let scene_focus = [
            camera.focus_from[0] + (camera.focus_to[0] - camera.focus_from[0]) * eased,
            camera.focus_from[1] + (camera.focus_to[1] - camera.focus_from[1]) * eased,
        ];
        // The shot's focus is expressed in its own frame, so it is carried
        // through the film's zoom before being added to the film's focus.
        focus = [focus[0] + (scene_focus[0] - 0.5) / zoom.max(0.01), focus[1] + (scene_focus[1] - 0.5) / zoom.max(0.01)];
        zoom *= scene_zoom;
        rotate += camera.rotate_to * eased;
    }
    let lens = !project.camera.is_empty() || scene.camera.is_some();
    // A camera move always renders off-screen. An explicit supersample does the
    // same even without a camera, so the extra resolution is downsampled instead
    // of being thrown away.
    let offscreen = lens || supersample(project) > 1.0001;
    let mut scratch = if offscreen { Some(pool.take()) } else { None };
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
        paint_node(project, fonts, media, target, node, local, frame_index, seconds, zoom, 1.0, limits, pool, 0)?;
    }
    if lens {
        let buffer = scratch.as_ref().expect("a camera renders off-screen");
        compositor.resample(out, buffer, zoom, focus, rotate)?;
    }
    else if let Some(buffer) = scratch.as_ref() {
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
                paint_node(project, fonts, media, out, node, local, frame_index, seconds, 1.0, *alpha, limits, pool, 0)?;
            }
        }
    }
    Ok(())
}

fn px(x: f32, w: u32) -> f32 {
    x * w as f32
}

#[allow(clippy::too_many_arguments)]
fn paint_item(
    project: &Project,
    fonts: &mut Fonts,
    media: &mut MediaLibrary,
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
                fonts.draw_rich_block(frame, visible, px(x_of(*x), fw as u32), top, size, *bold, color, *align, limit, lh, *tracking * s, rich_spans)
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
        Item::Shape { at, dur, shape, x, y, w, h, color, opacity, radius, stroke, progress, blend, fade_in, fade_out } => {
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
            let to_pixels = |list: &[[f32; 2]]| -> Vec<[f32; 2]> { list.iter().map(|p| [p[0] * fw, p[1] * fh]).collect() };
            // A position override moves the whole path so its authored centroid
            // lands on the track, which is what makes `follow` behave on a path
            // the way it behaves on every other item.
            let mut moved = points.clone();
            if let Some((cx, cy)) = item.anchor() {
                let dx = mx.unwrap_or(cx) - cx;
                let dy = my.unwrap_or(cy) - cy;
                if dx != 0.0 || dy != 0.0 {
                    for point in &mut moved {
                        point[0] += dx;
                        point[1] += dy;
                    }
                }
            }
            let mut shape = if *smooth { smooth_polyline(&moved, *closed, 12) } else { moved };
            if *closed && !*smooth && !shape.is_empty() {
                shape.push(shape[0]);
            }
            // Per-item transform: scale, then rotate, around the centroid.
            if (*scale - 1.0).abs() > 0.001 || rotate.abs() > 0.001 {
                let mut px_points = to_pixels(&shape);
                let count = px_points.len().max(1) as f32;
                let cx = px_points.iter().map(|p| p[0]).sum::<f32>() / count;
                let cy = px_points.iter().map(|p| p[1]).sum::<f32>() / count;
                let (sin, cos) = rotate.to_radians().sin_cos();
                for point in &mut px_points {
                    let dx = (point[0] - cx) * scale;
                    let dy = (point[1] - cy) * scale;
                    point[0] = cx + dx * cos - dy * sin;
                    point[1] = cy + dx * sin + dy * cos;
                }
                shape = px_points.iter().map(|p| [p[0] / fw, p[1] / fh]).collect();
            }
            let pixels = to_pixels(&shape);
            let additive = *blend == Blend::Add;
            if let Some(fill_color) = fill {
                let c = parse_or(Some(fill_color), Rgba([20, 40, 90, 255])).with_alpha(alpha);
                frame.fill_polygon(&pixels, c, additive);
            }
            if let Some(width) = stroke {
                let c = parse_or(Some(color), Rgba([110, 160, 255, 255])).with_alpha(alpha);
                frame.stroke_polyline(&pixels, width * s, c, progress_of(*progress).clamp(0.0, 1.0), additive);
                // A moving tip reads as a pen rather than a static outline.
                let drawn = progress_of(*progress).clamp(0.0, 1.0);
                if drawn > 0.01 && drawn < 0.999 {
                    if let Some(tip) = pixels.get((pixels.len() as f32 * drawn) as usize) {
                        frame.glow(tip[0], tip[1], width * 4.0 * s, c);
                    }
                }
            }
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
        Item::Instance { at, dur, component, project_origin, x, y, w, h, fit, opacity, fade_in, fade_out, required } => {
            let Some(life) = local.checked_sub(*at).filter(|life| *life < *dur) else {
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
            if depth >= MAX_INSTANCE_DEPTH {
                return Err(Error::invalid(format!(
                    "component `{component}` nests deeper than {MAX_INSTANCE_DEPTH} levels; check for a cycle"
                )));
            }
            let Some(definition) = find_component(project, component)
            else {
                if *required {
                    return Err(Error::invalid(format!("instance references unknown component `{component}`")));
                }
                return Ok(());
            };
            // The component is painted on its own transparent buffer and then
            // placed into the box like an image, so an instance stays a reuse
            // boundary instead of a copy of the definition's pixels.
            let mut buffer = pool.take();
            buffer.fill(Rgba([0, 0, 0, 0]));
            for child in &definition.items {
                paint_node(project, fonts, media, &mut buffer, child, content_frame, frame_index, _seconds, zoom, 1.0, limits, pool, depth + 1)?;
            }
            let bitmap = Bitmap::new(buffer.width, buffer.height, buffer.pixels.clone());
            pool.put(buffer);
            let (bw, bh) = (px(*w, fw as u32), px(*h, fh as u32));
            frame.draw_bitmap(&bitmap, px(x_of(*x), fw as u32) - bw / 2.0, px(y_of(*y), fh as u32) - bh / 2.0, bw, bh, *fit, alpha, 0.0);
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
