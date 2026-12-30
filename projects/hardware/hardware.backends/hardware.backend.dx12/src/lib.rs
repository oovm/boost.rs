//! Direct3D 12 compute backend.
//!
//! 运行时只依赖 Windows 自带的 `d3d12.dll` 与 DXGI，终端用户不需要安装
//! “Graphics Tools / DirectX 调试层” 可选功能。设置 `BOOST_DX12_DEBUG=1` 才会尝试启用
//! 调试层与 GPU 校验；该功能缺失时（没有 `d3d12sdklayers.dll`）自动退化为空操作，
//! 不影响正常提交与读回。
#![warn(missing_docs)]

#[cfg(windows)]
mod params;

#[cfg(windows)]
mod win;

#[cfg(not(windows))]
mod stub;

/// Opaque id for a DX12 buffer exported via NT shared handle (CUDA import).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SharedBufferId(pub u64);

/// One vertex of the vertex-buffer raster path.
///
/// `position` is in pixels of the render target with the origin at its top-left
/// corner, and `color` is straight (non-premultiplied) RGBA in `0..=1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex {
    /// Pixel-space position.
    pub position: [f32; 2],
    /// RGBA colour.
    pub color: [f32; 4],
}

/// One vertex of the 3D probe path: a clip-space-agnostic position in whatever
/// space the instance and view-projection matrices expect, plus an RGBA colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex3d {
    /// Position (x, y, z).
    pub position: [f32; 3],
    /// Straight RGBA colour in `0..=1`.
    pub color: [f32; 4],
}

/// One 3D probe draw: indexed and instanced.
///
/// Matrices use the row-vector convention: `vector * matrix`, so the
/// translation sits in row 3. `view_projection` is four rows of four floats.
#[derive(Debug, Clone, Copy)]
pub struct Probe3dRequest<'a> {
    /// Render-target width in pixels.
    pub width: u32,
    /// Render-target height in pixels.
    pub height: u32,
    /// Four rows of the view-projection matrix.
    pub view_projection: [[f32; 4]; 4],
    /// Vertex buffer (slot 0, per vertex).
    pub vertices: &'a [Vertex3d],
    /// Triangle-list index buffer into `vertices`.
    pub indices: &'a [u32],
    /// Per-instance world matrices (slot 1, four rows each, row 3 = translation).
    pub instances: &'a [[[f32; 4]; 4]],
}

/// Result of one 3D probe draw.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe3dFrame {
    /// RGBA8 colour target, `width * height * 4` bytes, row-major from the top-left.
    pub color: Vec<u8>,
    /// `R32_UINT` id target, `width * height` values; `0` = cleared, `n` = use `n - 1`.
    pub ids: Vec<u32>,
    /// `D32_FLOAT` depth target, `width * height` values in `0..=1`; `1.0` = cleared/far.
    pub depth: Vec<f32>,
    /// Small colour region read back on its own (async small readback path).
    pub region_color: Vec<u8>,
    /// Region rectangle `(x, y, width, height)` of `region_color`.
    pub region: (u32, u32, u32, u32),
    /// Indexed instanced draw calls issued (always 1 for this single-draw probe).
    pub draw_calls: u32,
    /// Instances in that draw.
    pub instances: u32,
    /// Triangles in that draw.
    pub triangles: u32,
    /// GPU timestamps around the draw in microseconds, when the adapter exposes them.
    pub gpu_draw_micros: Option<f64>,
}

/// One row of the 3D capability report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe3dCapability {
    /// Capability name.
    pub feature: &'static str,
    /// Whether this backend has a working path for it today.
    pub available: bool,
    /// Where the backend implements or would implement it.
    pub call_point: &'static str,
    /// What callers should use when `available` is false.
    pub fallback: &'static str,
}

/// Lookup counters of the generic-program pipeline cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProgramCacheStats {
    /// Dispatches served from the cache.
    pub hits: u64,
    /// Dispatches that had to encode `DXBC` and build a pipeline state.
    pub misses: u64,
    /// Pipelines currently cached.
    pub entries: usize,
}

