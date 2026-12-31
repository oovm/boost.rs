//! 音频框架：输出设备 + 程序化短音 + Symphonia 文件解码（经 `spark-media`）。
//!
//! **不**包含曲库或玩法语义；游戏自行映射事件到 [`PlayRequest`] / `Tone` / 资源路径。
//!
//! 宿主侧基于 rodio 0.22：`MixerDeviceSink` + [`Player`]。

#![forbid(missing_docs)]
use std::{
    cell::{Cell, RefCell},
    f32::consts::PI,
    num::{NonZeroU16, NonZeroU32},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rodio::{
    DeviceSinkBuilder, DeviceTrait, MixerDeviceSink, Player, buffer::SamplesBuffer,
    cpal::{self, traits::HostTrait},
    source::Source,
};
use spark_types::SparkError;

/// 重新导出：游戏可预解码后缓存。
pub use spark_media::{AudioDecoder, PcmAudio};

fn nz_u16(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.max(1)).expect("channels >= 1")
}

fn nz_u32(v: u32) -> NonZeroU32 {
    NonZeroU32::new(v.max(1)).expect("sample_rate >= 1")
}

/// 一段短音描述（Hz / 毫秒 / 音量 0..=1）。
///
/// 实际播放时频率下限钳到约 20 Hz，音量钳到 `0..=1`（见 [`AudioBus::play_tone`]）。
#[derive(Debug, Clone, Copy)]
pub struct Tone {
    /// 基频，单位 Hz（建议可听范围；过低会被播放路径抬高）。
    pub freq_hz: f32,
    /// 持续时长，单位毫秒；`0` 仍会发出至少 1 个样本。
    pub duration_ms: u32,
    /// 线性增益，约定 `0.0` 静音、`1.0` 满幅；越界在播放时钳制。
    pub volume: f32,
}

impl Tone {
    /// 构造短音描述；字段语义见 [`Tone`] 各字段文档。
    pub const fn new(freq_hz: f32, duration_ms: u32, volume: f32) -> Self {
        Self { freq_hz, duration_ms, volume }
    }
}

/// 播放请求（事件式，由宿主在帧末 `flush`）。
#[derive(Debug, Clone)]
pub enum PlayRequest {
    /// 程序化正弦短音。
    Tone(Tone),
    /// 从路径解码并播放的音频文件（经 `spark-media` / Symphonia）。
    File(PathBuf),
}

/// 待播放队列。系统只 `push`，音频宿主 `flush` 到 [`AudioBus`]。
#[derive(Debug, Default)]
pub struct AudioQueue {
    pending: Vec<PlayRequest>,
}

impl AudioQueue {
    /// 空队列。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一条播放请求（FIFO）。
    pub fn push(&mut self, req: PlayRequest) {
        self.pending.push(req);
    }

    /// 入队一条 [`PlayRequest::Tone`]。
    pub fn play_tone(&mut self, tone: Tone) {
        self.push(PlayRequest::Tone(tone));
    }

    /// 入队一条 [`PlayRequest::File`]；路径在 `flush` 时才解码。
    pub fn play_file(&mut self, path: impl Into<PathBuf>) {
        self.push(PlayRequest::File(path.into()));
    }

    /// 待处理请求数。
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// 队列是否为空。
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// 丢弃全部待处理请求（不播放）。
    pub fn clear(&mut self) {
        self.pending.clear();
    }

    /// 排空队列并交给总线播放。文件失败写入 `errors`（若提供）。
    pub fn flush(&mut self, bus: &AudioBus, mut errors: Option<&mut Vec<SparkError>>) {
        for req in self.pending.drain(..) {
            match req {
                PlayRequest::Tone(t) => bus.play_tone(t),
                PlayRequest::File(path) => {
                    if let Err(e) = bus.play_file(&path) {
                        if let Some(out) = errors.as_deref_mut() {
                            out.push(e);
                        }
                        else {
                            tracing::warn!(
                                event = "spark.audio.play_file_failed",
                                error = %e,
                                path = %path.display()
                            );
                        }
                    }
                }
            }
        }
    }
}

/// 已打开的输出设备描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    /// 系统输出设备名（优先取 cpal 的结构化设备描述）。
    pub name: String,
    /// 混音声道数。
    pub channels: u16,
    /// 混音采样率（Hz）。
    pub sample_rate: u32,
    /// 混音样本格式（`Debug` 文本，例如 `F32`）。
    pub sample_format: String,
}

