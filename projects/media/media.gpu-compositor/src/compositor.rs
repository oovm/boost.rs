//! Direct3D 12 compute-shader frame compositor.
//!
//! The kernels themselves live in [`crate::kernels`], so the same UCF programs
//! feed the D3D12 path here and the build-time WGSL bundles. Every operator
//! mirrors the CPU reference operation by operation; see that module for the
//! per-operator notes.
//!
//! The kernel is emitted to DXBC by `hardware.emitter` and dispatched through
//! `hardware.backend.dx12`; the production path contains no third-party GPU
//! runtime (合同 14 §1.2).

use std::collections::BTreeMap;
use std::fmt;
use std::time::Instant;

use hardware_backend_dx12::Dx12Backend;
use hardware_ir::{
    Access, Domain, Graph, Objective, ParamValue, Priority, ResourceGraph, ResourceId, ResourceKind, ResourceNode, ShaderId, TaskGraph, TaskId,
    TaskKind, TaskNode,
};
use hardware_program::{Program, program_hash};
use hardware_scheduler::{Backend as _, Error as SchedulerError};
use hardware_types::Dispatch;
use media_image::{Bitmap, Frame};

use crate::kernels::{DST, Op, SCRATCH, SRC, STOPS, WORKGROUP, build_program};
use crate::telemetry::{ColorInterpretation, GpuTelemetry, Sampling, TEX_CAPACITY, TextureCache, TextureKey};

/// `SV_DispatchThreadID.x` covers 65535 groups of 64 threads; larger frames
/// are walked in tiles with a uniform pixel offset.
const MAX_THREADS: usize = 65_535 * WORKGROUP as usize;

/// Backend resource ids 0..3 are the frame bindings (src/stops/dst/scratch).
/// Resident textures start here; the LRU cache slot is added to this base.
const TEX_BASE: u64 = 4;

/// Resident frame-backdrop resource id: the GPU-side accumulated frame the
/// chained passes read as their backdrop, retained between operators so a
/// contiguous GPU segment does not round-trip through the host after every
/// dispatch. It sits after the texture cache slots.
const BACKDROP: u64 = TEX_BASE + TEX_CAPACITY as u64;

/// Residency state for the resident backdrop buffer.
#[derive(Debug, Clone, Copy, Default)]
struct BackdropState {
    /// Whether the resident backdrop currently mirrors the host frame it was
    /// last synced from.
    ready: bool,
    /// Frame width the backdrop was last bound to.
    width: u32,
    /// Frame height the backdrop was last bound to.
    height: u32,
    /// Host pixels address the backdrop was last synced from; a different
    /// pooled/scratch frame forces a re-upload.
    host_ptr: usize,
    /// Host pixels address of the frame a CPU island mutated after the last GPU
    /// pass. Keyed by owner so a stale mark on the shared frame does not
    /// poison a pooled frame the GPU surface was rebound to.
    dirty_owner: Option<usize>,
}

/// How a decoded source bitmap is fit into its authored box. Mirrors
/// `media.raster::Fit` without depending on the raster contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuadFit {
    /// Stretch to fill the box, ignoring the source aspect.
    Stretch,
    /// Scale to fit inside the box, letterboxed.
    Contain,
    /// Scale to cover the box, cropping the overflow.
    Cover,
}

/// Authorized placement of one decoded bitmap onto the destination frame,
/// decomposed the same way as `Paint::draw_bitmap_transformed`.
#[derive(Debug, Clone, Copy)]
pub struct QuadPlacement {
    /// Authored box origin in frame pixels.
    pub box_x: f32,
    pub box_y: f32,
    pub box_w: f32,
    pub box_h: f32,
    /// Normalized anchor inside the box, e.g. `[0.5, 0.5]` centres it.
    pub anchor: [f32; 2],
    /// Normalized target point the anchor lands on, in frame fractions.
    pub position: [f32; 2],
    /// Uniform scale about the anchor.
    pub scale: f32,
    /// Rotation in degrees about the anchor.
    pub rotate_deg: f32,
    /// Normalized source crop `[cx, cy, cw, ch]`; `None` samples the whole bitmap.
    pub crop: Option<[f32; 4]>,
    /// Fit policy for the source inside the box.
    pub fit: QuadFit,
    /// Overall opacity `0..1`, already faded and multiplied by the node alpha.
    pub alpha: f32,
    /// Rounded-rectangle corner radius in frame pixels.
    pub radius: f32,
}

/// FNV-1a 64-bit digest of the decoded RGBA8 bytes, the texture cache identity.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce4_84222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Where a GPU failure happened.
///
/// A long render that dies on frame 360 needs to say which stage died, not
/// just that "the compositor failed": a device that never opened, a kernel that
/// never emitted and a readback that timed out are different problems.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuStage {
    /// Picking an adapter.
    Acquire,
    /// Opening the Direct3D 12 device.
    OpenDevice,
    /// Serializing an operator kernel.
    EmitKernel,
    /// Allocating the frame buffers.
    Prepare,
    /// Copying a source frame or gradient stops into device memory.
    Upload,
    /// Running the compute dispatch.
    Dispatch,
    /// Copying the rendered frame back to host memory.
    Readback,
}