/// 一块对 DXGI 可见的适配器。
///
/// NPU 通过 MCDM 暴露时也会出现在这里（计算专用适配器），可用来确认设备是否
/// 真正接到了 D3D12，而不是只有一条 PCI 记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    /// 适配器描述。
    pub name: String,
    /// PCI 厂商 ID。
    pub vendor_id: u32,
    /// PCI 设备 ID。
    pub device_id: u32,
    /// 专用显存字节数。
    pub dedicated_memory: u64,
    /// 是否为软件（WARP）适配器。
    pub software: bool,
}

impl AdapterInfo {
    /// 是否为软件光栅器（WARP / Microsoft Basic Render Driver）。
    ///
    /// 判定同时看 `DXGI_ADAPTER_DESC1.Flags` 的 `SOFTWARE` 位、微软的厂商 ID
    /// `0x1414`，以及显示名里的 `Basic Render`/`WARP`：CI 上的
    /// `windows-latest` 只暴露 Microsoft Basic Render Driver，在它上面创建设备
    /// 或提交计算会直接把进程打成 `STATUS_ACCESS_VIOLATION`。
    #[must_use]
    pub fn is_software(&self) -> bool {
        self.software || classify_software(self.vendor_id, 0, &self.name)
    }
}

/// 微软把 WARP 与 Microsoft Basic Render Driver 都挂在厂商 ID `0x1414` 下。
const MICROSOFT_VENDOR_ID: u32 = 0x1414;

/// `DXGI_ADAPTER_FLAG_SOFTWARE` 的位值，`windows` crate 只在 Windows 目标可用，
/// 因此这里直接取规范里的固定值，保持与非 Windows 目标共用同一份判定。
const DXGI_ADAPTER_FLAG_SOFTWARE_BIT: u32 = 0x2;

/// 按 `DXGI_ADAPTER_DESC1` 的厂商 ID、`Flags` 与显示名判定软件适配器。
fn classify_software(vendor_id: u32, flags: u32, name: &str) -> bool {
    vendor_id == MICROSOFT_VENDOR_ID || flags & DXGI_ADAPTER_FLAG_SOFTWARE_BIT != 0 || name.contains("Basic Render") || name.contains("WARP")
}

/// 一块对 DXCore 可见的计算适配器；MCDM 设备（如 NPU）会出现在这里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputeAdapterInfo {
    /// 驱动描述。
    pub name: String,
    /// 硬件 ID。
    pub hardware_id: String,
    /// 专用适配器内存字节数。
    pub dedicated_memory: u64,
    /// 是否支持 D3D12 core compute。
    pub d3d12_core_compute: bool,
    /// 是否支持 D3D12 图形。
    pub d3d12_graphics: bool,
}

/// One geometry (positions, optional UVs + triangle indices) of a resident scene.
#[derive(Clone, Debug)]
pub struct SceneGeometry {
    /// Geometry identity shared by every instance and every view.
    pub id: u64,
    /// Vertex positions in local space.
    pub positions: Vec<[f32; 3]>,
    /// Optional texture coordinates per vertex; empty selects `(0, 0)` for every vertex.
    pub uvs: Vec<[f32; 2]>,
    /// Optional linear RGBA colour per vertex; empty selects opaque white.
    pub colors: Vec<[f32; 4]>,
    /// Optional lightmap texture coordinates per vertex; empty selects `(0, 0)`.
    pub lightmap_uvs: Vec<[f32; 2]>,
    /// Triangle-list indices into `positions`.
    pub indices: Vec<u32>,
}

/// RGBA8 texture bound to one resident-scene material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneTexture {
    /// Texture width in texels, must be non-zero.
    pub width: u32,
    /// Texture height in texels, must be non-zero.
    pub height: u32,
    /// Tightly packed RGBA8 pixels from the top-left, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// 片元颜色与目标颜色的混合语义。遮罩裁切是独立轴，不能代替混合模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SceneBlendMode {
    /// 标准源 alpha 混合；alpha=1 时等价不透明。
    #[default]
    Alpha,
    /// 加法混合：`src.rgb * src.a + dst.rgb`，不写深度。
    Additive,
}

