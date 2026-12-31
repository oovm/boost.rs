use std::collections::{BTreeMap, BTreeSet};

#[path = "win_preview.rs"]
mod preview;
pub use preview::{PreviewBatch, PreviewFrame, PreviewRegion, PreviewRequest, PreviewVertex};

use hardware_capability::{Feature, FeatureSet, WiredStrategies};
use hardware_emitter::{
    CodegenOptions, TargetIsa, WORKGROUP_SIZE, emit_probe3d_dxbc, emit_raster_tri_dxbc, emit_vertex_raster_dxbc, encode_program, encode_shader,
    program_from_task,
};
use hardware_ir::{Graph, ParamValue};
use hardware_program::{Program, program_hash};
use hardware_scheduler::{Backend, Error as SchedulerError, Result};
use hardware_types::{ResourceId, TaskKind, TaskNode};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, RECT, WAIT_OBJECT_0},
        Graphics::{
            Direct3D::{D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_12_1, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST},
            Direct3D12::{
                D3D_ROOT_SIGNATURE_VERSION_1, D3D12_BLEND_DESC, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_ONE, D3D12_BLEND_OP_ADD,
                D3D12_BLEND_SRC_ALPHA, D3D12_CLEAR_VALUE, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC,
                D3D12_COMMAND_QUEUE_FLAG_NONE, D3D12_COMPARISON_FUNC_NEVER, D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_CPU_DESCRIPTOR_HANDLE,
                D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_CULL_MODE_NONE, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, D3D12_DEPTH_STENCIL_DESC,
                D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_DSV, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_DESCRIPTOR_RANGE,
                D3D12_DESCRIPTOR_RANGE_TYPE_SRV, D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS, D3D12_FEATURE_MULTISAMPLE_QUALITY_LEVELS,
                D3D12_FENCE_FLAG_NONE, D3D12_FILL_MODE_SOLID, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_GPU_DESCRIPTOR_HANDLE,
                D3D12_GRAPHICS_PIPELINE_STATE_DESC, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES,
                D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3D12_INDEX_BUFFER_VIEW,
                D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, D3D12_INPUT_ELEMENT_DESC, D3D12_INPUT_LAYOUT_DESC, D3D12_MEMORY_POOL_UNKNOWN,
                D3D12_MESSAGE, D3D12_MESSAGE_SEVERITY_ERROR, D3D12_MULTISAMPLE_QUALITY_LEVELS_FLAG_NONE, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_TIMESTAMP, D3D12_QUERY_TYPE_TIMESTAMP,
                D3D12_RASTERIZER_DESC, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
                D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_RESOLVE_DEST, D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_ROOT_CONSTANTS,
                D3D12_ROOT_DESCRIPTOR, D3D12_ROOT_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0,
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER_TYPE_SRV,
                D3D12_ROOT_PARAMETER_TYPE_UAV, D3D12_ROOT_SIGNATURE_DESC, D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
                D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_SHADER_BYTECODE, D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SHADER_VISIBILITY_ALL,
                D3D12_SHADER_VISIBILITY_PIXEL, D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
                D3D12_STATIC_SAMPLER_DESC, D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEX2D_SRV, D3D12_TEXTURE_ADDRESS_MODE_CLAMP, D3D12_TEXTURE_ADDRESS_MODE_WRAP,
                D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12_VERTEX_BUFFER_VIEW,
                D3D12_VIEWPORT, D3D12CreateDevice, D3D12GetDebugInterface, D3D12SerializeRootSignature, ID3D12CommandAllocator,
                ID3D12CommandQueue, ID3D12Debug, ID3D12Debug1, ID3D12DescriptorHeap, ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList,
                ID3D12InfoQueue, ID3D12PipelineState, ID3D12QueryHeap, ID3D12Resource, ID3D12RootSignature,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_FLOAT,
                    DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4, IDXGISwapChain3, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_STRETCH,
                DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
            },
        },
        System::Threading::{CreateEventW, INFINITE, WaitForSingleObject},
    },
    core::{Interface, PCSTR},
};

use crate::{
    AdapterInfo, ComputeAdapterInfo, Probe3dCapability, Probe3dFrame, Probe3dRequest, ProgramCacheStats, ResidentEvidence, ResidentInstance,
    ResidentSceneDesc, ResidentViewDesc, SceneBlendMode, SceneGeometry, SceneMaterial, SceneSky, SceneStats, SceneTexture, SharedBufferId, Vertex,
    ViewFrameStats,
    ViewVisibility, classify_software,
    params::{BackendError, f32_param, resource_param, str_param, u32_param},
};

struct DeviceBuffer {
    resource: ID3D12Resource,
    /// Logical size expected by the current graph and by host reads/writes.
    bytes: usize,
    /// Allocated size. A buffer may be larger than `bytes` after a shrink.
    capacity: usize,
    state: D3D12_RESOURCE_STATES,
}

struct SharedBuffer {
    resource: ID3D12Resource,
    handle: HANDLE,
    bytes: usize,
    state: D3D12_RESOURCE_STATES,
}

/// Bytes per [`Vertex`]: `POSITION` (`R32G32_FLOAT`) then `COLOR` (`R32G32B32A32_FLOAT`).
const VERTEX_STRIDE: u32 = 24;

/// Cached pipeline for one generic UCF program body.
struct CachedProgram {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

/// Maximum number of cached generic-program pipelines.
const PROGRAM_CACHE_CAPACITY: usize = 16;

impl Dx12Backend {
    /// 枚举 DXGI 适配器，用于确认 NPU/MCDM 等计算设备是否对 D3D12 可见。
    pub fn enumerate_adapters() -> Result<Vec<AdapterInfo>> {
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(dx_err)?;
            let mut adapters = Vec::new();
            let mut index = 0u32;
            while let Ok(adapter) = factory.EnumAdapters(index) {
                let adapter: IDXGIAdapter1 = adapter.cast().map_err(dx_err)?;
                let description = adapter.GetDesc1().map_err(dx_err)?;
                let name = String::from_utf16_lossy(&description.Description);
                let name = name.trim_end_matches('\0').to_string();
                adapters.push(AdapterInfo {
                    software: classify_software(description.VendorId, description.Flags, &name),
                    name,
                    vendor_id: description.VendorId,
                    device_id: description.DeviceId,
                    dedicated_memory: description.DedicatedVideoMemory as u64,
                });
                index += 1;
            }
            Ok(adapters)
        }
    }
}

/// 读取 DXCore 字符串属性。
unsafe fn dxcore_string(adapter: &IDXCoreAdapter, property: DXCoreAdapterProperty) -> Option<String> {
    let size = unsafe { adapter.GetPropertySize(property) }.ok()?;
    if size == 0 {
        return Some(String::new());
    }
    let mut bytes = vec![0u8; size];
    unsafe { adapter.GetProperty(property, size, bytes.as_mut_ptr().cast()) }.ok()?;
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

/// 读取 DXCore 的 `u64` 属性。
unsafe fn dxcore_u64(adapter: &IDXCoreAdapter, property: DXCoreAdapterProperty) -> Option<u64> {
    let size = unsafe { adapter.GetPropertySize(property) }.ok()?;
    if size < 8 {
        return None;
    }
    let mut value = 0u64;
    unsafe { adapter.GetProperty(property, 8, (&raw mut value).cast()) }.ok()?;
    Some(value)
}

impl Dx12Backend {
    /// 枚举 DXCore 计算适配器；NPU 走 MCDM，只在这里出现，不会出现在 DXGI 里。
    pub fn enumerate_compute_adapters() -> Result<Vec<ComputeAdapterInfo>> {
        unsafe {
            let factory: IDXCoreAdapterFactory = DXCoreCreateAdapterFactory().map_err(dx_err)?;
            let list: IDXCoreAdapterList =
                factory.CreateAdapterList::<IDXCoreAdapterList>(&[DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE]).map_err(dx_err)?;
            let mut adapters = Vec::new();
            for index in 0..list.GetAdapterCount() {
                let adapter: IDXCoreAdapter = list.GetAdapter(index).map_err(dx_err)?;
                adapters.push(ComputeAdapterInfo {
                    name: dxcore_string(&adapter, DriverDescription).unwrap_or_default(),
                    hardware_id: dxcore_string(&adapter, HardwareID).unwrap_or_default(),
                    dedicated_memory: dxcore_u64(&adapter, DedicatedAdapterMemory).unwrap_or(0),
                    d3d12_core_compute: adapter.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE),
                    d3d12_graphics: adapter.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS),
                });
            }
            Ok(adapters)
        }
    }
}

/// DirectX 12 backend with device-resident buffers and compute dispatch.
pub struct Dx12Backend {
    adapter_name: String,
    /// Description of the DXGI adapter this device was opened on.
    adapter_info: AdapterInfo,
    preview_pipelines: BTreeMap<u32, preview::Pipelines>,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    fence: ID3D12Fence,
    fence_value: u64,
    fence_event: HANDLE,
    buffers: BTreeMap<ResourceId, DeviceBuffer>,
    shared: BTreeMap<SharedBufferId, SharedBuffer>,
    next_shared: u64,
    strategies: WiredStrategies,
    /// Generic-program pipelines keyed by program hash, oldest first.
    program_cache: Vec<(u64, CachedProgram)>,
    program_hits: u64,
    program_misses: u64,
    /// Vertex-buffer raster pipeline, which only depends on the fixed shaders.
    vertex_raster_pipeline: Option<(ID3D12RootSignature, ID3D12PipelineState)>,
    /// Multisample count for the vertex-buffer raster path: 4, 2 or 1.
    raster_samples: u32,
    /// Last descriptor path label taken by a submit (for thin-gate assertions).
    last_descriptor_path: &'static str,
    /// Last sync path label taken by a submit (for thin-gate assertions).
    last_sync_path: &'static str,
    /// Last pipeline path label taken by a submit (for thin-gate assertions).
    last_pipeline_path: &'static str,
    info_queue: Option<ID3D12InfoQueue>,
}

/// Picks the highest multisample count the adapter supports for the vertex raster target.
/// 打开 D3D12 调试层与 GPU 校验，由 `BOOST_DX12_DEBUG` 控制。
///
/// 非法绑定、越界拷贝这类错误会在提交时以 HRESULT 返回，而不是让驱动在
/// `amdxc64.dll` 内部访问违规。
unsafe fn enable_debug_layer_if_requested() {
    if std::env::var_os("BOOST_DX12_DEBUG").is_none() {
        return;
    }
    let mut debug: Option<ID3D12Debug> = None;
    if unsafe { D3D12GetDebugInterface(&mut debug) }.is_ok() {
        if let Some(debug) = debug {
            unsafe {
                debug.EnableDebugLayer();
                if let Ok(gpu_validation) = debug.cast::<ID3D12Debug1>() {
                    gpu_validation.SetEnableGPUBasedValidation(true);
                }
            }
        }
    }
}

/// 取出信息队列里的错误；调试层关闭时返回 `None`。
unsafe fn take_validation_error(queue: &ID3D12InfoQueue) -> Option<String> {
    let count = unsafe { queue.GetNumStoredMessages() };
    let mut first = None;
    for index in 0..count {
        let mut length = 0usize;
        if unsafe { queue.GetMessage(index, None, &mut length) }.is_err() {
            continue;
        }
        let mut storage = vec![0u8; length];
        let message = storage.as_mut_ptr().cast::<D3D12_MESSAGE>();
        if unsafe { queue.GetMessage(index, Some(message), &mut length) }.is_err() {
            continue;
        }
        let message = unsafe { &*message };
        if first.is_none() && message.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
            let description = unsafe { std::slice::from_raw_parts(message.pDescription.cast::<u8>(), message.DescriptionByteLength) };
            first = Some(String::from_utf8_lossy(description).into_owned());
        }
    }
    unsafe { queue.ClearStoredMessages() };
    first
}

fn probe_raster_samples(device: &ID3D12Device) -> u32 {
    for samples in [4u32, 2] {
        let mut levels = D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleCount: samples,
            Flags: D3D12_MULTISAMPLE_QUALITY_LEVELS_FLAG_NONE,
            NumQualityLevels: 0,
        };
        let supported = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_MULTISAMPLE_QUALITY_LEVELS,
                std::ptr::from_mut(&mut levels).cast(),
                std::mem::size_of::<D3D12_FEATURE_DATA_MULTISAMPLE_QUALITY_LEVELS>() as u32,
            )
        };
        if supported.is_ok() && levels.NumQualityLevels > 0 {
            return samples;
        }
    }
    1
}

/// Converts premultiplied readback colour into straight RGBA.
///
/// The vertex raster blends source-alpha over a transparent target, so partial
/// coverage stores `colour * alpha`. Callers get the straight form the CPU and
/// SVG renderers produce.
fn unpremultiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha == 255 {
            continue;
        }
        if alpha == 0 {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 0;
            continue;
        }
        for channel in &mut pixel[..3] {
            let straight = (u32::from(*channel) * 255).div_ceil(alpha).min(255);
            *channel = straight as u8;
        }
    }
}

impl Dx12Backend {
    /// Opens the first hardware DXGI adapter and creates a Direct3D 12 device
    /// and queue.
    ///
    /// 软件适配器（WARP / Microsoft Basic Render Driver）会被拒绝：CI 的
    /// `windows-latest` 只有这类适配器，在它上面创建设备或提交计算会让进程
    /// 直接 `STATUS_ACCESS_VIOLATION`。需要软件适配器的宿主必须显式调用
    /// [`Self::new_allowing_software`]。
    pub fn new() -> Result<Self> {
        Self::open(false)
    }

    /// Opens a Direct3D 12 device, falling back to a software adapter
    /// (WARP / Microsoft Basic Render Driver) when no hardware adapter exists.
    ///
    /// 软件适配器只是尽力而为：提交可能很慢，甚至在驱动内部失败。
    pub fn new_allowing_software() -> Result<Self> {
        Self::open(true)
    }

    /// DXGI description of the adapter this device was opened on.
    pub fn adapter_info(&self) -> &AdapterInfo {
        &self.adapter_info
    }

    /// Why the driver took the device away, as a raw status code.
    ///
    /// A long render that loses its device reports the reason here; a caller
    /// that only sees a message cannot tell a timeout from a driver reset or an
    /// out-of-memory eviction. `None` means the device is still present, or that
    /// the driver refused to say.
    pub fn device_removed_reason(&self) -> Option<i32> {
        // SAFETY: the device handle is owned by `self` and stays valid for the
        // duration of the call.
        match unsafe { self.device.GetDeviceRemovedReason() } {
            Ok(()) => None,
            Err(error) => Some(error.code().0),
        }
    }

    fn open(allow_software: bool) -> Result<Self> {
        unsafe {
            enable_debug_layer_if_requested();
            let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(dx_err)?;
            let adapter = Self::pick_adapter(&factory, allow_software)?;
            let description = adapter.GetDesc1().map_err(dx_err)?;
            let length = description.Description.iter().position(|&v| v == 0).unwrap_or(description.Description.len());
            let adapter_name = String::from_utf16_lossy(&description.Description[..length]);
            let adapter_info = AdapterInfo {
                software: classify_software(description.VendorId, description.Flags, &adapter_name),
                name: adapter_name.clone(),
                vendor_id: description.VendorId,
                device_id: description.DeviceId,
                dedicated_memory: description.DedicatedVideoMemory as u64,
            };
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_1, &mut device)
                .or_else(|_| D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device))
                .map_err(dx_err)?;
            let device = device.ok_or_else(|| dx_err_msg("D3D12CreateDevice returned null"))?;
            let info_queue = if std::env::var_os("BOOST_DX12_DEBUG").is_some() { device.cast::<ID3D12InfoQueue>().ok() } else { None };

