//! Frame orchestration: compile the scene IR into pixels and push them
//! through the encoder together with the synthesized audio bed.

use std::path::{Path, PathBuf};

use geometry::{Rgba, apply, camera_at, fade, parse, parse_or, smooth_polyline};
use media_audio::{
    AudioPlan, BgmPlan, ClipPlacement, InstrumentRequest, NarrationPlacement, NotePlacement, PatternPlacement, PatternRequest,
    PatternTrackRequest, SfxPlacement, SfxRequest, VoicePlacement, build_audio_with,
};
use media_codec::{DecodeLimits, Encoder, MediaLibrary};
use media_image::{Bitmap, Frame};
use media_motion::Motion;
use media_post::Vignette;
use media_raster::Paint;
use media_scene::{Align, Background, Blend, Component, Item, Node, Project, ShapeKind, Space, resolve_design};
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
    /// Declared optional resources that were absent; each is documented silence.
    pub optional_missing: Vec<String>,
}

/// Report of one loudness normalization pass.
#[derive(serde::Serialize, Debug, Clone, Copy)]
pub struct LoudnessStats {
    /// Requested integrated loudness in LUFS.
    pub target_lufs: f32,
    /// Loudness measured before any gain.
    pub measured_lufs: f32,
    /// Loudness measured after the gain was applied.
    pub achieved_lufs: f32,
    /// Gain that was applied, in dB.
    pub gain_db: f32,
}

