use hardware_capability::{FeatureSet, WiredStrategies};
use hardware_ir::{Graph, ResourceId};
use hardware_scheduler::{Backend, Result};
use hardware_types::TaskNode;

use crate::{
    AdapterInfo, ComputeAdapterInfo, Probe3dCapability, Probe3dFrame, Probe3dRequest, ProgramCacheStats, ResidentInstance, ResidentSceneDesc,
    ResidentViewDesc, SceneMaterial, SceneSky, SceneStats, SharedBufferId, Vertex, ViewFrameStats, ViewVisibility,
};

/// The only failure a non-Windows DX12 handle can report.
fn unsupported() -> hardware_scheduler::Error {
    hardware_scheduler::Error::Backend("dx12".into(), "DirectX 12 backend requires Windows".into())
}

/// Non-Windows stub: DX12 is only available on Windows.
pub struct Dx12Backend {
    strategies: WiredStrategies,
}

impl Dx12Backend {
    /// DirectX 12 is unavailable off Windows.
    ///
    /// The stub used to hand out a handle whose every call failed; that made
    /// cross-platform callers treat the backend as usable and only discover
    /// otherwise mid-dispatch. Failing here lets them skip cleanly.
    pub fn new() -> Result<Self> {
        Err(unsupported())
    }

    /// Software-adapter fallback, equally unavailable off Windows.
    pub fn new_allowing_software() -> Result<Self> {
        Err(unsupported())
    }

    /// No adapter exists off Windows; report an empty software placeholder.
    pub fn adapter_info(&self) -> &AdapterInfo {
        static INFO: std::sync::OnceLock<AdapterInfo> = std::sync::OnceLock::new();
        INFO.get_or_init(|| AdapterInfo { name: String::new(), vendor_id: 0, device_id: 0, dedicated_memory: 0, software: true })
    }

    /// No device exists off Windows, so there is no removed-device verdict.
    pub fn device_removed_reason(&self) -> Option<i32> {
        None
    }

    /// No DXGI adapter exists on a non-Windows host, which is an empty list
    /// rather than a failure: probing for adapters is a query.
    pub fn enumerate_adapters() -> Result<Vec<AdapterInfo>> {
        Ok(Vec::new())
    }

    /// No DXCore adapter exists on a non-Windows host.
    pub fn enumerate_compute_adapters() -> Result<Vec<ComputeAdapterInfo>> {
        Ok(Vec::new())
    }

    /// Degrade-chain strategies resolved when the backend opened.
    pub fn strategies(&self) -> WiredStrategies {
        self.strategies
    }

    /// No multisampled raster target is ever created off Windows.
    pub fn raster_samples(&self) -> u32 {
        1
    }

    /// Descriptor path label (always empty on the stub).
    pub fn last_descriptor_path(&self) -> &'static str {
        ""
    }

    /// Sync path label (always empty on the stub).
    pub fn last_sync_path(&self) -> &'static str {
        ""
    }

    /// Pipeline path label (always empty on the stub).
    pub fn last_pipeline_path(&self) -> &'static str {
        ""
    }

    /// No pipeline cache is ever populated off Windows.
    pub fn program_cache_stats(&self) -> ProgramCacheStats {
        ProgramCacheStats::default()
    }

    /// No cached pipeline to drop off Windows.
    pub fn clear_program_cache(&mut self) {}

    /// Shared-buffer allocation, rejected on non-Windows hosts.
    pub fn shared_alloc(&mut self, _bytes: usize) -> Result<(SharedBufferId, isize)> {
        Err(unsupported())
    }

    /// Shared-buffer upload, rejected on non-Windows hosts.
    pub fn shared_write_f32(&mut self, _id: SharedBufferId, _values: &[f32]) -> Result<()> {
        Err(unsupported())
    }

    /// Shared-buffer NT handle, rejected on non-Windows hosts.
    pub fn shared_nt_handle(&self, _id: SharedBufferId) -> Result<isize> {
        Err(unsupported())
    }

    /// Shared-buffer publication, rejected on non-Windows hosts.
    pub fn publish_shared(&mut self, _resource: ResourceId, _shared: SharedBufferId) -> Result<()> {
        Err(unsupported())
    }

    /// Buffer upload, rejected on non-Windows hosts.
    ///
    /// The methods mirror the Windows surface so cross-platform tests compile
    /// against one API; every call fails explicitly instead of pretending to
    /// run a device that does not exist.
    pub fn write_f32(&mut self, _id: ResourceId, _values: &[f32]) -> Result<()> {
        Err(unsupported())
    }

    /// Float readback, rejected on non-Windows hosts.
    pub fn read_f32(&mut self, _id: ResourceId) -> Result<Vec<f32>> {
        Err(unsupported())
    }

    /// Byte readback, rejected on non-Windows hosts.
    pub fn read_u8(&mut self, _id: ResourceId) -> Result<Vec<u8>> {
        Err(unsupported())
    }

    /// Prepared-graph execution, rejected on non-Windows hosts.
    pub fn run_prepared(&mut self, _graph: &Graph) -> Result<()> {
        Err(unsupported())
    }

    /// Vertex-buffer rasterization, rejected on non-Windows hosts.
    pub fn draw_vertex_buffer(&mut self, _vertices: &[Vertex], _width: u32, _height: u32) -> Result<Vec<u8>> {
        Err(unsupported())
    }

    /// No 3D device exists off Windows, so the 3D probe reports every capability as absent.
    pub fn probe_3d_capabilities(&self) -> Vec<Probe3dCapability> {
        Vec::new()
    }

    /// 3D probe draw, rejected on non-Windows hosts.
    pub fn probe_3d(&mut self, _request: &Probe3dRequest<'_>) -> Result<Probe3dFrame> {
        Err(unsupported())
    }

    /// Resident GPU scenes, rejected on non-Windows hosts.
    pub fn resident_scene(&self, _desc: &ResidentSceneDesc) -> Result<ResidentScene> {
        Err(unsupported())
    }
}