            let queue_desc = D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                Priority: 0,
                Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
                NodeMask: 0,
            };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&queue_desc).map_err(dx_err)?;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(dx_err)?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(dx_err)?;
            let fence_event = CreateEventW(None, false, false, None).map_err(dx_err)?;

            let features = FeatureSet::new()
                .with(Feature::Bindless)
                .with(Feature::DescriptorHeap)
                .with(Feature::DynamicRendering)
                .with(Feature::EnhancedBarriers);
            let strategies = WiredStrategies::from_features(&features);
            let raster_samples = probe_raster_samples(&device);

            Ok(Self {
                adapter_name,
                adapter_info,
                preview_pipelines: BTreeMap::new(),
                device,
                queue,
                allocator,
                fence,
                fence_value: 0,
                fence_event,
                buffers: BTreeMap::new(),
                shared: BTreeMap::new(),
                next_shared: 1,
                strategies,
                program_cache: Vec::new(),
                program_hits: 0,
                program_misses: 0,
                vertex_raster_pipeline: None,
                raster_samples,
                last_descriptor_path: "",
                last_sync_path: "",
                last_pipeline_path: "",
                info_queue,
            })
        }
    }

    /// Picks the first hardware adapter, or the first software adapter when
    /// `allow_software` is set.
    ///
    /// 只读 `DXGI_ADAPTER_DESC1`，被跳过的适配器不会创建任何设备，所以探测本身
    /// 不会触发崩溃路径。
    fn pick_adapter(factory: &IDXGIFactory4, allow_software: bool) -> Result<IDXGIAdapter1> {
        unsafe {
            let mut software = None;
            let mut index = 0u32;
            while let Ok(adapter) = factory.EnumAdapters(index) {
                index += 1;
                let adapter: IDXGIAdapter1 = adapter.cast().map_err(dx_err)?;
                let description = adapter.GetDesc1().map_err(dx_err)?;
                let name = String::from_utf16_lossy(&description.Description);
                let name = name.trim_end_matches('\0').to_string();
                if !classify_software(description.VendorId, description.Flags, &name) {
                    return Ok(adapter);
                }
                if software.is_none() {
                    software = Some((adapter, name));
                }
            }
            match software {
                Some((_, name)) if !allow_software => {
                    Err(dx_err_msg(format!("only the software adapter {name} is available; refusing to dispatch on it")))
                }
                Some((adapter, _)) => Ok(adapter),
                None => Err(dx_err_msg("no DXGI adapter is available for Direct3D 12")),
            }
        }
    }

    /// Degrade-chain strategies resolved when the backend opened.
    pub fn strategies(&self) -> WiredStrategies {
        self.strategies
    }

    /// Multisample count used by the vertex-buffer raster target: 4, 2 or 1.
    pub fn raster_samples(&self) -> u32 {
        self.raster_samples
    }

    /// Descriptor path label from the last submit that bound descriptors.
    pub fn last_descriptor_path(&self) -> &'static str {
        self.last_descriptor_path
    }

    /// Sync path label from the last submit that issued a barrier.
    pub fn last_sync_path(&self) -> &'static str {
        self.last_sync_path
    }

    /// Pipeline path label from the last submit that created a pipeline.
    pub fn last_pipeline_path(&self) -> &'static str {
        self.last_pipeline_path
    }

    /// Lookup counters of the generic-program pipeline cache.
    pub fn program_cache_stats(&self) -> ProgramCacheStats {
        ProgramCacheStats { hits: self.program_hits, misses: self.program_misses, entries: self.program_cache.len() }
    }

    /// Removes every cached generic-program pipeline.
    pub fn clear_program_cache(&mut self) {
        self.program_cache.clear();
    }

    fn mark_sync_path(&mut self) {
        self.last_sync_path = self.strategies.sync_label();
    }

    fn mark_descriptor_path(&mut self) {
        self.last_descriptor_path = self.strategies.descriptor_label();
    }

    fn mark_pipeline_path(&mut self) {
        self.last_pipeline_path = self.strategies.pipeline_label();
    }

    /// Allocate a `HEAP_FLAG_SHARED` buffer and return its id + Win32 NT handle for CUDA import.
    pub fn shared_alloc(&mut self, bytes: usize) -> Result<(SharedBufferId, isize)> {
        unsafe {
            let resource = self.create_buffer(
                bytes,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_HEAP_FLAG_SHARED,
            )?;
            let handle = self.device.CreateSharedHandle(&resource, None, 0x1000_0000u32, None).map_err(dx_err)?;
            let id = SharedBufferId(self.next_shared);
            self.next_shared += 1;
            self.shared.insert(id, SharedBuffer { resource, handle, bytes, state: D3D12_RESOURCE_STATE_COMMON });
            let zeros = vec![0u8; bytes];
            self.shared_upload(id, &zeros)?;
            Ok((id, handle.0 as isize))
        }
    }

    /// Upload host `f32` values into a shared buffer.
    pub fn shared_write_f32(&mut self, id: SharedBufferId, values: &[f32]) -> Result<()> {
        let bytes = values.len() * 4;
        let buf = self.shared.get(&id).ok_or_else(|| map_backend_err(BackendError(format!("shared buffer {} not allocated", id.0))))?;
        if buf.bytes != bytes {
            return Err(map_backend_err(BackendError(format!("shared buffer {} expected {} bytes, got {bytes}", id.0, buf.bytes))));
        }
        let mut host = Vec::with_capacity(bytes);
        for v in values {
            host.extend_from_slice(&v.to_le_bytes());
        }
        self.shared_upload(id, &host)
    }

    /// NT handle previously returned by [`shared_alloc`] (still owned by this backend).
    pub fn shared_nt_handle(&self, id: SharedBufferId) -> Result<isize> {
        let buf = self.shared.get(&id).ok_or_else(|| map_backend_err(BackendError(format!("shared buffer {} not allocated", id.0))))?;
        Ok(buf.handle.0 as isize)
    }

    /// Publish a shared buffer under a graph [`ResourceId`] so Fill/Copy can target it.
    pub fn publish_shared(&mut self, resource: ResourceId, shared: SharedBufferId) -> Result<()> {
        let buf = self.shared.get(&shared).ok_or_else(|| map_backend_err(BackendError(format!("shared buffer {} not allocated", shared.0))))?;
        if let Some(existing) = self.buffers.get(&resource) {
            if existing.bytes != buf.bytes {
                return Err(map_backend_err(BackendError(format!("resource {} size mismatch for shared publish", resource.0))));
            }
            return Ok(());
        }
        self.buffers.insert(resource, DeviceBuffer { resource: buf.resource.clone(), bytes: buf.bytes, capacity: buf.bytes, state: buf.state });
        Ok(())
    }

    fn shared_upload(&mut self, id: SharedBufferId, bytes: &[u8]) -> Result<()> {
        unsafe {
            let upload = self.create_buffer(
                bytes.len(),
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ_UPLOAD(),
                D3D12_HEAP_FLAG_NONE,
            )?;
            {
                let mut ptr = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
                upload.Unmap(0, None);
            }

            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None).map_err(dx_err)?;

            {
                let buf = self.shared.get_mut(&id).unwrap();
                transition(&list, &buf.resource, buf.state, D3D12_RESOURCE_STATE_COPY_DEST);
                buf.state = D3D12_RESOURCE_STATE_COPY_DEST;
                list.CopyBufferRegion(&buf.resource, 0, &upload, 0, bytes.len() as u64);
                transition(&list, &buf.resource, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
                buf.state = D3D12_RESOURCE_STATE_COMMON;
            }

            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()?;
            Ok(())
        }
    }

    /// Upload host `f32` values into an allocated device buffer.
    pub fn write_f32(&mut self, id: ResourceId, values: &[f32]) -> Result<()> {
        let bytes = values.len() * 4;
        let buf = self.buffers.get(&id).ok_or_else(|| map_backend_err(BackendError(format!("resource {} not allocated", id.0))))?;
        if buf.bytes != bytes {
            return Err(map_backend_err(BackendError(format!("resource {} expected {} bytes, got {bytes}", id.0, buf.bytes))));
        }
        let mut host = Vec::with_capacity(bytes);
        for v in values {
            host.extend_from_slice(&v.to_le_bytes());
        }
        self.upload(id, &host)
    }

    /// Download a device buffer as `f32` values.
    pub fn read_f32(&mut self, id: ResourceId) -> Result<Vec<f32>> {
        let bytes = self.buffers.get(&id).ok_or_else(|| map_backend_err(BackendError(format!("resource {} not allocated", id.0))))?.bytes;
        let host = self.readback(id, bytes)?;
        Ok(host.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
    }

    /// Download a device buffer as raw bytes (e.g. `R8G8B8A8` raster readback).
    pub fn read_u8(&mut self, id: ResourceId) -> Result<Vec<u8>> {
        let bytes = self.buffers.get(&id).ok_or_else(|| map_backend_err(BackendError(format!("resource {} not allocated", id.0))))?.bytes;
        self.readback(id, bytes)
    }

    /// Run every task on this backend. Caller must [`prepare`] and seed inputs first.
    pub fn run_prepared(&mut self, graph: &Graph) -> Result<()> {
        graph.validate().map_err(SchedulerError::from)?;
        let order = graph.tasks.topological_order().map_err(SchedulerError::from)?;
        for task_id in order {
            let task = graph.tasks.nodes.iter().find(|t| t.id == task_id).expect("task in order must exist");
            self.submit_task(graph, task)?;
        }
        Ok(())
    }

    fn upload(&mut self, id: ResourceId, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            self.buf_bytes(id)?;
            return Ok(());
        }
        unsafe {
            let upload = self.create_buffer(
                bytes.len(),
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ_UPLOAD(),
                D3D12_HEAP_FLAG_NONE,
            )?;
            {
                let mut ptr = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
                upload.Unmap(0, None);
            }

            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None).map_err(dx_err)?;

            {
                let buf = self.buffers.get_mut(&id).unwrap();
                transition(&list, &buf.resource, buf.state, D3D12_RESOURCE_STATE_COPY_DEST);
                buf.state = D3D12_RESOURCE_STATE_COPY_DEST;
                list.CopyBufferRegion(&buf.resource, 0, &upload, 0, bytes.len() as u64);
                transition(&list, &buf.resource, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
                buf.state = D3D12_RESOURCE_STATE_COMMON;
            }

            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()?;
            Ok(())
        }
    }

    fn readback(&mut self, id: ResourceId, bytes: usize) -> Result<Vec<u8>> {
        unsafe {
            // Read only the logical frame size. The underlying resource keeps
            // its largest capacity, but copying the whole allocation would
            // return stale pixels for a temporarily smaller graph.
            let readback = self.create_buffer(
                bytes,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_HEAP_FLAG_NONE,
            )?;

            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None).map_err(dx_err)?;

            {
                let buf = self.buffers.get_mut(&id).unwrap();
                transition(&list, &buf.resource, buf.state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                buf.state = D3D12_RESOURCE_STATE_COPY_SOURCE;
                list.CopyBufferRegion(&readback, 0, &buf.resource, 0, bytes as u64);
                transition(&list, &buf.resource, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON);
                buf.state = D3D12_RESOURCE_STATE_COMMON;
            }

            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()?;

            let mut ptr = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
            let mut out = vec![0u8; bytes];
            std::ptr::copy_nonoverlapping(ptr.cast(), out.as_mut_ptr(), bytes);
            readback.Unmap(0, None);
            Ok(out)
        }
    }

    fn create_buffer(
        &self,
        bytes: usize,
        heap_type: windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE,
        flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
        initial: D3D12_RESOURCE_STATES,
        heap_flags: D3D12_HEAP_FLAGS,
    ) -> Result<ID3D12Resource> {
        unsafe {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: heap_type,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 0,
                VisibleNodeMask: 0,
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: bytes.max(1) as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
            };
            let mut resource: Option<ID3D12Resource> = None;
            self.device.CreateCommittedResource(&heap, heap_flags, &desc, initial, None, &mut resource).map_err(dx_err)?;
            resource.ok_or_else(|| dx_err_msg("CreateCommittedResource returned null"))
        }
    }

    fn gpu_va(&self, id: ResourceId) -> Result<u64> {
        let buf = self.buffers.get(&id).ok_or_else(|| map_backend_err(BackendError(format!("resource {} not allocated", id.0))))?;
        Ok(unsafe { buf.resource.GetGPUVirtualAddress() })
    }

    fn run_copy(&mut self, task: &TaskNode) -> Result<()> {
        let src = resource_param(task, "src").map_err(map_backend_err)?;
        let dst = resource_param(task, "dst").map_err(map_backend_err)?;
        let src_bytes = self
            .buffers
            .get(&src)
            .map(|b| b.bytes)
            .ok_or_else(|| map_backend_err(BackendError(format!("resource {} not allocated", src.0))))?;
        let dst_bytes = self
            .buffers
            .get(&dst)
            .map(|b| b.bytes)
            .ok_or_else(|| map_backend_err(BackendError(format!("resource {} not allocated", dst.0))))?;
        if src_bytes != dst_bytes {
            return Err(map_backend_err(BackendError(format!("copy size mismatch: src {src_bytes} dst {dst_bytes}"))));
        }
        if src_bytes == 0 {
            return Ok(());
        }

        unsafe {
            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None).map_err(dx_err)?;

            let src_res = self.buffers.get(&src).unwrap().resource.clone();
            let dst_res = self.buffers.get(&dst).unwrap().resource.clone();
            {
                let src_buf = self.buffers.get_mut(&src).unwrap();
                transition(&list, &src_res, src_buf.state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                src_buf.state = D3D12_RESOURCE_STATE_COPY_SOURCE;
            }
            {
                let dst_buf = self.buffers.get_mut(&dst).unwrap();
                transition(&list, &dst_res, dst_buf.state, D3D12_RESOURCE_STATE_COPY_DEST);
                dst_buf.state = D3D12_RESOURCE_STATE_COPY_DEST;
            }
            list.CopyBufferRegion(&dst_res, 0, &src_res, 0, src_bytes as u64);
            {
                let src_buf = self.buffers.get_mut(&src).unwrap();
                transition(&list, &src_res, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON);
                src_buf.state = D3D12_RESOURCE_STATE_COMMON;
            }
            {
                let dst_buf = self.buffers.get_mut(&dst).unwrap();
                transition(&list, &dst_res, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
                dst_buf.state = D3D12_RESOURCE_STATE_COMMON;
            }

            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()
        }
    }

    fn run_fill(&mut self, task: &TaskNode) -> Result<()> {
        let dst = resource_param(task, "dst").map_err(map_backend_err)?;
        let _value = f32_param(task, "value").map_err(map_backend_err)?;
        let bytes = self
            .buffers
            .get(&dst)
            .map(|b| b.bytes)
            .ok_or_else(|| map_backend_err(BackendError(format!("resource {} not allocated", dst.0))))?;
        if bytes % 4 != 0 {
            return Err(map_backend_err(BackendError(format!("fill destination {} length {bytes} is not a multiple of 4", dst.0))));
        }
        if bytes == 0 {
            return Ok(());
        }
        let count = (bytes / 4) as u32;
        let program = program_from_task(task).map_err(|err| map_emit_err(err.to_string()))?;
        let dxbc = encode_shader(&program, TargetIsa::Dxbc).map(|module| module.bytes).map_err(|err| map_emit_err(err.to_string()))?;
        self.mark_pipeline_path();
        let (root, pso) = self.create_fill_pso(&dxbc)?;
        let dst_va = self.gpu_va(dst)?;
        self.mark_sync_path();
        self.mark_descriptor_path();

        unsafe {
            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, Some(&pso)).map_err(dx_err)?;

            {
                let buf = self.buffers.get_mut(&dst).unwrap();
                transition(&list, &buf.resource, buf.state, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                buf.state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            }

            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.SetComputeRoot32BitConstant(0, count, 0);
            list.SetComputeRootUnorderedAccessView(1, dst_va);
            let groups = count.div_ceil(64).max(1);
            list.Dispatch(groups, 1, 1);

            {
                let buf = self.buffers.get_mut(&dst).unwrap();
                transition(&list, &buf.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
                buf.state = D3D12_RESOURCE_STATE_COMMON;
            }

            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()
        }
    }

    fn run_matmul(&mut self, task: &TaskNode) -> Result<()> {
        let a = resource_param(task, "a").map_err(map_backend_err)?;
        let b = resource_param(task, "b").map_err(map_backend_err)?;
        let out = resource_param(task, "out").map_err(map_backend_err)?;
        let m = u32_param(task, "m").map_err(map_backend_err)?;
        let n = u32_param(task, "n").map_err(map_backend_err)?;
        let k = u32_param(task, "k").map_err(map_backend_err)?;
        expect_bytes(a, self.buf_bytes(a)?, (m as usize) * (k as usize) * 4)?;
        expect_bytes(b, self.buf_bytes(b)?, (k as usize) * (n as usize) * 4)?;
        expect_bytes(out, self.buf_bytes(out)?, (m as usize) * (n as usize) * 4)?;

        let program = program_from_task(task).map_err(|err| map_emit_err(err.to_string()))?;
        let dxbc = encode_shader(&program, TargetIsa::Dxbc).map(|module| module.bytes).map_err(|err| map_emit_err(err.to_string()))?;
        self.mark_pipeline_path();
        let (root, pso) = self.create_matmul_pso(&dxbc)?;
        let a_va = self.gpu_va(a)?;
        let b_va = self.gpu_va(b)?;
        let out_va = self.gpu_va(out)?;
        self.mark_sync_path();
        self.mark_descriptor_path();

        unsafe {
            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, Some(&pso)).map_err(dx_err)?;

            for id in [a, b] {
                let buf = self.buffers.get_mut(&id).unwrap();
                transition(&list, &buf.resource, buf.state, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                buf.state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
            }
            {
                let buf = self.buffers.get_mut(&out).unwrap();
                transition(&list, &buf.resource, buf.state, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                buf.state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            }

            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let constants = [m, n, k, 0u32];
            list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, a_va);
            list.SetComputeRootShaderResourceView(2, b_va);
            list.SetComputeRootUnorderedAccessView(3, out_va);
            let groups = (m * n).div_ceil(64).max(1);
            list.Dispatch(groups, 1, 1);

            for id in [a, b, out] {
                let buf = self.buffers.get_mut(&id).unwrap();
                let before = buf.state;
                transition(&list, &buf.resource, before, D3D12_RESOURCE_STATE_COMMON);
                buf.state = D3D12_RESOURCE_STATE_COMMON;
            }

            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()
        }
    }

    /// Dispatch a serialized generic UCF program over its output buffer.
    ///
    /// Params: `program` (serialized UCF body with its hash), `output` (result
    /// buffer), `buffer_{n}` for every input resource the program reads,
    /// optional `uniform_{n}` scalars, and explicit dispatch dimensions.
    ///
    /// Uniforms travel as 32-bit root constants with the same layout the SPIR-V
    /// push-constant path uses: constant `0` is the dispatch count and constant
    /// `n + 1` is uniform slot `n`.
    fn run_program_task(&mut self, task: &TaskNode) -> Result<()> {
        let (version, expected_hash, body) = match task.params.get("program") {
            Some(ParamValue::Program { version, hash, body }) => (*version, *hash, body),
            _ => return Err(map_backend_err(BackendError("Dispatch requires a serialized generic UCF program".into()))),
        };
        if version != 1 {
            return Err(map_backend_err(BackendError(format!("unsupported generic UCF program version {version}"))));
        }
        let program: Program =
            serde_json::from_str(body).map_err(|error| map_backend_err(BackendError(format!("invalid generic UCF program body: {error}"))))?;
        let actual_hash = program_hash(&program);
        if actual_hash != expected_hash {
            return Err(map_backend_err(BackendError(format!(
                "generic UCF program hash mismatch: expected {expected_hash}, got {actual_hash}"
            ))));
        }

        let output = resource_param(task, "output").map_err(map_backend_err)?;
        let bytes = self.buf_bytes(output)?;
        if bytes == 0 || bytes % 4 != 0 {
            return Err(map_backend_err(BackendError(format!("generic UCF output resource {} must contain 4-byte scalar elements", output.0))));
        }
        let output_count =
            u32::try_from(bytes / 4).map_err(|_| map_backend_err(BackendError("generic UCF output element count exceeds u32".into())))?;
        let dispatch_count = match task.dispatch {
            hardware_types::Dispatch::Explicit { x, y, z } => x
                .checked_mul(y)
                .and_then(|value| value.checked_mul(z))
                .ok_or_else(|| map_backend_err(BackendError("generic UCF dispatch dimensions overflow".into())))?,
            hardware_types::Dispatch::Auto => {
                return Err(map_backend_err(BackendError("generic UCF dispatch requires explicit dimensions".into())));
            }
        };
        if dispatch_count > output_count {
            return Err(map_backend_err(BackendError(format!(
                "generic UCF dispatch count {dispatch_count} exceeds output capacity {output_count}"
            ))));
        }

        let mut reads = Vec::new();
        let mut writes = Vec::new();
        let bindings = hardware_emitter::program_bindings(&program);
        for resource in &bindings.reads {
            let key = format!("buffer_{resource}");
            let id = resource_param(task, &key).map_err(map_backend_err)?;
            let input_bytes = self.buf_bytes(id)?;
            if input_bytes == 0 {
                return Err(map_backend_err(BackendError(format!(
                    "generic UCF read binding {} is empty; a raw SRV would let the shader read out of bounds",
                    id.0
                ))));
            }
            if input_bytes % 4 != 0 {
                return Err(map_backend_err(BackendError(format!("generic UCF resource {} must contain 4-byte scalar elements", id.0))));
            }
            reads.push(id);
        }
        for resource in &bindings.writes {
            let key = format!("buffer_{resource}");
            let id = resource_param(task, &key).map_err(map_backend_err)?;
            let output_bytes = self.buf_bytes(id)?;
            if output_bytes % 4 != 0 {
                return Err(map_backend_err(BackendError(format!("generic UCF resource {} must contain 4-byte scalar elements", id.0))));
            }
            let capacity = output_bytes / 4;
            if capacity < dispatch_count as usize {
                return Err(map_backend_err(BackendError(format!(
                    "generic UCF write binding {} holds {capacity} elements but the dispatch writes {dispatch_count}; \
                     a raw UAV write past the end corrupts driver memory",
                    id.0
                ))));
            }
            writes.push(id);
        }

        let uniforms = hardware_emitter::program_uniform_count(&program);
        let mut constants = vec![dispatch_count];
        for slot in 0..uniforms {
            let value = match task.params.get(&format!("uniform_{slot}")) {
                Some(ParamValue::F64(value)) => (*value as f32).to_bits(),
                Some(ParamValue::I64(value)) => (*value as f32).to_bits(),
                Some(other) => {
                    return Err(map_backend_err(BackendError(format!("uniform_{slot} must be numeric, got {other:?}"))));
                }
                None => 0,
            };
            constants.push(value);
        }
        if constants.len() > 64 {
            return Err(map_backend_err(BackendError(format!(
                "generic UCF program needs {} root constants, the Direct3D 12 limit is 64",
                constants.len()
            ))));
        }

        // The program hash covers the binding shape, so one cache key per body
        // is enough: root constant count and resource registers follow from it.
        let mut params = Vec::with_capacity(reads.len() + writes.len() + 2);
        params.push(root_constants(0, constants.len() as u32));
        params.push(root_uav(0));
        params.extend((0..reads.len()).map(|slot| root_srv(slot as u32)));
        params.extend((0..writes.len()).map(|slot| root_uav(slot as u32 + 1)));

        self.mark_pipeline_path();
        let (root, pso) = match self.program_cache.iter().position(|(key, _)| *key == expected_hash) {
            Some(index) => {
                self.program_hits += 1;
                let entry = self.program_cache.remove(index);
                let pipeline = (entry.1.root.clone(), entry.1.pso.clone());
                self.program_cache.push(entry);
                pipeline
            }
            None => {
                self.program_misses += 1;
                let dxbc = encode_program(&program, "hardware_program_main", TargetIsa::Dxbc, CodegenOptions::default())
                    .map(|module| module.bytes)
                    .map_err(|error| map_emit_err(error.to_string()))?;
                let (root, pso) = self.create_compute_pso(&dxbc, &params)?;
                if self.program_cache.len() == PROGRAM_CACHE_CAPACITY {
                    self.program_cache.remove(0);
                }
                self.program_cache.push((expected_hash, CachedProgram { root: root.clone(), pso: pso.clone() }));
                (root, pso)
            }
        };
        let output_va = self.gpu_va(output)?;
        let read_vas = reads.iter().map(|id| self.gpu_va(*id)).collect::<Result<Vec<_>>>()?;
        let write_vas = writes.iter().map(|id| self.gpu_va(*id)).collect::<Result<Vec<_>>>()?;
        self.mark_sync_path();
        self.mark_descriptor_path();

        unsafe {
            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, Some(&pso)).map_err(dx_err)?;

            for id in &reads {
                let buf = self.buffers.get_mut(id).unwrap();
                transition(&list, &buf.resource, buf.state, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                buf.state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
            }
            for id in writes.iter().chain(std::iter::once(&output)) {
                let buf = self.buffers.get_mut(id).unwrap();
                transition(&list, &buf.resource, buf.state, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                buf.state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            }

            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, output_va);
            for (slot, va) in read_vas.iter().enumerate() {
                list.SetComputeRootShaderResourceView(2 + slot as u32, *va);
            }
            for (slot, va) in write_vas.iter().enumerate() {
                list.SetComputeRootUnorderedAccessView(2 + reads.len() as u32 + slot as u32, *va);
            }
            let groups = dispatch_count.div_ceil(WORKGROUP_SIZE).max(1);
            list.Dispatch(groups, 1, 1);

            for id in reads.iter().chain(writes.iter()).chain(std::iter::once(&output)) {
                let buf = self.buffers.get_mut(id).unwrap();
                let before = buf.state;
                transition(&list, &buf.resource, before, D3D12_RESOURCE_STATE_COMMON);
                buf.state = D3D12_RESOURCE_STATE_COMMON;
            }

            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()
        }
    }

    /// Rasterize into an R8G8B8A8 RT and copy packed pixels into buffer `dst`.
    ///
    /// Params: `dst`, `width`, `height`, optional `r`/`g`/`b`/`a` in `0..1`,
    /// optional `draw` = `clear` (default) or `tri` (yellow NDC triangle after clear).
    fn run_raster(&mut self, task: &TaskNode) -> Result<()> {
        let dst = resource_param(task, "dst").map_err(map_backend_err)?;
        let width = u32_param(task, "width").map_err(map_backend_err)?;
        let height = u32_param(task, "height").map_err(map_backend_err)?;
        if width == 0 || height == 0 {
            return Err(map_backend_err(BackendError("raster width/height must be > 0".into())));
        }
        let draw = str_param(task, "draw").unwrap_or("clear");
        if draw != "clear" && draw != "tri" {
            return Err(map_backend_err(BackendError(format!("raster draw must be `clear` or `tri`, got `{draw}`"))));
        }
        let r = f32_param(task, "r").unwrap_or(0.0);
        let g = f32_param(task, "g").unwrap_or(0.0);
        let b = f32_param(task, "b").unwrap_or(0.0);
        let a = f32_param(task, "a").unwrap_or(1.0);
        let need = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| map_backend_err(BackendError("raster size overflow".into())))?;
        let dst_bytes = self.buf_bytes(dst)?;
        if dst_bytes < need {
            return Err(map_backend_err(BackendError(format!("raster destination {} has {dst_bytes} bytes, need at least {need}", dst.0))));
        }

        let tri_shaders = if draw == "tri" { Some(emit_raster_tri_dxbc().map_err(map_emit_err)?) } else { None };

        unsafe {
            let clear = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 { Color: [r, g, b, a] },
            };
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 0,
                VisibleNodeMask: 0,
            };
            let rt_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: width as u64,
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            };
            let mut rt: Option<ID3D12Resource> = None;
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &rt_desc, D3D12_RESOURCE_STATE_RENDER_TARGET, Some(&clear), &mut rt)
                .map_err(dx_err)?;
            let rt = rt.ok_or_else(|| dx_err_msg("raster RT CreateCommittedResource null"))?;

            let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            };
            let rtv_heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&heap_desc).map_err(dx_err)?;
            let rtv: D3D12_CPU_DESCRIPTOR_HANDLE = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            self.device.CreateRenderTargetView(&rt, None, rtv);

            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut row_count = 0u32;
            let mut row_size = 0u64;
            let mut total = 0u64;
            self.device.GetCopyableFootprints(
                &rt_desc,
                0,
                1,
                0,
                Some(&mut footprint),
                Some(&mut row_count),
                Some(&mut row_size),
                Some(&mut total),
            );
            let staging = self.create_buffer(
                total as usize,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_HEAP_FLAG_NONE,
            )?;

            let graphics = match &tri_shaders {
                Some(shaders) => {
                    self.mark_pipeline_path();
                    Some(self.create_graphics_tri_pso(&shaders.vs, &shaders.ps)?)
                }
                None => None,
            };
            self.mark_sync_path();

            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None).map_err(dx_err)?;

            list.ClearRenderTargetView(rtv, &[r, g, b, a], None);
            if let Some((root, pso)) = &graphics {
                let viewport =
                    D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: width as f32, Height: height as f32, MinDepth: 0.0, MaxDepth: 1.0 };
                let scissor = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
                list.OMSetRenderTargets(1, Some(&rtv), false, None);
                list.RSSetViewports(&[viewport]);
                list.RSSetScissorRects(&[scissor]);
                list.SetGraphicsRootSignature(root);
                list.SetPipelineState(pso);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                list.DrawInstanced(3, 1, 0, 0);
            }
            transition(&list, &rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
            let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(rt.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(staging.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            copy_texture_region(&list, &mut dst_loc, &mut src_loc, None);
            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()?;

            let mut ptr = std::ptr::null_mut();
            staging.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
            let mut pixels = vec![0u8; need];
            let row_pitch = footprint.Footprint.RowPitch as usize;
            for y in 0..height as usize {
                let src_row = ptr.cast::<u8>().add(y * row_pitch);
                let dst_row = pixels.as_mut_ptr().add(y * (width as usize) * 4);
                std::ptr::copy_nonoverlapping(src_row, dst_row, (width as usize) * 4);
            }
            staging.Unmap(0, None);

            self.upload(dst, &pixels)
        }
    }

    /// Rasterize a triangle list from a host vertex buffer into an offscreen RGBA8 target.
    ///
    /// Vertices are `POSITION` (pixels, top-left origin) plus `COLOR`, drawn with
    /// a viewport-sized root constant. The target is cleared to transparent black
    /// and the readback returns `width * height * 4` tightly packed bytes. An empty
    /// vertex buffer is rejected instead of producing a blank frame.
    pub fn draw_vertex_buffer(&mut self, vertices: &[Vertex], width: u32, height: u32) -> Result<Vec<u8>> {
        if vertices.is_empty() {
            return Err(map_backend_err(BackendError("vertex buffer is empty".into())));
        }
        if width == 0 || height == 0 {
            return Err(map_backend_err(BackendError("raster width/height must be > 0".into())));
        }
        let need = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| map_backend_err(BackendError("raster size overflow".into())))?;

        let shaders = emit_vertex_raster_dxbc().map_err(map_emit_err)?;
        let mut host = Vec::with_capacity(vertices.len() * VERTEX_STRIDE as usize);
        for vertex in vertices {
            for value in vertex.position {
                host.extend_from_slice(&value.to_le_bytes());
            }
            for value in vertex.color {
                host.extend_from_slice(&value.to_le_bytes());
            }
        }

        unsafe {
            let upload = self.create_buffer(
                host.len(),
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ_UPLOAD(),
                D3D12_HEAP_FLAG_NONE,
            )?;
            {
                let mut ptr = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                std::ptr::copy_nonoverlapping(host.as_ptr(), ptr.cast(), host.len());
                upload.Unmap(0, None);
            }

            let clear = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 { Color: [0.0, 0.0, 0.0, 0.0] },
            };
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 0,
                VisibleNodeMask: 0,
            };
            let samples = self.raster_samples.max(1);
            let rt_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: width as u64,
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            };
            let mut rt: Option<ID3D12Resource> = None;
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &rt_desc, D3D12_RESOURCE_STATE_RENDER_TARGET, Some(&clear), &mut rt)
                .map_err(dx_err)?;
            let rt = rt.ok_or_else(|| dx_err_msg("vertex raster RT CreateCommittedResource null"))?;

            let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            };
            let rtv_heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&heap_desc).map_err(dx_err)?;
            let rtv: D3D12_CPU_DESCRIPTOR_HANDLE = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            self.device.CreateRenderTargetView(&rt, None, rtv);

            // Multisampled frames are resolved into a single-sample texture before the
            // readback copy, so the staging footprint always describes a plain image.
            let single_desc =
                D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Flags: D3D12_RESOURCE_FLAG_NONE, ..rt_desc };
            let resolved = if samples > 1 {
                let mut resource: Option<ID3D12Resource> = None;
                self.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &single_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut resource)
                    .map_err(dx_err)?;
                Some(resource.ok_or_else(|| dx_err_msg("vertex raster resolve CreateCommittedResource null"))?)
            }
            else {
                None
            };
            let copy_desc = if resolved.is_some() { &single_desc } else { &rt_desc };

            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut row_count = 0u32;
            let mut row_size = 0u64;
            let mut total = 0u64;
            self.device.GetCopyableFootprints(
                copy_desc,
                0,
                1,
                0,
                Some(&mut footprint),
                Some(&mut row_count),
                Some(&mut row_size),
                Some(&mut total),
            );
            let staging = self.create_buffer(
                total as usize,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_HEAP_FLAG_NONE,
            )?;

            self.mark_pipeline_path();
            let (root, pso) = match self.vertex_raster_pipeline.clone() {
                Some(cached) => cached,
                None => {
                    let created = self.create_vertex_raster_pso(&shaders.vs, &shaders.ps)?;
                    self.vertex_raster_pipeline = Some((created.0.clone(), created.1.clone()));
                    created
                }
            };
            self.mark_sync_path();

            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None).map_err(dx_err)?;

            list.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0], None);
            let viewport =
                D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: width as f32, Height: height as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            let scissor = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.RSSetViewports(&[viewport]);
            list.RSSetScissorRects(&[scissor]);
            list.SetGraphicsRootSignature(&root);
            list.SetPipelineState(&pso);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: upload.GetGPUVirtualAddress(),
                SizeInBytes: host.len() as u32,
                StrideInBytes: VERTEX_STRIDE,
            };
            list.IASetVertexBuffers(0, Some(&[view]));
            let size = [width as f32, height as f32];
            list.SetGraphicsRoot32BitConstants(0, size.len() as u32, size.as_ptr().cast(), 0);
            list.DrawInstanced(vertices.len() as u32, 1, 0, 0);

            let copy_source = match &resolved {
                Some(resolve) => {
                    transition(&list, &rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_RESOLVE_SOURCE);
                    transition(&list, resolve, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RESOLVE_DEST);
                    list.ResolveSubresource(resolve, 0, &rt, 0, DXGI_FORMAT_R8G8B8A8_UNORM);
                    transition(&list, resolve, D3D12_RESOURCE_STATE_RESOLVE_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
                    resolve.clone()
                }
                None => {
                    transition(&list, &rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
                    rt.clone()
                }
            };
            let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(copy_source)),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(staging.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            copy_texture_region(&list, &mut dst_loc, &mut src_loc, None);
            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()?;

            let mut ptr = std::ptr::null_mut();
            staging.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
            let mut pixels = vec![0u8; need];
            let row_pitch = footprint.Footprint.RowPitch as usize;
            for y in 0..height as usize {
                let src_row = ptr.cast::<u8>().add(y * row_pitch);
                let dst_row = pixels.as_mut_ptr().add(y * (width as usize) * 4);
                std::ptr::copy_nonoverlapping(src_row, dst_row, (width as usize) * 4);
            }
            staging.Unmap(0, None);
            unpremultiply(&mut pixels);
            Ok(pixels)
        }
    }

    fn create_graphics_tri_pso(&self, vs: &[u8], ps: &[u8]) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
        let layout = D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: std::ptr::null(), NumElements: 0 };
        self.create_graphics_pso(vs, ps, &[], layout, 1)
    }

    /// PSO for the vertex-buffer path: `POSITION` + `COLOR` in slot 0, one root constant pair.
    fn create_vertex_raster_pso(&self, vs: &[u8], ps: &[u8]) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
        let layout = [
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"POSITION\0".as_ptr()),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 0,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"COLOR\0".as_ptr()),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 8,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
        ];
        let desc = D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: layout.as_ptr(), NumElements: layout.len() as u32 };
        self.create_graphics_pso(vs, ps, &[root_constants(0, 2)], desc, self.raster_samples)
    }

    fn create_graphics_pso(
        &self,
        vs: &[u8],
        ps: &[u8],
        params: &[D3D12_ROOT_PARAMETER],
        input_layout: D3D12_INPUT_LAYOUT_DESC,
        samples: u32,
    ) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
        unsafe {
            // A shader that consumes vertex attributes only accepts a root signature
            // created with the input assembler flag.
            let flags = if input_layout.NumElements == 0 {
                D3D12_ROOT_SIGNATURE_FLAG_NONE
            }
            else {
                D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
            };
            let root_desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: if params.is_empty() { std::ptr::null() } else { params.as_ptr() },
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: flags,
            };
            let mut blob = None;
            let mut error_blob = None;
            D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error_blob)).map_err(dx_err)?;
            let blob = blob.ok_or_else(|| dx_err_msg("graphics root signature serialize null"))?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize());
            let root: ID3D12RootSignature = self.device.CreateRootSignature(0, bytes).map_err(dx_err)?;

            let mut rtv_formats = [DXGI_FORMAT_UNKNOWN; 8];
            rtv_formats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
            let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
                BlendState: D3D12_BLEND_DESC {
                    AlphaToCoverageEnable: false.into(),
                    IndependentBlendEnable: false.into(),
                    RenderTarget: std::mem::zeroed(),
                },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    FrontCounterClockwise: false.into(),
                    DepthBias: 0,
                    DepthBiasClamp: 0.0,
                    SlopeScaledDepthBias: 0.0,
                    DepthClipEnable: true.into(),
                    MultisampleEnable: false.into(),
                    AntialiasedLineEnable: false.into(),
                    ForcedSampleCount: 0,
                    ConservativeRaster: windows::Win32::Graphics::Direct3D12::D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
                },
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC { DepthEnable: false.into(), ..Default::default() },
                InputLayout: input_layout,
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: rtv_formats,
                SampleDesc: DXGI_SAMPLE_DESC { Count: samples.max(1), Quality: 0 },
                ..Default::default()
            };
            // Source-alpha blending over a transparent target. With no destination
            // coverage the stored colour is premultiplied; the vertex-buffer readback
            // divides it back out so callers always see straight RGBA.
            let target = &mut pso_desc.BlendState.RenderTarget[0];
            target.BlendEnable = true.into();
            target.SrcBlend = D3D12_BLEND_SRC_ALPHA;
            target.DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
            target.BlendOp = D3D12_BLEND_OP_ADD;
            target.SrcBlendAlpha = D3D12_BLEND_ONE;
            target.DestBlendAlpha = D3D12_BLEND_INV_SRC_ALPHA;
            target.BlendOpAlpha = D3D12_BLEND_OP_ADD;
            target.LogicOpEnable = false.into();
            target.LogicOp = windows::Win32::Graphics::Direct3D12::D3D12_LOGIC_OP_NOOP;
            target.RenderTargetWriteMask = 0x0f;

            let pso: ID3D12PipelineState = self.device.CreateGraphicsPipelineState(&pso_desc).map_err(dx_err)?;
            release_pso_root_signature(&mut pso_desc);
            Ok((root, pso))
        }
    }

    fn buf_bytes(&self, id: ResourceId) -> Result<usize> {
        self.buffers.get(&id).map(|b| b.bytes).ok_or_else(|| map_backend_err(BackendError(format!("resource {} not allocated", id.0))))
    }

    fn create_fill_pso(&self, dxbc: &[u8]) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
        let params = [root_constants(0, 1), root_uav(0)];
        self.create_compute_pso(dxbc, &params)
    }

    fn create_matmul_pso(&self, dxbc: &[u8]) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
        let params = [root_constants(0, 4), root_srv(0), root_srv(1), root_uav(0)];
        self.create_compute_pso(dxbc, &params)
    }

    fn create_compute_pso(&self, dxbc: &[u8], params: &[D3D12_ROOT_PARAMETER]) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
        unsafe {
            let root_desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            };
            let mut blob = None;
            let mut error_blob = None;
            D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error_blob)).map_err(dx_err)?;
            let blob = blob.ok_or_else(|| dx_err_msg("D3D12SerializeRootSignature returned null"))?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize());
            let root: ID3D12RootSignature = self.device.CreateRootSignature(0, bytes).map_err(dx_err)?;

            let cs = D3D12_SHADER_BYTECODE { pShaderBytecode: dxbc.as_ptr().cast(), BytecodeLength: dxbc.len() };
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                CS: cs,
                NodeMask: 0,
                CachedPSO: Default::default(),
                Flags: Default::default(),
            };
            let pso = self.device.CreateComputePipelineState(&desc).map_err(dx_err)?;
            std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
            Ok((root, pso))
        }
    }

    fn signal_fence(&mut self) -> Result<()> {
        unsafe {
            self.fence_value += 1;
            self.queue.Signal(&self.fence, self.fence_value).map_err(dx_err)?;
            if self.fence.GetCompletedValue() < self.fence_value {
                self.fence.SetEventOnCompletion(self.fence_value, self.fence_event).map_err(dx_err)?;
                let wait = WaitForSingleObject(self.fence_event, INFINITE);
                if wait != WAIT_OBJECT_0 {
                    return Err(dx_err_msg("fence wait failed"));
                }
            }
            if let Err(error) = self.device.GetDeviceRemovedReason() {
                return Err(dx_err_msg(format!("Direct3D 12 device removed (TDR or page fault): {error}")));
            }
            if let Some(queue) = &self.info_queue {
                if let Some(message) = take_validation_error(queue) {
                    return Err(dx_err_msg(format!("Direct3D 12 validation error: {message}")));
                }
            }
            Ok(())
        }
    }
}