/// One material of a resident scene: a straight RGBA tint multiplied by an
/// optional RGBA texture, with optional alpha-cutoff rejection.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneMaterial {
    /// Material identity.
    pub id: u64,
    /// Straight RGBA colour in `0..=1`.
    pub rgba: [f32; 4],
    /// Optional RGBA texture sampled with repeated linear addressing.
    pub texture: Option<SceneTexture>,
    /// Optional linear lightmap multiplied into the shaded RGB; white when absent.
    pub lightmap: Option<SceneTexture>,
    /// When set, fragments with alpha below this cutoff are discarded.
    pub alpha_cutoff: Option<f32>,
    /// Color blend semantics for this material.
    pub blend: SceneBlendMode,
}

/// Initial resident resources of a scene.
#[derive(Clone, Debug)]
pub struct ResidentSceneDesc {
    /// Geometry definitions, uploaded once.
    pub geometries: Vec<SceneGeometry>,
    /// Materials referenced by instances.
    pub materials: Vec<SceneMaterial>,
    /// Side of the resident square shadow map in texels; `0` selects 2048.
    pub shadow_size: u32,
}

/// One placeable object: geometry, material and world transform.
#[derive(Clone, Debug)]
pub struct ResidentInstance {
    /// Object identity written to the id target (`0` means cleared, so use `>= 1`).
    pub object: u32,
    /// Geometry identity from the scene description.
    pub geometry: u64,
    /// Material identity from the scene description.
    pub material: u64,
    /// World matrix, row-vector convention (translation in row 3), like the probe.
    pub transform: [[f32; 4]; 4],
}

/// One coherent full-target readback of a resident scene view: colour, object
/// id and depth are copied in a single command list before the fence wait, so
/// all three targets describe the same rendered frame.
#[derive(Clone, Debug, PartialEq)]
pub struct ResidentEvidence {
    /// View width in pixels.
    pub width: u32,
    /// View height in pixels.
    pub height: u32,
    /// RGBA8 colour target, row-major from the top-left, `width * height * 4` bytes.
    pub color: Vec<u8>,
    /// `R32_UINT` object id target, `width * height` values; `0` = cleared.
    pub object_ids: Vec<u32>,
    /// `D32_FLOAT` depth target, `width * height` values in `0..=1`; `1.0` = far.
    pub depth: Vec<f32>,
}

/// Six-direction sky environment colours, in linear RGB (alpha ignored).
/// Axes follow the view-projection world convention: +X/-X/+Y/-Y/+Z/-Z.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneSky {
    /// Direction towards +X.
    pub positive_x: [f32; 4],
    /// Direction towards -X.
    pub negative_x: [f32; 4],
    /// Direction towards +Y (up in the product projection).
    pub positive_y: [f32; 4],
    /// Direction towards -Y.
    pub negative_y: [f32; 4],
    /// Direction towards +Z.
    pub positive_z: [f32; 4],
    /// Direction towards -Z.
    pub negative_z: [f32; 4],
    /// Optional six-face sky atlas, six square tiles laid out horizontally in
    /// +X, -X, +Y, -Y, +Z, -Z order. When present it replaces the fallback colours.
    pub atlas: Option<SceneTexture>,
}

/// One observation target of a resident scene.
#[derive(Clone, Debug)]
pub struct ResidentViewDesc {
    /// View identity.
    pub id: String,
    /// Target width in pixels.
    pub width: u32,
    /// Target height in pixels.
    pub height: u32,
    /// View-projection matrix, four rows, row-vector convention.
    pub view_projection: [[f32; 4]; 4],
}

/// One entry of a view's visibility list: which object, at which LOD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewVisibility {
    /// Object identity.
    pub object: u32,
    /// Level of detail bucket; instances only batch together at the same level.
    pub lod: u32,
}