/// 显式打开输出设备时的结构化错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioDeviceError {
    /// 系统没有默认输出设备。
    NoDevice,
    /// 找到了候选设备但无法建立输出流。
    OpenFailed(String),
}

impl std::fmt::Display for AudioDeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDevice => write!(f, "no default audio output device"),
            Self::OpenFailed(message) => write!(f, "audio output device open failed: {message}"),
        }
    }
}

impl std::error::Error for AudioDeviceError {}

fn describe_device(device: &cpal::Device) -> String {
    let name = device
        .description()
        .ok()
        .map(|description| description.name().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "default-output".to_string());
    name
}

fn is_real_output_device(device: &cpal::Device) -> bool {
    device
        .description()
        .map(|description| description.driver().is_some_and(|driver| driver != "null"))
        .unwrap_or(false)
}

/// 已显式打开并持有的系统音频输出设备。
///
/// 与 [`AudioBus`] 不同，本类型打开失败返回 [`AudioDeviceError`]，适合安装自检和
/// 需要核对设备信息、重复创建与关闭释放的宿主。丢弃后输出流与后台播放停止。
pub struct AudioDevice {
    sink: MixerDeviceSink,
    info: AudioDeviceInfo,
    lost: Arc<AtomicBool>,
}

impl AudioDevice {
    /// 打开系统默认输出设备；失败不降级，返回结构化错误。
    pub fn open_default() -> Result<Self, AudioDeviceError> {
        let host = cpal::default_host();
        let default_device = host.default_output_device().ok_or(AudioDeviceError::NoDevice)?;
        let default_name = describe_device(&default_device);
        // 设备拔出或端点失效时，cpal 在音频线程报告流错误；仅置位，由拥有总线的一侧
        // 在后续播放请求中重新打开默认设备。回调不接触 sink，避免跨线程析构。
        let lost = Arc::new(AtomicBool::new(false));
        let callback = {
            let lost = Arc::clone(&lost);
            move |error: cpal::StreamError| {
                lost.store(true, Ordering::Release);
                tracing::warn!(event = "spark.audio.device_error", error = %error);
            }
        };
        let builder = DeviceSinkBuilder::from_device(default_device).map(|builder| builder.with_error_callback(callback.clone()));
        let (mut sink, name) = match builder.and_then(|builder| builder.open_stream()) {
            Ok(sink) => (sink, default_name),
            Err(first_error) => {
                let devices = host.output_devices().map_err(|error| AudioDeviceError::OpenFailed(format!("{first_error}; enumerate: {error}")))?;
                let mut opened = None;
                for device in devices.filter(is_real_output_device) {
                    let candidate_name = describe_device(&device);
                    let builder = DeviceSinkBuilder::from_device(device).map(|builder| builder.with_error_callback(callback.clone()));
                    if let Ok(sink) = builder.and_then(|builder| builder.open_sink_or_fallback()) {
                        opened = Some((sink, candidate_name));
                        break;
                    }
                }
                opened.ok_or_else(|| AudioDeviceError::OpenFailed(first_error.to_string()))?
            }
        };
        sink.log_on_drop(false);
        let config = sink.config();
        let info = AudioDeviceInfo {
            name,
            channels: config.channel_count().get(),
            sample_rate: config.sample_rate().get(),
            sample_format: format!("{:?}", config.sample_format()),
        };
        Ok(Self { sink, info, lost })
    }

    /// 已打开设备的实际混音描述。
    pub fn info(&self) -> &AudioDeviceInfo {
        &self.info
    }

    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// 播放程序化正弦短音（非阻塞，设备必须已打开）。
    pub fn play_tone(&self, tone: Tone) {
        let player = Player::connect_new(self.sink.mixer());
        let vol = tone.volume.clamp(0.0, 1.0);
        player.set_volume(vol);
        player.append(SineWave::new(tone.freq_hz, tone.duration_ms));
        player.detach();
    }

    /// 播放已解码 PCM（非阻塞）；空 PCM 直接忽略。
    pub fn play_pcm(&self, pcm: &PcmAudio) -> Result<(), SparkError> {
        if pcm.samples.is_empty() {
            return Ok(());
        }
        let player = Player::connect_new(self.sink.mixer());
        let buf = SamplesBuffer::new(nz_u16(pcm.channels), nz_u32(pcm.sample_rate), pcm.samples.clone());
        player.append(buf);
        player.detach();
        Ok(())
    }

