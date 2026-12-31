//! 安装态 Sparkle 设备宿主：单一设备调用链、重复创建拒绝、创建失败回收、关闭重开与短音输出。
//!
//! 本模块只创建无窗口 DX12 离屏设备与系统默认音频输出设备，不创建窗口、不读取商业游戏资源，
//! 也不包含 Steam 或 RA3 官方启动逻辑。渲染/音频后端只在本模块的 `open_render` / `open_audio`
//! 中构造；其他模块与产品绑定只能经 [`SparkleDeviceHost`] 调用。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sparkle_audio::{AudioDevice, AudioDeviceInfo, Tone};
use sparkle_harness::{Expectation, ProbeValue, Tolerance, run_scenario};
use sparkle_renderer::scene3d::{Dx12Scene3dRenderer, Scene3dRenderer};
use sparkle_runtime::{InputEventKind, KEY_ENTER};

use crate::view::{VisualBlock, VisualCamera, VisualDrawOrder, VisualViewport, build_visual_scene, pick_visual};
use crate::{
    FootprintShape, Prototype, PrototypeArmor, PrototypeCatalog, Ra3AdapterScenario, Ra3Scene,
};
use std::collections::BTreeMap;

/// 产品绑定与 Sparkle 原生宿主共享的 ABI 标识。
pub const NATIVE_ABI: &str = "ra3.sparkle-native-abi/1";
/// 唯一设备调用链标识；报告必须原样写出该值。
pub const DEVICE_CHAIN: &str = "sparkle.ra3.device::SparkleDeviceHost";

/// 安装态自检的受控故障。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostFault {
    /// 不注入故障。
    None,
    /// 首次打开渲染设备返回创建失败，随后验证槽位未泄漏并可重新打开。
    RenderCreate,
    /// 首次打开音频设备返回创建失败，随后验证槽位未泄漏并可重新打开。
    AudioCreate,
}

impl HostFault {
    /// 解析命令行/绑定传入的故障名；空串与 `none` 等价。
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "" | "none" => Ok(Self::None),
            "render-create" | "device-create" => Ok(Self::RenderCreate),
            "audio-create" => Ok(Self::AudioCreate),
            other => Err(format!("未知的故障注入：{other}（可用 none、render-create、audio-create）")),
        }
    }

    /// 故障名。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::RenderCreate => "render-create",
            Self::AudioCreate => "audio-create",
        }
    }
}

/// 设备创建或释放错误；稳定错误码与归属阶段供绑定和验收直接读取。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceError {
    /// 设备已经打开；第二次创建必须拒绝，不能静默替换原句柄。
    AlreadyOpen {
        /// `render` 或 `audio`。
        kind: &'static str,
    },
    /// 设备创建失败（真实后端错误或受控故障注入）。
    CreateFailed {
        /// `render` 或 `audio`。
        kind: &'static str,
        /// 底层错误或注入说明。
        detail: String,
    },
    /// 尚未打开即请求设备操作。
    NotOpen {
        /// `render` 或 `audio`。
        kind: &'static str,
    },
}

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyOpen { kind } => write!(f, "{kind} device already open"),
            Self::CreateFailed { kind, detail } => write!(f, "{kind} device create failed: {detail}"),
            Self::NotOpen { kind } => write!(f, "{kind} device is not open"),
        }
    }
}

impl std::error::Error for DeviceError {}

impl DeviceError {
    /// 稳定原因码。
    pub fn code(&self) -> &'static str {
        match self {
            Self::AlreadyOpen { .. } => "device_already_open",
            Self::CreateFailed { .. } => "device_create_failed",
            Self::NotOpen { .. } => "device_not_open",
        }
    }

    /// 错误所属设备种类。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::AlreadyOpen { kind } | Self::CreateFailed { kind, .. } | Self::NotOpen { kind } => kind,
        }
    }
}

/// 设备宿主调用计数；用于核对只有一条调用链且关闭次数与成功打开次数闭合。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceGateCounters {
    /// 渲染设备打开尝试次数（含重复与注入失败）。
    pub render_open_attempts: u32,
    /// 渲染设备实际创建成功次数。
    pub render_open_successes: u32,
    /// 渲染设备创建失败次数。
    pub render_create_failures: u32,
    /// 渲染设备重复创建被拒绝次数。
    pub render_duplicate_rejects: u32,
    /// 渲染设备关闭次数。
    pub render_closes: u32,
    /// 音频设备打开尝试次数（含重复与注入失败）。
    pub audio_open_attempts: u32,
    /// 音频设备实际创建成功次数。
    pub audio_open_successes: u32,
    /// 音频设备创建失败次数。
    pub audio_create_failures: u32,
    /// 音频设备重复创建被拒绝次数。
    pub audio_duplicate_rejects: u32,
    /// 音频设备关闭次数。
    pub audio_closes: u32,
}

impl DeviceGateCounters {
    /// 是否所有成功打开的设备都已关闭。
    pub fn fully_closed(&self) -> bool {
        self.render_open_successes == self.render_closes && self.audio_open_successes == self.audio_closes
    }
}