// D3D12 COM interfaces and the fence event are owned here and used on the submit thread.
unsafe impl Send for Dx12Backend {}
unsafe impl Sync for Dx12Backend {}

impl Drop for Dx12Backend {
    fn drop(&mut self) {
        unsafe {
            let shared = std::mem::take(&mut self.shared);
            for (_, buf) in shared {
                let _ = CloseHandle(buf.handle);
            }
            let _ = CloseHandle(self.fence_event);
        }
    }
}

impl Default for Dx12Backend {
    fn default() -> Self {
        Self::new().expect("DX12 device initialization failed")
    }
}

impl Backend for Dx12Backend {
    fn name(&self) -> &str {
        "dx12"
    }

    fn features(&self) -> FeatureSet {
        FeatureSet::new().with(Feature::Bindless).with(Feature::DescriptorHeap).with(Feature::DynamicRendering).with(Feature::EnhancedBarriers)
    }

    fn prepare(&mut self, graph: &Graph) -> Result<()> {
        for node in &graph.resources.nodes {
            let bytes = node
                .byte_size
                .ok_or_else(|| map_backend_err(BackendError(format!("resource {} needs byte_size for dx12 backend", node.id.0))))?
                as usize;
            if let Some(existing) = self.buffers.get_mut(&node.id) {
                if existing.capacity >= bytes {
                    // Resource ids identify operator slots, and a compositor
                    // alternates between world-size and output-size frames.
                    // Keep the largest allocation and track the current graph
                    // size separately: destroying and recreating these every
                    // few operations churns committed memory and makes device
                    // memory grow without improving throughput.
                    existing.bytes = bytes;
                    continue;
                }
                self.buffers.remove(&node.id);
            }
            let resource = self.create_buffer(
                bytes,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_HEAP_FLAG_NONE,
            )?;
            // Zero-initialize via upload of zeros.
            self.buffers.insert(node.id, DeviceBuffer { resource, bytes, capacity: bytes, state: D3D12_RESOURCE_STATE_COMMON });
            let zeros = vec![0u8; bytes];
            self.upload(node.id, &zeros)?;
        }
        Ok(())
    }