/// Statistics of one `ResidentScene::render` call.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewFrameStats {
    /// View that was rendered.
    pub view: String,
    /// Indexed instanced draw calls issued.
    pub draw_calls: u32,
    /// Batch groups drawn (`(geometry, material, lod)` triples).
    pub batches: u32,
    /// Instances drawn.
    pub instances: u32,
    /// Triangles submitted.
    pub triangles: u32,
    /// Instance bytes written to upload buffers in this frame.
    pub uploaded_bytes: u64,
    /// Batch buffers that received any bytes in this frame.
    pub uploaded_batches: u32,
    /// Instances whose data was written in this frame.
    pub uploaded_instances: u32,
    /// Geometry buffers uploaded over the scene's lifetime.
    pub geometry_uploads: u64,
    /// Whether the resident shadow map was cleared for this frame.
    pub shadow_cleared: bool,
    /// GPU pass duration in microseconds, when timestamps are available.
    pub gpu_micros: Option<f64>,
}

/// Counters of a resident scene over its lifetime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneStats {
    /// Geometry buffer uploads (initial build and device-loss rebuilds).
    pub geometry_uploads: u64,
    /// Instance bytes written to upload buffers.
    pub instance_upload_bytes: u64,
    /// Frames in which at least one batch buffer received bytes.
    pub instance_upload_batches: u64,
    /// Instances written to upload buffers.
    pub instance_upload_instances: u64,
    /// Frames rendered.
    pub frames: u64,
    /// Draw calls issued.
    pub draw_calls: u64,
    /// Whole-target readbacks (only explicit `read_color` calls).
    pub full_readbacks: u64,
    /// Small-region readbacks (picking and region checks).
    pub region_readbacks: u64,
    /// Times GPU resources were rebuilt from CPU descriptions after loss.
    pub device_rebuilds: u32,
    /// Albedo/lightmap texture uploads after initial creation.
    pub texture_uploads: u64,
    /// Bytes uploaded by albedo/lightmap texture updates.
    pub texture_upload_bytes: u64,
    /// Material records updated in place.
    pub material_updates: u64,
    /// Lightmap-only bytes uploaded by material updates.
    pub lightmap_update_bytes: u64,
    /// Geometry buffer bytes currently resident.
    pub resident_geometry_bytes: u64,
    /// Texture bytes currently resident (excluding the 1x1 default texture).
    pub resident_texture_bytes: u64,
}

/// One step that stays on the CPU (or a host responsibility), with its owner
/// and the reason it is not inside the GPU resident path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneSoftwareStep {
    /// Step name.
    pub step: &'static str,
    /// Which component owns it.
    pub owner: &'static str,
    /// Why the step lives there.
    pub reason: &'static str,
}

/// Steps of the resident-scene pipeline that are deliberately not GPU-resident.
#[must_use]
pub fn scene_software_steps() -> Vec<SceneSoftwareStep> {
    vec![
        SceneSoftwareStep {
            step: "visibility-and-lod",
            owner: "media.viewport",
            reason: "per-view visible sets and LOD buckets are chosen from projected screen size; the GPU receives explicit (object, lod) lists",
        },
        SceneSoftwareStep {
            step: "batch-plan-diff",
            owner: "dx12.resident-scene",
            reason: "membership is grouped by (geometry, material, lod) on CPU; only the groups whose membership or transforms changed rewrite their upload slice",
        },
        SceneSoftwareStep {
            step: "picking",
            owner: "media.viewport",
            reason: "an analytic ray pick stays the CPU reference; the GPU id target is read back only for the requested small region on a pointer event",
        },
        SceneSoftwareStep {
            step: "presentation",
            owner: "host",
            reason: "the resident scene renders to offscreen targets and owns no swap chain or window",
        },
        SceneSoftwareStep {
            step: "shadows",
            owner: "dx12.resident-scene",
            reason: "the shadow map is resident and cleared each frame; the parallel-light projection into it is G2",
        },
        SceneSoftwareStep {
            step: "device-loss",
            owner: "dx12.resident-scene",
            reason: "CPU descriptions are retained so a lost device rebuilds geometry, pipelines and targets; a real TDR cannot be forced in tests, so loss is simulated",
        },
    ]
}

#[cfg(windows)]
pub use win::{Dx12Backend, Dx12Swapchain, PreviewBatch, PreviewFrame, PreviewRegion, PreviewRequest, PreviewVertex, ResidentScene};

#[cfg(not(windows))]
pub use stub::{Dx12Backend, ResidentScene};

pub mod present;