/// 设备宿主事件（Unix 毫秒时间戳），供外部音频采集与原生报告对齐。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEvent {
    /// 事件发生时的 Unix 毫秒时间。
    pub at_unix_ms: u64,
    /// 事件名，例如 `render_open`、`tone`、`focus`、`audio_close`。
    pub name: &'static str,
    /// 事件细节。
    pub detail: String,
}

/// 设备宿主当前状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostStatus {
    /// 渲染设备是否打开。
    pub render_open: bool,
    /// 音频设备是否打开。
    pub audio_open: bool,
    /// 当前焦点状态。
    pub focused: bool,
    /// 调用计数。
    pub counters: DeviceGateCounters,
    /// 本宿主创建的窗口数（恒为 0）。
    pub windows_created: u32,
    /// 是否接入了窗口输入泵（离屏宿主恒为 false）。
    pub input_attached: bool,
    /// 唯一设备调用链。
    pub device_chain: &'static str,
}

/// 受控色块渲染结果；每个像素与对象 ID 均来自真实 GPU 读回。
#[derive(Debug, Clone, PartialEq)]
pub struct VisualReadbackCheck {
    /// 渲染设备身份。
    pub device: String,
    /// 前景像素颜色 `(170,100)`。
    pub foreground_pixel: [u8; 4],
    /// 前景对象 ID。
    pub foreground_id: u32,
    /// 前景深度。
    pub foreground_depth: f32,
    /// 背景像素颜色 `(110,100)`。
    pub background_pixel: [u8; 4],
    /// 背景对象 ID。
    pub background_id: u32,
    /// 背景深度。
    pub background_depth: f32,
    /// 空白像素对象 ID（应为 0）。
    pub blank_id: u32,
    /// 按物理坐标拾取前景对象 ID。
    pub pick_foreground: Option<u32>,
    /// 按物理坐标拾取背景对象 ID。
    pub pick_background: Option<u32>,
    /// 按物理坐标拾取空白结果（应为 `None`）。
    pub pick_blank: Option<u32>,
    /// 提交序号。
    pub submit_seq: u64,
    /// 读回序号。
    pub readback_seq: u64,
    /// 绘制调用数。
    pub draw_calls: u32,
    /// 实例数。
    pub instances: u32,
    /// 三角形数。
    pub triangles: u32,
}

impl VisualReadbackCheck {
    /// 校验受控色块画面符合 P1-B 合同（颜色容差 ±2，对象 ID 与遮挡关系精确）。
    pub fn passes(&self) -> bool {
        let color_near = |actual: [u8; 4], expected: [u8; 4]| {
            actual.iter().zip(expected.iter()).all(|(a, b)| a.abs_diff(*b) <= 2)
        };
        color_near(self.foreground_pixel, [25, 229, 51, 255])
            && color_near(self.background_pixel, [217, 25, 25, 255])
            && self.foreground_id == 1
            && self.background_id == 2
            && self.blank_id == 0
            && (self.foreground_depth - 0.2).abs() <= 0.01
            && (self.background_depth - 0.7).abs() <= 0.01
            && self.pick_foreground == Some(1)
            && self.pick_background == Some(2)
            && self.pick_blank.is_none()
            && self.draw_calls > 0
            && self.instances == 2
            && self.triangles == 4
    }
}

/// 安装态自有场景运行检查结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneRunCheck {
    /// 场景对象数。
    pub objects: usize,
    /// 成功提交的逻辑步数。
    pub steps: u64,
    /// 节点离屏帧数。
    pub frames: u64,
    /// 创建的窗口数（恒为 0）。
    pub windows_created: u64,
    /// 运行时观测数。
    pub observations: u64,
    /// 选中的首个对象下标（由运行时期望校验）。
    pub selected_index: i64,
    /// 选中的对象类型。
    pub selected_type: String,
}

/// 故障注入与恢复记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultOutcome {
    /// 注入的故障名。
    pub injected: String,
    /// 期望的错误码。
    pub expected_code: &'static str,
    /// 实际错误码。
    pub observed_code: String,
    /// 受控失败后是否重新打开成功。
    pub reopened_after_failure: bool,
    /// 注入失败后是否未泄漏已打开槽位。
    pub leaked_slot: bool,
    /// 错误归属。
    pub owner: &'static str,
}

/// 安装态自有场景自检报告。
#[derive(Debug, Clone, PartialEq)]
pub struct InstalledSelfCheck {
    /// 是否通过（注入创建失败模式为 false，但仍填 recovery 字段）。
    pub ok: bool,
    /// 阶段标识。
    pub stage: &'static str,
    /// 原因码；成功为 `ok`。
    pub reason: String,
    /// 补充详情。
    pub detail: Option<String>,
    /// 场景运行检查。
    pub scene_run: Option<SceneRunCheck>,
    /// GPU 受控色块读回检查。
    pub render: Option<VisualReadbackCheck>,
    /// 重复创建是否被拒绝。
    pub duplicate_rejected: bool,
    /// 渲染设备关闭后重开是否成功。
    pub reopen_succeeded: bool,
    /// 受控故障记录。
    pub fault: Option<FaultOutcome>,
    /// 最终调用计数。
    pub counters: DeviceGateCounters,
    /// 最终状态（必须全部关闭、无窗口、无输入附着）。
    pub status: HostStatus,
}