impl GpuStage {
    /// Stable kebab-case name for reports and wire data.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acquire => "acquire",
            Self::OpenDevice => "open-device",
            Self::EmitKernel => "emit-kernel",
            Self::Prepare => "prepare",
            Self::Upload => "upload",
            Self::Dispatch => "dispatch",
            Self::Readback => "readback",
        }
    }
}

impl fmt::Display for GpuStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A GPU compositor failure: no adapter, device loss or a failed readback.
///
/// The prose message stays the readable summary; the structured fields are what
/// a caller needs in order to attribute the failure without parsing text.
#[derive(Debug, Clone)]
pub struct GpuError {
    /// What failed, in one sentence.
    pub message: String,
    /// Which stage failed.
    pub stage: GpuStage,
    /// Operator that was running, when the failure happened inside one.
    pub op: Option<&'static str>,
    /// Raw platform status code reported by the backend.
    pub hresult: Option<i32>,
    /// Status code the driver gave for taking the device away, when it did.
    pub device_removed: Option<i32>,
    /// Output frame shape the failing call was working on.
    pub frame: Option<[u32; 2]>,
}

impl GpuError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), stage: GpuStage::Acquire, op: None, hresult: None, device_removed: None, frame: None }
    }

    fn at(mut self, stage: GpuStage) -> Self {
        self.stage = stage;
        self
    }

    fn with_backend(mut self, error: &SchedulerError) -> Self {
        self.hresult = error.hresult();
        self
    }

    fn with_frame(mut self, width: u32, height: u32) -> Self {
        self.frame = Some([width, height]);
        self
    }

    fn with_op(mut self, op: Op) -> Self {
        self.op = Some(op.name());
        self
    }
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "gpu compositor: {}", self.message)
    }
}

impl std::error::Error for GpuError {}

/// Wall time the GPU path spent in each stage, in microseconds.
///
/// Accumulated across every call since the last [`GpuCompositor::take_timings`],
/// so a caller can attribute a long render instead of guessing which half of
/// the pipeline is slow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuTimings {
    /// Allocating the frame buffers.
    pub prepare_micros: u64,
    /// Copying sources into device memory.
    pub upload_micros: u64,
    /// Running compute dispatches.
    pub dispatch_micros: u64,
    /// Copying frames back to host memory.
    pub readback_micros: u64,
}

/// One emitted kernel plus the serialized body the backend expects.
struct Kernel {
    hash: u64,
    body: String,
}

impl Kernel {
    fn new(program: &Program) -> Result<Self, GpuError> {
        let body = serde_json::to_string(program)
            .map_err(|error| GpuError::new(format!("serialize kernel: {error}")).at(GpuStage::EmitKernel))?;
        Ok(Self { hash: program_hash(program), body })
    }
}

/// The Direct3D 12 compositor: one device, one emitted kernel per operator.
///
/// Holds no frame state — frames enter and leave as [`media_image::Frame`]
/// values, so the CPU path and the GPU path share the same storage type.
pub struct GpuCompositor {
    backend: Dx12Backend,
    kernels: Vec<Kernel>,
    adapter_name: String,
    /// Whether a software adapter is acceptable; replayed when the device is
    /// reopened for a new frame shape.
    allow_software: bool,
    /// Accumulated stage timings since the last [`Self::take_timings`].
    timings: GpuTimings,
    /// A failure the device recovered from by reopening, if any.
    recovered: Option<GpuError>,
    /// Traffic, residency and device-loss counters since the last report.
    telemetry: GpuTelemetry,
    /// Resident source textures, keyed by digest/colour/sampling/device gen.
    textures: TextureCache,
    /// Resident backdrop residency state.
    backdrop: BackdropState,
    /// Count of GPU passes dispatched since construction; lets a CPU island
    /// tell whether a nested GPU quad reached the device and must be synced back.
    gpu_passes: u64,
    /// Increments each time the backend device is reopened; invalidates the
    /// texture cache identity.
    device_generation: u32,
}

impl GpuCompositor {
    /// Acquire a hardware D3D12 adapter and emit every operator kernel.
    ///
    /// Software adapters (`WARP` / Microsoft Basic Render Driver) are refused:
    /// dispatching on them can crash inside the driver. On a host that only
    /// exposes a software adapter this returns `Err`, and callers should stay
    /// on the CPU path. Use [`Self::with_fallback_adapter`] to opt in instead.
    pub fn new() -> Result<Self, GpuError> {
        Self::acquire(false)
    }

