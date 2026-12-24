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
use media_image::Frame;

use crate::kernels::{DST, Op, SCRATCH, SRC, STOPS, WORKGROUP, build_program};
use crate::telemetry::{GpuTelemetry, TextureCache};

/// `SV_DispatchThreadID.x` covers 65535 groups of 64 threads; larger frames
/// are walked in tiles with a uniform pixel offset.
const MAX_THREADS: usize = 65_535 * WORKGROUP as usize;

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
        let pixels = self.run(Op::Fill, frame.width, frame.height, None, &[], &params)?;
        frame.pixels = pixels;
        Ok(())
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
        let pixels = self.run(Op::VGradient, frame.width, frame.height, None, stops, &params)?;
        frame.pixels = pixels;
        Ok(())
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
        let pixels = self.run(Op::Radial, frame.width, frame.height, None, &[], &params)?;
        frame.pixels = pixels;
        Ok(())
    }

    /// Radial vignette: the one authored darkening formula
    /// (`media.post-processing::Vignette`), alpha passthrough.
    pub fn vignette(&mut self, frame: &mut Frame, strength: f32) -> Result<(), GpuError> {
        let strength = strength.clamp(0.0, 1.0);
        if strength <= 0.0 {
            return Ok(());
        }
        let pixels = self.run(Op::Vignette, frame.width, frame.height, Some(frame), &[], &[strength])?;
        frame.pixels = pixels;
        Ok(())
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
        let pixels = self.run(Op::Resample, dst.width, dst.height, Some(src), &[], &params)?;
        dst.pixels = pixels;
        Ok(())
    }

    /// Runs one operator over the whole output frame and returns its pixels.
    fn run(&mut self, op: Op, width: u32, height: u32, src: Option<&Frame>, stops: &[[u8; 4]], params: &[f32]) -> Result<Vec<u8>, GpuError> {
        let total = (width as usize) * (height as usize);
        if total == 0 {
            return Ok(Vec::new());
        }
        let dst_bytes = total * 4;
        let scratch_elems = total.min(MAX_THREADS);
        let source_bytes = src.map(|frame| frame.pixels.len()).unwrap_or(0);
        let stop_bytes = stops.len() * 4;

        let mut nodes = Vec::new();
        if src.is_some() {
            nodes.push(resource(SRC, source_bytes));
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
        if let Some(frame) = src {
            let written = self.backend.write_f32(ResourceId(SRC), &words(&frame.pixels));
            if let Err(error) = written {
                return Err(self.attribute(
                    GpuError::new(format!("upload source frame: {error}"))
                        .at(GpuStage::Upload)
                        .with_op(op)
                        .with_frame(width, height)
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
                        .with_frame(width, height)
                        .with_backend(&error),
                ));
            }
            self.telemetry.record_upload(stop_bytes as u64);
        }
        self.timings.upload_micros += upload_started.elapsed().as_micros() as u64;
        self.telemetry.observe_resident((dst_bytes + source_bytes + stop_bytes) as u64);

        let dispatch_started = Instant::now();
        let kernel = &self.kernels[op.index()];
        let mut offset = 0usize;
        while offset < total {
            let chunk = (total - offset).min(MAX_THREADS);
            let mut values = Vec::with_capacity(3 + params.len());
            values.push(width as f32);
            values.push(height as f32);
            values.push(offset as f32);
            values.extend_from_slice(params);

            let mut task_params = BTreeMap::new();
            task_params.insert(
                "program".to_string(),
                ParamValue::Program { version: 1, hash: kernel.hash, body: kernel.body.clone() },
            );
            task_params.insert("output".to_string(), ParamValue::I64(SCRATCH as i64));
            if src.is_some() {
                task_params.insert(format!("buffer_{SRC}"), ParamValue::I64(SRC as i64));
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
                        .with_frame(width, height)
                        .with_backend(&error),
                ));
            }
            offset += chunk;
        }
        self.timings.dispatch_micros += dispatch_started.elapsed().as_micros() as u64;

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
                        .with_op(op)
                        .with_frame(width, height)
                        .with_backend(&error),
                ));
            }
        };
        out.truncate(dst_bytes);
        Ok(out)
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