impl InstalledSelfCheck {
    /// 转为单行 JSON 文本，供薄绑定直接返回与验收账本保存。
    pub fn to_json(&self) -> String {
        let scene = self.scene_run.as_ref().map(|run| format!(
            "{{\"objects\":{},\"steps\":{},\"frames\":{},\"windowsCreated\":{},\"observations\":{},\"selectedIndex\":{},\"selectedType\":\"{}\"}}",
            run.objects, run.steps, run.frames, run.windows_created, run.observations, run.selected_index, json_escape(&run.selected_type)
        )).unwrap_or_else(|| "null".to_string());
        let render = self.render.as_ref().map(|render| format!(
            "{{\"device\":\"{}\",\"passes\":{},\"foregroundPixel\":{},\"backgroundPixel\":{},\"foregroundId\":{},\"backgroundId\":{},\"foregroundDepth\":{},\"backgroundDepth\":{},\"blankId\":{},\"pickForeground\":{},\"pickBackground\":{},\"pickBlank\":{},\"drawCalls\":{},\"instances\":{},\"triangles\":{},\"submitSeq\":{},\"readbackSeq\":{}}}",
            json_escape(&render.device), render.passes(),
            json_u8_4(render.foreground_pixel), json_u8_4(render.background_pixel),
            render.foreground_id, render.background_id, render.foreground_depth, render.background_depth, render.blank_id,
            json_opt_u32(render.pick_foreground), json_opt_u32(render.pick_background), json_opt_u32(render.pick_blank),
            render.draw_calls, render.instances, render.triangles, render.submit_seq, render.readback_seq
        )).unwrap_or_else(|| "null".to_string());
        format!(
            "{{\"schema\":\"sparkle.ra3.installed-selfcheck/v1\",\"ok\":{},\"stage\":\"{}\",\"reason\":\"{}\",\"detail\":{},\"sceneRun\":{},\"render\":{},\"duplicateRejected\":{},\"reopenSucceeded\":{},\"fault\":{},\"counters\":{},\"status\":{}}}",
            self.ok, json_escape(self.stage), json_escape(&self.reason), json_opt_string(&self.detail), scene, render,
            self.duplicate_rejected, self.reopen_succeeded, json_fault(self.fault.as_ref()), self.counters.to_json(), self.status.to_json()
        )
    }
}

fn json_u8_4(pixel: [u8; 4]) -> String {
    format!("[{},{},{},{}]", pixel[0], pixel[1], pixel[2], pixel[3])
}

fn json_opt_u32(value: Option<u32>) -> String {
    value.map(|v| v.to_string()).unwrap_or_else(|| "null".to_string())
}

/// 安装态 Sparkle 设备宿主。
pub struct SparkleDeviceHost {
    render: Option<Dx12Scene3dRenderer>,
    audio: Option<AudioDevice>,
    counters: DeviceGateCounters,
    focused: bool,
    windows_created: u32,
    input_attached: bool,
    events: Vec<HostEvent>,
}

impl Default for SparkleDeviceHost {
    fn default() -> Self {
        Self::new()
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_millis() as u64).unwrap_or(0)
}

impl SparkleDeviceHost {
    /// 构造尚未打开任何设备的宿主。
    pub fn new() -> Self {
        Self {
            render: None,
            audio: None,
            counters: DeviceGateCounters::default(),
            focused: true,
            windows_created: 0,
            input_attached: false,
            events: Vec::new(),
        }
    }

    fn record(&mut self, name: &'static str, detail: impl Into<String>) {
        self.events.push(HostEvent { at_unix_ms: now_unix_ms(), name, detail: detail.into() });
    }

    /// 已录制事件（按发生顺序）。
    pub fn events(&self) -> &[HostEvent] {
        &self.events
    }

    /// 当前状态快照。
    pub fn status(&self) -> HostStatus {
        HostStatus {
            render_open: self.render.is_some(),
            audio_open: self.audio.is_some(),
            focused: self.focused,
            counters: self.counters.clone(),
            windows_created: self.windows_created,
            input_attached: self.input_attached,
            device_chain: DEVICE_CHAIN,
        }
    }

    /// 唯一渲染设备打开入口。`inject_failure` 为 true 时在调用真实 DX12 后端口返回受控失败，
    /// 不占用槽位，随后可用 false 重新打开。
    pub fn open_render(&mut self, inject_failure: bool) -> Result<String, DeviceError> {
        self.counters.render_open_attempts += 1;
        if self.render.is_some() {
            self.counters.render_duplicate_rejects += 1;
            self.record("render_duplicate_rejected", "device_already_open");
            return Err(DeviceError::AlreadyOpen { kind: "render" });
        }
        if inject_failure {
            self.counters.render_create_failures += 1;
            self.record("render_create_failed", "injected");
            return Err(DeviceError::CreateFailed { kind: "render", detail: "injected render device create failure".to_string() });
        }
        match Dx12Scene3dRenderer::new() {
            Ok(renderer) => {
                let device = renderer.device_identity().to_string();
                self.render = Some(renderer);
                self.counters.render_open_successes += 1;
                self.record("render_open", device.clone());
                Ok(device)
            }
            Err(error) => {
                self.counters.render_create_failures += 1;
                let detail = error.to_string();
                self.record("render_create_failed", detail.clone());
                Err(DeviceError::CreateFailed { kind: "render", detail })
            }
        }
    }