    /// Acquire a D3D12 adapter, explicitly allowing the software fallback
    /// (`WARP` / Microsoft Basic Render Driver) when no hardware adapter exists.
    ///
    /// The software path is best effort: it is slow and, on some hosts, cannot
    /// dispatch at all. Prefer [`Self::new`] and only fall back when the CPU
    /// path is unusable.
    pub fn with_fallback_adapter() -> Result<Self, GpuError> {
        Self::acquire(true)
    }

    /// The adapter name, e.g. for `RenderStats` provenance.
    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// The backend label (`D3D12`), e.g. for provenance.
    #[must_use]
    pub fn backend(&self) -> &str {
        "D3D12"
    }

    fn acquire(allow_software: bool) -> Result<Self, GpuError> {
        if !cfg!(windows) {
            return Err(GpuError::new("DirectX 12 backend requires Windows").at(GpuStage::Acquire));
        }
        let backend = Self::open(allow_software)?;
        let adapter_name = crate::probe::default_adapter_name().unwrap_or_else(|| "D3D12 adapter".to_string());
        let kernels = Op::ALL
            .into_iter()
            .map(|op| Kernel::new(&build_program(op)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            backend,
            kernels,
            adapter_name,
            allow_software,
            timings: GpuTimings::default(),
            recovered: None,
            telemetry: GpuTelemetry::default(),
            textures: TextureCache::default(),
            backdrop: BackdropState::default(),
            gpu_passes: 0,
            device_generation: 0,
        })
    }

    fn open(allow_software: bool) -> Result<Dx12Backend, GpuError> {
        let opened = if allow_software { Dx12Backend::new_allowing_software() } else { Dx12Backend::new() };
        opened.map_err(|error| GpuError::new(format!("open D3D12 device: {error}")).at(GpuStage::OpenDevice).with_backend(&error))
    }

    /// Stage timings accumulated since the last call, then reset.
    ///
    /// Reading the timings is what makes a GPU render attributable: without it
    /// a slow run and a stalled run look the same from the outside.
    #[must_use]
    pub fn take_timings(&mut self) -> GpuTimings {
        std::mem::take(&mut self.timings)
    }

    /// A failure the compositor recovered from by reopening the device, if one
    /// happened since the last call.
    ///
    /// A render that finishes after a silent reopen is not a clean render; this
    /// is how a caller finds out.
    #[must_use]
    pub fn take_recovered(&mut self) -> Option<GpuError> {
        self.recovered.take()
    }

    /// Traffic, residency and device-loss counters since the last call, then
    /// reset. Texture hit/miss counters ride along with the cache.
    #[must_use]
    pub fn take_telemetry(&mut self) -> GpuTelemetry {
        let mut telemetry = std::mem::take(&mut self.telemetry);
        telemetry.texture_hits = self.textures.hits();
        telemetry.texture_misses = self.textures.misses();
        telemetry.vram_peak_bytes = telemetry.vram_peak_bytes.max(self.textures.resident_bytes());
        telemetry
    }

    /// Marks `frame` as having been mutated by a CPU island since the last GPU
    /// pass. The next GPU pass on this frame re-uploads its host pixels into the
    /// resident backdrop instead of reading a stale GPU copy. The mark is
    /// keyed to the written frame so it cannot poison another pooled frame the
    /// resident surface was rebound to.
    pub fn mark_host_dirty(&mut self, frame: &Frame) {
        if self.backdrop.ready {
            self.backdrop.dirty_owner = Some(frame.pixels.as_ptr() as usize);
        }
    }

    /// Copies the resident GPU frame back into the host `frame` at an explicit
    /// CPU-island / encode boundary. This is the only device-to-host readback:
    /// the GPU chain itself never reads back between operators.
    ///
    /// The resident backdrop already mirrors the latest DST (every pass copies
    /// DST→backdrop after dispatch), so after this call the host frame and the
    /// GPU surface agree.
    pub fn sync_to_host(&mut self, frame: &mut Frame) -> Result<(), GpuError> {
        let total = (frame.width as usize) * (frame.height as usize);
        if total == 0 {
            return Ok(());
        }
        // A CPU island mutated the host frame after the last GPU pass, so the
        // resident surface is stale and the host already holds the correct
        // result. Reading DST back now would clobber the CPU result with an
        // older GPU copy; leave the host pixels untouched.
        let frame_ptr = frame.pixels.as_ptr() as usize;
        let owner_match = self.backdrop.ready
            && self.backdrop.host_ptr == frame_ptr
            && self.backdrop.width == frame.width
            && self.backdrop.height == frame.height;
        let stale = owner_match && self.backdrop.dirty_owner == Some(frame_ptr);
        if stale || !owner_match {
            return Ok(());
        }
        let dst_bytes = total * 4;
        let readback_started = Instant::now();
        let read = self.backend.read_u8(ResourceId(DST));
        self.timings.readback_micros += readback_started.elapsed().as_micros() as u64;
        let mut out = match read {
            Ok(out) => {
                self.telemetry.record_readback(dst_bytes as u64);
                out
            }
            Err(error) => {
                return Err(self.attribute(
                    GpuError::new(format!("read back frame: {error}"))
                        .at(GpuStage::Readback)
                        .with_frame(frame.width, frame.height)
                        .with_backend(&error),
                ));
            }
        };
        out.truncate(dst_bytes);
        frame.pixels = out;
        self.backdrop.ready = true;
        self.backdrop.width = frame.width;
        self.backdrop.height = frame.height;
        self.backdrop.host_ptr = frame.pixels.as_ptr() as usize;
        self.backdrop.dirty_owner = None;
        Ok(())
    }