    fn submit_task(&mut self, _graph: &Graph, task: &TaskNode) -> Result<()> {
        match &task.kind {
            TaskKind::Copy => self.run_copy(task),
            TaskKind::Fill => self.run_fill(task),
            TaskKind::MatMul => self.run_matmul(task),
            TaskKind::Dispatch => self.run_program_task(task),
            TaskKind::Raster => self.run_raster(task),
            TaskKind::RtTrace => Err(map_backend_err(BackendError("ray tracing is not in the dx12 thin gate".into()))),
            other => Err(map_backend_err(BackendError(format!("dx12 backend does not implement {other:?}")))),
        }
    }

    fn flush(&mut self) -> Result<()> {
        // Per-submit fence waits already drain the queue; flush is a no-op barrier.
        Ok(())
    }
}

fn root_constants(shader_register: u32, num: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: shader_register, RegisterSpace: 0, Num32BitValues: num },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn root_uav(shader_register: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: shader_register, RegisterSpace: 0 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn root_srv(shader_register: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: shader_register, RegisterSpace: 0 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn transition(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) {
    if before == after {
        return;
    }
    let mut barriers = [D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }];
    unsafe {
        list.ResourceBarrier(&barriers);
        // The generated struct stores its COM pointer in ManuallyDrop, so the
        // temporary reference cloned above is not released by ordinary Rust
        // cleanup. Releasing it here matters: a frame issues several barriers,
        // and leaking one resource reference per barrier keeps every replaced
        // allocation alive until the process runs out of committed memory.
        let transition = &mut *barriers[0].Anonymous.Transition;
        std::mem::ManuallyDrop::drop(&mut transition.pResource);
    }
}

/// Issues one texture-region copy and releases the COM references held inside
/// the generated `D3D12_TEXTURE_COPY_LOCATION` structs.
///
/// Their `pResource` field is a `ManuallyDrop<Option<ID3D12Resource>>`, so a
/// location built from `resource.clone()` never releases that clone on scope
/// exit. Every leaked reference kept a readback staging buffer and the colour
/// target of a finished frame alive for the rest of the process, which is the
/// per-frame committed-memory growth observed on the offscreen path.
unsafe fn copy_texture_region(
    list: &ID3D12GraphicsCommandList,
    dst: &mut D3D12_TEXTURE_COPY_LOCATION,
    src: &mut D3D12_TEXTURE_COPY_LOCATION,
    source_box: Option<*const windows::Win32::Graphics::Direct3D12::D3D12_BOX>,
) {
    unsafe {
        list.CopyTextureRegion(dst, 0, 0, 0, src, source_box);
        std::mem::ManuallyDrop::drop(&mut dst.pResource);
        std::mem::ManuallyDrop::drop(&mut src.pResource);
    }
}

/// Releases the `pRootSignature` clone stored in a pipeline-state description
/// once the pipeline object has been created.
unsafe fn release_pso_root_signature(desc: &mut D3D12_GRAPHICS_PIPELINE_STATE_DESC) {
    unsafe {
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
    }
}

/// Upload heaps start in `GENERIC_READ`.
#[allow(non_snake_case)]
fn D3D12_RESOURCE_STATE_GENERIC_READ_UPLOAD() -> D3D12_RESOURCE_STATES {
    windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_GENERIC_READ
}

fn expect_bytes(id: ResourceId, have: usize, need: usize) -> Result<()> {
    if have != need {
        return Err(map_backend_err(BackendError(format!("resource {} has {have} bytes, expected {need}", id.0))));
    }
    Ok(())
}

fn dx_err(error: windows::core::Error) -> SchedulerError {
    SchedulerError::BackendHresult { backend: "dx12".into(), message: error.to_string(), hresult: error.code().0 }
}

fn dx_err_msg(message: impl Into<String>) -> SchedulerError {
    SchedulerError::Backend("dx12".into(), message.into())
}

use windows::Win32::Graphics::DXCore::{
    DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE, DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS, DXCoreAdapterProperty, DXCoreCreateAdapterFactory,
    DedicatedAdapterMemory, DriverDescription, HardwareID, IDXCoreAdapter, IDXCoreAdapterFactory, IDXCoreAdapterList,
};

fn map_emit_err(error: String) -> SchedulerError {
    SchedulerError::Backend("dx12".into(), error)
}

fn map_backend_err(error: BackendError) -> SchedulerError {
    SchedulerError::Backend("dx12".into(), error.0)
}

/// Bytes per [`Vertex3d`]: `POSITION` (`R32G32B32_FLOAT`) then `COLOR` (`R32G32B32A32_FLOAT`).
const VERTEX3D_STRIDE: u32 = 28;
/// Bytes per instance matrix row set: four `R32G32B32A32_FLOAT` rows.
const INSTANCE3D_STRIDE: u32 = 64;

/// The capability table of the 3D probe path, measured against what this file
/// actually wires (not what D3D12 could do in principle).
fn probe3d_capabilities(timestamps: bool) -> Vec<Probe3dCapability> {
    vec![
        Probe3dCapability {
            feature: "3d-vertices",
            available: true,
            call_point: "Dx12Backend::probe_3d (slot 0 POSITION R32G32B32_FLOAT + COLOR)",
            fallback: "none (2D path cannot carry z)",
        },
        Probe3dCapability {
            feature: "indexed-draw",
            available: true,
            call_point: "ID3D12GraphicsCommandList::IASetIndexBuffer + DrawIndexedInstanced (R32_UINT)",
            fallback: "non-indexed draw_vertex_buffer (no sharing of vertices)",
        },
        Probe3dCapability {
            feature: "instanced-transforms",
            available: true,
            call_point: "slot 1 INSTANCE rows, per-instance step rate, SV_InstanceID in the probe VS",
            fallback: "one draw per object with a host-side matrix",
        },
        Probe3dCapability {
            feature: "depth-buffer",
            available: true,
            call_point: "D32_FLOAT DSV, D3D12_COMPARISON_FUNC_LESS, depth write all",
            fallback: "CPU painter sort / analytic ray depth",
        },
        Probe3dCapability {
            feature: "integer-id-target",
            available: true,
            call_point: "second RTV (R32_UINT, SV_Target1 = SV_InstanceID + 1)",
            fallback: "CPU ray-cast id from the same scene data",
        },
        Probe3dCapability {
            feature: "offscreen-targets",
            available: true,
            call_point: "DEFAULT-heap textures (colour, id, depth) + READBACK staging copy",
            fallback: "none needed",
        },
        Probe3dCapability {
            feature: "small-region-readback",
            available: true,
            call_point: "CopyTextureRegion with D3D12_BOX into a region-sized staging buffer (probe_3d.region_color)",
            fallback: "full-target readback",
        },
        Probe3dCapability {
            feature: "gpu-timestamps",
            available: timestamps,
            call_point: "ID3D12CommandQueue::GetTimestampFrequency + TIMESTAMP query heap around the draw",
            fallback: "host Instant around submit",
        },
        Probe3dCapability {
            feature: "present",
            available: false,
            call_point: "none: headless offscreen path, no swap chain or window handle is created here",
            fallback: "offscreen targets + readback; a windowed host owns presentation",
        },
    ]
}

impl Dx12Backend {
    /// Capability report of the 3D probe path on this device.
    pub fn probe_3d_capabilities(&self) -> Vec<Probe3dCapability> {
        let timestamps = unsafe { self.queue.GetTimestampFrequency().is_ok() };
        probe3d_capabilities(timestamps)
    }

    /// Draw one indexed, instanced 3D probe pass and read the targets back.
    ///
    /// Colour goes to an `R8G8B8A8_UNORM` target, the instance id to an
    /// `R32_UINT` target (`0` = cleared, `n` = instance `n - 1`), and depth is
    /// tested against a `D32_FLOAT` buffer cleared to `1.0`. A small region is
    /// read back on its own to exercise the region copy path.
    ///
    /// # Errors
    /// Empty geometry, zero size, an out-of-range index, or any failed D3D12 call.
    pub fn probe_3d(&mut self, request: &Probe3dRequest<'_>) -> Result<Probe3dFrame> {
        let Probe3dRequest { width, height, view_projection, vertices, indices, instances } = *request;
        let (width, height) = (width, height);
        if vertices.is_empty() || indices.is_empty() || instances.is_empty() {
            return Err(map_backend_err(BackendError("probe_3d needs vertices, indices and at least one instance".into())));
        }
        if indices.len() % 3 != 0 {
            return Err(map_backend_err(BackendError("probe_3d index count must be a multiple of 3".into())));
        }
        if let Some(bad) = indices.iter().find(|index| **index as usize >= vertices.len()) {
            return Err(map_backend_err(BackendError(format!("probe_3d index {bad} is outside {} vertices", vertices.len()))));
        }
        if width == 0 || height == 0 {
            return Err(map_backend_err(BackendError("probe_3d width/height must be > 0".into())));
        }
        let pixel_count =
            (width as usize).checked_mul(height as usize).ok_or_else(|| map_backend_err(BackendError("probe_3d size overflow".into())))?;
        let region = (width / 4, height / 4, (width / 2).max(1).min(width), (height / 2).max(1).min(height));
        let shaders = emit_probe3d_dxbc().map_err(map_emit_err)?;

        let mut vertex_host = Vec::with_capacity(vertices.len() * VERTEX3D_STRIDE as usize);
        for vertex in vertices {
            for value in vertex.position {
                vertex_host.extend_from_slice(&value.to_le_bytes());
            }
            for value in vertex.color {
                vertex_host.extend_from_slice(&value.to_le_bytes());
            }
        }
        let index_host: Vec<u8> = indices.iter().flat_map(|index| index.to_le_bytes()).collect();
        // The shader dots a point with each INSTANCE register, so the upload stores
        // one column of the row-vector matrix per register (INSTANCE0 = column 0).
        let mut instance_host = Vec::with_capacity(instances.len() * INSTANCE3D_STRIDE as usize);
        for matrix in instances {
            for column in 0..4 {
                for row in matrix {
                    instance_host.extend_from_slice(&row[column].to_le_bytes());
                }
            }
        }
        unsafe {
            let upload_of = |backend: &Dx12Backend, bytes: &[u8]| -> Result<ID3D12Resource> {
                let resource = backend.create_buffer(
                    bytes.len(),
                    D3D12_HEAP_TYPE_UPLOAD,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_GENERIC_READ_UPLOAD(),
                    D3D12_HEAP_FLAG_NONE,
                )?;
                let mut ptr = std::ptr::null_mut();
                resource.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
                resource.Unmap(0, None);
                Ok(resource)
            };
            let vertex_upload = upload_of(self, &vertex_host)?;
            let index_upload = upload_of(self, &index_host)?;
            let instance_upload = upload_of(self, &instance_host)?;

            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 0,
                VisibleNodeMask: 0,
            };
            let texture_desc = |format, flags| D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: width as u64,
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: flags,
            };
            let color_desc = texture_desc(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
            let color_clear = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 { Color: [0.0, 0.0, 0.0, 0.0] },
            };
            let mut color: Option<ID3D12Resource> = None;
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &color_desc,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    Some(&color_clear),
                    &mut color,
                )
                .map_err(dx_err)?;
            let color = color.ok_or_else(|| dx_err_msg("probe_3d colour target null"))?;

            let id_desc = texture_desc(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
            let id_clear = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_R32_UINT,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 { Color: [0.0, 0.0, 0.0, 0.0] },
            };
            let mut id_target: Option<ID3D12Resource> = None;
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &id_desc,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    Some(&id_clear),
                    &mut id_target,
                )
                .map_err(dx_err)?;
            let id_target = id_target.ok_or_else(|| dx_err_msg("probe_3d id target null"))?;

            let depth_desc = D3D12_RESOURCE_DESC {
                Flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS(0x2),
                ..texture_desc(DXGI_FORMAT_D32_FLOAT, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS(0))
            };
            let depth_clear = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_D32_FLOAT,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 {
                    DepthStencil: windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VALUE { Depth: 1.0, Stencil: 0 },
                },
            };
            let mut depth: Option<ID3D12Resource> = None;
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &depth_desc,
                    D3D12_RESOURCE_STATE_DEPTH_WRITE,
                    Some(&depth_clear),
                    &mut depth,
                )
                .map_err(dx_err)?;
            let depth = depth.ok_or_else(|| dx_err_msg("probe_3d depth target null"))?;

            let rtv_desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            };
            let rtv_heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&rtv_desc).map_err(dx_err)?;
            let rtv_size = self.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
            let color_rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            let id_rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: color_rtv.ptr + rtv_size as usize };
            self.device.CreateRenderTargetView(&color, None, color_rtv);
            self.device.CreateRenderTargetView(&id_target, None, id_rtv);

            let dsv_desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            };
            let dsv_heap: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&dsv_desc).map_err(dx_err)?;
            let dsv = dsv_heap.GetCPUDescriptorHandleForHeapStart();
            self.device.CreateDepthStencilView(&depth, None, dsv);

            // Staging copies: full colour, full id, and a region-sized colour copy.
            let mut color_footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut rows = 0u32;
            let mut row_bytes = 0u64;
            let mut color_total = 0u64;
            self.device.GetCopyableFootprints(
                &color_desc,
                0,
                1,
                0,
                Some(&mut color_footprint),
                Some(&mut rows),
                Some(&mut row_bytes),
                Some(&mut color_total),
            );
            let color_staging = self.create_buffer(
                color_total as usize,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_HEAP_FLAG_NONE,
            )?;
            let mut id_footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut id_total = 0u64;
            self.device.GetCopyableFootprints(
                &id_desc,
                0,
                1,
                0,
                Some(&mut id_footprint),
                Some(&mut rows),
                Some(&mut row_bytes),
                Some(&mut id_total),
            );
            let id_staging = self.create_buffer(
                id_total as usize,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_HEAP_FLAG_NONE,
            )?;
            let mut depth_footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut depth_total = 0u64;
            self.device.GetCopyableFootprints(
                &depth_desc,
                0,
                1,
                0,
                Some(&mut depth_footprint),
                Some(&mut rows),
                Some(&mut row_bytes),
                Some(&mut depth_total),
            );
            let depth_staging = self.create_buffer(
                depth_total as usize,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_HEAP_FLAG_NONE,
            )?;
            let region_row_pitch = color_footprint.Footprint.RowPitch;
            let region_staging = self.create_buffer(
                region_row_pitch as usize * region.3 as usize,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_HEAP_FLAG_NONE,
            )?;

            self.mark_pipeline_path();
            let (root, pso) = self.create_probe3d_pso(&shaders.vs, &shaders.ps)?;
            self.mark_sync_path();

            // GPU timestamps: resolve two timestamps around the draw when the device exposes a clock.
            let frequency = self.queue.GetTimestampFrequency().ok();
            let query_heap = frequency.and_then(|_| {
                let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 };
                let mut heap: Option<ID3D12QueryHeap> = None;
                self.device.CreateQueryHeap(&desc, &mut heap).ok()?;
                heap
            });
            let timestamp_buffer = match query_heap {
                Some(_) => Some(self.create_buffer(
                    16,
                    D3D12_HEAP_TYPE_READBACK,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_HEAP_FLAG_NONE,
                )?),
                None => None,
            };

            self.allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None).map_err(dx_err)?;

            list.ClearRenderTargetView(color_rtv, &[0.0, 0.0, 0.0, 0.0], None);
            list.ClearRenderTargetView(id_rtv, &[0.0, 0.0, 0.0, 0.0], None);
            list.ClearDepthStencilView(dsv, windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAG_DEPTH, 1.0, 0, None);
            let viewport =
                D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: width as f32, Height: height as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            let scissor = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
            let targets = [color_rtv, id_rtv];
            list.OMSetRenderTargets(2, Some(targets.as_ptr()), false, Some(&dsv));
            list.RSSetViewports(&[viewport]);
            list.RSSetScissorRects(&[scissor]);
            list.SetGraphicsRootSignature(&root);
            list.SetPipelineState(&pso);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);

            let vertex_view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: vertex_upload.GetGPUVirtualAddress(),
                SizeInBytes: vertex_host.len() as u32,
                StrideInBytes: VERTEX3D_STRIDE,
            };
            let instance_view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: instance_upload.GetGPUVirtualAddress(),
                SizeInBytes: instance_host.len() as u32,
                StrideInBytes: INSTANCE3D_STRIDE,
            };
            let views = [vertex_view, instance_view];
            list.IASetVertexBuffers(0, Some(&views));
            let index_view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: index_upload.GetGPUVirtualAddress(),
                SizeInBytes: index_host.len() as u32,
                Format: DXGI_FORMAT_R32_UINT,
            };
            list.IASetIndexBuffer(Some(&index_view));

            // scene.hlsl dots the clip-space point with each VIEW_PROJECTION register,
            // so upload one matrix column per register, matching the row-vector input.
            let flat = scene_projection_constants(view_projection);
            if let (Some(heap), Some(buffer)) = (&query_heap, &timestamp_buffer) {
                list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                list.SetGraphicsRoot32BitConstants(0, 16, flat.as_ptr().cast(), 0);
                list.DrawIndexedInstanced(indices.len() as u32, instances.len() as u32, 0, 0, 0);
                list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, buffer, 0);
            }
            else {
                list.SetGraphicsRoot32BitConstants(0, 16, flat.as_ptr().cast(), 0);
                list.DrawIndexedInstanced(indices.len() as u32, instances.len() as u32, 0, 0, 0);
            }

            transition(&list, &color, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
            transition(&list, &id_target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
            transition(&list, &depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COPY_SOURCE);
            let copy_location =
                |resource: &ID3D12Resource, footprint: Option<windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT>| {
                    let anonymous = match footprint {
                        Some(footprint) => windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                        None => windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                        Type: if footprint.is_some() {
                            D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT
                        }
                        else {
                            D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX
                        },
                        Anonymous: anonymous,
                    }
                };
            let color_src = copy_location(&color, None);
            let mut color_dst = copy_location(&color_staging, Some(color_footprint));
            let mut color_src = color_src;
            copy_texture_region(&list, &mut color_dst, &mut color_src, None);
            let id_src = copy_location(&id_target, None);
            let mut id_dst = copy_location(&id_staging, Some(id_footprint));
            let mut id_src = id_src;
            copy_texture_region(&list, &mut id_dst, &mut id_src, None);
            let depth_src = copy_location(&depth, None);
            let mut depth_dst = copy_location(&depth_staging, Some(depth_footprint));
            let mut depth_src = depth_src;
            copy_texture_region(&list, &mut depth_dst, &mut depth_src, None);
            transition(&list, &color, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
            transition(&list, &id_target, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
            transition(&list, &depth, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE);
            // Region copy: only the requested rectangle leaves the GPU.
            let region_placed = windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: windows::Win32::Graphics::Direct3D12::D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: region.2,
                    Height: region.3,
                    Depth: 1,
                    RowPitch: region_row_pitch,
                },
            };
            let source_box = windows::Win32::Graphics::Direct3D12::D3D12_BOX {
                left: region.0,
                top: region.1,
                front: 0,
                right: region.0 + region.2,
                bottom: region.1 + region.3,
                back: 1,
            };
            let region_src = copy_location(&color, None);
            list.CopyTextureRegion(&copy_location(&region_staging, Some(region_placed)), 0, 0, 0, &region_src, Some(&source_box));

            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            self.queue.ExecuteCommandLists(&lists);
            self.signal_fence()?;

            let read_rows = |staging: &ID3D12Resource,
                             footprint: &windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
                             row: usize,
                             column_bytes: usize|
             -> Result<Vec<u8>> {
                let mut ptr = std::ptr::null_mut();
                staging.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                let mut out = vec![0u8; row * column_bytes];
                let pitch = footprint.Footprint.RowPitch as usize;
                for y in 0..row {
                    let src = ptr.cast::<u8>().add(y * pitch);
                    let dst = out.as_mut_ptr().add(y * column_bytes);
                    std::ptr::copy_nonoverlapping(src, dst, column_bytes);
                }
                staging.Unmap(0, None);
                Ok(out)
            };
            let color_bytes = read_rows(&color_staging, &color_footprint, height as usize, width as usize * 4)?;
            let id_bytes = read_rows(&id_staging, &id_footprint, height as usize, width as usize * 4)?;
            let ids: Vec<u32> = id_bytes.chunks_exact(4).map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])).collect();
            let depth_bytes = read_rows(&depth_staging, &depth_footprint, height as usize, width as usize * 4)?;
            let depths: Vec<f32> =
                depth_bytes.chunks_exact(4).map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])).collect();
            if ids.len() != pixel_count || depths.len() != pixel_count || color_bytes.len() != pixel_count * 4 {
                return Err(map_backend_err(BackendError("probe_3d readback size does not match the target".into())));
            }
            let region_color = {
                let mut ptr = std::ptr::null_mut();
                region_staging.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                let mut out = vec![0u8; region.2 as usize * region.3 as usize * 4];
                for y in 0..region.3 as usize {
                    let src = ptr.cast::<u8>().add(y * region_row_pitch as usize);
                    let dst = out.as_mut_ptr().add(y * region.2 as usize * 4);
                    std::ptr::copy_nonoverlapping(src, dst, region.2 as usize * 4);
                }
                region_staging.Unmap(0, None);
                out
            };
            let gpu_draw_micros = match (frequency, &query_heap, &timestamp_buffer) {
                (Some(frequency), Some(_), Some(buffer)) if frequency > 0 => {
                    let mut ptr = std::ptr::null_mut();
                    if buffer.Map(0, None, Some(&mut ptr)).is_ok() {
                        let stamps = std::slice::from_raw_parts(ptr.cast::<u64>(), 2);
                        let micros =
                            if stamps[1] >= stamps[0] { Some((stamps[1] - stamps[0]) as f64 * 1_000_000.0 / frequency as f64) } else { None };
                        buffer.Unmap(0, None);
                        micros
                    }
                    else {
                        None
                    }
                }
                _ => None,
            };
            Ok(Probe3dFrame {
                color: color_bytes,
                ids,
                depth: depths,
                region_color,
                region,
                draw_calls: 1,
                instances: instances.len() as u32,
                triangles: (indices.len() / 3) as u32,
                gpu_draw_micros,
            })
        }
    }

    /// PSO for the 3D probe: vertex slot (position + colour), instance slot
    /// (four matrix columns uploaded transposed), two render targets (colour +
    /// uint id) and depth.
    fn create_probe3d_pso(&self, vs: &[u8], ps: &[u8]) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_BLEND_DESC, D3D12_COMPARISON_FUNC_LESS, D3D12_DEPTH_WRITE_MASK_ALL, D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
        };
        unsafe {
            let params = [root_constants(0, 16)];
            let root_desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
            };
            let mut blob = None;
            let mut error_blob = None;
            D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error_blob)).map_err(dx_err)?;
            let blob = blob.ok_or_else(|| dx_err_msg("probe3d root signature serialize null"))?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize());
            let root: ID3D12RootSignature = self.device.CreateRootSignature(0, bytes).map_err(dx_err)?;

            let layout = [
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"POSITION\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"COLOR\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 12,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"INSTANCE\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"INSTANCE\0".as_ptr()),
                    SemanticIndex: 1,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 16,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"INSTANCE\0".as_ptr()),
                    SemanticIndex: 2,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 32,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"INSTANCE\0".as_ptr()),
                    SemanticIndex: 3,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 1,
                    AlignedByteOffset: 48,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                },
            ];
            let input_layout = D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: layout.as_ptr(), NumElements: layout.len() as u32 };
            let mut rtv_formats = [DXGI_FORMAT_UNKNOWN; 8];
            rtv_formats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
            rtv_formats[1] = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT;
            let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
                BlendState: D3D12_BLEND_DESC {
                    AlphaToCoverageEnable: false.into(),
                    IndependentBlendEnable: false.into(),
                    RenderTarget: std::mem::zeroed(),
                },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    FrontCounterClockwise: false.into(),
                    DepthBias: 0,
                    DepthBiasClamp: 0.0,
                    SlopeScaledDepthBias: 0.0,
                    DepthClipEnable: true.into(),
                    MultisampleEnable: false.into(),
                    AntialiasedLineEnable: false.into(),
                    ForcedSampleCount: 0,
                    ConservativeRaster: windows::Win32::Graphics::Direct3D12::D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
                },
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                    DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                    ..Default::default()
                },
                InputLayout: input_layout,
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 2,
                RTVFormats: rtv_formats,
                DSVFormat: DXGI_FORMAT_D32_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            for target in 0..2 {
                let rt = &mut pso_desc.BlendState.RenderTarget[target];
                rt.BlendEnable = false.into();
                rt.LogicOpEnable = false.into();
                rt.LogicOp = windows::Win32::Graphics::Direct3D12::D3D12_LOGIC_OP_NOOP;
                rt.RenderTargetWriteMask = 0x0f;
            }
            let pso: ID3D12PipelineState = self.device.CreateGraphicsPipelineState(&pso_desc).map_err(dx_err)?;
            release_pso_root_signature(&mut pso_desc);
            Ok((root, pso))
        }
    }
}