    /// 关闭渲染设备；已关闭时返回 `Ok(false)`。
    pub fn close_render(&mut self) -> bool {
        if self.render.take().is_some() {
            self.counters.render_closes += 1;
            self.record("render_close", "released");
            true
        } else {
            false
        }
    }

    /// 使用真实 GPU 读回受控前后色块；不读取商业场景资源。
    pub fn render_visual_check(&mut self) -> Result<VisualReadbackCheck, DeviceError> {
        let Some(renderer) = self.render.as_mut()
        else {
            return Err(DeviceError::NotOpen { kind: "render" });
        };
        let device = renderer.device_identity().to_string();
        let viewport = VisualViewport::new(320, 200, 1.0, 320.0, 200.0).map_err(|detail| DeviceError::CreateFailed { kind: "render", detail })?;
        let camera = VisualCamera::new(0.0, 1.0).map_err(|detail| DeviceError::CreateFailed { kind: "render", detail })?;
        let blocks = [
            VisualBlock { object_id: 2, center_image: [110.0, 100.0], size_image: [60.0, 60.0], world_z: 0.7, color: [0.85, 0.10, 0.10, 1.0] },
            VisualBlock { object_id: 1, center_image: [170.0, 100.0], size_image: [60.0, 60.0], world_z: 0.2, color: [0.10, 0.90, 0.20, 1.0] },
        ];
        let scene = build_visual_scene(&viewport, &camera, &blocks, VisualDrawOrder::Submitted)
            .map_err(|detail| DeviceError::CreateFailed { kind: "render", detail })?;
        let frame = renderer.render(&scene).map_err(|error| DeviceError::CreateFailed { kind: "render", detail: error.to_string() })?;
        let pixel = |x: u32, y: u32| frame.pixel_at(x, y).ok_or_else(|| DeviceError::NotOpen { kind: "render" });
        let id = |x: u32, y: u32| frame.object_id(x, y).unwrap_or(0);
        let depth = |x: u32, y: u32| frame.depth_at(x, y).unwrap_or(1.0);
        let pick = |x: f32, y: f32| match pick_visual(&frame, &viewport, x, y) {
            crate::VisualPick::World { object_id } => object_id,
            crate::VisualPick::Ui => None,
        };
        Ok(VisualReadbackCheck {
            device,
            foreground_pixel: pixel(170, 100)?,
            foreground_id: id(170, 100),
            foreground_depth: depth(170, 100),
            background_pixel: pixel(110, 100)?,
            background_id: id(110, 100),
            background_depth: depth(110, 100),
            blank_id: id(300, 20),
            pick_foreground: pick(170.0, 100.0),
            pick_background: pick(110.0, 100.0),
            pick_blank: pick(300.0, 20.0),
            submit_seq: frame.submit_seq,
            readback_seq: frame.readback_seq,
            draw_calls: frame.draw_calls,
            instances: frame.instances,
            triangles: frame.triangles,
        })
    }

    /// 唯一音频设备打开入口。`inject_failure` 为 true 时返回受控创建失败且不占用槽位。
    pub fn open_audio(&mut self, inject_failure: bool) -> Result<AudioDeviceInfo, DeviceError> {
        self.counters.audio_open_attempts += 1;
        if self.audio.is_some() {
            self.counters.audio_duplicate_rejects += 1;
            self.record("audio_duplicate_rejected", "device_already_open");
            return Err(DeviceError::AlreadyOpen { kind: "audio" });
        }
        if inject_failure {
            self.counters.audio_create_failures += 1;
            self.record("audio_create_failed", "injected");
            return Err(DeviceError::CreateFailed { kind: "audio", detail: "injected audio device create failure".to_string() });
        }
        match AudioDevice::open_default() {
            Ok(device) => {
                let info = device.info().clone();
                self.audio = Some(device);
                self.counters.audio_open_successes += 1;
                self.record("audio_open", info.name.clone());
                Ok(info)
            }
            Err(error) => {
                self.counters.audio_create_failures += 1;
                let detail = error.to_string();
                self.record("audio_create_failed", detail.clone());
                Err(DeviceError::CreateFailed { kind: "audio", detail })
            }
        }
    }

    /// 已打开音频设备的信息。
    pub fn audio_info(&self) -> Option<&AudioDeviceInfo> {
        self.audio.as_ref().map(AudioDevice::info)
    }

    /// 关闭音频设备；已关闭时返回 `Ok(false)`。
    pub fn close_audio(&mut self) -> bool {
        if self.audio.take().is_some() {
            self.counters.audio_closes += 1;
            self.record("audio_close", "released");
            true
        } else {
            false
        }
    }

    /// 向已打开设备播放一条自有短音；未打开返回 `NotOpen`。
    pub fn play_tone(&mut self, freq_hz: f32, duration_ms: u32, volume: f32) -> Result<(), DeviceError> {
        let Some(device) = self.audio.as_ref()
        else {
            return Err(DeviceError::NotOpen { kind: "audio" });
        };
        if !freq_hz.is_finite() || freq_hz <= 0.0 || duration_ms == 0 || !volume.is_finite() {
            return Err(DeviceError::CreateFailed { kind: "audio", detail: "invalid tone parameters".to_string() });
        }
        device.play_tone(Tone::new(freq_hz, duration_ms, volume));
        self.record("tone", format!("{freq_hz}Hz {duration_ms}ms volume={volume}"));
        Ok(())
    }