    /// Registers the resident BACKDROP node in the prepare graph and reports
    /// whether the resident backdrop already mirrors the host `frame`.
    ///
    /// Returns `true` when the backdrop is bound and needs no upload; `false`
    /// when the caller must follow up with [`Self::upload_backdrop`] after
    /// `prepare` allocates the buffer. Registration and upload are split so the
    /// BACKDROP allocation exists before its bytes are written — the same
    /// register-first, upload-after ordering SRC/STOPS already follow.
    fn register_backdrop(&mut self, frame: &Frame, nodes: &mut Vec<ResourceNode>) -> bool {
        let total = (frame.width as usize) * (frame.height as usize);
        if total == 0 {
            return true;
        }
        let dst_bytes = total * 4;
        let bound = self.backdrop.ready
            && self.backdrop.width == frame.width
            && self.backdrop.height == frame.height
            && self.backdrop.host_ptr == frame.pixels.as_ptr() as usize
            && self.backdrop.dirty_owner != Some(frame.pixels.as_ptr() as usize);
        nodes.push(resource(BACKDROP, dst_bytes));
        bound
    }

    /// Pushes the host `frame` pixels into the resident BACKDROP buffer. The
    /// buffer must already have been allocated by `prepare`; call this only when
    /// [`Self::register_backdrop`] returned `false`.
    fn upload_backdrop(&mut self, frame: &Frame) -> Result<(), GpuError> {
        let total = (frame.width as usize) * (frame.height as usize);
        if total == 0 {
            return Ok(());
        }
        let dst_bytes = total * 4;
        let upload_started = Instant::now();
        let written = self.backend.write_f32(ResourceId(BACKDROP), &words(&frame.pixels));
        self.timings.upload_micros += upload_started.elapsed().as_micros() as u64;
        if let Err(error) = written {
            return Err(self.attribute(
                GpuError::new(format!("upload backdrop frame: {error}"))
                    .at(GpuStage::Upload)
                    .with_frame(frame.width, frame.height)
                    .with_backend(&error),
            ));
        }
        self.telemetry.record_upload(dst_bytes as u64);
        self.telemetry.observe_resident(dst_bytes as u64);
        self.backdrop.ready = true;
        self.backdrop.width = frame.width;
        self.backdrop.height = frame.height;
        self.backdrop.host_ptr = frame.pixels.as_ptr() as usize;
        self.backdrop.dirty_owner = None;
        Ok(())
    }

    /// Copies the latest pass output DST into the resident backdrop so the
    /// next chained pass reads the accumulated frame entirely on the device,
    /// and records that the backdrop now mirrors the target frame's GPU output.
    fn copy_dst_to_backdrop(&mut self, frame: &Frame) -> Result<(), GpuError> {
        let total = (frame.width as usize) * (frame.height as usize);
        if total == 0 {
            return Ok(());
        }
        let mut params = BTreeMap::new();
        params.insert("src".to_string(), ParamValue::I64(DST as i64));
        params.insert("dst".to_string(), ParamValue::I64(BACKDROP as i64));
        let graph = Graph {
            resources: ResourceGraph {
                nodes: vec![resource(DST, total * 4), resource(BACKDROP, total * 4)],
            },
            tasks: TaskGraph {
                nodes: vec![TaskNode {
                    id: TaskId(0),
                    kind: TaskKind::Copy,
                    shader: ShaderId(0),
                    params,
                    dispatch: Dispatch::default(),
                    objective: Objective::MaxThroughput,
                    priority: Priority::Batch,
                }],
                edges: Vec::new(),
            },
        };
        self.prepare(&graph)?;
        let copied = self.backend.run_prepared(&graph);
        if let Err(error) = copied {
            return Err(self.attribute(
                GpuError::new(format!("copy dst to backdrop: {error}"))
                    .at(GpuStage::Dispatch)
                    .with_frame(frame.width, frame.height)
                    .with_backend(&error),
            ));
        }
        self.backdrop.ready = true;
        self.backdrop.width = frame.width;
        self.backdrop.height = frame.height;
        self.backdrop.host_ptr = frame.pixels.as_ptr() as usize;
        self.backdrop.dirty_owner = None;
        Ok(())
    }