// ---------------------------------------------------------------------------
// Resident GPU scene (G1): geometry, materials, instances, batches, targets
// and the shadow map stay on the device between frames.
// ---------------------------------------------------------------------------

/// Bytes per scene vertex: `POSITION` (12), `TEXCOORD0` (8), RGBA colour (16), then `TEXCOORD1` (8).
const SCENE_VERTEX_STRIDE: u32 = 44;
/// Bytes per scene instance: four matrix columns (64), RGBA tint (16), object id (4).
const SCENE_INSTANCE_STRIDE: u32 = 84;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct BatchKey {
    geometry: u64,
    material: u64,
    lod: u32,
}

#[derive(Default)]
struct SceneBatch {
    objects: Vec<u32>,
    slots: BTreeMap<u32, usize>,
    dirty_slots: BTreeSet<usize>,
    dirty_all: bool,
}

struct SceneView {
    desc: ResidentViewDesc,
    groups: BTreeMap<BatchKey, SceneBatch>,
    object_group: BTreeMap<u32, BatchKey>,
    clear_color: [f32; 4],
    sky: Option<SceneSky>,
}

struct SceneGpuGeometry {
    vertices: ID3D12Resource,
    vertex_bytes: usize,
    indices: ID3D12Resource,
    index_bytes: usize,
    index_count: u32,
}

struct SceneGpuTargets {
    color: ID3D12Resource,
    id_target: ID3D12Resource,
    /// The D32 texture behind the DSV; dropping it would leave the descriptor dangling.
    depth: ID3D12Resource,
    rtv_heap: ID3D12DescriptorHeap,
    dsv_heap: ID3D12DescriptorHeap,
    color_rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    id_rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    dsv: D3D12_CPU_DESCRIPTOR_HANDLE,
}

struct SceneGpu {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    pso_additive: ID3D12PipelineState,
    sky_root: ID3D12RootSignature,
    sky_pso: ID3D12PipelineState,
    sky_slot: usize,
    sky_atlas: Option<ID3D12Resource>,
    geometries: BTreeMap<u64, SceneGpuGeometry>,
    views: BTreeMap<String, SceneGpuTargets>,
    /// One instance upload buffer per (view, batch group).
    buffers: BTreeMap<(String, BatchKey), (ID3D12Resource, usize)>,
    shadow: ID3D12Resource,
    shadow_size: u32,
    /// Shader-visible SRV heap: slot 0 is a 1x1 white texture, then one slot per material.
    srv_heap: ID3D12DescriptorHeap,
    srv_step: u32,
    srv_gpu_start: u64,
    material_slots: BTreeMap<u64, usize>,
    /// Texture resources kept alive for the descriptors in `srv_heap`.
    textures: BTreeMap<(u64, u8), ID3D12Resource>,
    default_texture: ID3D12Resource,
}

/// Native DXGI flip-model swap chain owned by one window. It borrows the
/// backend's device and queue only when created; presentation copies the
/// resident scene colour target on the GPU before `Present`.
pub struct Dx12Swapchain {
    swapchain: IDXGISwapChain3,
    width: u32,
    height: u32,
    hwnd: isize,
}

impl Dx12Swapchain {
    /// Resizes the existing swap chain in place for a `WM_SIZE` resize. The same
    /// HWND keeps owning the flip chain; callers must release their own back-buffer
    /// references before calling (present drops them before returning).
    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(SchedulerError::Backend(
                "dx12".into(),
                format!("swap chain dimensions must be non-zero, got {width}x{height}"),
            ));
        }
        if width == self.width && height == self.height {
            return Ok(());
        }
        unsafe {
            self.swapchain
                .ResizeBuffers(2, width, height, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))
                .map_err(dx_err)?;
        }
        self.width = width;
        self.height = height;
        Ok(())
    }

    /// Owning window handle this swap chain was created for.
    pub fn hwnd(&self) -> isize {
        self.hwnd
    }
}

/// Snapshot of a [ResidentScene] kept across frames to compute instance batches,
/// materials and target dimensions on the CPU side.
pub struct ResidentScene {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    fence: ID3D12Fence,
    fence_value: u64,
    fence_event: HANDLE,
    geometry_cpu: BTreeMap<u64, SceneGeometry>,
    materials: BTreeMap<u64, SceneMaterial>,
    instances: BTreeMap<u32, ResidentInstance>,
    views: BTreeMap<String, SceneView>,
    gpu: Option<SceneGpu>,
    shadow_size: u32,
    ever_built: bool,
    stats: SceneStats,
    sky_atlas_cache: Option<SceneTexture>,
}

unsafe fn scene_upload(device: &ID3D12Device, bytes: &[u8]) -> Result<ID3D12Resource> {
    unsafe {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 0,
            VisibleNodeMask: 0,
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: bytes.len().max(1) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut resource: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ_UPLOAD(), None, &mut resource)
            .map_err(dx_err)?;
        let resource = resource.ok_or_else(|| dx_err_msg("scene upload resource null"))?;
        if !bytes.is_empty() {
            let mut ptr = std::ptr::null_mut();
            resource.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
            resource.Unmap(0, None);
        }
        Ok(resource)
    }
}

unsafe fn scene_readback(device: &ID3D12Device, bytes: usize) -> Result<ID3D12Resource> {
    unsafe {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 0,
            VisibleNodeMask: 0,
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: bytes.max(1) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut resource: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut resource)
            .map_err(dx_err)?;
        resource.ok_or_else(|| dx_err_msg("scene readback resource null"))
    }
}

unsafe fn scene_texture(
    device: &ID3D12Device,
    width: u32,
    height: u32,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
    clear: Option<&D3D12_CLEAR_VALUE>,
) -> Result<ID3D12Resource> {
    unsafe {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 0,
            VisibleNodeMask: 0,
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: width as u64,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        let mut resource: Option<ID3D12Resource> = None;
        let clear_ptr = clear.map(|value| value as *const D3D12_CLEAR_VALUE);
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, clear_ptr, &mut resource).map_err(dx_err)?;
        resource.ok_or_else(|| dx_err_msg("scene texture null"))
    }
}

unsafe fn scene_gpu_view(device: &ID3D12Device, desc: &ResidentViewDesc) -> Result<SceneGpuTargets> {
    unsafe {
        let color_clear = D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 { Color: [0.0, 0.0, 0.0, 0.0] },
        };
        let color = scene_texture(
            device,
            desc.width,
            desc.height,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            Some(&color_clear),
        )?;
        let id_clear = D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_R32_UINT,
            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 { Color: [0.0, 0.0, 0.0, 0.0] },
        };
        let id_target = scene_texture(
            device,
            desc.width,
            desc.height,
            DXGI_FORMAT_R32_UINT,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            Some(&id_clear),
        )?;
        let depth_clear = D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_D32_FLOAT,
            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_VALUE_0 {
                DepthStencil: windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VALUE { Depth: 1.0, Stencil: 0 },
            },
        };
        let depth = scene_texture(
            device,
            desc.width,
            desc.height,
            DXGI_FORMAT_D32_FLOAT,
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS(0x2),
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
            Some(&depth_clear),
        )?;
        let rtv_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 2,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        };
        let rtv_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&rtv_desc).map_err(dx_err)?;
        let rtv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let color_rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
        let id_rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: color_rtv.ptr + rtv_size as usize };
        device.CreateRenderTargetView(&color, None, color_rtv);
        device.CreateRenderTargetView(&id_target, None, id_rtv);
        let dsv_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        };
        let dsv_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&dsv_desc).map_err(dx_err)?;
        let dsv = dsv_heap.GetCPUDescriptorHandleForHeapStart();
        device.CreateDepthStencilView(&depth, None, dsv);
        Ok(SceneGpuTargets { color, id_target, depth, rtv_heap, dsv_heap, color_rtv, id_rtv, dsv })
    }
}

/// Uploads one RGBA8 texture and leaves it in `PIXEL_SHADER_RESOURCE`.
unsafe fn scene_upload_texture(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    allocator: &ID3D12CommandAllocator,
    fence: &ID3D12Fence,
    fence_value: &mut u64,
    fence_event: HANDLE,
    texture: &SceneTexture,
) -> Result<ID3D12Resource> {
    unsafe {
        let resource = scene_texture(
            device,
            texture.width,
            texture.height,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
        )?;
        let row_bytes = texture.width as usize * 4;
        let row_pitch = (row_bytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize - 1) & !(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize - 1);
        let mut upload_host = vec![0u8; row_pitch * texture.height as usize];
        for row in 0..texture.height as usize {
            let src = &texture.rgba[row * row_bytes..(row + 1) * row_bytes];
            upload_host[row * row_pitch..row * row_pitch + row_bytes].copy_from_slice(src);
        }
        let upload = scene_upload(device, &upload_host)?;
        allocator.Reset().map_err(dx_err)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator, None).map_err(dx_err)?;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Width: texture.width,
                Height: texture.height,
                Depth: 1,
                RowPitch: row_pitch as u32,
            },
        };
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(upload.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        drop(std::mem::ManuallyDrop::into_inner(dst.pResource));
        drop(std::mem::ManuallyDrop::into_inner(src.pResource));
        transition(&list, &resource, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
        list.Close().map_err(dx_err)?;
        let lists = [Some(list.cast().map_err(dx_err)?)];
        queue.ExecuteCommandLists(&lists);
        *fence_value += 1;
        queue.Signal(fence, *fence_value).map_err(dx_err)?;
        if fence.GetCompletedValue() < *fence_value {
            fence.SetEventOnCompletion(*fence_value, fence_event).map_err(dx_err)?;
            if WaitForSingleObject(fence_event, INFINITE) != WAIT_OBJECT_0 {
                return Err(dx_err_msg("scene texture upload fence wait failed"));
            }
        }
        Ok(resource)
    }
}