    /// 应用失焦事件：只更新焦点状态，不关闭、不禁音音频设备。
    pub fn focus_lost(&mut self) {
        self.focused = false;
        self.record("focus", "focused=false");
    }

    /// 应用恢复焦点事件：只更新焦点状态，音频设备应仍是同一实例。
    pub fn focus_restored(&mut self) {
        self.focused = true;
        self.record("focus", "focused=true");
    }

    /// 关闭全部设备；返回是否有任一设备被关闭。
    pub fn close_all(&mut self) -> bool {
        let render = self.close_render();
        let audio = self.close_audio();
        render || audio
    }

    /// 等待指定毫秒，供音频采集与失焦周期对齐。
    pub fn wait_ms(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms.min(5_000)));
    }
}

/// 设备自检只验证“运行自有场景、渲染、读回与关闭重开”，不进入玩法规则；这里为自检场景中的类型构造
/// 仅用于选择/渲染的存活性原型。正式玩法运行必须传入产品从官方 XML 生成的完整原型目录。
fn selfcheck_liveness_catalog(scene: &Ra3Scene) -> PrototypeCatalog {
    let mut prototypes = BTreeMap::new();
    for object in &scene.objects {
        prototypes.entry(object.type_name.clone()).or_insert_with(|| Prototype {
            id: object.type_name.clone(),
            kind_of: vec!["SELECTABLE".to_string()],
            mobile: true,
            selectable: true,
            can_attack: false,
            max_health: object.gameplay.initial_health.max(1),
            speed_world_per_sec: 10.0,
            locomotor_id: None,
            shapes: vec![FootprintShape {
                shape_type: "BOX".to_string(),
                major_radius: 10.0,
                minor_radius: 10.0,
                height: 20.0,
                offset_x: 0.0,
                offset_y: 0.0,
                offset_z: 0.0,
            }],
            collision_radius: 10.0,
            footprint_offset_z: 0.0,
            weapon: None,
            production: None,
            armor: PrototypeArmor {
                armor_template_id: "selfcheck-liveness".to_string(),
                percent_by_damage_type: BTreeMap::new(),
                default_percent: 100.0,
            },
        });
    }
    PrototypeCatalog { prototypes }
}