    /// 播放 PCM 并返回可停止句柄；空 PCM 返回 `Ok(None)`。
    pub fn start_pcm(&self, pcm: &PcmAudio, volume: f32, speed: f32, looping: bool) -> Result<Option<Playback>, SparkError> {
        if pcm.samples.is_empty() {
            return Ok(None);
        }
        let player = Player::connect_new(self.sink.mixer());
        player.set_volume(volume.clamp(0.0, 1.0));
        player.set_speed(speed.clamp(0.05, 4.0));
        player.append(PcmStream::new(pcm, looping));
        Ok(Some(Playback { player }))
    }
}

/// 音频总线。创建设备失败时降级为静默（不崩游戏）。
///
/// 显式输出模式（[`AudioBus::try_open`]/[`AudioBus::open_default`]）在流报告设备失效后
/// 丢弃旧设备，并在下一次播放或查询设备信息时重新打开系统默认输出。
pub struct AudioBus {
    device: RefCell<Option<AudioDevice>>,
    muted: bool,
    output_enabled: bool,
    open_count: Cell<u64>,
}

impl AudioBus {
    /// 无输出设备的静默总线（测试 / 无音频宿主）。
    pub fn silent() -> Self {
        Self { device: RefCell::new(None), muted: true, output_enabled: false, open_count: Cell::new(0) }
    }

    /// 尝试打开系统默认输出设备；失败时降级为静默总线（`device == None` 且视为静音）。
    ///
    /// 成功时 `muted == false`；设备不可用时不返回错误，便于游戏在无声卡环境继续跑。
    pub fn try_open() -> Self {
        let bus = Self { device: RefCell::new(None), muted: false, output_enabled: true, open_count: Cell::new(0) };
        bus.recover_if_lost();
        bus
    }

    /// 显式打开系统默认输出设备，失败返回结构化错误而不是降级为静默。
    pub fn open_default() -> Result<Self, AudioDeviceError> {
        let device = AudioDevice::open_default()?;
        Ok(Self { device: RefCell::new(Some(device)), muted: false, output_enabled: true, open_count: Cell::new(1) })
    }

    /// 成功打开输出设备的累计次数（含首次打开与设备失效后的重新打开）。
    ///
    /// 静默总线始终为 `0`；显式输出模式首次打开失败时为 `0`，之后恢复成功递增。
    pub fn open_count(&self) -> u64 {
        self.open_count.get()
    }

    /// 重新打开默认输出设备；只有显式输出模式且非用户静音时生效。
    fn recover_if_lost(&self) {
        if !self.output_enabled || self.muted {
            return;
        }
        let lost = self.device.borrow().as_ref().is_some_and(AudioDevice::is_lost);
        if lost {
            tracing::warn!(event = "spark.audio.device_lost");
            *self.device.borrow_mut() = None;
        }
        let missing = self.device.borrow().is_none();
        if missing {
            match AudioDevice::open_default() {
                Ok(device) => {
                    tracing::info!(event = "spark.audio.output_ready", device = %device.info().name, recovered = true);
                    *self.device.borrow_mut() = Some(device);
                    self.open_count.set(self.open_count.get().saturating_add(1));
                }
                Err(err) => {
                    tracing::warn!(event = "spark.audio.output_unavailable", ?err, recovered = true);
                }
            }
        }
    }

    /// 已打开输出设备的描述（副本）；静默总线或当前无设备时返回 `None`。
    pub fn device_info(&self) -> Option<AudioDeviceInfo> {
        self.recover_if_lost();
        self.device.borrow().as_ref().map(|device| device.info().clone())
    }

    /// 设置用户静音开关；为真时 [`Self::play_tone`] / [`Self::play_file`] 等立即空操作。
    ///
    /// 与「无设备」独立：即使已打开设备，静音也会吞掉播放请求。
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// 当前是否静音：显式静音，或尚无可用输出设备时均为真。
    pub fn is_muted(&self) -> bool {
        self.muted || !self.output_enabled || self.device.borrow().is_none()
    }

    /// 播放程序化正弦短音（非阻塞）。
    pub fn play_tone(&self, tone: Tone) {
        if self.muted {
            return;
        }
        self.recover_if_lost();
        if let Some(device) = self.device.borrow().as_ref() {
            device.play_tone(tone);
        }
    }

    /// 用 Symphonia（`spark-media`）解码文件并播放。
    pub fn play_file(&self, path: impl AsRef<Path>) -> Result<(), SparkError> {
        if self.muted || !self.desired_output_available() {
            return Ok(());
        }
        let pcm = AudioDecoder::decode_path(path, None)?;
        self.play_pcm(&pcm)
    }