/// PSO of the resident scene: vertex slot 0 holds `POSITION` + `TEXCOORD0`;
/// instance slot 1 holds four matrix columns, the RGBA tint and the object id;
/// materials sample an SRV table with a static wrapping linear sampler.
unsafe fn scene_sky_pso(device: &ID3D12Device) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BLEND_DESC, D3D12_DEPTH_WRITE_MASK_ZERO, D3D12_GRAPHICS_PIPELINE_STATE_DESC,
        D3D12_SHADER_BYTECODE,
    };
    unsafe {
        let vs = include_bytes!(concat!(env!("OUT_DIR"), "/sky.vs"));
        let ps = include_bytes!(concat!(env!("OUT_DIR"), "/sky.ps"));
        let sky_root = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 44 },
            },
        };
        let sky_range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let sky_table = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &sky_range },
            },
        };
        let sky_params = [sky_root, sky_table];
        let sky_sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        };
        let root_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: 2,
            pParameters: sky_params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sky_sampler,
            Flags: windows::Win32::Graphics::Direct3D12::D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        let mut blob = None;
        let mut error_blob = None;
        D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error_blob)).map_err(dx_err)?;
        let blob = blob.ok_or_else(|| dx_err_msg("sky root signature serialize null"))?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize());
        let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(dx_err)?;
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
            PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
            BlendState: D3D12_BLEND_DESC {
                AlphaToCoverageEnable: false.into(),
                IndependentBlendEnable: true.into(),
                RenderTarget: std::mem::zeroed(),
            },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                FrontCounterClockwise: false.into(),
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: false.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
                ..Default::default()
            },
            InputLayout: D3D12_INPUT_LAYOUT_DESC::default(),
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 2,
            RTVFormats: [
                DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_FORMAT_R32_UINT,
                DXGI_FORMAT_UNKNOWN,
                DXGI_FORMAT_UNKNOWN,
                DXGI_FORMAT_UNKNOWN,
                DXGI_FORMAT_UNKNOWN,
                DXGI_FORMAT_UNKNOWN,
                DXGI_FORMAT_UNKNOWN,
            ],
            DSVFormat: DXGI_FORMAT_D32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let mut pso_desc = desc;
        pso_desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 0x0f;
        pso_desc.BlendState.RenderTarget[1].RenderTargetWriteMask = 0;
        let pso: ID3D12PipelineState = device.CreateGraphicsPipelineState(&pso_desc).map_err(dx_err)?;
        release_pso_root_signature(&mut pso_desc);
        Ok((root, pso))
    }
}

unsafe fn scene_pso(device: &ID3D12Device, additive: bool) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BLEND_DESC, D3D12_COMPARISON_FUNC_LESS, D3D12_DEPTH_WRITE_MASK_ALL, D3D12_DEPTH_WRITE_MASK_ZERO,
        D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
    };
    unsafe {
        let vs = include_bytes!(concat!(env!("OUT_DIR"), "/scene.vs"));
        let ps = include_bytes!(concat!(env!("OUT_DIR"), "/scene.ps"));
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 2,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let texture_table = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
            },
        };
        let params = [root_constants(0, 20), texture_table];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        };
        let root_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        let mut blob = None;
        let mut error_blob = None;
        D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error_blob)).map_err(dx_err)?;
        let blob = blob.ok_or_else(|| dx_err_msg("scene root signature serialize null"))?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize());
        let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(dx_err)?;

        let per_instance = D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA;
        let mut layout = vec![
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"POSITION\0".as_ptr()),
                SemanticIndex: 0,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 0,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 12,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"COLOR\0".as_ptr()),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 20,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                SemanticIndex: 1,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 36,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
        ];
        for index in 0..4u32 {
            layout.push(D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(b"INSTANCE\0".as_ptr()),
                SemanticIndex: index,
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                InputSlot: 1,
                AlignedByteOffset: 16 * index,
                InputSlotClass: per_instance,
                InstanceDataStepRate: 1,
            });
        }
        layout.push(D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(b"COLOR\0".as_ptr()),
            SemanticIndex: 1,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            InputSlot: 1,
            AlignedByteOffset: 64,
            InputSlotClass: per_instance,
            InstanceDataStepRate: 1,
        });
        layout.push(D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(b"OBJECT\0".as_ptr()),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32_UINT,
            InputSlot: 1,
            AlignedByteOffset: 80,
            InputSlotClass: per_instance,
            InstanceDataStepRate: 1,
        });
        let input_layout = D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: layout.as_ptr(), NumElements: layout.len() as u32 };
        let mut rtv_formats = [DXGI_FORMAT_UNKNOWN; 8];
        rtv_formats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        rtv_formats[1] = DXGI_FORMAT_R32_UINT;
        let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
            PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
            BlendState: D3D12_BLEND_DESC {
                AlphaToCoverageEnable: false.into(),
                IndependentBlendEnable: true.into(),
                RenderTarget: std::mem::zeroed(),
            },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                FrontCounterClockwise: false.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: true.into(),
                MultisampleEnable: false.into(),
                AntialiasedLineEnable: false.into(),
                ForcedSampleCount: 0,
                ConservativeRaster: windows::Win32::Graphics::Direct3D12::D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
            },
            DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: if additive { D3D12_DEPTH_WRITE_MASK_ZERO } else { D3D12_DEPTH_WRITE_MASK_ALL },
                DepthFunc: if additive { windows::Win32::Graphics::Direct3D12::D3D12_COMPARISON_FUNC_LESS_EQUAL } else { D3D12_COMPARISON_FUNC_LESS },
                ..Default::default()
            },
            InputLayout: input_layout,
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 2,
            RTVFormats: rtv_formats,
            DSVFormat: DXGI_FORMAT_D32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        for target in 0..2 {
            let rt = &mut pso_desc.BlendState.RenderTarget[target];
            rt.LogicOpEnable = false.into();
            rt.LogicOp = windows::Win32::Graphics::Direct3D12::D3D12_LOGIC_OP_NOOP;
            rt.RenderTargetWriteMask = if target == 0 { 0x0f } else { 0x01 };
            if target == 0 {
                rt.BlendEnable = true.into();
                rt.SrcBlend = D3D12_BLEND_SRC_ALPHA;
                // Additive uses destination = ONE; standard path keeps one-minus-source-alpha.
                rt.DestBlend = if additive { D3D12_BLEND_ONE } else { D3D12_BLEND_INV_SRC_ALPHA };
                rt.BlendOp = D3D12_BLEND_OP_ADD;
                rt.SrcBlendAlpha = D3D12_BLEND_ONE;
                rt.DestBlendAlpha = if additive { D3D12_BLEND_ONE } else { D3D12_BLEND_INV_SRC_ALPHA };
                rt.BlendOpAlpha = D3D12_BLEND_OP_ADD;
            }
            else {
                rt.BlendEnable = false.into();
            }
        }
        let pso: ID3D12PipelineState = device.CreateGraphicsPipelineState(&pso_desc).map_err(dx_err)?;
        release_pso_root_signature(&mut pso_desc);
        Ok((root, pso))
    }
}

/// Inverts a row-vector 4x4 matrix; returns None when singular.
pub(crate) fn invert_view_projection(matrix: [[f32; 4]; 4]) -> Option<[[f32; 4]; 4]> {
    let mut a = [[0f64; 8]; 4];
    for row in 0..4 {
        for col in 0..4 {
            a[row][col] = f64::from(matrix[row][col]);
        }
        a[row][4 + row] = 1.0;
    }
    for col in 0..4 {
        let mut pivot = col;
        for row in col + 1..4 {
            if a[row][col].abs() > a[pivot][col].abs() {
                pivot = row;
            }
        }
        if a[pivot][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, pivot);
        let divisor = a[col][col];
        for value in &mut a[col] {
            *value /= divisor;
        }
        for row in 0..4 {
            if row == col {
                continue;
            }
            let factor = a[row][col];
            for k in 0..8 {
                a[row][k] -= factor * a[col][k];
            }
        }
    }
    let mut out = [[0f32; 4]; 4];
    for row in 0..4 {
        for col in 0..4 {
            out[row][col] = a[row][4 + col] as f32;
        }
    }
    Some(out)
}