/// 执行安装态自有场景自检：运行自有 RA3 场景、打开真实 DX12 设备读回受控色块、
/// 验证重复创建拒绝和关闭重开；可选注入渲染设备创建失败并验证回收后重开成功。
pub fn run_installed_self_check(scene_json: &str, fault: HostFault) -> InstalledSelfCheck {
    let mut host = SparkleDeviceHost::new();
    let scene = match Ra3Scene::from_json(scene_json) {
        Ok(scene) => scene,
        Err(error) => {
            return InstalledSelfCheck {
                ok: false,
                stage: "scene",
                reason: "scene_invalid".to_string(),
                detail: Some(error),
                scene_run: None,
                render: None,
                duplicate_rejected: false,
                reopen_succeeded: false,
                fault: None,
                counters: host.status().counters,
                status: host.status(),
            };
        }
    };
    let Some(first) = scene.objects.first()
    else {
        return InstalledSelfCheck {
            ok: false,
            stage: "scene",
            reason: "scene_empty".to_string(),
            detail: None,
            scene_run: None,
            render: None,
            duplicate_rejected: false,
            reopen_succeeded: false,
            fault: None,
            counters: host.status().counters,
            status: host.status(),
        };
    };
    let (image_x, image_y) = scene.world_to_image(first.world_x, first.world_y);
    let scenario = Ra3AdapterScenario::simulation("installed-selfcheck", scene.clone(), 3)
        .with_catalog(selfcheck_liveness_catalog(&scene))
        .with_inputs(vec![
            (1, InputEventKind::PointerMove { x: image_x, y: image_y }),
            (2, InputEventKind::Key { code: KEY_ENTER, pressed: true }),
            (3, InputEventKind::Key { code: KEY_ENTER, pressed: false }),
        ])
        .with_expectations(vec![
            Expectation::FieldAtStep {
                step: 2,
                field: "selected_index".to_string(),
                expected: ProbeValue::Int(0),
                tolerance: Tolerance::exact(),
            },
            Expectation::FieldAtStep {
                step: 2,
                field: "selected_type".to_string(),
                expected: ProbeValue::Text(first.type_name.clone()),
                tolerance: Tolerance::exact(),
            },
            Expectation::NoRuntimeFailure,
        ]);
    let report = run_scenario(&scenario);
    let scene_run = SceneRunCheck {
        objects: scene.objects.len(),
        steps: report.steps_committed,
        frames: report.frames_completed,
        windows_created: u64::from(report.windows_created),
        observations: report.observations as u64,
        selected_index: 0,
        selected_type: first.type_name.clone(),
    };
    if !report.status.is_success() {
        return InstalledSelfCheck {
            ok: false,
            stage: "runtime",
            reason: "self_scene_failed".to_string(),
            detail: Some(format!("runtime status={} at step {}", report.status.as_str(), report.steps_committed)),
            scene_run: Some(scene_run),
            render: None,
            duplicate_rejected: false,
            reopen_succeeded: false,
            fault: None,
            counters: host.status().counters,
            status: host.status(),
        };
    }

    let mut fault_outcome = None;
    if fault == HostFault::RenderCreate {
        let expected = matches!(host.open_render(true), Err(DeviceError::CreateFailed { .. }));
        if !expected {
            return self_check_failure(host, "fault", "fault_not_observed", "render create fault did not fail", Some(scene_run));
        }
        let leaked_slot = host.status().render_open;
        let reopened_after_failure = host.open_render(false).is_ok();
        fault_outcome = Some(FaultOutcome {
            injected: fault.as_str().to_string(),
            expected_code: "device_create_failed",
            observed_code: "device_create_failed".to_string(),
            reopened_after_failure,
            leaked_slot,
            owner: "sparkle.ra3.device",
        });
        if !reopened_after_failure || leaked_slot {
            return self_check_failure(host, "fault", "fault_recovery_failed", "render device did not recover after injected failure", Some(scene_run));
        }
    } else if host.open_render(false).is_err() {
        return self_check_failure(host, "open_render", "device_create_failed", "render device creation failed", Some(scene_run));
    }

    let duplicate_rejected = matches!(host.open_render(false), Err(DeviceError::AlreadyOpen { kind: "render" }));
    let render = match host.render_visual_check() {
        Ok(check) => check,
        Err(error) => return self_check_failure(host, "render", error.code(), &error.to_string(), Some(scene_run)),
    };
    let render_passed = render.passes();
    let closed = host.close_render();
    let reopen_succeeded = host.open_render(false).is_ok();
    let _ = host.close_render();
    let status = host.status();
    let fully_closed = status.counters.fully_closed() && !status.render_open && !status.audio_open;
    let no_residual = status.windows_created == 0 && !status.input_attached && status.counters.render_open_successes == status.counters.render_closes;
    let fault_expected_failure = fault == HostFault::RenderCreate;
    let ok = render_passed && duplicate_rejected && closed && reopen_succeeded && fully_closed && no_residual && !fault_expected_failure;
    let (reason, stage, detail) = if fault_expected_failure && render_passed && duplicate_rejected && reopen_succeeded && fully_closed {
        ("device_create_failed".to_string(), "open_render", Some("injected failure observed; slot recovered and later reopened".to_string()))
    } else if !render_passed {
        ("render_contract_failed".to_string(), "render", Some("controlled block readback did not match contract".to_string()))
    } else if !duplicate_rejected {
        ("duplicate_not_rejected".to_string(), "duplicate", None)
    } else if !reopen_succeeded || !fully_closed {
        ("release_or_reopen_failed".to_string(), "close_reopen", None)
    } else if !ok {
        ("residual_state".to_string(), "status", None)
    } else {
        ("ok".to_string(), "complete", None)
    };
    InstalledSelfCheck {
        ok,
        stage,
        reason,
        detail,
        scene_run: Some(scene_run),
        render: Some(render),
        duplicate_rejected,
        reopen_succeeded,
        fault: fault_outcome,
        counters: host.status().counters,
        status,
    }
}

fn self_check_failure(
    mut host: SparkleDeviceHost,
    stage: &'static str,
    reason: &str,
    detail: &str,
    scene_run: Option<SceneRunCheck>,
) -> InstalledSelfCheck {
    let _ = host.close_all();
    let status = host.status();
    InstalledSelfCheck {
        ok: false,
        stage,
        reason: reason.to_string(),
        detail: Some(detail.to_string()),
        scene_run,
        render: None,
        duplicate_rejected: false,
        reopen_succeeded: false,
        fault: None,
        counters: status.counters.clone(),
        status,
    }
}

/// 安装态音频循环检查报告：真实打开默认输出、重复创建拒绝、短音、失焦/恢复保持设备、
/// 关闭释放、重开与再次关闭。
#[derive(Debug, Clone, PartialEq)]
pub struct AudioCycleCheck {
    /// 正常路径是否通过；注入创建失败时为 false，但仍记录故障回收结果。
    pub ok: bool,
    /// 阶段标识。
    pub stage: &'static str,
    /// 原因码；成功为 `ok`。
    pub reason: String,
    /// 补充详情。
    pub detail: Option<String>,
    /// 首次打开的设备信息。
    pub initial_device: Option<AudioDeviceInfo>,
    /// 重开后设备信息。
    pub reopened_device: Option<AudioDeviceInfo>,
    /// 重复创建是否被拒绝且原设备保持打开。
    pub duplicate_rejected: bool,
    /// 失焦时原设备仍保持打开。
    pub focus_lost_preserved_open: bool,
    /// 恢复焦点时原设备仍保持打开。
    pub focus_restored_preserved_open: bool,
    /// 重开设备是否与首次一致。
    pub reopen_device_matches: bool,
    /// 首次关闭是否真正释放。
    pub closed_released: bool,
    /// 再次关闭是否为空操作。
    pub second_close_released_nothing: bool,
    /// 受控故障结果。
    pub fault: Option<FaultOutcome>,
    /// 最终调用计数。
    pub counters: DeviceGateCounters,
    /// 已录制事件（带 Unix 毫秒时间戳，供外部音频采集对齐）。
    pub events: Vec<HostEvent>,
    /// 最终状态（必须全部关闭、无窗口、无输入附着）。
    pub status: HostStatus,
}