/// Report of one limiter pass, in the render's own serializable shape.
#[derive(serde::Serialize, Debug, Clone, Copy)]
pub struct LimiterStats {
    /// Deepest gain reduction applied, in dB (negative or zero).
    pub max_reduction_db: f32,
    /// Peak of the limited output, in dBFS.
    pub output_peak_db: f32,
    /// Samples that pulled the gain down.
    pub limited: usize,
}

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
    /// clamped to +/-24 dB and applied before any limiter, so the report names
    /// the measured value, the gain and what the file actually achieved.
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
                if stops.is_empty() {
                    self.fill(frame, Rgba([8, 10, 20, 255]))
                }
                else {
                    self.v_gradient(frame, &stops)
                }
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
#[cfg(feature = "gpu")]
fn gpu_failure(error: media_gpu::GpuError) -> Error {
    Error::encode(error.to_string())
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
            Err(reason) if preference == "gpu" => {
                Err(Error::unsupported(format!("compositor `gpu` requested but unavailable: {reason}")))
            }
            Err(reason) => Ok(CompositorSetup {
                compositor: RunCompositor::Cpu,
                label: format!("cpu (degraded: {reason})"),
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
        // The encoder picks its container from the extension, so the partial
        // file keeps `.mp4` and only gains a distinguishing suffix.
        let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "out.mp4".to_string());
        let stem = name.strip_suffix(".mp4").unwrap_or(name.as_str());
        let path = out.with_file_name(format!("{stem}.{}.partial.mp4", std::process::id()));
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
    let (bytes, used) = match &project.fonts {
        Some(spec) => {
            let mut bytes = Vec::with_capacity(3);
            let mut used = Vec::with_capacity(3);
            for (role, path) in spec.faces() {
                let data = std::fs::read(path).map_err(|e| Error::io(format!("project font `{role}` at {path} cannot be read: {e}")))?;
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
                    if let Ok(data) = std::fs::read(path) {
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
    };
    let fonts = Fonts::from_bytes(&bytes[0], &bytes[1], &bytes[2])?;
    let hashes = bytes.iter().map(|data| fnv1a(data)).collect();
    Ok((fonts, used, hashes))
}

fn fnv1a(bytes: &[u8]) -> String {
    media_types::digest(bytes)
}

/// Names the encoder that actually wrote the file.
///
/// The portable MJPEG/PCM backend runs wherever no system H.264 encoder is
/// available, so a fixed `media-foundation` label would make a portable
/// delivery look like a Media Foundation one.
fn backend_label(has_audio: bool, audio_codec: &str) -> String {
    let container = if media_codec::Capabilities::of_current_platform().h264_encode { "media-foundation+h264" } else { "portable+mjpeg" };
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
    // 强度完全来自 `project.post`；未声明就是不压暗。
    let vignette = project.post.vignette.map(Vignette::new);
    let has_audio = project.audio.is_some();
    let plan = lower_audio(&project);
    let optional_missing = preflight(&project, &mut fonts, &mut media, limits, &plan, &|| options.cancelled())?;
    if options.cancelled() {
        return Err(Error::cancelled("render cancelled after resource preflight"));
    }
    let assets = fingerprint_assets(&project, &plan, &optional_missing);
    let audio = build_audio_with(&plan, &mut media, limits, &|| options.cancelled())?;
    // Loudness normalization runs first, then the limiter: gaining toward a
    // target can push peaks up, and the ceiling must be the last word.
    let mut loudness = None;
    let mut limiter = None;
    let mut audio = audio;
    if let Some(target) = options.loudness_target_lufs {
        let mut floats: Vec<f32> = audio.iter().map(|sample| *sample as f32 / i16::MAX as f32).collect();
        let measured = media_dsp::measure_loudness(&floats, 2, plan.sample_rate);
        let gain_db = (target - measured.integrated_lufs).clamp(-24.0, 24.0);
        let gain = 10f32.powf(gain_db / 20.0);
        for sample in &mut floats {
            *sample = (*sample * gain).clamp(-1.0, 1.0);
        }
        let achieved = media_dsp::measure_loudness(&floats, 2, plan.sample_rate);
        for (index, value) in floats.iter().enumerate() {
            audio[index] = (value * i16::MAX as f32).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        }
        loudness = Some(LoudnessStats {
            target_lufs: target,
            measured_lufs: measured.integrated_lufs,
            achieved_lufs: achieved.integrated_lufs,
            gain_db,
        });
    }
    if let Some(ceiling) = options.limiter_ceiling_db {
        let mut floats: Vec<f32> = audio.iter().map(|sample| *sample as f32 / i16::MAX as f32).collect();
        let report = media_dsp::limit_interleaved(&mut floats, ceiling, 60.0, plan.sample_rate as f32);
        for (index, value) in floats.iter().enumerate() {
            audio[index] = (value * i16::MAX as f32).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        }
        limiter =
            Some(LimiterStats { max_reduction_db: report.max_reduction_db, output_peak_db: report.output_peak_db, limited: report.limited });
    }
    let audio_level = has_audio.then(|| media_harness::measure_pcm16(&audio));
    if options.cancelled() {
        return Err(Error::cancelled("render cancelled after the audio bed was built"));
    }
    let bitrate = (w * h * fps / 2).clamp(2_000_000, 20_000_000);
    let mut partial = PartialOutput::new(out);
    if let Some(parent) = partial.path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(format!("cannot create output directory {}: {e}", parent.display())))?;
    }
    let mut encoder = Encoder::open_with_audio_codec(&partial.path, w, h, fps, bitrate, plan.sample_rate, has_audio, options.audio_codec)?;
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
    for f in first..last {
        if options.cancelled() {
            return Err(Error::cancelled(format!("render cancelled at frame {f} of {first}..{last}")));
        }
        paint_frame(&project, &mut fonts, &mut media, vignette.as_ref(), &mut compositor, &mut pool, f, &mut frame, limits)?;
        if let Some(cues) = options.subtitles {
            paint_burned_subtitles(&mut fonts, &mut frame, f, cues);
        }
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
        progress(f + 1 - first, total);
    }
    encoder.finish()?;
    partial.publish(out)?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(RenderStats {
        frames: total,
        width: w,
        height: h,
        fps,
        seconds,
        out: out.display().to_string(),
        bytes,
        backend: backend_label(has_audio, &audio_codec),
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
                Ok(stats)
            }
            Err(error) => {
                match error.code() {
                    "invalid_scene" | "invalid_input" => {
                        tracer.record(EventKind::ValidationFailed { subject: "render".to_string(), message: error.message.clone() })
                    }
                    "cancelled" => tracer.record(EventKind::Cancelled { frame: cancelled_frame(&error.message) }),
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
    let vignette = project.post.vignette.map(Vignette::new);
    let mut compositor = resolve_compositor(None)?.compositor;
    paint_frame(&project, &mut fonts, &mut media, vignette.as_ref(), &mut compositor, &mut pool, frame, &mut frame_buffer, limits)?;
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

/// Lowers the scene's `AudioSpec` into the mixer's neutral track plan.
///
/// The plan carries the project default sample rate; `media.audio` never sees
/// the scene IR, so the audio crate stays free of scene semantics. This is
/// the authoritative lowering: hosts and tests reuse it instead of building
/// plans by hand.
#[must_use]
pub fn lower_audio(project: &Project) -> AudioPlan {
    let spec = project.audio.as_ref();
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
                        request: SfxRequest {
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
                        request: InstrumentRequest {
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
        clips: spec
            .map(|a| {
                a.clips
                    .iter()
                    .map(|c| ClipPlacement {
                        src: c.src.clone(),
                        at_frames: c.at,
                        duration_frames: c.dur,
                        offset_frames: c.offset_frames,
                        volume: c.volume,
                        fade_in_frames: 0,
                        fade_out_frames: 0,
                        // Imported audio is a required input unless declared optional.
                        required: c.required,
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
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
    if let Some(vignette) = project.post.vignette {
        if !vignette.is_finite() || !(0.0..=1.0).contains(&vignette) {
            return Err(Error::invalid(format!("post.vignette must be within 0..=1, got {vignette}")));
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
        check_background(index, &scene.background, &mut problems);
        for (slot, node) in scene.items.iter().enumerate() {
            let where_ = format!("scene {index} item {slot}");
            check_node(project, &where_, node, &mut problems);
        }
    }
    for (index, component) in project.components.iter().enumerate() {
        let where_ = format!("component {index} `{}`", component.id);
        for (slot, node) in component.items.iter().enumerate() {
            check_node(project, &format!("{where_} item {slot}"), node, &mut problems);
        }
    }
    for problem in component_cycles(project) {
        problems.push(problem);
    }
    if problems.is_empty() { Ok(()) } else { Err(Error::invalid(format!("scene contract: {}", problems.join("; ")))) }
}

/// Validates one node: its identity, its motion contract and its item.
fn check_node(project: &Project, where_: &str, node: &Node, problems: &mut Vec<String>) {
    check_item_colors(where_, &node.item, problems);
    node.anim.validate(where_, problems);
    // Motion properties are part of the node contract, so a property the item
    // cannot express is a located error instead of a silently ignored track.
    let (supports_position, supports_progress) = match &node.item {
        Item::Bands { .. } | Item::Grain { .. } | Item::Layer { .. } => (false, false),
        Item::Path { .. } | Item::Chart { .. } | Item::Callout { .. } => (true, true),
        Item::Shape { shape, .. } => (true, *shape == ShapeKind::Line),
        _ => (true, false),
    };
    if !supports_position && (node.anim.x.is_some() || node.anim.y.is_some()) {
        problems.push(format!("{where_}: this item has no position, so `x`/`y` motion does not apply"));
    }
    if !supports_progress && (node.anim.progress.is_some() || node.anim.follow.is_some()) {
        problems.push(format!("{where_}: this item has no progress, so `progress`/`follow` motion does not apply"));
    }
    if let Item::Layer { items, .. } = &node.item {
        for (slot, child) in items.iter().enumerate() {
            check_node(project, &format!("{where_} layer item {slot}"), child, problems);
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
        Item::Image { dur, .. } | Item::Video { dur, .. } | Item::Instance { dur, .. } => check_dur(where_, *dur, problems),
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
    if let Some(narration) = &plan.narration {
        declared.push(("narration".to_string(), narration.wav.clone()));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for (kind, path) in declared {
        if optional_missing.iter().any(|missing| *missing == path) || !seen.insert(path.clone()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path)
        else {
            continue;
        };
        out.push(AssetFingerprint { kind, path, bytes: bytes.len() as u64, hash: fnv1a(&bytes) });
    }
    out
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
    paint_item(project, fonts, media, frame, &node.item, local, frame_index, seconds, zoom, alpha_mul, limits, &motion, pool, depth)
}

#[allow(clippy::too_many_arguments)]
fn paint_frame(
    project: &Project,
    fonts: &mut Fonts,
    media: &mut MediaLibrary,
    vignette: Option<&Vignette>,
    compositor: &mut RunCompositor,
    pool: &mut FramePool,
    frame_index: u32,
    out: &mut Frame,
    limits: DecodeLimits,
) -> Result<(), Error> {
    out.fill(Rgba([0, 0, 0, 255]));
    // A global curve gives one continuous move for the whole film; a scene
    // camera is a per-block move used when no global curve is declared.
    let global = !project.camera.is_empty();
    let pose = camera_at(&project.camera, frame_index);
    let (global_zoom, global_focus, global_rotate) = (pose.zoom, pose.focus, pose.rotate);
    let scene = project.scenes.iter().find(|s| frame_index >= s.start && frame_index < s.start + s.duration);
    if let Some(scene) = scene {
        let seconds = project.time_base().to_seconds(frame_index) as f32;
        let local = frame_index - scene.start;
        // With a camera the scene renders off-screen, then that buffer is
        // pushed, pulled or panned into the output frame like a real lens.
        let camera = scene.camera.as_ref();
        // A camera move always renders off-screen. An explicit supersample does
        // the same even without a camera, so the extra resolution is downsampled
        // instead of being thrown away.
        let offscreen = global || camera.is_some() || supersample(project) > 1.0001;
        let mut scratch = if offscreen { Some(pool.take()) } else { None };
        let target: &mut Frame = match scratch.as_mut() {
            Some(buffer) => {
                buffer.fill(Rgba([0, 0, 0, 255]));
                buffer
            }
            None => out,
        };
        // The off-screen buffer may be larger than the output so a pushed-in
        // camera still has real pixels to show instead of an upscale.
        compositor.paint_background(target, &scene.background, seconds)?;
        for node in &scene.items {
            // Screen-space nodes are painted after the lens, below.
            if node.space == Space::Screen {
                continue;
            }
            paint_node(project, fonts, media, target, node, local, frame_index, seconds, global_zoom, 1.0, limits, pool, 0)?;
        }
        if global {
            // `zoom` is normalized to the whole world buffer, so the buffer's
            // own scale cancels out: a 1.62 push samples exactly as many source
            // pixels as the output needs.
            let buffer = scratch.as_ref().expect("global camera renders off-screen");
            compositor.resample(out, buffer, global_zoom, global_focus, global_rotate)?;
        }
        else if let Some(camera) = camera {
            let t = if scene.duration > 1 { local as f32 / (scene.duration - 1) as f32 } else { 1.0 };
            let eased = apply(camera.ease, t);
            let zoom = camera.zoom_from + (camera.zoom_to - camera.zoom_from) * eased;
            let focus = [
                camera.focus_from[0] + (camera.focus_to[0] - camera.focus_from[0]) * eased,
                camera.focus_from[1] + (camera.focus_to[1] - camera.focus_from[1]) * eased,
            ];
            let buffer = scratch.as_ref().expect("scene camera renders off-screen");
            compositor.resample(out, buffer, zoom, focus, camera.rotate_to * eased)?;
        }
        else if let Some(buffer) = scratch.as_ref() {
            // Supersampled world without a camera: a straight box downsample.
            compositor.resample(out, buffer, 1.0, [0.5, 0.5], 0.0)?;
        }
        if let Some(buffer) = scratch.take() {
            pool.put(buffer);
        }
    }
    // Corner darkening is an authored look, not a house style: no declaration,
    // no darkening.
    if let Some(vignette) = vignette {
        compositor.vignette(out, vignette.strength)?;
    }
    // Screen-space nodes skip the lens and the look: they are painted straight
    // onto the output frame, on the same scene-local clock as the world nodes,
    // so an annotation keeps its size and position while the camera pushes in.
    if let Some(scene) = scene {
        let seconds = project.time_base().to_seconds(frame_index) as f32;
        let local = frame_index - scene.start;
        for node in &scene.items {
            if node.space == Space::Screen {
                paint_node(project, fonts, media, out, node, local, frame_index, seconds, 1.0, 1.0, limits, pool, 0)?;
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
            stagger,
            rise,
            clip,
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
            let drawn = if *rise > 0.0 {
                // Character-by-character entrance reads as motion, not as a
                // block of text fading in.
                fonts.draw_staggered(frame, visible, px(x_of(*x), fw as u32), top, size, *bold, color, *align, *stagger, *rise * s, life)
            }
            else {
                fonts.draw_block(frame, visible, px(x_of(*x), fw as u32), top, size, *bold, color, *align, limit, lh)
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
        Item::Counter { at, dur, from, to, x, y, size, color, prefix, suffix, decimals, ease, fade_in, fade_out } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let span = (*dur - (*dur).min(*fade_in + *fade_out)).max(1);
            let t = apply(*ease, life as f32 / span as f32);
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
        Item::Image { at, dur, src, x, y, w, h, fit, opacity, radius, fade_in, fade_out, required } => {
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
            frame.draw_bitmap(
                &bitmap,
                px(x_of(*x), fw as u32) - bw / 2.0,
                px(y_of(*y), fh as u32) - bh / 2.0,
                bw,
                bh,
                *fit,
                alpha,
                *radius * s,
            );
        }
        Item::Video { at, dur, src, src_in, x, y, w, h, fit, opacity, radius, fade_in, fade_out, required } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * opacity * alpha_mul;
            if alpha <= 0.001 {
                return Ok(());
            }
            let source_seconds = project.time_base().to_seconds(*src_in + life);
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
            frame.draw_bitmap(
                &bitmap,
                px(x_of(*x), fw as u32) - bw / 2.0,
                px(y_of(*y), fh as u32) - bh / 2.0,
                bw,
                bh,
                *fit,
                alpha,
                *radius * s,
            );
        }
        Item::Shape { at, dur, shape, x, y, w, h, color, radius, stroke, progress, blend, fade_in, fade_out } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
            let alpha = fade(life, *dur, *fade_in, *fade_out) * alpha_mul;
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
            let mut shape = if *smooth { smooth_polyline(points, *closed, 12) } else { points.clone() };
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
        Item::Instance { at, dur, component, x, y, w, h, fit, opacity, fade_in, fade_out, required } => {
            if local < *at || local >= *at + *dur {
                return Ok(());
            }
            let life = local - *at;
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
                paint_node(project, fonts, media, &mut buffer, child, life, frame_index, _seconds, zoom, 1.0, limits, pool, depth + 1)?;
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

#[cfg(test)]
mod tests {
    /// The reported backend names the encoder of this host, not a fixed
    /// Windows path.
    #[test]
    fn the_backend_label_follows_the_host_encoder() {
        let label = super::backend_label(true, "pcm");
        if media_codec::Capabilities::of_current_platform().h264_encode {
            assert_eq!(label, "media-foundation+h264+pcm");
            assert_eq!(super::backend_label(false, ""), "media-foundation+h264");
        }
        else {
            assert_eq!(label, "portable+mjpeg+pcm");
            assert_eq!(super::backend_label(false, ""), "portable+mjpeg");
        }
    }

    /// A cue burned into the picture changes the delivered frames, and the
    /// words come from the same resolved lines the subtitle exporter writes.
    #[cfg(windows)]
    #[test]
    fn a_burned_cue_is_part_of_the_delivered_frames() {
        let project = serde_json::json!({
            "width": 320, "height": 180, "fps": 15, "duration_frames": 15,
            "scenes": [{ "start": 0, "duration": 15,
                "background": { "kind": "solid", "color": "#101820" }, "items": [] }],
            "audio": null
        });
        let dir = std::env::temp_dir().join("opencut-burnin-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("plain.mp4");
        let burned = dir.join("burned.mp4");
        super::render_project(&project.to_string(), &plain, &mut |_, _| {}).expect("plain render");
        let cues = [super::BurnInCue { range: [0, 15], lines: vec!["先看请求".into(), "再看结果".into()] }];
        let options = super::RenderOptions { subtitles: Some(&cues), ..Default::default() };
        super::render_project_with(&project.to_string(), &burned, &options, &mut |_, _| {}).expect("burned render");

        let mut library = media_codec::MediaLibrary::new();
        let limits = media_codec::DecodeLimits::unbounded();
        let plain_frame = library.video_frame(plain.to_str().unwrap(), 0.1, limits).expect("plain frame");
        let burned_frame = library.video_frame(burned.to_str().unwrap(), 0.1, limits).expect("burned frame");
        let band = |frame: &media_image::Bitmap| -> u64 {
            let start = frame.rgba.len() / 5 * 4;
            frame.rgba[start..].chunks_exact(4).map(|px| px[0] as u64 + px[1] as u64 + px[2] as u64).sum()
        };
        assert!(band(&burned_frame) > band(&plain_frame), "the burned cue raises the bottom band");
    }

    /// A push-in must not scale or crop an annotation authored in screen space:
    /// the same words in world space are scaled by the lens. This is the
    /// regression for text that was clipped by a scene camera.
    #[test]
    fn a_push_in_leaves_a_screen_annotation_alone() {
        let film = |space: Option<&str>| {
            let mut item = serde_json::json!({
                "kind": "text", "at": 0, "dur": 15, "fade_in": 0, "fade_out": 0,
                "content": "EDGE", "x": 0.82, "y": 0.5, "size": 20, "color": "#ffffff", "align": "center"
            });
            if let Some(space) = space {
                item["space"] = serde_json::json!(space);
            }
            serde_json::json!({
                "width": 320, "height": 180, "fps": 15, "duration_frames": 15,
                "scenes": [{
                    "start": 0, "duration": 15,
                    "background": { "kind": "solid", "color": "#101820" },
                    "camera": { "zoom_from": 1.0, "zoom_to": 2.0, "focus_from": [0.5, 0.5], "focus_to": [0.5, 0.5] },
                    "items": [item]
                }],
                "audio": null
            })
        };
        // Lit columns `[start, end)` of one painted frame.
        let span = |json: &serde_json::Value, frame_index: u32| -> (u32, u32) {
            let project: media_scene::Project = serde_json::from_value(json.clone()).expect("project");
            let (mut fonts, _, _) = super::resolve_fonts(&project).expect("fonts");
            let mut media = media_codec::MediaLibrary::new();
            let mut pool = super::FramePool::new(320, 180);
            let mut frame = media_image::Frame::new(320, 180);
            super::paint_frame(&project, &mut fonts, &mut media, None, &mut super::RunCompositor::Cpu, &mut pool, frame_index, &mut frame, media_codec::DecodeLimits::unbounded()).expect("frame");
            let mut span = (320, 0);
            for y in 0..180 {
                for x in 0..320 {
                    let at = ((y * 320 + x) * 4) as usize;
                    if frame.pixels[at] > 180 && frame.pixels[at + 1] > 180 && frame.pixels[at + 2] > 180 {
                        span.0 = span.0.min(x);
                        span.1 = span.1.max(x + 1);
                    }
                }
            }
            span
        };
        let screen = film(Some("screen"));
        assert_eq!(span(&screen, 0), span(&screen, 14), "a push-in must not touch a screen annotation");
        let world = film(None);
        let (first, last) = (span(&world, 0), span(&world, 14));
        assert!(last.0 < first.0 || last.1 > first.1, "the lens does scale world text: {first:?} -> {last:?}");
    }

    /// A delivery profile that promises one audio codec must fail rather than
    /// deliver another one.
    #[test]
    fn a_required_audio_codec_is_not_silently_replaced() {
        let project = serde_json::json!({
            "width": 160, "height": 90, "fps": 15, "duration_frames": 15,
            "scenes": [{ "start": 0, "duration": 15,
                "background": { "kind": "solid", "color": "#101820" }, "items": [] }],
            "audio": { "bgm": { "volume": 0.2, "mood": "pad" } }
        });
        let dir = std::env::temp_dir().join("opencut-codec-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("strict.mp4");
        let options = super::RenderOptions { audio_codec: Some("opus"), ..Default::default() };
        let error = super::render_project_with(&project.to_string(), &out, &options, &mut |_, _| {}).expect_err("unknown codec is refused");
        assert!(error.to_string().contains("opus"), "{error}");
        assert!(!out.exists(), "a refused profile publishes nothing");
    }

    /// A requested ceiling limits the delivered bed and the report says what it
    /// did, measured after limiting rather than before.
    #[test]
    fn a_limiter_ceiling_changes_the_delivered_bed_and_is_reported() {
        let project = serde_json::json!({
            "width": 160, "height": 90, "fps": 15, "duration_frames": 15,
            "scenes": [{ "start": 0, "duration": 15,
                "background": { "kind": "solid", "color": "#101820" }, "items": [] }],
            "audio": { "bgm": { "volume": 1.0, "mood": "pad" }, "sfx": [{ "at": 0, "kind": "whoosh", "volume": 1.0 }] }
        });
        let dir = std::env::temp_dir().join("opencut-limiter-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("limited.mp4");
        let options = super::RenderOptions { limiter_ceiling_db: Some(-1.0), ..Default::default() };
        let stats = super::render_project_with(&project.to_string(), &out, &options, &mut |_, _| {}).expect("render");
        let limiter = stats.limiter.expect("a requested limiter reports what it did");
        assert!(limiter.output_peak_db <= -1.0 + 1e-3, "{}", limiter.output_peak_db);
        let level = stats.audio_level.expect("the limited bed is measured");
        assert!(level.peak_db <= -1.0 + 1e-2, "the report describes the limited bed: {}", level.peak_db);
    }

    /// A loudness target moves the bed toward the target and reports both the
    /// measured value and what the delivered samples achieve.
    #[test]
    fn a_loudness_target_normalizes_the_bed_and_reports_both_values() {
        let project = serde_json::json!({
            "width": 160, "height": 90, "fps": 15, "duration_frames": 30,
            "scenes": [{ "start": 0, "duration": 30,
                "background": { "kind": "solid", "color": "#101820" }, "items": [] }],
            "audio": { "bgm": { "volume": 0.15, "mood": "pad" } }
        });
        let dir = std::env::temp_dir().join("opencut-loudness-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("normalized.mp4");
        let options = super::RenderOptions { loudness_target_lufs: Some(-18.0), ..Default::default() };
        let stats = super::render_project_with(&project.to_string(), &out, &options, &mut |_, _| {}).expect("render");
        let loudness = stats.loudness.expect("a requested target reports its numbers");
        assert!((loudness.target_lufs + 18.0).abs() < 0.01);
        assert!(loudness.gain_db > 0.0, "the quiet bed is gained up: {}", loudness.gain_db);
        assert!((loudness.achieved_lufs + 18.0).abs() < 1.5, "{}", loudness.achieved_lufs);
        assert!((loudness.achieved_lufs - loudness.measured_lufs - loudness.gain_db).abs() < 1.0);
    }

    /// Renders a tiny film end to end: rasterize, synthesize audio, encode MP4.
    #[test]
    fn renders_minimal_film() {
        let project = serde_json::json!({
            "width": 320,
            "height": 240,
            "fps": 15,
            "duration_frames": 30,
            "scenes": [{
                "start": 0,
                "duration": 30,
                "background": { "kind": "v-gradient", "colors": ["#05070f", "#0b1226"] },
                "items": [
                    { "kind": "text", "at": 0, "dur": 30, "content": "OpenCut", "size": 48.0,
                      "bold": true, "color": "#e6eefa", "x": 0.5, "y": 0.4, "align": "center",
                      "fade_in": 5, "fade_out": 5 },
                    { "kind": "counter", "at": 0, "dur": 30, "from": 0.0, "to": 1234.0, "x": 0.5,
                      "y": 0.7, "size": 36.0, "color": "#7aa2ff", "decimals": 0, "ease": "out-cubic",
                      "fade_in": 5, "fade_out": 5 },
                    { "kind": "progress", "at": 0, "dur": 30 }
                ]
            }],
            "audio": {
                "bgm": { "volume": 0.2, "mood": "pad" },
                "sfx": [{ "at": 5, "kind": "whoosh", "volume": 0.4 }]
            }
        });
        let out = std::env::temp_dir().join("opencut-smoke.mp4");
        let stats = super::render_project(&project.to_string(), &out, &mut |_, _| {}).expect("render");
        assert_eq!(stats.frames, 30);
        assert!(stats.audio);
        // The report measures the bed that was actually interleaved with the
        // video, so "there is audio" comes with a level a reviewer can check.
        let level = stats.audio_level.expect("a film with audio reports its bed level");
        assert!(level.samples > 0);
        assert!(level.peak_db > -60.0, "bed too quiet: {} dBFS", level.peak_db);
        let meta = std::fs::metadata(&out).expect("output exists");
        assert!(meta.len() > 1_000, "mp4 too small: {}", meta.len());
    }

    /// Semantic color tokens are resolved before validation, so a film may
    /// author `$accent` everywhere and still encode concrete pixels.
    #[test]
    fn renders_design_tokens_as_concrete_colors() {
        let project = serde_json::json!({
            "width": 160, "height": 120, "fps": 10, "duration_frames": 10,
            "design": { "colors": [
                { "role": "ink", "value": "#e6eefa" },
                { "role": "accent", "value": "#7aa2ff", "locked": true }
            ] },
            "scenes": [{
                "start": 0, "duration": 10,
                "background": { "kind": "v-gradient", "colors": ["$ink", "$accent"] },
                "items": [{ "kind": "text", "at": 0, "dur": 10, "content": "tokens", "size": 24.0,
                            "color": "$accent", "x": 0.5, "y": 0.5 }]
            }],
            "audio": null
        });
        let out = std::env::temp_dir().join("media-render-design-tokens.mp4");
        let stats = super::render_project(&project.to_string(), &out, &mut |_, _| {}).expect("render");
        assert_eq!(stats.frames, 10);
        assert!(std::fs::metadata(&out).expect("output exists").len() > 1_000);
    }

    /// A traced run records project shape, fonts, encoder facts and publishing,
    /// and a rejected project becomes an explainable validation finding.
    #[cfg(feature = "trace")]
    #[cfg(windows)]
    #[test]
    fn traced_render_records_stages_and_classifies_failures() {
        use media_harness::{EventKind, FindingCode, analyze};

        let project = serde_json::json!({
            "width": 160, "height": 120, "fps": 10, "duration_frames": 10,
            "scenes": [{
                "start": 0, "duration": 10,
                "background": { "kind": "solid", "color": "#05070f" },
                "items": [{ "kind": "text", "at": 0, "dur": 10, "content": "MV", "size": 24.0,
                            "color": "#ffffff", "x": 0.5, "y": 0.5 }]
            }],
            "audio": null
        });
        let out = std::env::temp_dir().join("media-render-traced.mp4");
        let run = super::render_project_traced(&project.to_string(), &out, &Default::default(), &mut |_, _| {});
        let stats = run.result.expect("render succeeds");
        assert_eq!(stats.frames, 10);

        let has = |predicate: fn(&EventKind) -> bool| run.trace.events.iter().any(|event| predicate(&event.kind));
        assert!(has(|kind| matches!(kind, EventKind::ProjectLoaded { frames: 10, scenes: 1, .. })));
        assert!(has(|kind| matches!(kind, EventKind::FontResolved { .. })));
        assert!(has(|kind| matches!(kind, EventKind::EncodeOpened { frames: 10, .. })));
        assert!(has(|kind| matches!(kind, EventKind::Encoded { frames: 10, .. })));
        assert!(has(|kind| matches!(kind, EventKind::Published { .. })));
        assert!(analyze(&run.trace, &Default::default()).is_empty(), "a clean run has no findings");

        let rejected = super::render_project_traced("{}", &out, &Default::default(), &mut |_, _| {});
        assert!(rejected.result.is_err());
        let findings = analyze(&rejected.trace, &Default::default());
        assert!(
            findings.iter().any(|finding| finding.code == FindingCode::ValidationFailure),
            "rejected project must be explained: {findings:?}"
        );
    }

    /// A film-wide camera curve with zoom-gated layers and a soft light: the
    /// one-take path must compile, render and move the frame without cutting.
    #[test]
    fn renders_one_take_camera() {
        let project = serde_json::json!({
            "width": 320, "height": 240, "fps": 15, "duration_frames": 30,
            "scenes": [{
                "start": 0, "duration": 30,
                "background": { "kind": "solid", "color": "#05070f" },
                "items": [{
                    "kind": "layer", "at": 0, "dur": 30, "zoom_from": 0.9, "zoom_to": 2.0,
                    "items": [
                        { "kind": "glow", "at": 0, "dur": 30, "x": 0.5, "y": 0.5,
                          "radius": 0.2, "color": "#ffcc88", "intensity": 1.0 },
                        { "kind": "path", "at": 0, "dur": 30,
                          "points": [[0.0, 0.8], [0.5, 0.6], [1.0, 0.8]],
                          "smooth": true, "stroke": 3.0, "color": "#7aa2ff" }
                    ]
                }]
            }],
            "camera": [
                { "at": 0, "zoom": 1.6, "focus": [0.5, 0.5] },
                { "at": 29, "zoom": 1.0, "focus": [0.5, 0.5], "ease": "in-out-quart" }
            ],
            "audio": null
        });
        let out = std::env::temp_dir().join("opencut-one-take.mp4");
        let stats = super::render_project(&project.to_string(), &out, &mut |_, _| {}).expect("render");
        assert_eq!(stats.frames, 30);
        assert!(std::fs::metadata(&out).unwrap().len() > 1_000);
    }

    #[test]
    fn renders_without_audio_track() {
        let project = serde_json::json!({
            "width": 320, "height": 240, "fps": 15, "duration_frames": 15,
            "scenes": [{ "start": 0, "duration": 15,
                "background": { "kind": "solid", "color": "#101828" },
                "items": [] }],
            "audio": null
        });
        let out = std::env::temp_dir().join("opencut-video-only.mp4");
        let stats = super::render_project(&project.to_string(), &out, &mut |_, _| {}).expect("render");
        assert!(!stats.audio);
        assert!(stats.audio_level.is_none(), "a film without audio must not report a level");
        assert!(std::fs::metadata(&out).unwrap().len() > 500);
    }

    /// The OpenCut sound-effect path end to end inside the audio domain: the
    /// scene wire JSON lowers through `lower_audio`, the bed is mixed from
    /// `media.synthesis` renders, and the placed effects are audible, finite
    /// and byte-identical across builds (the seed contract).
    #[test]
    fn sfx_bed_is_audible_deterministic_and_lowers_from_wire_json() {
        let json = serde_json::json!({
            "width": 64, "height": 64, "fps": 30, "duration_frames": 90,
            "scenes": [],
            "audio": { "sfx": [
                { "at": 10, "kind": "whoosh", "volume": 0.8 },
                { "at": 60, "kind": "impact", "volume": 0.6 }
            ] }
        })
        .to_string();
        let project: media_scene::Project = serde_json::from_str(&json).expect("openscut wire json");
        let plan = super::lower_audio(&project);
        assert_eq!(plan.sfx.len(), 2);
        let build = || {
            let mut media = media_codec::MediaLibrary::new();
            media_audio::build_audio(&plan, &mut media, media_codec::DecodeLimits::unbounded()).expect("bed")
        };
        let a = build();
        let b = build();
        assert_eq!(a, b, "the same plan must render the same bed");
        let sr = plan.sample_rate as usize;
        for (at, name) in [(10usize, "whoosh"), (60, "impact")] {
            let start = at * sr / 30;
            let end = (start + sr / 4).min(a.len() / 2);
            let peak = a[start * 2..end * 2].iter().fold(0i16, |m, s| m.max(s.abs()));
            assert!(peak > 200, "{name} region silent: peak {peak}");
        }
        let bad = serde_json::json!({
            "width": 64, "height": 64, "fps": 30, "duration_frames": 10,
            "scenes": [], "audio": { "sfx": [{ "at": 0, "kind": "airhorn" }] }
        })
        .to_string();
        let project = serde_json::from_str::<media_scene::Project>(&bad).expect("wire json parses");
        let plan = super::lower_audio(&project);
        let mut media = media_codec::MediaLibrary::new();
        let error =
            media_audio::build_audio(&plan, &mut media, media_codec::DecodeLimits::unbounded()).expect_err("unknown kind must fail explicitly");
        assert_eq!(error.code(), "invalid_input");
    }

    /// The OpenCut voice path end to end: a song written as scene wire JSON
    /// lowers to a voice placement and is synthesized into the film bed at the
    /// declared frame, without touching any external audio asset.
    #[test]
    fn voice_bed_is_synthesized_from_wire_json() {
        let json = serde_json::json!({
            "width": 64, "height": 64, "fps": 30, "duration_frames": 90,
            "scenes": [],
            "audio": {
                "sfx": [{ "at": 0, "preset": "impact-snap", "volume": 0.5 }],
                "voice": [{
                    "at": 15,
                    "volume": 0.9,
                    "song": {
                        "tempo_bpm": 120,
                        "vibrato": { "rate_hz": 5.0, "depth": 0.02, "delay_s": 0.1 },
                        "breath": 0.1,
                        "seed": 3,
                        "syllables": [
                            { "onset": "r", "vowel": "a", "pitch": 392.0, "beats": 1.0 },
                            { "vowel": "o", "pitch": 523.25, "beats": 1.0 }
                        ]
                    }
                }]
            }
        })
        .to_string();
        let project: media_scene::Project = serde_json::from_str(&json).expect("wire json");
        let plan = super::lower_audio(&project);
        assert_eq!(plan.voice.len(), 1, "the song must lower to a voice placement");
        assert_eq!(plan.voice[0].at_frames, 15);
        assert!((plan.voice[0].song.tempo_bpm - 120.0).abs() < 1e-6, "tempoBpm must survive the wire");
        let mut media = media_codec::MediaLibrary::new();
        let bed = media_audio::build_audio(&plan, &mut media, media_codec::DecodeLimits::unbounded()).expect("bed");
        let start = 15 * plan.sample_rate as usize / 30;
        let end = (start + plan.sample_rate as usize / 2).min(bed.len() / 2);
        let peak = bed[start * 2..end * 2].iter().fold(0i16, |m, s| m.max(s.abs()));
        assert!(peak > 200, "voice region silent: peak {peak}");
    }

    /// Drums and instruments are authored in the film audio bed: a groove and
    /// a bass note lower to the mixer and are audible at the declared frames.
    #[test]
    fn instrument_notes_and_grooves_lower_from_wire_json() {
        let json = serde_json::json!({
            "width": 64, "height": 64, "fps": 30, "duration_frames": 90,
            "scenes": [],
            "audio": {
                "patterns": [{ "at": 0, "preset": "four-on-floor", "bars": 1, "volume": 0.9 }],
                "notes": [
                    { "at": 15, "instrument": "bass", "note": 36, "duration": 0.5, "velocity": 0.8 },
                    { "at": 30, "instrument": "kick", "velocity": 0.9 }
                ]
            }
        })
        .to_string();
        let project: media_scene::Project = serde_json::from_str(&json).expect("wire json");
        let plan = super::lower_audio(&project);
        assert_eq!(plan.patterns.len(), 1);
        assert_eq!(plan.notes.len(), 2);
        assert_eq!(plan.patterns[0].at_frames, 0);
        let mut media = media_codec::MediaLibrary::new();
        let bed = media_audio::build_audio(&plan, &mut media, media_codec::DecodeLimits::unbounded()).expect("bed");
        let peak = bed.iter().fold(0i16, |a, s| a.max(s.abs()));
        assert!(peak > 500, "drums and bass must be audible: {peak}");
        // 未知乐器必须显式报错，不能静默丢弃。
        let bad = serde_json::json!({
            "width": 64, "height": 64, "fps": 30, "duration_frames": 10,
            "scenes": [], "audio": { "notes": [{ "at": 0, "instrument": "theremin" }] }
        })
        .to_string();
        let project = serde_json::from_str::<media_scene::Project>(&bad).expect("wire json");
        let plan = super::lower_audio(&project);
        let mut media = media_codec::MediaLibrary::new();
        let error =
            media_audio::build_audio(&plan, &mut media, media_codec::DecodeLimits::unbounded()).expect_err("unknown instrument must fail");
        assert_eq!(error.code(), "invalid_input");
    }

    /// Writes a PNG with our own encoder, imports it back through WIC and
    /// checks that the pixels survive the round trip.
    #[cfg(windows)]
    #[test]
    fn imports_image_roundtrip() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fixture.png");
        let (width, height) = (64u32, 48u32);
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[(x * 4) as u8, (y * 5) as u8, 0x40, 0xFF]);
            }
        }
        media_codec::write_png(&path, width, height, &pixels).expect("write png");

        let mut media = media_codec::MediaLibrary::new();
        let bitmap = media.image(path.to_str().unwrap(), media_codec::DecodeLimits::unbounded()).expect("decode png");
        assert_eq!((bitmap.width, bitmap.height), (width, height));
        // Row 1, column 3 should come back as encoded (allow 1 bit of slack).
        let i = (width + 3) as usize * 4;
        assert!((i32::from(bitmap.rgba[i]) - 12).abs() <= 2, "red {}", bitmap.rgba[i]);
        assert!((i32::from(bitmap.rgba[i + 1]) - 5).abs() <= 2, "green {}", bitmap.rgba[i + 1]);
        assert!((i32::from(bitmap.rgba[i + 2]) - 0x40).abs() <= 2, "blue {}", bitmap.rgba[i + 2]);
    }

    /// Renders a clip with this pipeline, imports it as media, and mixes an
    /// audio file generated by our own WAV writer.
    #[cfg(windows)]
    #[test]
    fn imports_video_and_audio() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Produce a source clip with OpenCut itself.
        let source = dir.join("source.mp4");
        let clip = serde_json::json!({
            "width": 160, "height": 120, "fps": 15, "duration_frames": 15,
            "scenes": [{ "start": 0, "duration": 15,
                "background": { "kind": "solid", "color": "#c02030" }, "items": [] }],
            "audio": null
        });
        super::render_project(&clip.to_string(), &source, &mut |_, _| {}).expect("source clip");

        // 1b. Decode the clip back and check the pixels, so a silent import
        // failure cannot pass as a green test.
        let mut library = media_codec::MediaLibrary::new();
        let frame = library.video_frame(source.to_str().unwrap(), 0.1, media_codec::DecodeLimits::unbounded()).expect("decode video frame");
        assert_eq!((frame.width, frame.height), (160, 120));
        // 取中心像素：暗角（post::Vignette）只压边缘角，中心保留源色，
        // 断言验证的是视频回环而不是暗角强度。
        let center = (80 * 160 + 60) * 4;
        assert!(frame.rgba[center] > 120 && frame.rgba[center + 1] < 100, "expected the red source, got {:?}", &frame.rgba[center..center + 4]);

        // 2. Write a short PCM16 WAV with our own writer.
        let wav = dir.join("tone.wav");
        let mut samples = Vec::new();
        for i in 0..media_types::SAMPLE_RATE as usize / 2 {
            let t = i as f64 / media_types::SAMPLE_RATE as f64;
            let value = ((t * 440.0 * std::f64::consts::TAU).sin() * 0.4 * i16::MAX as f64) as i16;
            samples.push(value);
            samples.push(value);
        }
        media_codec::write_wav(wav.to_str().unwrap(), &samples, media_types::SAMPLE_RATE).expect("wav");

        // 3. Import both in a film.
        let film = serde_json::json!({
            "width": 320, "height": 240, "fps": 15, "duration_frames": 30,
            "scenes": [{ "start": 0, "duration": 30,
                "background": { "kind": "solid", "color": "#05070f" },
                "items": [
                    { "kind": "video", "at": 0, "dur": 30, "src": source.to_str().unwrap(),
                      "x": 0.5, "y": 0.5, "w": 0.6, "h": 0.6, "fit": "contain" },
                    { "kind": "image", "at": 0, "dur": 30, "src": dir.join("fixture.png").to_str().unwrap(),
                      "x": 0.82, "y": 0.18, "w": 0.14, "h": 0.14, "fit": "cover", "radius": 12.0 }
                ]
            }],
            "audio": { "clips": [{ "src": wav.to_str().unwrap(), "at": 0, "volume": 0.8 }] }
        });
        let out = dir.join("imported.mp4");
        let stats = super::render_project(&film.to_string(), &out, &mut |_, _| {}).expect("render imports");
        assert_eq!(stats.frames, 30);
        assert!(stats.audio);
        // Every external file is fingerprinted from its bytes, so the artifact
        // stays traceable after the sources change on disk.
        let kinds: Vec<&str> = stats.assets.iter().map(|asset| asset.kind.as_str()).collect();
        assert!(kinds.contains(&"image") && kinds.contains(&"video") && kinds.contains(&"audio"), "kinds: {kinds:?}");
        for asset in &stats.assets {
            let bytes = std::fs::read(&asset.path).expect("fingerprinted file exists");
            assert_eq!(asset.bytes, bytes.len() as u64, "{}", asset.path);
            assert_eq!(asset.hash, super::fnv1a(&bytes), "hash must match the bytes on disk: {}", asset.path);
        }
        assert!(std::fs::metadata(&out).unwrap().len() > 2_000);
    }

    /// A declared required image that cannot decode stops the render before any
    /// frame is encoded: a missing picture must never pass as a finished film.
    #[test]
    fn missing_required_image_fails_without_publishing() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        let absent = dir.join("definitely-absent-import.png");
        let out = dir.join("required-image.mp4");
        let _ = std::fs::remove_file(&out);
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 15,
            "scenes": [{ "start": 0, "duration": 15,
                "background": { "kind": "solid", "color": "#05070f" },
                "items": [{ "kind": "image", "at": 0, "dur": 15, "src": absent.to_str().unwrap(),
                            "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5 }] }],
            "audio": null
        });
        let error = super::render_project(&film.to_string(), &out, &mut |_, _| {}).expect_err("missing image must fail");
        assert_eq!(error.code(), "media", "{error}");
        assert!(error.message.contains("resource preflight failed"), "{error}");
        assert!(!out.exists(), "a failed render must not publish an artifact");
    }

    /// The same absent picture declared optional is documented silence: the
    /// render succeeds and the stats name the slot that stayed empty.
    #[test]
    fn optional_image_stays_silent_and_is_reported() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let absent = dir.join("optional-absent.png");
        let out = dir.join("optional-image.mp4");
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 10,
            "scenes": [{ "start": 0, "duration": 10,
                "background": { "kind": "solid", "color": "#05070f" },
                "items": [{ "kind": "image", "at": 0, "dur": 10, "src": absent.to_str().unwrap(),
                            "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5, "required": false }] }],
            "audio": null
        });
        let stats = super::render_project(&film.to_string(), &out, &mut |_, _| {}).expect("optional slot renders");
        assert_eq!(stats.optional_missing.len(), 1);
        assert!(stats.optional_missing[0].ends_with("optional-absent.png"));
        // An empty optional slot is documented silence, not a loaded input.
        assert!(stats.assets.is_empty(), "absent optional files must not be fingerprinted: {:?}", stats.assets);
        assert!(out.exists());
    }

    /// Cancellation is polled during resource preflight, so a host that gives
    /// up on a large project stops before the audio bed or any frame is built.
    #[test]
    fn preflight_honours_cancellation() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("cancelled-preflight.mp4");
        let _ = std::fs::remove_file(&out);
        let image = dir.join("cancel-fixture.png");
        media_codec::write_png(&image, 8, 8, &vec![0x40u8; 8 * 8 * 4]).expect("write png");
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 10,
            "scenes": [{ "start": 0, "duration": 10,
                "background": { "kind": "solid", "color": "#05070f" },
                "items": [{ "kind": "image", "at": 0, "dur": 10, "src": image.to_str().unwrap(),
                            "x": 0.5, "y": 0.5, "w": 0.5, "h": 0.5 }] }],
            "audio": null
        });
        let cancel = || true;
        let options = super::RenderOptions { cancel: Some(&cancel), ..Default::default() };
        let error = super::render_project_with(&film.to_string(), &out, &options, &mut |_, _| {}).expect_err("cancel must stop the run");
        assert_eq!(error.code(), "cancelled", "{error}");
        assert!(!out.exists(), "a cancelled render must not publish an artifact");
    }

    /// Nested layers are preflight items of their own: a stop request is seen
    /// even when the outer scene and item checks have already passed.
    #[test]
    fn nested_preflight_items_poll_cancellation() {
        let out = std::env::temp_dir().join("opencut-media-tests").join("cancelled-nested.mp4");
        let _ = std::fs::remove_file(&out);
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 10,
            "scenes": [{ "start": 0, "duration": 10,
                "background": { "kind": "solid", "color": "#05070f" },
                "items": [{ "kind": "layer", "at": 0, "dur": 10, "zoom_from": 1.0, "zoom_to": 1.0,
                    "items": [{ "kind": "glow", "at": 0, "dur": 10, "x": 0.5, "y": 0.5,
                                "radius": 0.2, "color": "#ffcc88", "intensity": 1.0 }] }] }],
            "audio": null
        });
        let polls = std::cell::Cell::new(0u32);
        let stop = || {
            polls.set(polls.get() + 1);
            polls.get() >= 4
        };
        let options = super::RenderOptions { cancel: Some(&stop), ..Default::default() };
        let error =
            super::render_project_with(&film.to_string(), &out, &options, &mut |_, _| {}).expect_err("a nested item must observe the stop");
        assert_eq!(error.code(), "cancelled", "{error}");
        assert!(!out.exists(), "a cancelled preflight must not publish an artifact");
    }

    /// Narration is a slot, not a guess: a path that does not decode aborts the
    /// mix instead of producing a film that quietly has no voice.
    #[test]
    fn undecodable_narration_fails() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let broken = dir.join("broken-narration.wav");
        std::fs::write(&broken, b"not a wave file").unwrap();
        let out = dir.join("narration.mp4");
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 10,
            "scenes": [],
            "audio": { "narration": { "wav": broken.to_str().unwrap() } }
        });
        let error = super::render_project(&film.to_string(), &out, &mut |_, _| {}).expect_err("broken narration must fail");
        assert!(error.message.contains("narration"), "{error}");
        assert!(!out.exists());
    }

    /// Colors are a contract: an unparseable value is reported, never replaced
    /// by a default that repaints the film.
    #[test]
    fn invalid_color_is_reported_with_its_location() {
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 10,
            "scenes": [{ "start": 0, "duration": 10,
                "background": { "kind": "solid", "color": "#05070f" },
                "items": [{ "kind": "text", "at": 0, "dur": 10, "content": "hi", "size": 20.0,
                            "color": "tomato", "x": 0.5, "y": 0.5 }] }],
            "audio": null
        });
        let out = std::env::temp_dir().join("opencut-media-tests").join("bad-color.mp4");
        let error = super::render_project(&film.to_string(), &out, &mut |_, _| {}).expect_err("bad color must fail");
        assert_eq!(error.code(), "invalid_scene", "{error}");
        assert!(error.message.contains("scene 0 item 0"), "{error}");
        assert!(error.message.contains("tomato"), "{error}");
    }

    /// Zero fades mean "no fade": the first frame already shows the text at full
    /// opacity instead of the old forced one-frame ramp.
    #[cfg(windows)]
    #[test]
    fn zero_fade_in_is_not_forced_to_one_frame() {
        let render = |fade_in: u32| {
            let film = serde_json::json!({
                "width": 64, "height": 64, "fps": 15, "duration_frames": 6,
                "scenes": [{ "start": 0, "duration": 6,
                    "background": { "kind": "solid", "color": "#000000" },
                    "items": [{ "kind": "text", "at": 0, "dur": 6, "content": "OO", "size": 40.0,
                                "bold": true, "color": "#ffffff", "x": 0.5, "y": 0.4,
                                "fade_in": fade_in, "fade_out": 0 }] }],
                "audio": null
            });
            let out = std::env::temp_dir().join(format!("opencut-fade-{fade_in}.mp4"));
            super::render_project(&film.to_string(), &out, &mut |_, _| {}).expect("render");
            let mut library = media_codec::MediaLibrary::new();
            let frame = library.video_frame(out.to_str().unwrap(), 0.0, media_codec::DecodeLimits::unbounded()).expect("frame");
            frame.rgba.chunks(4).map(|p| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])).max().unwrap_or(0)
        };
        let sharp = render(0);
        let ramped = render(15);
        assert!(sharp > 300, "zero fade must paint the text on frame 0, got {sharp}");
        assert!(ramped < sharp / 3, "a long fade must still start dark: {ramped} vs {sharp}");
    }

    /// A glyph missing from every loaded face is located and rejected before the
    /// encoder opens, instead of rendering as a blank box.
    #[test]
    fn missing_glyph_fails_preflight() {
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 10,
            "scenes": [{ "start": 0, "duration": 10,
                "background": { "kind": "solid", "color": "#000000" },
                "items": [{ "kind": "text", "at": 0, "dur": 10, "content": "\u{10FFFD}", "size": 20.0,
                            "color": "#ffffff", "x": 0.5, "y": 0.5 }] }],
            "audio": null
        });
        let out = std::env::temp_dir().join("opencut-media-tests").join("missing-glyph.mp4");
        let error = super::render_project(&film.to_string(), &out, &mut |_, _| {}).expect_err("missing glyph must fail");
        assert!(error.message.contains("no glyph"), "{error}");
        assert!(!out.exists());
    }

    /// Cancellation stops between frames and leaves the previous good output
    /// untouched; the partial file never appears under the final name.
    #[test]
    fn cancel_keeps_the_previous_output() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("cancel.mp4");
        std::fs::write(&out, b"previous good output").unwrap();
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 60,
            "scenes": [{ "start": 0, "duration": 60,
                "background": { "kind": "solid", "color": "#101828" }, "items": [] }],
            "audio": null
        });
        let seen = std::cell::Cell::new(0u32);
        let stop = || seen.get() >= 15;
        let options = super::RenderOptions { range: None, cancel: Some(&stop), ..Default::default() };
        let error = super::render_project_with(&film.to_string(), &out, &options, &mut |done, _| seen.set(done))
            .expect_err("cancel must surface as an error");
        assert_eq!(error.code(), "cancelled", "{error}");
        assert_eq!(std::fs::read(&out).unwrap(), b"previous good output");
        let residue: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with("cancel.") && name.ends_with(".partial.mp4")
            })
            .collect();
        assert!(residue.is_empty(), "a cancelled run must remove its partial file");
    }

    /// An interval export writes only that range, renumbered from zero.
    #[test]
    fn range_export_writes_only_the_interval() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("range.mp4");
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 60,
            "scenes": [{ "start": 0, "duration": 60,
                "background": { "kind": "solid", "color": "#203040" }, "items": [] }],
            "audio": null
        });
        let options = super::RenderOptions { range: Some(super::FrameRange { start: 15, end: 45 }), cancel: None, ..Default::default() };
        let stats = super::render_project_with(&film.to_string(), &out, &options, &mut |_, _| {}).expect("range");
        assert_eq!(stats.frames, 30);
        assert_eq!(stats.range, [15, 45]);
        // The 30 written frames are 2 s at 15 fps; the 60-frame film would be
        // 4 s, so this pins `seconds` to the interval and not the source length.
        assert!((stats.seconds - 2.0).abs() < 1e-9, "seconds must cover the interval, got {}", stats.seconds);
        assert_eq!(stats.seconds, stats.frames as f64 / stats.fps as f64);
        assert!(out.exists());
    }

    /// Scenes carry stable identities and exact frame spans, so a storyboard or
    /// an interval export can name the block it points at instead of counting
    /// array positions.
    #[test]
    fn scene_spans_name_blocks_and_mark_the_written_interval() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("scene-spans.mp4");
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 60,
            "scenes": [
                { "id": "cold-open", "start": 0, "duration": 20,
                  "background": { "kind": "solid", "color": "#101820" }, "items": [] },
                { "id": "mechanism", "start": 20, "duration": 25,
                  "background": { "kind": "solid", "color": "#203040" }, "items": [] },
                { "start": 45, "duration": 15,
                  "background": { "kind": "solid", "color": "#304050" }, "items": [] }
            ],
            "audio": null
        });
        let options = super::RenderOptions { range: Some(super::FrameRange { start: 20, end: 45 }), cancel: None, ..Default::default() };
        let stats = super::render_project_with(&film.to_string(), &out, &options, &mut |_, _| {}).expect("range render");
        let spans: Vec<(&str, [u32; 2], bool)> = stats.scenes.iter().map(|span| (span.id.as_str(), span.range, span.rendered)).collect();
        assert_eq!(spans, vec![("cold-open", [0, 20], false), ("mechanism", [20, 45], true), ("scene-2", [45, 60], false)]);
    }

    /// A scene id is the stable handle a revision points at: blank or repeated
    /// ids are rejected instead of resolving to the wrong block.
    #[test]
    fn scene_ids_must_be_unique_and_non_empty() {
        let base = |scenes: serde_json::Value| {
            serde_json::json!({
                "width": 64, "height": 64, "fps": 15, "duration_frames": 30,
                "scenes": scenes, "audio": null
            })
            .to_string()
        };
        let duplicate = base(serde_json::json!([
            { "id": "a", "start": 0, "duration": 15, "background": { "kind": "solid", "color": "#101820" }, "items": [] },
            { "id": "a", "start": 15, "duration": 15, "background": { "kind": "solid", "color": "#101820" }, "items": [] }
        ]));
        let out = std::env::temp_dir().join("opencut-media-tests").join("duplicate-scene.mp4");
        let error = super::render_project(&duplicate, &out, &mut |_, _| {}).expect_err("duplicate id must fail");
        assert!(error.message.contains("duplicate scene id"), "{error}");

        let blank = base(serde_json::json!([
            { "id": "  ", "start": 0, "duration": 15, "background": { "kind": "solid", "color": "#101820" }, "items": [] }
        ]));
        let error = super::render_project(&blank, &out, &mut |_, _| {}).expect_err("blank id must fail");
        assert!(error.message.contains("id must not be empty"), "{error}");
    }

    /// Vignette is opt-in: the same film keeps bright corners unless `post`
    /// declares a strength.
    #[cfg(windows)]
    #[test]
    fn vignette_is_opt_in() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let corner = |post: serde_json::Value, name: &str| {
            let film = serde_json::json!({
                "width": 64, "height": 64, "fps": 15, "duration_frames": 4,
                "scenes": [{ "start": 0, "duration": 4,
                    "background": { "kind": "solid", "color": "#ffffff" }, "items": [] }],
                "audio": null,
                "post": post
            });
            let out = dir.join(name);
            super::render_project(&film.to_string(), &out, &mut |_, _| {}).expect("render");
            let mut library = media_codec::MediaLibrary::new();
            let frame = library.video_frame(out.to_str().unwrap(), 0.0, media_codec::DecodeLimits::unbounded()).expect("frame");
            u32::from(frame.rgba[0])
        };
        let plain = corner(serde_json::json!({}), "vignette-off.mp4");
        let dark = corner(serde_json::json!({ "vignette": 0.9 }), "vignette-on.mp4");
        assert!(plain > 200, "an undeclared vignette must leave the corner bright: {plain}");
        assert!(dark < plain, "a declared vignette must darken the corner: {dark} vs {plain}");
    }

    /// The compositor choice is explicit and reported: `cpu` says `cpu`,
    /// an unknown value fails before any pixel is produced, and `gpu` either
    /// names the adapter or fails the run — it never silently becomes CPU.
    #[test]
    fn compositor_choice_is_reported_and_explicit() {
        let dir = std::env::temp_dir().join("opencut-media-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 2,
            "scenes": [{ "start": 0, "duration": 2,
                "background": { "kind": "solid", "color": "#101820" }, "items": [] }],
            "audio": null
        })
        .to_string();
        let options = |name: &'static str| super::RenderOptions { compositor: Some(name), ..Default::default() };
        let stats = super::render_project_with(&film, &dir.join("compositor-cpu.mp4"), &options("cpu"), &mut |_, _| {})
            .expect("cpu render");
        assert_eq!(stats.compositor, "cpu");
        let error = super::render_project_with(&film, &dir.join("compositor-bogus.mp4"), &options("vulkan"), &mut |_, _| {})
            .expect_err("an unknown compositor must fail the run");
        assert!(error.message.contains("compositor must be"), "{error}");
        match super::render_project_with(&film, &dir.join("compositor-gpu.mp4"), &options("gpu"), &mut |_, _| {}) {
            Ok(stats) => assert!(stats.compositor.starts_with("gpu: "), "{}", stats.compositor),
            Err(error) => assert_eq!(error.code(), "unsupported_platform", "{error}"),
        }
    }

    /// The GPU path must reproduce the CPU reference frame: the same scene
    /// painted through `paint_frame` on both backends stays within the
    /// composed per-operator byte contract (±1 each, ±2 through two).
    #[test]
    fn gpu_paints_the_same_frames_as_cpu() {
        let mut compositor = match super::acquire_gpu() {
            Ok(compositor) => compositor,
            Err(_) => return, // no adapter on this host: nothing to compare against
        };
        let json = serde_json::json!({
            "width": 96, "height": 64, "fps": 15, "duration_frames": 2,
            "scenes": [{ "start": 0, "duration": 2,
                "background": { "kind": "radial", "center": "#203050", "edge": "#05070f" }, "items": [] }],
            "audio": null, "post": { "vignette": 0.6 }
        })
        .to_string();
        let mut project: media_scene::Project = serde_json::from_str(&json).unwrap();
        super::resolve_design(&mut project).unwrap();
        super::validate(&project).unwrap();
        let (mut fonts, _, _) = super::resolve_fonts(&project).unwrap();
        let mut media = media_codec::MediaLibrary::new();
        let limits = media_codec::DecodeLimits::project_default();
        let vignette = project.post.vignette.map(media_post::Vignette::new);
        let mut pool = super::FramePool::new(project.width, project.height);
        let mut paint = |compositor: &mut super::RunCompositor, out: &mut media_image::Frame| {
            super::paint_frame(&project, &mut fonts, &mut media, vignette.as_ref(), compositor, &mut pool, 1, out, limits)
                .expect("paint");
        };
        let mut cpu_frame = media_image::Frame::new(project.width, project.height);
        paint(&mut super::RunCompositor::Cpu, &mut cpu_frame);
        let mut gpu_frame = media_image::Frame::new(project.width, project.height);
        paint(&mut compositor, &mut gpu_frame);
        assert_eq!(cpu_frame.pixels.len(), gpu_frame.pixels.len());
        let worst = cpu_frame.pixels.iter().zip(&gpu_frame.pixels).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap_or(0);
        assert!(worst <= 2, "gpu frame deviates from the cpu reference by {worst} byte levels");
    }

    /// Reads back a preview PNG through the same decoder used for imports.
    fn preview_pixels(json: &str, frame: u32, name: &str) -> (u32, u32, Vec<u8>) {
        let dir = std::env::temp_dir().join("opencut-media-tests").join("preview");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join(name);
        let stats = super::preview_frame(json, frame, &out).expect("preview frame");
        let mut library = media_codec::MediaLibrary::new();
        let bitmap = library.image(out.to_str().unwrap(), media_codec::DecodeLimits::unbounded()).expect("decode png");
        assert_eq!((bitmap.width, bitmap.height), (stats.width, stats.height));
        (bitmap.width, bitmap.height, bitmap.rgba.clone())
    }

    /// Brightest column of a frame: the horizontal position of a white shape.
    fn brightest_column(width: u32, height: u32, rgba: &[u8]) -> u32 {
        let mut best = (0u32, 0u32);
        for x in 0..width {
            let mut sum = 0u32;
            for y in 0..height {
                let i = ((y * width + x) as usize) * 4;
                sum += u32::from(rgba[i]) + u32::from(rgba[i + 1]) + u32::from(rgba[i + 2]);
            }
            if sum > best.1 {
                best = (x, sum);
            }
        }
        best.0
    }

    /// A position track moves a node across frames through the preview path.
    #[cfg(windows)]
    #[test]
    fn keyframed_position_moves_a_node() {
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 30,
            "scenes": [{ "start": 0, "duration": 30,
                "background": { "kind": "solid", "color": "#000000" },
                "items": [{
                    "kind": "shape", "shape": "rect", "at": 0, "dur": 30,
                    "x": 0.1, "y": 0.5, "w": 0.06, "h": 0.06, "color": "#ffffff",
                    "fade_in": 0, "fade_out": 0,
                    "id": "mover",
                    "anim": { "x": { "keys": [
                        { "at": 0, "value": 0.1 },
                        { "at": 29, "value": 0.9, "ease": "linear" }
                    ] } }
                }]
            }],
            "audio": null
        });
        let json = film.to_string();
        let (w, h, early) = preview_pixels(&json, 2, "mover-early.png");
        let (_, _, late) = preview_pixels(&json, 27, "mover-late.png");
        let start = brightest_column(w, h, &early);
        let end = brightest_column(w, h, &late);
        assert!(start < 20, "the shape starts left, got column {start}");
        assert!(end > 44, "the shape ends right, got column {end}");
    }

    /// Following a path places the node along the path's length, not at its
    /// declared `x`.
    #[cfg(windows)]
    #[test]
    fn follow_path_drives_position() {
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 30,
            "scenes": [{ "start": 0, "duration": 30,
                "background": { "kind": "solid", "color": "#000000" },
                "items": [{
                    "kind": "shape", "shape": "line", "at": 0, "dur": 30,
                    "x": 0.5, "y": 0.5, "w": 0.08, "h": 0.0, "color": "#ffffff", "stroke": 6.0,
                    "fade_in": 0, "fade_out": 0,
                    "anim": {
                        "progress": { "keys": [
                            { "at": 0, "value": 0.0 },
                            { "at": 29, "value": 1.0, "ease": "linear" }
                        ] },
                        "follow": { "points": [[0.1, 0.5], [0.9, 0.5]] }
                    }
                }]
            }],
            "audio": null
        });
        let json = film.to_string();
        let (w, h, early) = preview_pixels(&json, 1, "follow-early.png");
        let (_, _, late) = preview_pixels(&json, 28, "follow-late.png");
        assert!(brightest_column(w, h, &early) < 20, "follow starts at the path head");
        assert!(brightest_column(w, h, &late) > 44, "follow ends at the path tail");
    }

    /// A radial shape fills its `w` × `h` box: a wide, short `circle` paints out
    /// to `w` horizontally and stops at `h` vertically, so the height is no
    /// longer a silently discarded field.
    #[cfg(windows)]
    #[test]
    fn radial_shape_fills_both_axes() {
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 4,
            "scenes": [{ "start": 0, "duration": 4,
                "background": { "kind": "solid", "color": "#000000" },
                "items": [{
                    "kind": "shape", "shape": "circle", "at": 0, "dur": 4,
                    "x": 0.5, "y": 0.5, "w": 0.8, "h": 0.2, "color": "#ffffff",
                    "fade_in": 0, "fade_out": 0
                }]
            }],
            "audio": null
        });
        let (w, h, rgba) = preview_pixels(&film.to_string(), 1, "shape-ellipse.png");
        let lit = |x: u32, y: u32| u32::from(rgba[((y * w + x) * 4) as usize]);
        assert!(lit(w / 2 + 12, h / 2) > 200, "the horizontal radius reaches `w`");
        assert_eq!(lit(w / 2, h / 2 + 12), 0, "nothing is painted past `h / 2`");
    }

    /// One component definition, two instances: the definition is painted at
    /// each placement instead of being copied into the film data.
    #[cfg(windows)]
    #[test]
    fn component_instances_reuse_one_definition() {
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 10,
            "components": [{
                "id": "dot",
                "items": [{ "kind": "shape", "shape": "rect", "at": 0, "dur": 10,
                            "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "color": "#ffffff",
                            "fade_in": 0, "fade_out": 0 }]
            }],
            "scenes": [{ "start": 0, "duration": 10,
                "background": { "kind": "solid", "color": "#000000" },
                "items": [
                    { "kind": "instance", "at": 0, "dur": 10, "component": "dot",
                      "x": 0.25, "y": 0.5, "w": 0.2, "h": 0.2, "fade_in": 0, "fade_out": 0 },
                    { "kind": "instance", "at": 0, "dur": 10, "component": "dot",
                      "x": 0.75, "y": 0.5, "w": 0.2, "h": 0.2, "fade_in": 0, "fade_out": 0 }
                ]
            }],
            "audio": null
        });
        let (w, h, rgba) = preview_pixels(&film.to_string(), 0, "instances.png");
        let bright = |x: f32| {
            let column = (x * w as f32) as u32;
            let middle = h / 2;
            let i = ((middle * w + column) as usize) * 4;
            u32::from(rgba[i]) + u32::from(rgba[i + 1]) + u32::from(rgba[i + 2])
        };
        assert!(bright(0.25) > 200, "left instance must paint its component");
        assert!(bright(0.75) > 200, "right instance must paint the same definition");
        assert!(bright(0.5) < 40, "the gap between placements stays empty");
    }

    /// A component that reaches itself cannot be painted; it is rejected while
    /// the project is still data.
    #[test]
    fn component_cycles_are_rejected() {
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 10,
            "components": [{
                "id": "loop",
                "items": [{ "kind": "instance", "at": 0, "dur": 10, "component": "loop",
                            "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0 }]
            }],
            "scenes": [{ "start": 0, "duration": 10, "background": { "kind": "solid", "color": "#000000" }, "items": [] }],
            "audio": null
        });
        let out = std::env::temp_dir().join("opencut-media-tests").join("cycle.png");
        let error = super::preview_frame(&film.to_string(), 0, &out).expect_err("a cycle must be rejected");
        assert!(error.message.contains("component cycle"), "{error}");
    }

    /// Motion the item cannot express is a located error, not a dropped track.
    #[test]
    fn motion_the_item_cannot_express_is_rejected() {
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 10,
            "scenes": [{ "start": 0, "duration": 10,
                "background": { "kind": "solid", "color": "#000000" },
                "items": [{ "kind": "bands", "at": 0, "dur": 10, "color": "#8fb4ff",
                            "fade_in": 0, "fade_out": 0,
                            "anim": { "x": { "keys": [{ "at": 0, "value": 0.2 }] } } }]
            }],
            "audio": null
        });
        let out = std::env::temp_dir().join("opencut-media-tests").join("bad-motion.png");
        let error = super::preview_frame(&film.to_string(), 0, &out).expect_err("unsupported motion must fail");
        assert!(error.message.contains("does not apply"), "{error}");
    }

    /// A previewed frame and the exported frame come from the same painter: a
    /// flat frame must agree within codec tolerance.
    #[cfg(windows)]
    #[test]
    fn preview_matches_the_exported_frame() {
        let film = serde_json::json!({
            "width": 64, "height": 64, "fps": 15, "duration_frames": 6,
            "scenes": [{ "start": 0, "duration": 6,
                "background": { "kind": "solid", "color": "#3060a0" }, "items": [] }],
            "audio": null
        });
        let json = film.to_string();
        let (_, _, preview) = preview_pixels(&json, 2, "identity.png");
        let out = std::env::temp_dir().join("opencut-media-tests").join("identity.mp4");
        super::render_project(&json, &out, &mut |_, _| {}).expect("render");
        let mut library = media_codec::MediaLibrary::new();
        let exported = library.video_frame(out.to_str().unwrap(), 2.0 / 15.0, media_codec::DecodeLimits::unbounded()).expect("frame");
        let middle = ((32 * 64 + 32) as usize) * 4;
        for channel in 0..3 {
            let a = i32::from(preview[middle + channel]);
            let b = i32::from(exported.rgba[middle + channel]);
            assert!((a - b).abs() <= 24, "channel {channel}: preview {a} vs export {b}");
        }
    }

    /// A chart reveals its series left to right: progress 0 paints no bars,
    /// progress 1 paints them in the declared series color.
    #[cfg(windows)]
    #[test]
    fn chart_progress_reveals_the_series() {
        let film = |progress: f32| {
            serde_json::json!({
                "width": 320, "height": 180, "fps": 30, "duration_frames": 30,
                "scenes": [{ "start": 0, "duration": 30,
                    "background": { "kind": "solid", "color": "#05070f" },
                    "items": [{
                        "kind": "chart", "at": 0, "dur": 30,
                        "x": 0.5, "y": 0.5, "w": 0.7, "h": 0.6,
                        "fade_in": 5, "fade_out": 5,
                        "domain": [0.0, 1.0],
                        "bars": [{ "values": [0.2, 0.5, 0.9], "color": "#7aa2ff" }],
                        "lines": [{ "points": [0.3, 0.4, 0.7], "color": "#e8b86d" }],
                        "axis": "#5d6f8c", "grid": "#22304c",
                        "y_ticks": [{ "value": 0.5, "label": "50" }],
                        "x_labels": ["a", "b", "c"],
                        "progress": progress
                    }]
                }],
                "audio": null
            })
        };
        let count_blue = |pixels: &[u8]| pixels.chunks(4).filter(|p| p[0] == 0x7a && p[1] == 0xa2 && p[2] == 0xff).count();
        let (_, _, hidden) = preview_pixels(&film(0.0).to_string(), 15, "chart-progress-0.png");
        let (_, _, shown) = preview_pixels(&film(1.0).to_string(), 15, "chart-progress-1.png");
        assert_eq!(count_blue(&hidden), 0, "progress 0 must not paint the bars");
        assert!(count_blue(&shown) > 100, "progress 1 must paint the bars");
    }

    /// A callout draws its leader and anchor dot before fading the label in:
    /// progress 0 paints nothing, progress 1 paints the declared leader color.
    #[cfg(windows)]
    #[test]
    fn callout_progress_reveals_leader_then_label() {
        let film = |progress: f32| {
            serde_json::json!({
                "width": 320, "height": 180, "fps": 30, "duration_frames": 30,
                "scenes": [{ "start": 0, "duration": 30,
                    "background": { "kind": "solid", "color": "#05070f" },
                    "items": [{
                        "kind": "callout", "at": 0, "dur": 30,
                        "ax": 0.2, "ay": 0.7, "x": 0.65, "y": 0.3,
                        "text": "3.4x", "note": "vs baseline",
                        "size": 26.0, "color": "#e8b86d", "panel": "#132038",
                        "elbow": true, "progress": progress,
                        "fade_in": 0, "fade_out": 0
                    }]
                }],
                "audio": null
            })
        };
        let count_leader = |pixels: &[u8]| pixels.chunks(4).filter(|p| p[0] == 0xe8 && p[1] == 0xb8 && p[2] == 0x6d).count();
        let (_, _, hidden) = preview_pixels(&film(0.0).to_string(), 15, "callout-progress-0.png");
        let (_, _, shown) = preview_pixels(&film(1.0).to_string(), 15, "callout-progress-1.png");
        assert_eq!(count_leader(&hidden), 0, "progress 0 must not paint the leader");
        assert!(count_leader(&shown) > 20, "progress 1 must paint the leader and anchor dot");
        assert_ne!(hidden, shown, "the two frames must differ");
    }

    /// An explicit supersample renders the world larger and downsamples it, so
    /// an edge that lands between pixels gains intermediate values even when the
    /// film has no camera asking for that buffer.
    #[cfg(windows)]
    #[test]
    fn supersample_softens_edges_without_a_camera() {
        let film = |ss: Option<f32>| {
            serde_json::json!({
                "width": 200, "height": 120, "fps": 30, "duration_frames": 1,
                "supersample": ss,
                "scenes": [{ "start": 0, "duration": 1,
                    "background": { "kind": "solid", "color": "#000000" },
                    "items": [{
                        "kind": "shape", "at": 0, "dur": 1, "shape": "line",
                        "x": 0.5, "y": 0.5, "w": 0.9, "h": 0.6,
                        "color": "#ffffff", "stroke": 2.0, "progress": 1.0,
                        "fade_in": 0, "fade_out": 0
                    }]
                }],
                "audio": null
            })
        };
        let partial = |pixels: &[u8]| pixels.chunks(4).filter(|p| p[0] > 8 && p[0] < 247).count();
        let (_, _, plain) = preview_pixels(&film(None).to_string(), 0, "ss-1.png");
        let (_, _, richer) = preview_pixels(&film(Some(2.0)).to_string(), 0, "ss-2.png");
        assert!(partial(&plain) > 0, "a sloped stroke already feathers at 1x");
        assert!(partial(&richer) > partial(&plain), "supersampling must widen the feathered edge: {} vs {}", partial(&richer), partial(&plain));
    }
}