    /// 播放已解码 PCM。
    pub fn play_pcm(&self, pcm: &PcmAudio) -> Result<(), SparkError> {
        if self.muted {
            return Ok(());
        }
        self.recover_if_lost();
        let device = self.device.borrow();
        let Some(device) = device.as_ref()
        else {
            return Ok(());
        };
        device.play_pcm(pcm)
    }

    /// 播放 PCM 并返回可停止句柄。静音或无设备时返回 `Ok(None)`。
    ///
    /// `volume` 为 0..=1，`speed` 为 1.0 原速。`looping` 为真时循环到 [`Playback`] 停止。
    pub fn start_pcm(&self, pcm: &PcmAudio, volume: f32, speed: f32, looping: bool) -> Result<Option<Playback>, SparkError> {
        if self.muted {
            return Ok(None);
        }
        self.recover_if_lost();
        let device = self.device.borrow();
        let Some(device) = device.as_ref()
        else {
            return Ok(None);
        };
        device.start_pcm(pcm, volume, speed, looping)
    }

    /// 播放前判断是否需要/能够解码文件：不用户静音且显式输出。
    fn desired_output_available(&self) -> bool {
        self.recover_if_lost();
        self.device.borrow().is_some()
    }
}

/// 持有中的播放。丢弃或 [`Playback::stop`] 时停止。
pub struct Playback {
    player: Player,
}

impl Playback {
    /// 停止并清空。
    pub fn stop(self) {
        self.player.stop();
    }

    /// 调整音量（0..=1）。
    pub fn set_volume(&self, volume: f32) {
        self.player.set_volume(volume.clamp(0.0, 1.0));
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.player.stop();
    }
}

/// 交错 PCM 流。循环时在末尾回到 0。
pub struct PcmStream {
    samples: Arc<[f32]>,
    channels: NonZeroU16,
    sample_rate: NonZeroU32,
    index: usize,
    looping: bool,
}

impl PcmStream {
    /// 从 [`PcmAudio`] 构造 PCM 迭代器。`looping` 为真时在末尾回到起点。
    pub fn new(pcm: &PcmAudio, looping: bool) -> Self {
        Self {
            samples: Arc::from(pcm.samples.as_slice()),
            channels: nz_u16(pcm.channels),
            sample_rate: nz_u32(pcm.sample_rate),
            index: 0,
            looping,
        }
    }

    /// 声道数（至少 1；无效输入按 1 处理）。
    pub fn channels(&self) -> u16 {
        self.channels.get()
    }

    /// 采样率 Hz（至少 1；无效输入按 1 处理）。
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.get()
    }
}

impl Iterator for PcmStream {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.samples.is_empty() {
            return None;
        }
        if self.index >= self.samples.len() {
            if !self.looping {
                return None;
            }
            self.index = 0;
        }
        let sample = self.samples[self.index];
        self.index += 1;
        Some(sample)
    }
}

impl Source for PcmStream {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> NonZeroU16 {
        self.channels
    }

    fn sample_rate(&self) -> NonZeroU32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        if self.looping {
            return None;
        }
        let frames = self.samples.len() / self.channels.get() as usize;
        Some(Duration::from_secs_f64(frames as f64 / self.sample_rate.get() as f64))
    }
}

/// 有限长正弦源。
struct SineWave {
    freq: f32,
    sample_rate: NonZeroU32,
    samples_left: usize,
    t: f32,
}

impl SineWave {
    fn new(freq: f32, duration_ms: u32) -> Self {
        let sample_rate = nz_u32(44_100);
        let samples = (sample_rate.get() as u64 * duration_ms as u64 / 1000) as usize;
        Self { freq: freq.max(20.0), sample_rate, samples_left: samples.max(1), t: 0.0 }
    }
}

impl Iterator for SineWave {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.samples_left == 0 {
            return None;
        }
        self.samples_left -= 1;
        let sample = (self.t * self.freq * 2.0 * PI).sin() * 0.25;
        self.t += 1.0 / self.sample_rate.get() as f32;
        let fade = if self.samples_left < 256 { self.samples_left as f32 / 256.0 } else { 1.0 };
        Some(sample * fade)
    }
}

impl Source for SineWave {
    fn current_span_len(&self) -> Option<usize> {
        Some(self.samples_left)
    }

    fn channels(&self) -> NonZeroU16 {
        nz_u16(1)
    }

    fn sample_rate(&self) -> NonZeroU32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        let ms = self.samples_left as u64 * 1000 / self.sample_rate.get() as u64;
        Some(Duration::from_millis(ms))
    }
}