fn scene_projection_constants(matrix: [[f32; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for column in 0..4 {
        for row in 0..4 {
            out[column * 4 + row] = matrix[row][column];
        }
    }
    out
}

#[cfg(test)]
mod scene_projection_tests {
    use super::scene_projection_constants;

    #[test]
    fn projection_constants_are_columns_for_the_dot_shader() {
        let m = [
            [1.0, 2.0, 3.0, 4.0],
            [5.0, 6.0, 7.0, 8.0],
            [9.0, 10.0, 11.0, 12.0],
            [13.0, 14.0, 15.0, 16.0],
        ];
        let c = scene_projection_constants(m);
        assert_eq!(c, [1.0, 5.0, 9.0, 13.0, 2.0, 6.0, 10.0, 14.0, 3.0, 7.0, 11.0, 15.0, 4.0, 8.0, 12.0, 16.0]);
        let world = [0.5, -1.0, 2.0, 1.0];
        for i in 0..4 {
            let actual = (0..4).map(|j| world[j] * c[i * 4 + j]).sum::<f32>();
            let expected = (0..4).map(|j| world[j] * m[j][i]).sum::<f32>();
            assert!((actual - expected).abs() < 1e-6, "component {i}: {actual} vs {expected}");
        }
    }
}

fn scene_instance_bytes(instance: &ResidentInstance, rgba: [f32; 4], out: &mut Vec<u8>) {
    for column in 0..4 {
        for row in instance.transform {
            out.extend_from_slice(&row[column].to_le_bytes());
        }
    }
    for value in rgba {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(&instance.object.to_le_bytes());
}

unsafe fn read_scene_rows(
    staging: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: usize,
    columns: usize,
) -> Result<Vec<u8>> {
    unsafe {
        let mut ptr = std::ptr::null_mut();
        staging.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
        let mut out = vec![0u8; rows * columns];
        let pitch = footprint.Footprint.RowPitch as usize;
        for row in 0..rows {
            let src = ptr.cast::<u8>().add(row * pitch);
            let dst = out.as_mut_ptr().add(row * columns);
            std::ptr::copy_nonoverlapping(src, dst, columns);
        }
        staging.Unmap(0, None);
        Ok(out)
    }
}

impl ResidentScene {
    /// Creates a resident scene on the same device and queue as `backend`.
    ///
    /// # Errors
    /// Empty/invalid geometry, duplicate ids, or a failed D3D12 call.
    pub fn new(backend: &Dx12Backend, desc: &ResidentSceneDesc) -> Result<Self> {
        let mut geometry_cpu = BTreeMap::new();
        for geometry in &desc.geometries {
            if geometry.positions.is_empty() || geometry.indices.is_empty() || geometry.indices.len() % 3 != 0 {
                return Err(map_backend_err(BackendError(format!("scene geometry {} needs positions and triangle indices", geometry.id))));
            }
            if !geometry.uvs.is_empty() && geometry.uvs.len() != geometry.positions.len() {
                return Err(map_backend_err(BackendError(format!(
                    "scene geometry {} has {} uvs for {} positions",
                    geometry.id,
                    geometry.uvs.len(),
                    geometry.positions.len()
                ))));
            }
            if !geometry.colors.is_empty() && geometry.colors.len() != geometry.positions.len() {
                return Err(map_backend_err(BackendError(format!(
                    "scene geometry {} has {} colors for {} positions",
                    geometry.id,
                    geometry.colors.len(),
                    geometry.positions.len()
                ))));
            }
            if !geometry.lightmap_uvs.is_empty() && geometry.lightmap_uvs.len() != geometry.positions.len() {
                return Err(map_backend_err(BackendError(format!(
                    "scene geometry {} has {} lightmap uvs for {} positions",
                    geometry.id,
                    geometry.lightmap_uvs.len(),
                    geometry.positions.len()
                ))));
            }
            if geometry.positions.iter().flatten().any(|value| !value.is_finite())
                || geometry.uvs.iter().flatten().any(|value| !value.is_finite())
                || geometry.lightmap_uvs.iter().flatten().any(|value| !value.is_finite())
                || geometry.colors.iter().flatten().any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
            {
                return Err(map_backend_err(BackendError(format!("scene geometry {} contains non-finite values", geometry.id))));
            }
            if let Some(bad) = geometry.indices.iter().find(|index| **index as usize >= geometry.positions.len()) {
                return Err(map_backend_err(BackendError(format!(
                    "scene geometry {} index {bad} outside {} vertices",
                    geometry.id,
                    geometry.positions.len()
                ))));
            }
            if geometry_cpu.insert(geometry.id, geometry.clone()).is_some() {
                return Err(map_backend_err(BackendError(format!("scene geometry {} defined twice", geometry.id))));
            }
        }
        let mut materials = BTreeMap::new();
        for material in &desc.materials {
            if material.rgba.iter().any(|value| !value.is_finite() || !(0.0..=1.0).contains(value)) {
                return Err(map_backend_err(BackendError(format!("scene material {} rgba must be finite in 0..=1", material.id))));
            }
            if let Some(cutoff) = material.alpha_cutoff {
                if !cutoff.is_finite() || !(0.0..=1.0).contains(&cutoff) {
                    return Err(map_backend_err(BackendError(format!("scene material {} alpha cutoff must be finite in 0..=1", material.id))));
                }
            }
            if let Some(texture) = &material.texture {
                if texture.width == 0 || texture.height == 0 {
                    return Err(map_backend_err(BackendError(format!("scene material {} texture has zero size", material.id))));
                }
                let expected = (texture.width as usize)
                    .checked_mul(texture.height as usize)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .ok_or_else(|| map_backend_err(BackendError(format!("scene material {} texture size overflows", material.id))))?;
                if texture.rgba.len() != expected {
                    return Err(map_backend_err(BackendError(format!(
                        "scene material {} texture has {} bytes, expected {expected}",
                        material.id,
                        texture.rgba.len()
                    ))));
                }
            }
            if materials.insert(material.id, material.clone()).is_some() {
                return Err(map_backend_err(BackendError(format!("scene material {} defined twice", material.id))));
            }
        }
        unsafe {
            let event = CreateEventW(None, false, false, None).map_err(dx_err)?;
            Ok(Self {
                device: backend.device.clone(),
                queue: backend.queue.clone(),
                allocator: backend.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(dx_err)?,
                fence: backend.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(dx_err)?,
                fence_value: 0,
                fence_event: event,
                geometry_cpu,
                materials,
                instances: BTreeMap::new(),
                views: BTreeMap::new(),
                gpu: None,
                shadow_size: if desc.shadow_size == 0 { 2048 } else { desc.shadow_size },
                ever_built: false,
                stats: SceneStats::default(),
                sky_atlas_cache: None,
            })
        }
    }

    /// Adds one instance; the object id must be non-zero and unused.
    ///
    /// # Errors
    /// Duplicate/zero object id, or unknown geometry/material.
    pub fn add_instance(&mut self, instance: &ResidentInstance) -> Result<()> {
        if instance.object == 0 {
            return Err(map_backend_err(BackendError("scene object id 0 is reserved for the cleared target".into())));
        }
        if !self.geometry_cpu.contains_key(&instance.geometry) {
            return Err(map_backend_err(BackendError(format!(
                "scene instance {} references unknown geometry {}",
                instance.object, instance.geometry
            ))));
        }
        if !self.materials.contains_key(&instance.material) {
            return Err(map_backend_err(BackendError(format!(
                "scene instance {} references unknown material {}",
                instance.object, instance.material
            ))));
        }
        if self.instances.insert(instance.object, instance.clone()).is_some() {
            return Err(map_backend_err(BackendError(format!("scene object {} already exists", instance.object))));
        }
        Ok(())
    }

    /// Replaces the world transform of one instance and marks only its batch
    /// slots dirty in the views that list it.
    ///
    /// # Errors
    /// Unknown object.
    pub fn update_instance(&mut self, object: u32, transform: [[f32; 4]; 4]) -> Result<()> {
        let instance =
            self.instances.get_mut(&object).ok_or_else(|| map_backend_err(BackendError(format!("scene object {object} does not exist"))))?;
        instance.transform = transform;
        for view in self.views.values_mut() {
            if let Some(key) = view.object_group.get(&object).copied() {
                if let Some(batch) = view.groups.get_mut(&key) {
                    if let Some(slot) = batch.slots.get(&object).copied() {
                        batch.dirty_slots.insert(slot);
                    }
                }
            }
        }
        Ok(())
    }

    /// Removes one instance from the scene and every view's visibility list.
    ///
    /// # Errors
    /// Unknown object.
    pub fn remove_instance(&mut self, object: u32) -> Result<()> {
        if self.instances.remove(&object).is_none() {
            return Err(map_backend_err(BackendError(format!("scene object {object} does not exist"))));
        }
        for view in self.views.values_mut() {
            if let Some(key) = view.object_group.remove(&object) {
                if let Some(batch) = view.groups.get_mut(&key) {
                    batch.objects.retain(|entry| *entry != object);
                    batch.slots.remove(&object);
                    batch.dirty_slots.clear();
                    batch.dirty_all = true;
                }
                if view.groups.get(&key).is_some_and(|batch| batch.objects.is_empty()) {
                    view.groups.remove(&key);
                }
            }
        }
        Ok(())
    }

    /// Sets or clears the six-direction sky environment for one view.
    /// Colours are linear RGB; the sky pass is drawn behind opaque geometry and
    /// does not depend on camera translation because directions come from inverse view-projection rays.
    pub fn set_view_sky(&mut self, view_id: &str, sky: Option<SceneSky>) -> Result<()> {
        let atlas = sky.as_ref().and_then(|sky| sky.atlas.clone());
        if atlas != self.sky_atlas_cache {
            if let Some(atlas) = &atlas {
                self.ensure_gpu()?;
                let resource = unsafe {
                    scene_upload_texture(
                        &self.device,
                        &self.queue,
                        &self.allocator,
                        &self.fence,
                        &mut self.fence_value,
                        self.fence_event,
                        atlas,
                    )?
                };
                if let Some(gpu) = self.gpu.as_mut() {
                    let srv_cpu_start = unsafe { gpu.srv_heap.GetCPUDescriptorHandleForHeapStart() };
                    let srv_step = unsafe { self.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
                    let view_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                        },
                    };
                    let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: srv_cpu_start.ptr + srv_step as usize * gpu.sky_slot };
                    unsafe { self.device.CreateShaderResourceView(&resource, Some(&view_desc), handle) };
                    gpu.sky_atlas = Some(resource);
                    self.stats.texture_uploads += 1;
                    self.stats.texture_upload_bytes += atlas.rgba.len() as u64;
                    self.stats.resident_texture_bytes += atlas.rgba.len() as u64;
                }
            } else if let Some(gpu) = self.gpu.as_mut() {
                gpu.sky_atlas = None;
            }
            self.sky_atlas_cache = atlas;
        }
        let view = self
            .views
            .get_mut(view_id)
            .ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
        view.sky = sky;
        Ok(())
    }

    /// Declares or updates a view; targets are recreated only when the size changes.
    ///
    /// # Errors
    /// Zero or overflowing size, or a failed D3D12 call.
    pub fn define_view(&mut self, desc: &ResidentViewDesc) -> Result<()> {
        if desc.width == 0 || desc.height == 0 || desc.width > 16384 || desc.height > 16384 {
            return Err(map_backend_err(BackendError(format!("scene view {} needs a size in 1..=16384", desc.id))));
        }
        self.ensure_gpu()?;
        let same_size = self.views.get(&desc.id).is_some_and(|view| view.desc.width == desc.width && view.desc.height == desc.height);
        if !same_size {
            let targets = unsafe { scene_gpu_view(&self.device, desc)? };
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.views.insert(desc.id.clone(), targets);
                gpu.buffers.retain(|(view, _), _| view != &desc.id);
            }
        }
        match self.views.get_mut(&desc.id) {
            Some(view) => {
                if !same_size {
                    for batch in view.groups.values_mut() {
                        batch.dirty_all = true;
                    }
                }
                view.desc = desc.clone();
            }
            None => {
                self.views.insert(
                    desc.id.clone(),
                    SceneView { desc: desc.clone(), groups: BTreeMap::new(), object_group: BTreeMap::new(), clear_color: [0.0; 4], sky: None },
                );
            }
        }
        Ok(())
    }

    /// Sets a view's clear colour (straight RGBA, defaults to transparent black).
    ///
    /// # Errors
    /// Unknown view or non-finite colour component.
    pub fn set_view_clear_color(&mut self, view_id: &str, color: [f32; 4]) -> Result<()> {
        if color.iter().any(|component| !component.is_finite()) {
            return Err(map_backend_err(BackendError("scene clear colour must be finite".into())));
        }
        let view = self.views.get_mut(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
        view.clear_color = color;
        Ok(())
    }

    /// Replaces one view's visible list. Only groups whose membership changed
    /// are marked for upload; other views keep their buffers.
    ///
    /// # Errors
    /// Unknown view or object.
    pub fn set_visibility(&mut self, view_id: &str, visible: &[ViewVisibility]) -> Result<()> {
        let view = self.views.get_mut(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
        let mut groups: BTreeMap<BatchKey, SceneBatch> = BTreeMap::new();
        let mut object_group = BTreeMap::new();
        for entry in visible {
            let instance = self
                .instances
                .get(&entry.object)
                .ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} lists unknown object {}", entry.object))))?;
            let key = BatchKey { geometry: instance.geometry, material: instance.material, lod: entry.lod };
            let batch = groups.entry(key).or_default();
            let slot = batch.objects.len();
            batch.objects.push(entry.object);
            batch.slots.insert(entry.object, slot);
            object_group.insert(entry.object, key);
        }
        let mut next_groups = BTreeMap::new();
        for (key, mut batch) in groups {
            if let Some(old) = view.groups.get(&key) {
                if old.objects == batch.objects {
                    batch.dirty_slots = old.dirty_slots.clone();
                    batch.dirty_all = old.dirty_all;
                }
                else {
                    batch.dirty_all = true;
                }
            }
            else {
                batch.dirty_all = true;
            }
            next_groups.insert(key, batch);
        }
        view.groups = next_groups;
        view.object_group = object_group;
        Ok(())
    }

    /// Renders one view from its resident buffers, uploading only dirty
    /// instance slices. No pixels leave the GPU here.
    ///
    /// # Errors
    /// Unknown view, missing material/geometry, or a failed D3D12 call.
    pub fn render(&mut self, view_id: &str) -> Result<ViewFrameStats> {
        self.ensure_gpu()?;
        let ResidentScene { device, queue, allocator, fence, fence_value, fence_event, materials, instances, views, gpu, stats, .. } = self;
        let allocator = allocator.clone();
        let fence = fence.clone();
        let fence_event = *fence_event;
        let gpu = gpu.as_mut().ok_or_else(|| dx_err_msg("scene gpu missing"))?;
        // Kept alive for the SRV descriptors created in `ensure_gpu`.
        let _ = (&gpu.textures, &gpu.default_texture);
        let view = views.get_mut(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
        let (color_rtv, id_rtv, dsv) = {
            let targets = gpu.views.get(view_id).ok_or_else(|| dx_err_msg("scene view targets missing"))?;
            let _ = (&targets.rtv_heap, &targets.dsv_heap);
            (targets.color_rtv, targets.id_rtv, targets.dsv)
        };
        let mut frame = ViewFrameStats { view: view_id.to_string(), geometry_uploads: stats.geometry_uploads, ..ViewFrameStats::default() };
        unsafe {
            allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(dx_err)?;
            list.ClearRenderTargetView(color_rtv, &view.clear_color, None);
            list.ClearRenderTargetView(id_rtv, &[0.0, 0.0, 0.0, 0.0], None);
            list.ClearDepthStencilView(dsv, windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAG_DEPTH, 1.0, 0, None);
            let viewport = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: view.desc.width as f32,
                Height: view.desc.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = RECT { left: 0, top: 0, right: view.desc.width as i32, bottom: view.desc.height as i32 };
            let render_targets = [color_rtv, id_rtv];
            list.OMSetRenderTargets(2, Some(render_targets.as_ptr()), false, Some(&dsv));
            list.RSSetViewports(&[viewport]);
            list.RSSetScissorRects(&[scissor]);
            list.SetGraphicsRootSignature(&gpu.root);
            list.SetDescriptorHeaps(&[Some(gpu.srv_heap.clone())]);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let vp = scene_projection_constants(view.desc.view_projection);
            list.SetGraphicsRoot32BitConstants(0, 16, vp.as_ptr().cast(), 0);

            if let Some(sky) = view.sky.clone() {
                let inverse = invert_view_projection(view.desc.view_projection)
                    .ok_or_else(|| dx_err_msg("sky view-projection is singular"))?;
                let mut constants = [0f32; 44];
                constants[..16].copy_from_slice(&scene_projection_constants(inverse));
                for (slot, colour) in [
                    sky.positive_x,
                    sky.negative_x,
                    sky.positive_y,
                    sky.negative_y,
                    sky.positive_z,
                    sky.negative_z,
                ]
                .into_iter()
                .enumerate()
                {
                    constants[16 + slot * 4..16 + slot * 4 + 4].copy_from_slice(&colour);
                }
                constants[40] = if sky.atlas.is_some() { 1.0 } else { 0.0 };
                list.SetPipelineState(&gpu.sky_pso);
                list.SetGraphicsRootSignature(&gpu.sky_root);
                list.SetGraphicsRoot32BitConstants(0, 44, constants.as_ptr().cast(), 0);
                let srv_gpu_start = unsafe { gpu.srv_heap.GetGPUDescriptorHandleForHeapStart() };
                let srv_step = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
                list.SetGraphicsRootDescriptorTable(
                    1,
                    D3D12_GPU_DESCRIPTOR_HANDLE { ptr: srv_gpu_start.ptr + srv_step as u64 * gpu.sky_slot as u64 },
                );
                list.DrawInstanced(3, 1, 0, 0);
                list.SetGraphicsRootSignature(&gpu.root);
                list.SetGraphicsRoot32BitConstants(0, 16, vp.as_ptr().cast(), 0);
            }

            // Opaque and alpha-masked batches first, then additive batches over the resolved frame.
            let mut ordered: Vec<_> = view.groups.iter().collect();
            ordered.sort_by_key(|(key, _)| {
                materials.get(&key.material).is_some_and(|material| material.blend == SceneBlendMode::Additive)
            });
            for (key_ref, batch_ref) in ordered {
                let key = *key_ref;
                let batch = batch_ref;
                if batch.objects.is_empty() {
                    continue;
                }
                let additive_material = materials
                    .get(&key.material)
                    .ok_or_else(|| map_backend_err(BackendError(format!("scene material {} is not resident", key.material))))?;
                list.SetPipelineState(if additive_material.blend == SceneBlendMode::Additive {
                    &gpu.pso_additive
                } else {
                    &gpu.pso
                });
                let (vertices, vertex_bytes, indices, index_bytes, index_count) = gpu
                    .geometries
                    .get(&key.geometry)
                    .map(|geometry| {
                        (geometry.vertices.clone(), geometry.vertex_bytes, geometry.indices.clone(), geometry.index_bytes, geometry.index_count)
                    })
                    .ok_or_else(|| map_backend_err(BackendError(format!("scene geometry {} is not resident", key.geometry))))?;
                let material = materials
                    .get(&key.material)
                    .ok_or_else(|| map_backend_err(BackendError(format!("scene material {} is not resident", key.material))))?;
                let rgba = material.rgba;
                let cutoff = material.alpha_cutoff.map_or(-1.0, f32::from);
                let needed = batch.objects.len() * SCENE_INSTANCE_STRIDE as usize;
                let buffer_key = (view_id.to_string(), key);
                let reallocated = match gpu.buffers.get(&buffer_key) {
                    Some((_, capacity)) if *capacity >= needed => false,
                    _ => {
                        let resource = scene_upload(device, &vec![0u8; needed])?;
                        gpu.buffers.insert(buffer_key.clone(), (resource, needed));
                        true
                    }
                };
                let resource = {
                    let (resource, _) = gpu.buffers.get(&buffer_key).ok_or_else(|| dx_err_msg("scene batch buffer missing"))?;
                    resource.clone()
                };
                let upload_all = reallocated || batch.dirty_all;
                let mut written_instances = 0u64;
                if upload_all || !batch.dirty_slots.is_empty() {
                    let mut ptr = std::ptr::null_mut();
                    resource.Map(0, None, Some(&mut ptr)).map_err(dx_err)?;
                    let base = ptr.cast::<u8>();
                    let write_slot = |slot: usize, written: &mut u64| -> Result<()> {
                        let object = batch.objects[slot];
                        let instance =
                            instances.get(&object).ok_or_else(|| map_backend_err(BackendError(format!("scene object {object} vanished"))))?;
                        let mut bytes = Vec::with_capacity(SCENE_INSTANCE_STRIDE as usize);
                        scene_instance_bytes(instance, rgba, &mut bytes);
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(slot * SCENE_INSTANCE_STRIDE as usize), bytes.len());
                        *written += 1;
                        Ok(())
                    };
                    if upload_all {
                        for slot in 0..batch.objects.len() {
                            write_slot(slot, &mut written_instances)?;
                        }
                    }
                    else {
                        for slot in &batch.dirty_slots {
                            write_slot(*slot, &mut written_instances)?;
                        }
                    }
                    resource.Unmap(0, None);
                }
                let slot = gpu.material_slots.get(&key.material).copied().unwrap_or(0);
                list.SetGraphicsRootDescriptorTable(
                    1,
                    D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.srv_gpu_start + u64::from(gpu.srv_step) * slot as u64 },
                );
                let params = [cutoff, 0.0, 0.0, 0.0];
                list.SetGraphicsRoot32BitConstants(0, 4, params.as_ptr().cast(), 16);
                let vertex_view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: vertices.GetGPUVirtualAddress(),
                    SizeInBytes: vertex_bytes as u32,
                    StrideInBytes: SCENE_VERTEX_STRIDE,
                };
                let instance_view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: resource.GetGPUVirtualAddress(),
                    SizeInBytes: needed as u32,
                    StrideInBytes: SCENE_INSTANCE_STRIDE,
                };
                let views_array = [vertex_view, instance_view];
                list.IASetVertexBuffers(0, Some(&views_array));
                let index_view = D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: indices.GetGPUVirtualAddress(),
                    SizeInBytes: index_bytes as u32,
                    Format: DXGI_FORMAT_R32_UINT,
                };
                list.IASetIndexBuffer(Some(&index_view));
                list.DrawIndexedInstanced(index_count, batch.objects.len() as u32, 0, 0, 0);
                frame.draw_calls += 1;
                frame.batches += 1;
                frame.instances += batch.objects.len() as u32;
                frame.triangles += batch.objects.len() as u32 * (index_count / 3);
                if written_instances > 0 {
                    let bytes = written_instances * SCENE_INSTANCE_STRIDE as u64;
                    frame.uploaded_bytes += bytes;
                    frame.uploaded_batches += 1;
                    frame.uploaded_instances += written_instances as u32;
                    stats.instance_upload_bytes += bytes;
                    stats.instance_upload_batches += 1;
                    stats.instance_upload_instances += written_instances;
                }
            }
            // The shadow map stays resident; G1 guarantees its storage (the
            // light projection into it arrives with G2).
            frame.shadow_cleared = gpu.shadow_size > 0;
            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            queue.ExecuteCommandLists(&lists);
            *fence_value += 1;
            queue.Signal(&fence, *fence_value).map_err(dx_err)?;
            if fence.GetCompletedValue() < *fence_value {
                fence.SetEventOnCompletion(*fence_value, fence_event).map_err(dx_err)?;
                if WaitForSingleObject(fence_event, INFINITE) != WAIT_OBJECT_0 {
                    return Err(dx_err_msg("scene fence wait failed"));
                }
            }
            if let Err(error) = device.GetDeviceRemovedReason() {
                return Err(dx_err_msg(format!("Direct3D 12 device removed (TDR or page fault): {error}")));
            }
        }
        for batch in view.groups.values_mut() {
            batch.dirty_all = false;
            batch.dirty_slots.clear();
        }
        stats.frames += 1;
        stats.draw_calls += u64::from(frame.draw_calls);
        Ok(frame)
    }

    /// Copies the colour target of `view_id` to the current swap-chain back
    /// buffer on the GPU and presents it with vertical sync. The resident
    /// colour target returns to `RENDER_TARGET` so another frame can render
    /// immediately; no CPU readback is involved.
    ///
    /// # Errors
    /// Unknown view, view/swap-chain size mismatch, or a failed D3D12/DXGI call.
    pub fn present(&mut self, view_id: &str, swapchain: &mut Dx12Swapchain) -> Result<()> {
        self.ensure_gpu()?;
        let ResidentScene { device, queue, allocator, fence, fence_value, fence_event, views, gpu, .. } = self;
        let allocator = allocator.clone();
        let fence = fence.clone();
        let fence_event = *fence_event;
        let gpu = gpu.as_mut().ok_or_else(|| dx_err_msg("scene gpu missing"))?;
        let (color, width, height) = {
            let targets =
                gpu.views.get(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
            let view = views.get(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
            (targets.color.clone(), view.desc.width, view.desc.height)
        };
        if width != swapchain.width || height != swapchain.height {
            return Err(map_backend_err(BackendError(format!(
                "scene view {view_id} is {width}x{height} but swap chain is {}x{}",
                swapchain.width, swapchain.height
            ))));
        }
        unsafe {
            allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(dx_err)?;
            let index = swapchain.swapchain.GetCurrentBackBufferIndex();
            let backbuffer: ID3D12Resource = swapchain.swapchain.GetBuffer(index).map_err(dx_err)?;
            transition(&list, &color, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
            transition(&list, &backbuffer, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST);
            list.CopyResource(&backbuffer, &color);
            transition(&list, &backbuffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT);
            transition(&list, &color, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            queue.ExecuteCommandLists(&lists);
            *fence_value += 1;
            queue.Signal(&fence, *fence_value).map_err(dx_err)?;
            if fence.GetCompletedValue() < *fence_value {
                fence.SetEventOnCompletion(*fence_value, fence_event).map_err(dx_err)?;
                if WaitForSingleObject(fence_event, INFINITE) != WAIT_OBJECT_0 {
                    return Err(dx_err_msg("scene present fence wait failed"));
                }
            }
            swapchain.swapchain.Present(1, DXGI_PRESENT(0)).ok().map_err(dx_err)?;
        }
        Ok(())
    }

    /// Reads the whole colour target (explicit acceptance/export readback;
    /// counted separately from interactive frames).
    ///
    /// # Errors
    /// Unknown view or a failed D3D12 call.
    pub fn read_color(&mut self, view_id: &str) -> Result<(u32, u32, Vec<u8>)> {
        self.ensure_gpu()?;
        let ResidentScene { device, queue, allocator, fence, fence_value, fence_event, views, gpu, stats, .. } = self;
        let allocator = allocator.clone();
        let fence = fence.clone();
        let fence_event = *fence_event;
        let gpu = gpu.as_mut().ok_or_else(|| dx_err_msg("scene gpu missing"))?;
        let (color, width, height) = {
            let targets =
                gpu.views.get(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
            let view = views.get(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
            (targets.color.clone(), view.desc.width, view.desc.height)
        };
        unsafe {
            let desc = color.GetDesc();
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut rows = 0u32;
            let mut row_bytes = 0u64;
            let mut total = 0u64;
            device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), Some(&mut rows), Some(&mut row_bytes), Some(&mut total));
            let staging = scene_readback(device, total as usize)?;
            allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(dx_err)?;
            transition(&list, &color, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
            let location = |resource: &ID3D12Resource, placed: Option<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                Type: if placed.is_some() { D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT } else { D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX },
                Anonymous: match placed {
                    Some(footprint) => windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                    None => windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                },
            };
            let mut dst_loc = location(&staging, Some(footprint));
            let mut src_loc = location(&color, None);
            copy_texture_region(&list, &mut dst_loc, &mut src_loc, None);
            transition(&list, &color, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            queue.ExecuteCommandLists(&lists);
            *fence_value += 1;
            queue.Signal(&fence, *fence_value).map_err(dx_err)?;
            if fence.GetCompletedValue() < *fence_value {
                fence.SetEventOnCompletion(*fence_value, fence_event).map_err(dx_err)?;
                if WaitForSingleObject(fence_event, INFINITE) != WAIT_OBJECT_0 {
                    return Err(dx_err_msg("scene fence wait failed"));
                }
            }
            let pixels = read_scene_rows(&staging, &footprint, height as usize, width as usize * 4)?;
            stats.full_readbacks += 1;
            Ok((width, height, pixels))
        }
    }

    /// Reads colour, object id and depth from one rendered view in a single
    /// command list and fence wait, so all three targets describe the same frame.
    ///
    /// # Errors
    /// Unknown view or a failed D3D12 call.
    pub fn read_evidence(&mut self, view_id: &str) -> Result<ResidentEvidence> {
        self.ensure_gpu()?;
        let ResidentScene { device, queue, allocator, fence, fence_value, fence_event, views, gpu, stats, .. } = self;
        let allocator = allocator.clone();
        let fence = fence.clone();
        let fence_event = *fence_event;
        let gpu = gpu.as_mut().ok_or_else(|| dx_err_msg("scene gpu missing"))?;
        let (color, id_target, depth, width, height) = {
            let targets =
                gpu.views.get(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
            let view = views.get(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
            (targets.color.clone(), targets.id_target.clone(), targets.depth.clone(), view.desc.width, view.desc.height)
        };
        unsafe {
            let stage = |resource: &ID3D12Resource| -> Result<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
                let desc = resource.GetDesc();
                let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                let mut rows = 0u32;
                let mut row_bytes = 0u64;
                let mut total = 0u64;
                device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), Some(&mut rows), Some(&mut row_bytes), Some(&mut total));
                Ok((scene_readback(device, total as usize)?, footprint))
            };
            let (color_staging, color_footprint) = stage(&color)?;
            let (id_staging, id_footprint) = stage(&id_target)?;
            let (depth_staging, depth_footprint) = stage(&depth)?;
            allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(dx_err)?;
            transition(&list, &color, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
            transition(&list, &id_target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
            transition(&list, &depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COPY_SOURCE);
            let location = |resource: &ID3D12Resource, placed: Option<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                Type: if placed.is_some() { D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT } else { D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX },
                Anonymous: match placed {
                    Some(footprint) => windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                    None => windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                },
            };
            let mut color_dst = location(&color_staging, Some(color_footprint));
            let mut color_src = location(&color, None);
            copy_texture_region(&list, &mut color_dst, &mut color_src, None);
            let mut id_dst = location(&id_staging, Some(id_footprint));
            let mut id_src = location(&id_target, None);
            copy_texture_region(&list, &mut id_dst, &mut id_src, None);
            let mut depth_dst = location(&depth_staging, Some(depth_footprint));
            let mut depth_src = location(&depth, None);
            copy_texture_region(&list, &mut depth_dst, &mut depth_src, None);
            transition(&list, &color, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
            transition(&list, &id_target, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
            transition(&list, &depth, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE);
            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            queue.ExecuteCommandLists(&lists);
            *fence_value += 1;
            queue.Signal(&fence, *fence_value).map_err(dx_err)?;
            if fence.GetCompletedValue() < *fence_value {
                fence.SetEventOnCompletion(*fence_value, fence_event).map_err(dx_err)?;
                if WaitForSingleObject(fence_event, INFINITE) != WAIT_OBJECT_0 {
                    return Err(dx_err_msg("scene fence wait failed"));
                }
            }
            let columns = width as usize * 4;
            let color = read_scene_rows(&color_staging, &color_footprint, height as usize, columns)?;
            let id_bytes = read_scene_rows(&id_staging, &id_footprint, height as usize, columns)?;
            let depth_bytes = read_scene_rows(&depth_staging, &depth_footprint, height as usize, columns)?;
            let object_ids: Vec<u32> =
                id_bytes.chunks_exact(4).map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])).collect();
            let depth: Vec<f32> =
                depth_bytes.chunks_exact(4).map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])).collect();
            stats.full_readbacks += 1;
            Ok(ResidentEvidence { width, height, color, object_ids, depth })
        }
    }

    /// Reads a small rectangle of the colour target.
    ///
    /// # Errors
    /// Unknown view, out-of-bounds rectangle, or a failed D3D12 call.
    pub fn read_color_region(&mut self, view_id: &str, rect: (u32, u32, u32, u32)) -> Result<Vec<u8>> {
        self.read_region(view_id, rect, false)
    }

    /// Reads a small rectangle of the id target (`0` = cleared, otherwise the
    /// object id). This is the only readback an interactive pick performs.
    ///
    /// # Errors
    /// Unknown view, out-of-bounds rectangle, or a failed D3D12 call.
    pub fn read_ids_region(&mut self, view_id: &str, rect: (u32, u32, u32, u32)) -> Result<Vec<u32>> {
        let bytes = self.read_region(view_id, rect, true)?;
        Ok(bytes.chunks_exact(4).map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])).collect())
    }

    fn read_region(&mut self, view_id: &str, rect: (u32, u32, u32, u32), ids: bool) -> Result<Vec<u8>> {
        self.ensure_gpu()?;
        let ResidentScene { device, queue, allocator, fence, fence_value, fence_event, views, gpu, stats, .. } = self;
        let allocator = allocator.clone();
        let fence = fence.clone();
        let fence_event = *fence_event;
        let gpu = gpu.as_mut().ok_or_else(|| dx_err_msg("scene gpu missing"))?;
        let (source, width, height) = {
            let targets =
                gpu.views.get(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
            let view = views.get(view_id).ok_or_else(|| map_backend_err(BackendError(format!("scene view {view_id} is not defined"))))?;
            (if ids { targets.id_target.clone() } else { targets.color.clone() }, view.desc.width, view.desc.height)
        };
        let (x, y, w, h) = rect;
        if w == 0 || h == 0 || x.checked_add(w).is_none_or(|right| right > width) || y.checked_add(h).is_none_or(|bottom| bottom > height) {
            return Err(map_backend_err(BackendError(format!("scene region {rect:?} is outside {width}x{height}"))));
        }
        let pitch = (w * 4).div_ceil(256) * 256;
        unsafe {
            let staging = scene_readback(device, pitch as usize * h as usize)?;
            allocator.Reset().map_err(dx_err)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(dx_err)?;
            transition(&list, &source, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
            let location = |resource: &ID3D12Resource, placed: Option<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                Type: if placed.is_some() { D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT } else { D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX },
                Anonymous: match placed {
                    Some(footprint) => windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                    None => windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                },
            };
            let placed = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: windows::Win32::Graphics::Direct3D12::D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: if ids { DXGI_FORMAT_R32_UINT } else { DXGI_FORMAT_R8G8B8A8_UNORM },
                    Width: w,
                    Height: h,
                    Depth: 1,
                    RowPitch: pitch,
                },
            };
            let source_box =
                windows::Win32::Graphics::Direct3D12::D3D12_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
            let mut dst_loc = location(&staging, Some(placed));
            let mut src_loc = location(&source, None);
            copy_texture_region(&list, &mut dst_loc, &mut src_loc, Some(&source_box));
            transition(&list, &source, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
            list.Close().map_err(dx_err)?;
            let lists = [Some(list.cast().map_err(dx_err)?)];
            queue.ExecuteCommandLists(&lists);
            *fence_value += 1;
            queue.Signal(&fence, *fence_value).map_err(dx_err)?;
            if fence.GetCompletedValue() < *fence_value {
                fence.SetEventOnCompletion(*fence_value, fence_event).map_err(dx_err)?;
                if WaitForSingleObject(fence_event, INFINITE) != WAIT_OBJECT_0 {
                    return Err(dx_err_msg("scene fence wait failed"));
                }
            }
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: placed.Footprint };
            let bytes = read_scene_rows(&staging, &footprint, h as usize, w as usize * 4)?;
            stats.region_readbacks += 1;
            Ok(bytes)
        }
    }

    /// Drops every GPU-owned object while keeping the CPU descriptions, so the
    /// next call rebuilds geometry, pipeline, targets and buffers and bumps
    /// `device_rebuilds`. Real device removal cannot be forced in tests.
    pub fn simulate_device_loss(&mut self) {
        self.gpu = None;
        for view in self.views.values_mut() {
            for batch in view.groups.values_mut() {
                batch.dirty_all = true;
                batch.dirty_slots.clear();
            }
        }
    }

    /// Lifetime counters of this scene.
    pub fn stats(&self) -> SceneStats {
        self.stats
    }

    /// Whether the shadow map storage is currently resident.
    pub fn shadow_resident(&self) -> bool {
        match &self.gpu {
            Some(gpu) => {
                // Touch the resource so the field is the live owner of the shadow map.
                let _ = &gpu.shadow;
                gpu.shadow_size > 0
            }
            None => false,
        }
    }

    /// Updates a material's tint/textures in place without rebuilding geometry,