    /// Completes a failure with the driver's own device-removed verdict.
    ///
    /// The backend error says a call failed; only the device can say whether it
    /// was removed and why. A device-removed verdict also raises the loss
    /// counter the report has to surface.
    fn attribute(&mut self, mut error: GpuError) -> GpuError {
        if error.device_removed.is_none() {
            error.device_removed = self.backend.device_removed_reason();
        }
        if error.device_removed.is_some() {
            self.telemetry.device_loss_count += 1;
        }
        error
    }

    /// Paints the whole frame with one solid color (background contract).
    pub fn fill(&mut self, frame: &mut Frame, color: [u8; 4]) -> Result<(), GpuError> {
        let mut params = vec![0.0; 4];
        for (slot, channel) in color.iter().enumerate() {
            params[slot] = f32::from(*channel);
        }
        self.run(Op::Fill, frame, None, false, &[], &params)
    }

    /// Vertical gradient through evenly spaced stops (background contract).
    ///
    /// The stop list mirrors `Paint::v_gradient`: empty is a no-op, a single
    /// stop is a fill, otherwise per-row `Rgba::lerp` with rounding cast.
    pub fn v_gradient(&mut self, frame: &mut Frame, stops: &[[u8; 4]]) -> Result<(), GpuError> {
        if stops.is_empty() {
            return Ok(());
        }
        if stops.len() == 1 {
            return self.fill(frame, stops[0]);
        }
        let params = vec![stops.len() as f32, (stops.len() - 1) as f32, frame.height.saturating_sub(1).max(1) as f32];
        self.run(Op::VGradient, frame, None, false, stops, &params)
    }

    /// Radial gradient center→edge (background contract).
    pub fn radial(&mut self, frame: &mut Frame, center: [u8; 4], edge: [u8; 4]) -> Result<(), GpuError> {
        let mut params = vec![0.0; 8];
        for (slot, channel) in center.iter().enumerate() {
            params[slot] = f32::from(*channel);
        }
        for (slot, channel) in edge.iter().enumerate() {
            params[4 + slot] = f32::from(*channel);
        }
        self.run(Op::Radial, frame, None, false, &[], &params)
    }

    /// Radial vignette: the one authored darkening formula
    /// (`media.post-processing::Vignette`), alpha passthrough. The accumulated
    /// frame is read from the resident backdrop on the device.
    pub fn vignette(&mut self, frame: &mut Frame, strength: f32) -> Result<(), GpuError> {
        let strength = strength.clamp(0.0, 1.0);
        if strength <= 0.0 {
            return Ok(());
        }
        self.run(Op::Vignette, frame, None, true, &[], &[strength])
    }

    /// Camera resample: samples `src` around `focus` at `zoom` and optional
    /// rotation into `dst`, reproducing `Paint::resample_from` — including
    /// the truncating byte cast and the constant opaque alpha.
    pub fn resample(&mut self, dst: &mut Frame, src: &Frame, zoom: f32, focus: [f32; 2], rotate_deg: f32) -> Result<(), GpuError> {
        let zoom = zoom.max(0.05);
        let angle = rotate_deg.to_radians();
        let (sin, cos) = angle.sin_cos();
        let ratio = src.width as f32 / (dst.width as f32 * zoom);
        let taps = (ratio.ceil() as u32).clamp(1, 3);
        let step = ratio / taps as f32;
        let params = vec![
            src.width as f32,
            src.height as f32,
            zoom,
            focus[0],
            focus[1],
            taps as f32,
            step,
            sin,
            cos,
        ];
        self.run(Op::Resample, dst, Some(src), false, &[], &params)
    }