impl AudioCycleCheck {
    /// 转为单行 JSON 文本，供薄绑定直接返回与验收账本保存。
    pub fn to_json(&self) -> String {
        let mut json = String::from("{\"schema\":\"sparkle.ra3.audio-cycle/v1\",");
        json.push_str(&format!("\"ok\":{},\"stage\":\"{}\",\"reason\":\"{}\",", self.ok, json_escape(self.stage), json_escape(&self.reason)));
        json.push_str(&format!("\"detail\":{},", json_opt_string(&self.detail)));
        json.push_str(&format!("\"initialDevice\":{},\"reopenedDevice\":{},", json_device(self.initial_device.as_ref()), json_device(self.reopened_device.as_ref())));
        json.push_str(&format!("\"duplicateRejected\":{},\"focusLostPreservedOpen\":{},\"focusRestoredPreservedOpen\":{},\"reopenDeviceMatches\":{},\"closedReleased\":{},\"secondCloseReleasedNothing\":{},", self.duplicate_rejected, self.focus_lost_preserved_open, self.focus_restored_preserved_open, self.reopen_device_matches, self.closed_released, self.second_close_released_nothing));
        json.push_str(&format!("\"fault\":{},", json_fault(self.fault.as_ref())));
        json.push_str(&format!("\"counters\":{},\"events\":{},\"status\":{}}}", self.counters.to_json(), json_events(&self.events), self.status.to_json()));
        json
    }
}

/// 执行安装态音频循环：真实输出设备、重复创建拒绝、失焦/恢复、关闭释放、重开与再次关闭。
/// `fault` 为 [`HostFault::AudioCreate`] 时先注入创建失败，验证未泄漏槽位并成功重开后再关闭。
pub fn run_installed_audio_cycle(fault: HostFault, duplicate: bool) -> AudioCycleCheck {
    let mut host = SparkleDeviceHost::new();
    if fault == HostFault::AudioCreate {
        let error = host.open_audio(true).expect_err("injected audio create failure must be returned");
        let leaked_slot = host.status().audio_open;
        let reopened_after_failure = host.open_audio(false).is_ok();
        let fault_outcome = FaultOutcome {
            injected: fault.as_str().to_string(),
            expected_code: "device_create_failed",
            observed_code: error.code().to_string(),
            reopened_after_failure,
            leaked_slot,
            owner: "sparkle.ra3.device",
        };
        let reopened_device = host.audio_info().cloned();
        let closed_released = host.close_audio();
        let second_close_released_nothing = !host.close_audio();
        let status = host.status();
        let fully_closed = status.counters.fully_closed() && !status.audio_open && !status.render_open;
        let ok = false;
        let (reason, stage, detail) = if leaked_slot || !reopened_after_failure || !closed_released || !fully_closed {
            ("fault_recovery_failed".to_string(), "open_audio", Some("injected failure observed but slot recovery was incomplete".to_string()))
        } else {
            ("device_create_failed".to_string(), "open_audio", Some("injected failure observed; slot recovered and later reopened".to_string()))
        };
        return AudioCycleCheck {
            ok,
            stage,
            reason,
            detail,
            initial_device: None,
            reopened_device,
            duplicate_rejected: false,
            focus_lost_preserved_open: false,
            focus_restored_preserved_open: false,
            reopen_device_matches: false,
            closed_released,
            second_close_released_nothing,
            fault: Some(fault_outcome),
            counters: status.counters.clone(),
            events: host.events().to_vec(),
            status,
        };
    }
    let initial = match host.open_audio(false) {
        Ok(info) => info,
        Err(error) => {
            let status = host.status();
            return AudioCycleCheck {
                ok: false,
                stage: "open_audio",
                reason: error.code().to_string(),
                detail: Some(error.to_string()),
                initial_device: None,
                reopened_device: None,
                duplicate_rejected: false,
                focus_lost_preserved_open: false,
                focus_restored_preserved_open: false,
                reopen_device_matches: false,
                closed_released: false,
                second_close_released_nothing: false,
                fault: None,
                counters: status.counters.clone(),
                events: host.events().to_vec(),
                status,
            };
        }
    };
    let duplicate_rejected = if duplicate {
        matches!(host.open_audio(false), Err(DeviceError::AlreadyOpen { kind: "audio" })) && host.status().audio_open && host.audio_info() == Some(&initial)
    } else {
        false
    };
    let played_first = host.play_tone(880.0, 180, 0.25).is_ok();
    host.wait_ms(430);
    host.focus_lost();
    let focus_lost_preserved_open = !host.status().focused && host.status().audio_open && host.audio_info() == Some(&initial);
    let played_focus = host.play_tone(1320.0, 180, 0.25).is_ok();
    host.wait_ms(430);
    host.focus_restored();
    let focus_restored_preserved_open = host.status().focused && host.status().audio_open && host.audio_info() == Some(&initial);
    let played_restored = host.play_tone(880.0, 180, 0.25).is_ok();
    host.wait_ms(430);
    let closed_released = host.close_audio();
    let second_close_released_nothing = !host.close_audio() && !host.status().audio_open;
    host.wait_ms(350);
    let reopened = host.open_audio(false).ok();
    let reopen_device_matches = reopened.as_ref().is_some_and(|info| info == &initial);
    let played_reopened = if reopened.is_some() { host.play_tone(660.0, 180, 0.25).is_ok() } else { false };
    host.wait_ms(430);
    let closed_again = host.close_audio();
    let status = host.status();
    let fully_closed = status.counters.fully_closed() && !status.audio_open && !status.render_open;
    let no_residual = status.windows_created == 0 && !status.input_attached && status.counters.audio_open_successes == status.counters.audio_closes;
    let ok = played_first && played_focus && played_restored && played_reopened && (!duplicate || duplicate_rejected) && focus_lost_preserved_open && focus_restored_preserved_open && closed_released && second_close_released_nothing && reopen_device_matches && closed_again && fully_closed && no_residual;
    let (reason, stage, detail) = if !played_first || !played_focus || !played_restored || !played_reopened {
        ("tone_play_failed".to_string(), "tone", Some("a tone could not be scheduled on the open device".to_string()))
    } else if duplicate && !duplicate_rejected {
        ("duplicate_not_rejected".to_string(), "duplicate", None)
    } else if !focus_lost_preserved_open || !focus_restored_preserved_open {
        ("focus_cycle_failed".to_string(), "focus", None)
    } else if !closed_released || !second_close_released_nothing || !closed_again {
        ("release_failed".to_string(), "close", None)
    } else if !reopen_device_matches {
        ("reopen_failed".to_string(), "reopen", None)
    } else if !fully_closed || !no_residual {
        ("residual_state".to_string(), "status", None)
    } else {
        ("ok".to_string(), "complete", None)
    };
    AudioCycleCheck {
        ok,
        stage,
        reason,
        detail,
        initial_device: Some(initial),
        reopened_device: reopened,
        duplicate_rejected,
        focus_lost_preserved_open,
        focus_restored_preserved_open,
        reopen_device_matches,
        closed_released,
        second_close_released_nothing,
        fault: None,
        counters: status.counters.clone(),
        events: host.events().to_vec(),
        status,
    }
}

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn json_opt_string(value: &Option<String>) -> String {
    value.as_ref().map(|text| format!("\"{}\"", json_escape(text))).unwrap_or_else(|| "null".to_string())
}