impl Default for Dx12Backend {
    fn default() -> Self {
        Self { strategies: WiredStrategies::from_features(&FeatureSet::new()) }
    }
}

impl Backend for Dx12Backend {
    fn name(&self) -> &str {
        "dx12"
    }

    fn features(&self) -> FeatureSet {
        FeatureSet::new()
    }

    fn submit_task(&mut self, _graph: &Graph, _task: &TaskNode) -> Result<()> {
        Err(hardware_scheduler::Error::Backend("dx12".into(), "DirectX 12 backend requires Windows".into()))
    }
}
/// Non-Windows stub of the resident GPU scene: every call fails explicitly.
pub struct ResidentScene;

impl ResidentScene {
    /// Resident scenes need a DX12 device, which does not exist here.
    pub fn new(_backend: &Dx12Backend, _desc: &ResidentSceneDesc) -> Result<Self> {
        Err(unsupported())
    }
    /// Adding an instance fails without a device.
    pub fn add_instance(&mut self, _instance: &ResidentInstance) -> Result<()> {
        Err(unsupported())
    }
    /// Updating an instance fails without a device.
    pub fn update_instance(&mut self, _object: u32, _transform: [[f32; 4]; 4]) -> Result<()> {
        Err(unsupported())
    }
    /// Removing an instance fails without a device.
    pub fn remove_instance(&mut self, _object: u32) -> Result<()> {
        Err(unsupported())
    }
    /// Defining a view fails without a device.
    pub fn define_view(&mut self, _desc: &ResidentViewDesc) -> Result<()> {
        Err(unsupported())
    }
    /// Setting a clear colour fails without a device.
    pub fn set_view_clear_color(&mut self, _view_id: &str, _color: [f32; 4]) -> Result<()> {
        Err(unsupported())
    }

    /// Material update is rejected off Windows.
    pub fn update_material(&mut self, _material: &SceneMaterial) -> Result<()> {
        Err(unsupported())
    }

    /// View sky update is rejected off Windows.
    pub fn set_view_sky(&mut self, _view_id: &str, _sky: Option<SceneSky>) -> Result<()> {
        Err(unsupported())
    }
    /// Setting visibility fails without a device.
    pub fn set_visibility(&mut self, _view_id: &str, _visible: &[ViewVisibility]) -> Result<()> {
        Err(unsupported())
    }
    /// Rendering fails without a device.
    pub fn render(&mut self, _view_id: &str) -> Result<ViewFrameStats> {
        Err(unsupported())
    }
    /// Colour readback fails without a device.
    pub fn read_color(&mut self, _view_id: &str) -> Result<(u32, u32, Vec<u8>)> {
        Err(unsupported())
    }
    /// Combined colour/id/depth readback fails without a device.
    pub fn read_evidence(&mut self, _view_id: &str) -> Result<crate::ResidentEvidence> {
        Err(unsupported())
    }
    /// Region colour readback fails without a device.
    pub fn read_color_region(&mut self, _view_id: &str, _rect: (u32, u32, u32, u32)) -> Result<Vec<u8>> {
        Err(unsupported())
    }
    /// Region id readback fails without a device.
    pub fn read_ids_region(&mut self, _view_id: &str, _rect: (u32, u32, u32, u32)) -> Result<Vec<u32>> {
        Err(unsupported())
    }
    /// Simulated loss is a no-op without a device.
    pub fn simulate_device_loss(&mut self) {}
    /// No scene counters exist without a device.
    pub fn stats(&self) -> SceneStats {
        SceneStats::default()
    }
    /// No shadow map exists without a device.
    pub fn shadow_resident(&self) -> bool {
        false
    }
}