    /// Composites one decoded bitmap over the destination through the node
    /// transform, reproducing `Paint::draw_bitmap_transformed`. The source
    /// crop, fit offset, anchor box and target point are decomposed here; the
    /// kernel inverse-maps each surviving target pixel back to its texel.
    ///
    /// The decoded RGBA8 bytes are cached by digest/colour/sampling/device
    /// generation, so a repeated static layer does not re-upload. The existing
    /// target frame rides the read-only `STOPS` binding as the backdrop.
    pub fn composite_quad(&mut self, dst: &mut Frame, bitmap: &Bitmap, placement: &QuadPlacement) -> Result<(), GpuError> {
        if bitmap.width == 0 || bitmap.height == 0 || dst.width == 0 || dst.height == 0 {
            return Ok(());
        }
        let scale = placement.scale.max(0.01);
        let alpha = placement.alpha.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            return Ok(());
        }
        let angle = placement.rotate_deg.to_radians();
        let (sin, cos) = angle.sin_cos();
        let fw = dst.width as f32;
        let fh = dst.height as f32;
        let [box_x, box_y, box_w, box_h] = [placement.box_x, placement.box_y, placement.box_w, placement.box_h];
        let anchor_box = [box_x + placement.anchor[0] * box_w, box_y + placement.anchor[1] * box_h];
        let target = [placement.position[0] * fw, placement.position[1] * fh];
        let [cx, cy, cw, ch] = placement.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let src_w0 = bitmap.width as f32;
        let src_h0 = bitmap.height as f32;
        let src_w = src_w0 * cw;
        let src_h = src_h0 * ch;
        if src_w <= 0.0 || src_h <= 0.0 {
            return Ok(());
        }
        let contain = placement.fit == QuadFit::Contain;
        let fit_scale = match placement.fit {
            QuadFit::Stretch => None,
            QuadFit::Contain | QuadFit::Cover => Some(if contain { (box_w / src_w).min(box_h / src_h) } else { (box_w / src_w).max(box_h / src_h) }),
        };
        let drawn_w = fit_scale.map(|sc| src_w * sc).unwrap_or(box_w);
        let drawn_h = fit_scale.map(|sc| src_h * sc).unwrap_or(box_h);
        let ox = box_x + (box_w - drawn_w) / 2.0;
        let oy = box_y + (box_h - drawn_h) / 2.0;
        let radius = placement.radius.min(box_w / 2.0).min(box_h / 2.0);

        let key = TextureKey {
            digest: fnv1a(&bitmap.rgba),
            color: ColorInterpretation::StraightSrgb,
            sampling: Sampling::Bilinear,
            device_generation: self.device_generation,
        };
        let tex_bytes = bitmap.rgba.len() as u64;
        let total = (dst.width as usize) * (dst.height as usize);
        let dst_bytes = total * 4;
        let scratch_elems = total.min(MAX_THREADS);
        let cached = self.textures.get(&key);
        let entry = match cached {
            Some(entry) => entry,
            None => {
                let entry = self.textures.insert(key, tex_bytes);
                let tex_id = TEX_BASE + entry.slot as u64;
                let mut nodes = vec![resource(tex_id, bitmap.rgba.len())];
                let backdrop_bound = self.register_backdrop(dst, &mut nodes);
                nodes.push(resource(DST, dst_bytes));
                nodes.push(resource(SCRATCH, scratch_elems * 4));
                let base = Graph {
                    resources: ResourceGraph { nodes },
                    tasks: TaskGraph { nodes: Vec::new(), edges: Vec::new() },
                };
                self.prepare(&base)?;
                if !backdrop_bound {
                    self.upload_backdrop(dst)?;
                }
                let written = self.backend.write_f32(ResourceId(tex_id), &words(&bitmap.rgba));
                if let Err(error) = written {
                    return Err(self.attribute(
                        GpuError::new(format!("upload texture: {error}"))
                            .at(GpuStage::Upload)
                            .with_op(Op::CompositeQuad)
                            .with_frame(dst.width, dst.height)
                            .with_backend(&error),
                    ));
                }
                self.telemetry.record_upload(tex_bytes);
                entry
            }
        };
        let tex_id = TEX_BASE + entry.slot as u64;
        let mut nodes = vec![resource(tex_id, bitmap.rgba.len())];
        let backdrop_bound = self.register_backdrop(dst, &mut nodes);
        nodes.push(resource(DST, dst_bytes));
        nodes.push(resource(SCRATCH, scratch_elems * 4));
        let base = Graph {
            resources: ResourceGraph { nodes },
            tasks: TaskGraph { nodes: Vec::new(), edges: Vec::new() },
        };
        self.prepare(&base)?;
        if !backdrop_bound {
            self.upload_backdrop(dst)?;
        }
        self.telemetry.observe_resident((dst_bytes as u64) + tex_bytes);

        let params = vec![
            src_w0,
            src_h0,
            cx,
            cy,
            cw,
            ch,
            box_x,
            box_y,
            box_w,
            box_h,
            anchor_box[0],
            anchor_box[1],
            target[0],
            target[1],
            scale,
            sin,
            cos,
            ox,
            oy,
            drawn_w,
            drawn_h,
            radius,
            alpha,
        ];