/// pipelines or view targets. Only valid for an already-declared material id.
    pub fn update_material(&mut self, material: &SceneMaterial) -> Result<()> {
        if !self.materials.contains_key(&material.id) {
            return Err(map_backend_err(BackendError(format!("scene material {} is not declared", material.id))));
        }
        if material.rgba.iter().any(|value| !value.is_finite() || !(0.0..=1.0).contains(value)) {
            return Err(map_backend_err(BackendError(format!("scene material {} rgba must be finite in 0..=1", material.id))));
        }
        let old_material = self.materials.get(&material.id).cloned();
        let albedo_changed = old_material.as_ref().is_none_or(|old| old.texture != material.texture);
        let lightmap_changed = old_material.as_ref().is_none_or(|old| old.lightmap != material.lightmap);
        let device = self.device.clone();
        let queue = self.queue.clone();
        let allocator = self.allocator.clone();
        let fence = self.fence.clone();
        let fence_event = self.fence_event;
        let mut fence_value = self.fence_value;
        let albedo = if albedo_changed {
            match &material.texture {
                Some(texture) => Some(unsafe {
                    scene_upload_texture(&device, &queue, &allocator, &fence, &mut fence_value, fence_event, texture)?
                }),
                None => None,
            }
        } else {
            None
        };
        let lightmap = if lightmap_changed {
            match &material.lightmap {
                Some(texture) => Some(unsafe {
                    scene_upload_texture(&device, &queue, &allocator, &fence, &mut fence_value, fence_event, texture)?
                }),
                None => None,
            }
        } else {
            None
        };
        if albedo_changed {
            if let Some(texture) = &material.texture {
                self.stats.texture_uploads += 1;
                self.stats.texture_upload_bytes += texture.rgba.len() as u64;
            }
        }
        if lightmap_changed {
            if let Some(texture) = &material.lightmap {
                let bytes = texture.rgba.len() as u64;
                self.stats.texture_uploads += 1;
                self.stats.texture_upload_bytes += bytes;
                self.stats.lightmap_update_bytes += bytes;
            }
        }
        self.stats.material_updates += 1;
        self.fence_value = fence_value;
        self.materials.insert(material.id, material.clone());
        if let Some(gpu) = self.gpu.as_mut() {
            let slot = *gpu
                .material_slots
                .get(&material.id)
                .ok_or_else(|| dx_err_msg("scene material slot missing"))?;
            let srv_cpu_start = unsafe { gpu.srv_heap.GetCPUDescriptorHandleForHeapStart() };
            let srv_step = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
            let view_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            let mut bind = |kind: u8, slot_index: usize, resource: Option<ID3D12Resource>| {
                let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: srv_cpu_start.ptr + srv_step as usize * slot_index };
                match resource {
                    Some(resource) => {
                        unsafe {
                            device.CreateShaderResourceView(&resource, Some(&view_desc), handle);
                        }
                        gpu.textures.insert((material.id, kind), resource);
                    }
                    None => {
                        unsafe {
                            device.CreateShaderResourceView(&gpu.default_texture, Some(&view_desc), handle);
                        }
                        gpu.textures.remove(&(material.id, kind));
                    }
                }
            };
            if albedo_changed {
                bind(0, slot, albedo);
            }
            if lightmap_changed {
                bind(1, slot + 1, lightmap);
            }
        }
        Ok(())
    }

    fn ensure_gpu(&mut self) -> Result<()> {
        if self.gpu.is_some() {
            return Ok(());
        }
        let mut geometry_gpu = BTreeMap::new();
        for (id, geometry) in &self.geometry_cpu {
            let mut vertex_host = Vec::with_capacity(geometry.positions.len() * SCENE_VERTEX_STRIDE as usize);
            for (index, position) in geometry.positions.iter().enumerate() {
                for value in position {
                    vertex_host.extend_from_slice(&value.to_le_bytes());
                }
                let uv = geometry.uvs.get(index).copied().unwrap_or([0.0, 0.0]);
                for value in uv {
                    vertex_host.extend_from_slice(&value.to_le_bytes());
                }
                let color = geometry.colors.get(index).copied().unwrap_or([1.0, 1.0, 1.0, 1.0]);
                for value in color {
                    vertex_host.extend_from_slice(&value.to_le_bytes());
                }
                let lightmap_uv = geometry.lightmap_uvs.get(index).copied().unwrap_or([0.0, 0.0]);
                for value in lightmap_uv {
                    vertex_host.extend_from_slice(&value.to_le_bytes());
                }
            }
            let index_host: Vec<u8> = geometry.indices.iter().flat_map(|index| index.to_le_bytes()).collect();
            let (vertices, indices) = unsafe { (scene_upload(&self.device, &vertex_host)?, scene_upload(&self.device, &index_host)?) };
            self.stats.geometry_uploads += 1;
            self.stats.resident_geometry_bytes += (vertex_host.len() + index_host.len()) as u64;
            geometry_gpu.insert(
                *id,
                SceneGpuGeometry {
                    vertices,
                    vertex_bytes: vertex_host.len(),
                    indices,
                    index_bytes: index_host.len(),
                    index_count: geometry.indices.len() as u32,
                },
            );
        }
        let srv_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 1 + self.materials.len() as u32 * 2 + 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let srv_heap: ID3D12DescriptorHeap = unsafe {
            self.device.CreateDescriptorHeap(&srv_desc).map_err(|e| {
                eprintln!("stage srv_heap: {e:?}");
                dx_err(e)
            })?
        };
        let srv_step = unsafe { self.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        let srv_cpu_start = unsafe { srv_heap.GetCPUDescriptorHandleForHeapStart() };
        let srv_gpu_start = unsafe { srv_heap.GetGPUDescriptorHandleForHeapStart().ptr };
        let view_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
            },
        };
        let default_texture = unsafe {
            scene_upload_texture(
                &self.device,
                &self.queue,
                &self.allocator,
                &self.fence,
                &mut self.fence_value,
                self.fence_event,
                &SceneTexture { width: 1, height: 1, rgba: vec![255, 255, 255, 255] },
            )?
        };
        unsafe {
            self.device.CreateShaderResourceView(&default_texture, Some(&view_desc), srv_cpu_start);
            let sky_slot = 1 + self.materials.len() * 2;
            let sky_handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: srv_cpu_start.ptr + srv_step as usize * sky_slot };
            self.device.CreateShaderResourceView(&default_texture, Some(&view_desc), sky_handle);
        }
        let mut material_slots = BTreeMap::new();
        let mut textures = BTreeMap::new();
        for (index, (id, material)) in self.materials.iter().enumerate() {
            let slot = 1 + index * 2;
            let albedo_handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: srv_cpu_start.ptr + srv_step as usize * slot };
            if let Some(texture) = &material.texture {
                let resource = unsafe {
                    scene_upload_texture(
                        &self.device,
                        &self.queue,
                        &self.allocator,
                        &self.fence,
                        &mut self.fence_value,
                        self.fence_event,
                        texture,
                    )?
                };
                unsafe {
                    self.device.CreateShaderResourceView(&resource, Some(&view_desc), albedo_handle);
                }
                textures.insert((*id, 0), resource);
                self.stats.resident_texture_bytes += texture.rgba.len() as u64;
            }
            else {
                unsafe {
                    self.device.CreateShaderResourceView(&default_texture, Some(&view_desc), albedo_handle);
                }
            }
            let lightmap_handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: srv_cpu_start.ptr + srv_step as usize * (slot + 1) };
            if let Some(lightmap) = &material.lightmap {
                let resource = unsafe {
                    scene_upload_texture(
                        &self.device,
                        &self.queue,
                        &self.allocator,
                        &self.fence,
                        &mut self.fence_value,
                        self.fence_event,
                        lightmap,
                    )?
                };
                unsafe {
                    self.device.CreateShaderResourceView(&resource, Some(&view_desc), lightmap_handle);
                }
                textures.insert((*id, 1), resource);
                self.stats.resident_texture_bytes += lightmap.rgba.len() as u64;
            }
            else {
                unsafe {
                    self.device.CreateShaderResourceView(&default_texture, Some(&view_desc), lightmap_handle);
                }
            }
            material_slots.insert(*id, slot);
        }
        let (root, pso) = unsafe { scene_pso(&self.device, false)? };
        let (_, pso_additive) = unsafe { scene_pso(&self.device, true)? };
        let (sky_root, sky_pso) = unsafe { scene_sky_pso(&self.device)? };
        let mut targets = BTreeMap::new();
        for (id, view) in &self.views {
            targets.insert(id.clone(), unsafe { scene_gpu_view(&self.device, &view.desc)? });
        }
        let shadow = unsafe {
            scene_texture(
                &self.device,
                self.shadow_size,
                self.shadow_size,
                DXGI_FORMAT_D32_FLOAT,
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS(0x2),
                D3D12_RESOURCE_STATE_DEPTH_WRITE,
                None,
            )?
        };
        self.gpu = Some(SceneGpu {
            root,
            pso,
            pso_additive,
            sky_root,
            sky_pso,
            sky_slot: 1 + self.materials.len() * 2,
            sky_atlas: None,
            geometries: geometry_gpu,
            views: targets,
            buffers: BTreeMap::new(),
            shadow,
            shadow_size: self.shadow_size,
            srv_heap,
            srv_step,
            srv_gpu_start,
            material_slots,
            textures,
            default_texture,
        });
        if self.ever_built {
            self.stats.device_rebuilds += 1;
        }
        self.ever_built = true;
        Ok(())
    }
}

impl Drop for ResidentScene {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.fence_event);
        }
    }
}

impl Dx12Backend {
    /// Creates a resident GPU scene on this backend's device and queue.
    ///
    /// # Errors
    /// Invalid scene description or a failed D3D12 call.
    pub fn resident_scene(&self, desc: &ResidentSceneDesc) -> Result<ResidentScene> {
        ResidentScene::new(self, desc)
    }

    /// Creates a two-buffer flip-model swap chain for `hwnd` on this device's
    /// direct queue. The window must be a valid Win32 HWND in the current
    /// process. Both dimensions must be non-zero.
    pub fn create_swapchain(&self, hwnd: isize, width: u32, height: u32) -> Result<Dx12Swapchain> {
        if width == 0 || height == 0 {
            return Err(SchedulerError::Backend(
                "dx12".into(),
                format!("swap chain dimensions must be non-zero, got {width}x{height}"),
            ));
        }
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(dx_err)?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };
            let hwnd = windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void);
            let swap1 = factory
                .CreateSwapChainForHwnd(&self.queue, hwnd, &desc, None, None)
                .map_err(dx_err)?;
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
            let swapchain: IDXGISwapChain3 = swap1.cast().map_err(dx_err)?;
            Ok(Dx12Swapchain { swapchain, width, height, hwnd: hwnd.0 as isize })
        }
    }
}