fn json_device(info: Option<&AudioDeviceInfo>) -> String {
    info.map(|info| format!(
        "{{\"name\":\"{}\",\"channels\":{},\"sampleRate\":{},\"sampleFormat\":\"{}\"}}",
        json_escape(&info.name), info.channels, info.sample_rate, json_escape(&info.sample_format)
    )).unwrap_or_else(|| "null".to_string())
}

fn json_fault(fault: Option<&FaultOutcome>) -> String {
    fault.map(|fault| format!(
        "{{\"injected\":\"{}\",\"expectedCode\":\"{}\",\"observedCode\":\"{}\",\"reopenedAfterFailure\":{},\"leakedSlot\":{},\"owner\":\"{}\"}}",
        json_escape(&fault.injected), json_escape(fault.expected_code), json_escape(&fault.observed_code), fault.reopened_after_failure, fault.leaked_slot, json_escape(fault.owner)
    )).unwrap_or_else(|| "null".to_string())
}

fn json_events(events: &[HostEvent]) -> String {
    let items = events.iter().map(|event| format!(
        "{{\"atUnixMs\":{},\"name\":\"{}\",\"detail\":\"{}\"}}",
        event.at_unix_ms, json_escape(event.name), json_escape(&event.detail)
    )).collect::<Vec<_>>().join(",");
    format!("[{items}]")
}

impl DeviceGateCounters {
    /// 计数转为 JSON 对象文本。
    pub fn to_json(&self) -> String {
        format!(
            "{{\"renderOpenAttempts\":{},\"renderOpenSuccesses\":{},\"renderCreateFailures\":{},\"renderDuplicateRejects\":{},\"renderCloses\":{},\"audioOpenAttempts\":{},\"audioOpenSuccesses\":{},\"audioCreateFailures\":{},\"audioDuplicateRejects\":{},\"audioCloses\":{},\"fullyClosed\":{}}}",
            self.render_open_attempts, self.render_open_successes, self.render_create_failures, self.render_duplicate_rejects, self.render_closes,
            self.audio_open_attempts, self.audio_open_successes, self.audio_create_failures, self.audio_duplicate_rejects, self.audio_closes, self.fully_closed()
        )
    }
}

impl HostStatus {
    /// 状态转为 JSON 对象文本。
    pub fn to_json(&self) -> String {
        format!(
            "{{\"renderOpen\":{},\"audioOpen\":{},\"focused\":{},\"windowsCreated\":{},\"inputAttached\":{},\"deviceChain\":\"{}\",\"counters\":{}}}",
            self.render_open, self.audio_open, self.focused, self.windows_created, self.input_attached, json_escape(self.device_chain), self.counters.to_json()
        )
    }
}