        let dispatch_started = Instant::now();
        let kernel = &self.kernels[Op::CompositeQuad.index()];
        let mut offset = 0usize;
        while offset < total {
            let chunk = (total - offset).min(MAX_THREADS);
            let mut values = Vec::with_capacity(3 + params.len());
            values.push(dst.width as f32);
            values.push(dst.height as f32);
            values.push(offset as f32);
            values.extend_from_slice(&params);

            let mut task_params = BTreeMap::new();
            task_params.insert(
                "program".to_string(),
                ParamValue::Program { version: 1, hash: kernel.hash, body: kernel.body.clone() },
            );
            task_params.insert("output".to_string(), ParamValue::I64(SCRATCH as i64));
            task_params.insert(format!("buffer_{SRC}"), ParamValue::I64(tex_id as i64));
            task_params.insert(format!("buffer_{STOPS}"), ParamValue::I64(BACKDROP as i64));
            task_params.insert(format!("buffer_{DST}"), ParamValue::I64(DST as i64));
            for (slot, value) in values.iter().enumerate() {
                task_params.insert(format!("uniform_{slot}"), ParamValue::F64(f64::from(*value)));
            }

            let graph = Graph {
                resources: ResourceGraph { nodes: base.resources.nodes.clone() },
                tasks: TaskGraph {
                    nodes: vec![TaskNode {
                        id: TaskId(offset as u64),
                        kind: TaskKind::Dispatch,
                        shader: ShaderId(Op::CompositeQuad.shader()),
                        params: task_params,
                        dispatch: Dispatch::Explicit { x: chunk as u32, y: 1, z: 1 },
                        objective: Objective::MaxThroughput,
                        priority: Priority::Batch,
                    }],
                    edges: Vec::new(),
                },
            };
            let dispatched = self.backend.run_prepared(&graph);
            if let Err(error) = dispatched {
                return Err(self.attribute(
                    GpuError::new(format!("dispatch {}: {error}", Op::CompositeQuad.name()))
                        .at(GpuStage::Dispatch)
                        .with_op(Op::CompositeQuad)
                        .with_frame(dst.width, dst.height)
                        .with_backend(&error),
                ));
            }
            offset += chunk;
        }
        self.timings.dispatch_micros += dispatch_started.elapsed().as_micros() as u64;
        self.gpu_passes += 1;
        // Carry the accumulated frame into the resident backdrop for the next
        // chained pass; the host frame is left untouched until an explicit
        // `sync_to_host` boundary.
        self.copy_dst_to_backdrop(dst)
    }

    /// Runs one operator over the whole output frame. The result stays resident
    /// in DST and is copied into the resident backdrop; the host frame is not
    /// read back until an explicit [`Self::sync_to_host`] boundary.
    ///
    /// `source` is an independent source frame (resample) uploaded to the SRC
    /// binding. `backdrop_on_src` binds the SRC slot to the resident backdrop
    /// instead (vignette). `stops` carries the small gradient-stop list.
    fn run(
        &mut self,
        op: Op,
        frame: &Frame,
        source: Option<&Frame>,
        backdrop_on_src: bool,
        stops: &[[u8; 4]],
        params: &[f32],
    ) -> Result<(), GpuError> {
        let total = (frame.width as usize) * (frame.height as usize);
        if total == 0 {
            return Ok(());
        }
        let dst_bytes = total * 4;
        let scratch_elems = total.min(MAX_THREADS);
        let source_bytes = source.map(|frame| frame.pixels.len()).unwrap_or(0);
        let stop_bytes = stops.len() * 4;

        let mut nodes = Vec::new();
        let backdrop_bound;
        if source.is_some() {
            nodes.push(resource(SRC, source_bytes));
            backdrop_bound = true;
        } else if backdrop_on_src {
            backdrop_bound = self.register_backdrop(frame, &mut nodes);
        } else {
            backdrop_bound = true;
        }
        if !stops.is_empty() {
            nodes.push(resource(STOPS, stop_bytes));
        }
        nodes.push(resource(DST, dst_bytes));
        nodes.push(resource(SCRATCH, scratch_elems * 4));

        let base = Graph {
            resources: ResourceGraph { nodes },
            tasks: TaskGraph { nodes: Vec::new(), edges: Vec::new() },
        };
        self.prepare(&base)?;

        let upload_started = Instant::now();
        if let Some(src) = source {
            let written = self.backend.write_f32(ResourceId(SRC), &words(&src.pixels));
            if let Err(error) = written {
                return Err(self.attribute(
                    GpuError::new(format!("upload source frame: {error}"))
                        .at(GpuStage::Upload)
                        .with_op(op)
                        .with_frame(frame.width, frame.height)
                        .with_backend(&error),
                ));
            }
            self.telemetry.record_upload(source_bytes as u64);
        }
        if !stops.is_empty() {
            let packed: Vec<u8> = stops.iter().flat_map(|stop| *stop).collect();
            let written = self.backend.write_f32(ResourceId(STOPS), &words(&packed));
            if let Err(error) = written {
                return Err(self.attribute(
                    GpuError::new(format!("upload gradient stops: {error}"))
                        .at(GpuStage::Upload)
                        .with_op(op)
                        .with_frame(frame.width, frame.height)
                        .with_backend(&error),
                ));
            }
            self.telemetry.record_upload(stop_bytes as u64);
        }
        if !backdrop_bound {
            self.upload_backdrop(frame)?;
        }
        self.timings.upload_micros += upload_started.elapsed().as_micros() as u64;
        self.telemetry.observe_resident((dst_bytes + source_bytes + stop_bytes) as u64);

        let src_id = if source.is_some() { SRC } else if backdrop_on_src { BACKDROP } else { SRC };
        let dispatch_started = Instant::now();
        let kernel = &self.kernels[op.index()];
        let mut offset = 0usize;
        while offset < total {
            let chunk = (total - offset).min(MAX_THREADS);
            let mut values = Vec::with_capacity(3 + params.len());
            values.push(frame.width as f32);
            values.push(frame.height as f32);
            values.push(offset as f32);
            values.extend_from_slice(params);

            let mut task_params = BTreeMap::new();
            task_params.insert(
                "program".to_string(),
                ParamValue::Program { version: 1, hash: kernel.hash, body: kernel.body.clone() },
            );
            task_params.insert("output".to_string(), ParamValue::I64(SCRATCH as i64));
            if source.is_some() || backdrop_on_src {
                task_params.insert(format!("buffer_{SRC}"), ParamValue::I64(src_id as i64));
            }
            if !stops.is_empty() {
                task_params.insert(format!("buffer_{STOPS}"), ParamValue::I64(STOPS as i64));
            }
            task_params.insert(format!("buffer_{DST}"), ParamValue::I64(DST as i64));
            for (slot, value) in values.iter().enumerate() {
                task_params.insert(format!("uniform_{slot}"), ParamValue::F64(f64::from(*value)));
            }

            let graph = Graph {
                resources: ResourceGraph { nodes: base.resources.nodes.clone() },
                tasks: TaskGraph {
                    nodes: vec![TaskNode {
                        id: TaskId(offset as u64),
                        kind: TaskKind::Dispatch,
                        shader: ShaderId(op.shader()),
                        params: task_params,
                        // `Explicit` counts threads; the backend groups them in 64s.
                        dispatch: Dispatch::Explicit { x: chunk as u32, y: 1, z: 1 },
                        objective: Objective::MaxThroughput,
                        priority: Priority::Batch,
                    }],
                    edges: Vec::new(),
                },
            };
            let dispatched = self.backend.run_prepared(&graph);
            if let Err(error) = dispatched {
                return Err(self.attribute(
                    GpuError::new(format!("dispatch {}: {error}", op.name()))
                        .at(GpuStage::Dispatch)
                        .with_op(op)
                        .with_frame(frame.width, frame.height)
                        .with_backend(&error),
                ));
            }
            offset += chunk;
        }
        self.timings.dispatch_micros += dispatch_started.elapsed().as_micros() as u64;
        self.gpu_passes += 1;
        self.copy_dst_to_backdrop(frame)
    }

    /// Count of GPU passes dispatched; used to detect a nested GPU quad reached
    /// inside an otherwise-CPU island.
    #[must_use]
    pub fn gpu_pass_count(&self) -> u64 {
        self.gpu_passes
    }

    /// Allocates the frame buffers. The D3D12 backend retains the largest
    /// allocation per resource id and tracks the current logical size.
    ///
    /// A reopen is a recovery attempt, not a reason to forget why the first
    /// attempt failed: the original error is carried into the reopened failure
    /// so a device that keeps dying still says what killed it first.
    fn prepare(&mut self, graph: &Graph) -> Result<(), GpuError> {
        let started = Instant::now();
        let first = self.backend.prepare(graph);
        self.timings.prepare_micros += started.elapsed().as_micros() as u64;
        let first = match first {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        let recovered = self.attribute(GpuError::new(format!("allocate frame buffers: {first}")).at(GpuStage::Prepare).with_backend(&first));
        self.backend = Self::open(self.allow_software)?;
        let reopened = Instant::now();
        let second = self.backend.prepare(graph);
        self.timings.prepare_micros += reopened.elapsed().as_micros() as u64;
        match second {
            Ok(()) => {
                // The device is new: cached buffers belong to the old generation.
                self.device_generation += 1;
                self.textures.clear();
                self.backdrop = BackdropState::default();
                self.recovered = Some(recovered);
                Ok(())
            }
            Err(error) => Err(self.attribute(
                GpuError::new(format!("allocate frame buffers: {error} (this followed a reopen after: {first})"))
                    .at(GpuStage::Prepare)
                    .with_backend(&error),
            )),
        }
    }
}

/// A device buffer for one resource id.
fn resource(id: u64, bytes: usize) -> ResourceNode {
    ResourceNode {
        id: ResourceId(id),
        kind: ResourceKind::Buffer,
        domain: Domain::Vram,
        access: Access::ReadWrite,
        byte_size: Some(bytes as u64),
    }
}

/// Reinterprets packed little-endian bytes as the `f32` lanes `write_f32`
/// uploads. The kernel reads them back as `u32` words, so the bit pattern is
/// preserved exactly.
fn words(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(4).map(|chunk| f32::from_bits(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))).collect()
}
