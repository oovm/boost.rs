//! 时间轴音轨：嵌入资产、轨道与片段、有理时钟取样、离线混音与波形摘要。
//!
//! 这里是动画端（Open2D/Open3D）与 Boost 之间的中立音频合同，不知道工程文档
//! 的字段拼写：资产按 id 引用并带固定修订，片段记录工程起点帧与源入出样本
//! （半开区间 `[入, 出)`），轨道记录持久静音与增益。独听与监听总音量是一次
//! 监听会话的临时状态，由 [`TimelineMixOptions`] 传入，不写回模型。
//!
//! 工程时钟是有理时间基。帧到样本的换算始终按「绝对端点四舍五入再相减」：
//! 起点样本与终点样本各自从帧号独立换算，禁止把每帧样本数取整后逐帧累加。
//! 源样本率与工程样本率不同时经共享的重采样器换算，不做隐式丢帧。缺失或解不
//! 开的资产是显式错误，错误消息带轨道、片段与资产 id，绝不静默补零冒充交付。

use std::collections::{BTreeMap, BTreeSet};

use data_binary_wav::{parse_wav_f32, parse_wav_pcm16, parse_wav_pcm24};
use media_digital_signal_processing::resample::StereoResampler;
use media_types::{Error, TimeBase};

use crate::audio::{clip_gain, quantize_pcm16};

/// 一条音轨的用途标签。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioTrackKind {
    /// 对白、独白与旁白。
    Dialogue,
    /// 动作拟音与音效。
    Sfx,
    /// 环境底声。
    Ambience,
    /// 配乐。
    Music,
}

impl AudioTrackKind {
    /// 解析规范的 kebab-case 名称；未知名称是显式错误。
    ///
    /// # Errors
    /// 名称不是 `dialogue`、`sfx`、`ambience` 或 `music` 时返回 `invalid_input`。
    pub fn parse(name: &str) -> Result<Self, Error> {
        match name {
            "dialogue" => Ok(Self::Dialogue),
            "sfx" => Ok(Self::Sfx),
            "ambience" => Ok(Self::Ambience),
            "music" => Ok(Self::Music),
            _ => Err(Error::invalid_input(format!("unknown audio track kind `{name}`"))),
        }
    }

    /// 规范名称，与 [`AudioTrackKind::parse`] 互逆。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dialogue => "dialogue",
            Self::Sfx => "sfx",
            Self::Ambience => "ambience",
            Self::Music => "music",
        }
    }
}

/// 一份固定的嵌入音频资产：原始 WAV 字节与修订号。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioAsset {
    /// 文档内稳定的资产 id。
    pub id: String,
    /// 固定修订号；替换内容必须产生新修订。
    pub revision: u32,
    /// 原始 WAV 字节：PCM16、PCM24 或 32 位浮点，单声道会按立体声展开。
    pub bytes: Vec<u8>,
}

/// 解码后的立体声资产，保留文件声明的样本率。
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedAsset {
    /// 文件 `fmt ` 块声明的样本率。
    pub sample_rate: u32,
    /// 交织展开的立体声帧。
    pub frames: Vec<[f32; 2]>,
}

/// 波形显示的峰值摘要。
#[derive(Clone, Debug, PartialEq)]
pub struct AudioWaveform {
    /// 资产自己的样本率。
    pub sample_rate: u32,
    /// 资产总帧数。
    pub frames: usize,
    /// 每个分箱的双声道最大绝对值。
    pub peaks: Vec<f32>,
}

impl AudioAsset {
    /// 原始字节的内容摘要，用来核对保存或迁目录前后源文件未被改写。
    #[must_use]
    pub fn digest(&self) -> String {
        media_types::digest(&self.bytes)
    }

    /// 解码资产字节；三种 WAV 口径之外或非 RIFF/WAVE 容器是显式错误。
    ///
    /// # Errors
    /// 字节不是受支持的 PCM16、PCM24 或 32 位浮点 WAV 时返回 `invalid_input`。
    pub fn decode(&self) -> Result<DecodedAsset, Error> {
        let (sample_rate, frames) = parse_wav_pcm16(&self.bytes)
            .map(|wav| (wav.sample_rate, wav.frames))
            .or_else(|| parse_wav_pcm24(&self.bytes).map(|wav| (wav.sample_rate, wav.frames)))
            .or_else(|| parse_wav_f32(&self.bytes).map(|wav| (wav.sample_rate, wav.frames)))
            .ok_or_else(|| {
                Error::invalid_input(format!(
                    "audio asset `{}` is not a PCM16, PCM24 or 32-bit float WAV",
                    self.id
                ))
            })?;
        Ok(DecodedAsset { sample_rate, frames })
    }

    /// 计算资产的波形峰值摘要。
    ///
    /// # Errors
    /// 资产无法解码，或 `bins` 为 0 时返回 `invalid_input`。
    pub fn waveform(&self, bins: usize) -> Result<AudioWaveform, Error> {
        let decoded = self.decode()?;
        waveform_summary(&decoded.frames, decoded.sample_rate, bins)
    }
}

/// 按固定分箱计算立体声峰值摘要；空分箱记为 0。
///
/// # Errors
/// 样本率为 0 或 `bins` 为 0 时返回 `invalid_input`。
pub fn waveform_summary(frames: &[[f32; 2]], sample_rate: u32, bins: usize) -> Result<AudioWaveform, Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("a waveform needs a positive sample rate"));
    }
    if bins == 0 {
        return Err(Error::invalid_input("a waveform needs at least one bin"));
    }
    let mut peaks = vec![0.0f32; bins];
    let count = frames.len();
    if count > 0 {
        for (index, slot) in peaks.iter_mut().enumerate() {
            let start = (index as u128 * count as u128 / bins as u128) as usize;
            let end = ((index as u128 + 1) * count as u128 / bins as u128) as usize;
            for frame in &frames[start..end] {
                *slot = slot.max(frame[0].abs()).max(frame[1].abs());
            }
        }
    }
    Ok(AudioWaveform { sample_rate, frames: count, peaks })
}

/// 一个片段：引用资产、记录工程起点帧与源入出样本。
#[derive(Clone, Debug)]
pub struct AudioClip {
    /// 时间轴内唯一稳定的片段 id。
    pub id: String,
    /// 引用的资产 id。
    pub asset: String,
    /// 工程起点帧（按时间轴的有理时间基换算为绝对样本）。
    pub start_frame: u32,
    /// 源起始样本（含）。
    pub source_in: usize,
    /// 源结束样本（不含）。
    pub source_out: usize,
    /// 片段线性增益，0..=4。
    pub gain: f32,
    /// 片段开头的线性淡入长度（输出样本）。
    pub fade_in: u32,
    /// 片段结尾的线性淡出长度（输出样本）。
    pub fade_out: u32,
    /// 锁定的片段在插入停顿时保持工程位置不动。
    pub locked: bool,
}

/// 一条音轨：用途标签、增益、持久静音与片段。
#[derive(Clone, Debug)]
pub struct AudioTrack {
    /// 时间轴内唯一稳定的轨道 id。
    pub id: String,
    /// 显示名称。
    pub name: String,
    /// 用途标签。
    pub kind: AudioTrackKind,
    /// 轨道线性增益，0..=4。
    pub gain: f32,
    /// 持久静音：写入工程并参与导出。
    pub muted: bool,
    /// 片段列表。
    pub clips: Vec<AudioClip>,
}

/// 一次监听会话的临时状态，不进入工程文档。
#[derive(Clone, Debug)]
pub struct TimelineMixOptions {
    /// 监听总音量，0..=4；缺省 1。
    pub monitor_gain: f32,
    /// 临时独听轨道 id；空表示监听所有未静音轨道。
    pub solo_tracks: Vec<String>,
}

impl Default for TimelineMixOptions {
    fn default() -> Self {
        Self { monitor_gain: 1.0, solo_tracks: Vec::new() }
    }
}

/// 一条完整的动画音轨时间轴。
#[derive(Clone, Debug)]
pub struct AudioTimeline {
    /// 工程有理时间基（如 24 fps 或 30000/1001）。
    pub time_base: TimeBase,
    /// 工程样本率；资产按共享重采样器换算到这一率。
    pub sample_rate: u32,
    /// 工程总帧数（半开区间 `[0, duration_frames)`）。
    pub duration_frames: u32,
    /// 嵌入资产。
    pub assets: Vec<AudioAsset>,
    /// 音轨，按声明顺序叠放。
    pub tracks: Vec<AudioTrack>,
}

/// 把帧号换算为绝对样本位置，四舍五入到最近样本。
///
/// 同一个端点无论单独换算还是作为区间端点都得到同一个样本，所以输出区间
/// 长度是「终点样本减起点样本」，不会随取整方式逐帧漂移。
///
/// # Errors
/// 样本率为 0、时间基非法或结果超出 `usize` 时返回 `invalid_input`。
pub fn sample_at_frame(time_base: TimeBase, sample_rate: u32, frame: u32) -> Result<usize, Error> {
    if sample_rate == 0 || time_base.numerator() == 0 || time_base.denominator() == 0 {
        return Err(Error::invalid_input("audio sample conversion needs a positive rate and time base"));
    }
    let numerator = u128::from(frame) * u128::from(sample_rate) * u128::from(time_base.denominator());
    let denominator = u128::from(time_base.numerator());
    let rounded = (2 * numerator + denominator) / (2 * denominator);
    usize::try_from(rounded).map_err(|_| Error::invalid_input("audio frame maps past the addressable sample range"))
}

/// 把源样本率下的样本号换算到另一率，四舍五入到最近样本。
///
/// 同一换算用于混音定位与时间轴拆分：切分点先按 [`sample_at_frame`] 落到
/// 工程样本，再按本函数回到资产样本率，两处端点规则一致。
///
/// # Errors
/// 任一率为 0 时返回 `invalid_input`。
pub fn scale_samples(index: usize, from_rate: u32, to_rate: u32) -> Result<usize, Error> {
    if from_rate == 0 || to_rate == 0 {
        return Err(Error::invalid_input("audio sample scaling needs positive rates"));
    }
    if from_rate == to_rate {
        return Ok(index);
    }
    let numerator = index as u128 * u128::from(to_rate);
    let rounded = (2 * numerator + u128::from(from_rate)) / (2 * u128::from(from_rate));
    usize::try_from(rounded).map_err(|_| Error::invalid_input("audio sample position exceeds usize"))
}

impl AudioTimeline {
    /// 工程帧对应的绝对样本位置。
    ///
    /// # Errors
    /// 见 [`sample_at_frame`]。
    pub fn sample_at_frame(&self, frame: u32) -> Result<usize, Error> {
        sample_at_frame(self.time_base, self.sample_rate, frame)
    }

    /// 工程总样本数，按同一绝对端点规则从 `duration_frames` 换算。
    ///
    /// # Errors
    /// 见 [`sample_at_frame`]。
    pub fn total_samples(&self) -> Result<usize, Error> {
        self.sample_at_frame(self.duration_frames)
    }

    /// 校验结构与引用：样本率、时间基、资产/轨道/片段 id 唯一性、增益范围、
    /// 片段起点在工程内与源区间非空。
    ///
    /// # Errors
    /// 任何一条不满足都返回 `invalid_input`，消息指明出错的轨道或片段。
    pub fn validate(&self) -> Result<(), Error> {
        if !(8_000..=192_000).contains(&self.sample_rate) {
            return Err(Error::invalid_input(format!(
                "audio timeline sample rate {} must be within 8000..=192000",
                self.sample_rate
            )));
        }
        if self.time_base.numerator() == 0 || self.time_base.denominator() == 0 {
            return Err(Error::invalid_input("audio timeline time base must be positive"));
        }
        if self.duration_frames == 0 {
            return Err(Error::invalid_input("audio timeline needs at least one frame"));
        }
        let mut asset_ids = BTreeSet::new();
        for asset in &self.assets {
            if asset.id.trim().is_empty() || !asset_ids.insert(asset.id.as_str()) {
                return Err(Error::invalid_input(format!("invalid or duplicate audio asset id `{}`", asset.id)));
            }
        }
        let mut track_ids = BTreeSet::new();
        let mut clip_ids = BTreeSet::new();
        for track in &self.tracks {
            if track.id.trim().is_empty() || !track_ids.insert(track.id.as_str()) {
                return Err(Error::invalid_input(format!("invalid or duplicate audio track id `{}`", track.id)));
            }
            if track.name.trim().is_empty() {
                return Err(Error::invalid_input(format!("audio track `{}` needs a name", track.id)));
            }
            if !track.gain.is_finite() || !(0.0..=4.0).contains(&track.gain) {
                return Err(Error::invalid_input(format!(
                    "audio track `{}` gain {} must be finite and within 0..=4",
                    track.id, track.gain
                )));
            }
            for clip in &track.clips {
                if clip.id.trim().is_empty() || !clip_ids.insert(clip.id.as_str()) {
                    return Err(Error::invalid_input(format!("invalid or duplicate audio clip id `{}`", clip.id)));
                }
                if !asset_ids.contains(clip.asset.as_str()) {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` references missing asset `{}`",
                        track.id, clip.id, clip.asset
                    )));
                }
                if clip.start_frame >= self.duration_frames {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` starts at frame {} outside the {} frame timeline",
                        track.id, clip.id, clip.start_frame, self.duration_frames
                    )));
                }
                if clip.source_in >= clip.source_out {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` source range {}..{} must be non-empty and increasing",
                        track.id, clip.id, clip.source_in, clip.source_out
                    )));
                }
                if !clip.gain.is_finite() || !(0.0..=4.0).contains(&clip.gain) {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` gain {} must be finite and within 0..=4",
                        track.id, clip.id, clip.gain
                    )));
                }
            }
        }
        Ok(())
    }

    /// 按当前修订、持久静音、增益与淡变混出整条立体声时间轴（监听选项取缺省）。
    ///
    /// # Errors
    /// 结构非法、引用缺失、资产无法解码或片段源区间超出资产长度时返回
    /// `invalid_input`，消息定位到轨道、片段与资产。
    pub fn render(&self, options: &TimelineMixOptions) -> Result<Vec<f32>, Error> {
        self.validate()?;
        let total = self.total_samples()?;
        self.mix(0..total, options)
    }

    /// 混出半开帧区间 `[start_frame, end_frame)`；区间端点各自按绝对样本舍入
    /// 换算后相减。
    ///
    /// # Errors
    /// 帧区间越界或不在递增顺序，或者混音本身失败时返回 `invalid_input`。
    pub fn render_frames(&self, start_frame: u32, end_frame: u32, options: &TimelineMixOptions) -> Result<Vec<f32>, Error> {
        self.validate()?;
        if start_frame > end_frame || end_frame > self.duration_frames {
            return Err(Error::invalid_input(format!(
                "audio frame range {start_frame}..{end_frame} is outside the {} frame timeline",
                self.duration_frames
            )));
        }
        let start = self.sample_at_frame(start_frame)?;
        let end = self.sample_at_frame(end_frame)?;
        self.mix(start..end, options)
    }

    /// 混出半开样本区间 `[start, end)`，供设备输出按缓冲窗口取音。
    ///
    /// # Errors
    /// 样本区间越界或混音失败时返回 `invalid_input`。
    pub fn render_samples(&self, range: std::ops::Range<usize>, options: &TimelineMixOptions) -> Result<Vec<f32>, Error> {
        self.mix(range, options)
    }

    /// 以缺省混音选项导出交织立体声 PCM16 WAV 字节。
    ///
    /// 浮点混音保留余量，只在交付边界量化为 PCM16；任何引用缺失或资产解不开
    /// 都返回错误，不静默补零。
    ///
    /// # Errors
    /// 混音或 WAV 封装失败时返回 `invalid_input`。
    pub fn export_wav(&self) -> Result<Vec<u8>, Error> {
        let mixed = self.render(&TimelineMixOptions::default())?;
        let pcm = quantize_pcm16(&mixed);
        data_binary_wav::encode_wav_pcm16(&pcm, self.sample_rate)
            .map_err(|error| Error::invalid_input(format!("wav export failed: {error}")))
    }

    /// 在 `at_frame` 之前插入 `frames` 帧停顿：未锁定且起点不早于插入点的片段
    /// 顺延，锁定的片段留在原位，工程总帧数增加。
    ///
    /// 顺延改变的是片段的工程帧号，具体样本位置仍由 [`AudioTimeline::sample_at_frame`]
    /// 在混音时重新换算，所以插入不会累积取整误差。
    ///
    /// # Errors
    /// 时间轴结构非法、插入帧数为 0、插入点越过结尾或帧号溢出时返回
    /// `invalid_input`。
    pub fn insert_frames(&mut self, at_frame: u32, frames: u32) -> Result<(), Error> {
        self.validate()?;
        if frames == 0 {
            return Err(Error::invalid_input("an inserted pause needs at least one frame"));
        }
        if at_frame > self.duration_frames {
            return Err(Error::invalid_input(format!(
                "cannot insert at frame {at_frame} past the {} frame timeline",
                self.duration_frames
            )));
        }
        let duration = self
            .duration_frames
            .checked_add(frames)
            .ok_or_else(|| Error::invalid_input("inserted pause exceeds the frame clock"))?;
        for track in &self.tracks {
            for clip in &track.clips {
                if !clip.locked && clip.start_frame >= at_frame && clip.start_frame.checked_add(frames).is_none() {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` moves past the frame clock",
                        track.id, clip.id
                    )));
                }
            }
        }
        self.duration_frames = duration;
        for track in &mut self.tracks {
            for clip in &mut track.clips {
                if !clip.locked && clip.start_frame >= at_frame {
                    clip.start_frame += frames;
                }
            }
        }
        Ok(())
    }

    fn mix(&self, range: std::ops::Range<usize>, options: &TimelineMixOptions) -> Result<Vec<f32>, Error> {
        self.validate()?;
        validate_mix_options(self, options)?;
        let total = self.total_samples()?;
        if range.start > range.end || range.end > total {
            return Err(Error::invalid_input(format!(
                "audio sample range {}..{} is outside the timeline's {total} samples",
                range.start, range.end
            )));
        }
        let length = range
            .len()
            .checked_mul(2)
            .ok_or_else(|| Error::invalid_input("audio timeline window is too large"))?;
        let mut buf = vec![0.0f32; length];

        // 每个被引用的资产都先解码并核对源区间：静音轨道与窗口外的片段也不
        // 隐藏坏资产，错误消息定位到第一条出错的轨道与片段。
        let mut prepared: BTreeMap<String, PreparedAsset> = BTreeMap::new();
        for track in &self.tracks {
            for clip in &track.clips {
                if !prepared.contains_key(&clip.asset) {
                    let asset = self.assets.iter().find(|asset| asset.id == clip.asset).ok_or_else(|| {
                        Error::invalid_input(format!(
                            "audio track `{}` clip `{}` references missing asset `{}`",
                            track.id, clip.id, clip.asset
                        ))
                    })?;
                    let decoded = asset.decode().map_err(|error| {
                        Error::invalid_input(format!(
                            "audio track `{}` clip `{}` cannot use asset `{}`: {}",
                            track.id, clip.id, clip.asset, error.message
                        ))
                    })?;
                    let source_frames = decoded.frames.len();
                    let source_rate = decoded.sample_rate;
                    let frames = resample_to(decoded.frames, source_rate, self.sample_rate).map_err(|error| {
                        Error::invalid_input(format!(
                            "audio track `{}` clip `{}` cannot resample asset `{}`: {}",
                            track.id, clip.id, clip.asset, error.message
                        ))
                    })?;
                    prepared.insert(clip.asset.clone(), PreparedAsset { source_frames, source_rate, frames });
                }
                let source_frames = prepared
                    .get(&clip.asset)
                    .map(|prepared| prepared.source_frames)
                    .ok_or_else(|| Error::invalid_input("missing prepared audio asset"))?;
                if clip.source_out > source_frames {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` source range {}..{} exceeds asset `{}` with {source_frames} frames",
                        track.id, clip.id, clip.source_in, clip.source_out, clip.asset
                    )));
                }
            }
        }

        let solo_active = !options.solo_tracks.is_empty();
        for track in &self.tracks {
            if track.muted || (solo_active && !options.solo_tracks.iter().any(|id| id == &track.id)) {
                continue;
            }
            for clip in &track.clips {
                let prepared = prepared
                    .get(&clip.asset)
                    .ok_or_else(|| Error::invalid_input("missing prepared audio asset"))?;
                let clip_start = self.sample_at_frame(clip.start_frame)?;
                let source_in = scale_samples(clip.source_in, prepared.source_rate, self.sample_rate)?;
                let source_out = scale_samples(clip.source_out, prepared.source_rate, self.sample_rate)?
                    .min(prepared.frames.len());
                let clip_len = source_out.saturating_sub(source_in);
                let placed = clip_len.min(total.saturating_sub(clip_start));
                if placed == 0 || clip_start >= range.end || clip_start.saturating_add(placed) <= range.start {
                    continue;
                }
                let first = range.start.saturating_sub(clip_start).min(placed);
                let end = range.end.saturating_sub(clip_start).min(placed);
                let fade_in = clip.fade_in as usize;
                let fade_out = clip.fade_out as usize;
                let base_gain = track.gain * clip.gain * options.monitor_gain;
                for i in first..end {
                    let at = clip_start + i - range.start;
                    let sample = prepared.frames[source_in + i];
                    let gain = base_gain * clip_gain(i, placed, fade_in, fade_out);
                    buf[at * 2] += sample[0] * gain;
                    buf[at * 2 + 1] += sample[1] * gain;
                }
            }
        }
        Ok(buf)
    }
}

fn validate_mix_options(timeline: &AudioTimeline, options: &TimelineMixOptions) -> Result<(), Error> {
    if !options.monitor_gain.is_finite() || !(0.0..=4.0).contains(&options.monitor_gain) {
        return Err(Error::invalid_input(format!(
            "audio monitor gain {} must be finite and within 0..=4",
            options.monitor_gain
        )));
    }
    for id in &options.solo_tracks {
        if !timeline.tracks.iter().any(|track| &track.id == id) {
            return Err(Error::invalid_input(format!("audio monitor solo references unknown track `{id}`")));
        }
    }
    Ok(())
}

struct PreparedAsset {
    source_frames: usize,
    source_rate: u32,
    /// 换算到工程样本率后的完整帧序列。
    frames: Vec<[f32; 2]>,
}

fn resample_to(frames: Vec<[f32; 2]>, from: u32, to: u32) -> Result<Vec<[f32; 2]>, Error> {
    if from == to {
        return Ok(frames);
    }
    let resampler = StereoResampler::new(from, to)
        .ok_or_else(|| Error::invalid_input(format!("cannot resample audio from {from} Hz to {to} Hz")))?;
    let total = resampler
        .output_frames(frames.len())
        .ok_or_else(|| Error::invalid_input("audio is too long to resample"))?;
    let span = resampler
        .input_range(frames.len(), 0..total)
        .ok_or_else(|| Error::invalid_input("audio resample window is out of range"))?;
    let mut out = vec![[0.0f32; 2]; total];
    resampler
        .convert(frames.len(), 0..total, &frames[span], &mut out)
        .ok_or_else(|| Error::invalid_input("audio resample failed"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo_constant(rate: u32, frames: usize, value: f32) -> Vec<u8> {
        let mut samples = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            samples.push(value);
            samples.push(value);
        }
        data_binary_wav::encode_wav_f32(&samples, rate).expect("encode constant wav")
    }

    fn stereo_ramp(rate: u32, frames: usize) -> Vec<u8> {
        let mut samples = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            let value = (index + 1) as f32 / (frames as f32 + 1.0);
            samples.push(value);
            samples.push(-value);
        }
        data_binary_wav::encode_wav_f32(&samples, rate).expect("encode ramp wav")
    }

    fn asset(id: &str, bytes: Vec<u8>) -> AudioAsset {
        AudioAsset { id: id.to_owned(), revision: 1, bytes }
    }

    fn clip(id: &str, asset: &str, start_frame: u32, source_in: usize, source_out: usize) -> AudioClip {
        AudioClip {
            id: id.to_owned(),
            asset: asset.to_owned(),
            start_frame,
            source_in,
            source_out,
            gain: 1.0,
            fade_in: 0,
            fade_out: 0,
            locked: false,
        }
    }

    fn track(id: &str, clips: Vec<AudioClip>) -> AudioTrack {
        AudioTrack {
            id: id.to_owned(),
            name: id.to_owned(),
            kind: AudioTrackKind::Dialogue,
            gain: 1.0,
            muted: false,
            clips,
        }
    }

    fn timeline(assets: Vec<AudioAsset>, tracks: Vec<AudioTrack>) -> AudioTimeline {
        AudioTimeline { time_base: TimeBase::from_fps(24), sample_rate: 48_000, duration_frames: 192, assets, tracks }
    }

    fn peak(samples: &[f32], from: usize, to: usize) -> f32 {
        samples[from * 2..to * 2].iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()))
    }

    #[test]
    fn frames_convert_to_absolute_rounded_sample_endpoints() {
        let base = TimeBase::rational(30_000, 1001).expect("ntsc base");
        assert_eq!(sample_at_frame(base, 48_000, 18_000).unwrap(), 28_828_800);
        assert_eq!(sample_at_frame(base, 48_000, 1).unwrap(), 1_602);
        let whole = TimeBase::from_fps(24);
        assert_eq!(sample_at_frame(whole, 48_000, 48).unwrap(), 96_000);
        assert_eq!(sample_at_frame(whole, 48_000, 192).unwrap(), 384_000);
        assert!(sample_at_frame(whole, 0, 1).is_err());
        assert_eq!(scale_samples(24_000, 24_000, 48_000).unwrap(), 48_000);
        assert_eq!(scale_samples(100, 48_000, 24_000).unwrap(), 50);
        assert_eq!(scale_samples(7, 48_000, 24_000).unwrap(), 4);
        assert!(scale_samples(1, 0, 48_000).is_err());
    }

    #[test]
    fn clips_land_on_absolute_samples_and_honor_source_trim() {
        let tone = asset("tone", stereo_constant(48_000, 48_000, 0.5));
        let mut placed = clip("c1", "tone", 48, 1000, 2000);
        placed.gain = 0.5;
        let mixed = timeline(vec![tone], vec![track("voice", vec![placed])]).render(&TimelineMixOptions::default()).unwrap();
        assert_eq!(mixed.len(), 384_000 * 2);
        assert_eq!(peak(&mixed, 0, 96_000), 0.0, "clip starts at frame 48 = sample 96000");
        assert!((mixed[96_000 * 2] - 0.25).abs() < 1e-6, "source sample 1000 lands at 96000");
        assert!((mixed[96_999 * 2] - 0.25).abs() < 1e-6, "source sample 1999 lands at 96999");
        assert_eq!(peak(&mixed, 97_000, 120_000), 0.0, "source out is exclusive");
    }

    #[test]
    fn fades_and_track_gain_shape_only_their_clip() {
        let tone = asset("tone", stereo_constant(48_000, 48_000, 0.5));
        let mut placed = clip("c1", "tone", 0, 0, 1000);
        placed.fade_in = 100;
        placed.fade_out = 100;
        let mut voice = track("voice", vec![placed]);
        voice.gain = 0.5;
        let mixed = timeline(vec![tone], vec![voice]).render(&TimelineMixOptions::default()).unwrap();
        assert_eq!(mixed[0], 0.0, "fade-in opens from silence");
        assert!((mixed[50 * 2] - 0.5 * 0.5 * 0.5).abs() < 1e-5, "half-way up the fade");
        assert!((mixed[500 * 2] - 0.25).abs() < 1e-6, "plateau applies track gain");
        assert_eq!(mixed[999 * 2], 0.0, "fade-out closes at the last sample");
        assert_eq!(peak(&mixed, 1000, 2000), 0.0);
    }

    #[test]
    fn persistent_mute_and_temporary_solo_control_audibility() {
        let first = asset("a", stereo_constant(48_000, 48_000, 0.25));
        let second = asset("b", stereo_constant(48_000, 48_000, 0.5));
        let mut left = track("left", vec![clip("c1", "a", 0, 0, 100)]);
        left.muted = true;
        let right = track("right", vec![clip("c2", "b", 0, 0, 100)]);
        let mut tl = timeline(vec![first, second], vec![left, right]);
        tl.duration_frames = 24;
        let plain = tl.render(&TimelineMixOptions::default()).unwrap();
        assert!((plain[0] - 0.5).abs() < 1e-6, "persistent mute stays silent in delivery");

        tl.tracks[0].muted = false;
        let both = tl.render(&TimelineMixOptions::default()).unwrap();
        assert!((both[0] - 0.75).abs() < 1e-6, "both tracks sum");
        let solo = TimelineMixOptions { monitor_gain: 0.5, solo_tracks: vec!["right".to_owned()] };
        let heard = tl.render(&solo).unwrap();
        assert!((heard[0] - 0.25).abs() < 1e-6, "solo keeps the named track and monitor gain scales it");
        let unknown = TimelineMixOptions { monitor_gain: 1.0, solo_tracks: vec!["ghost".to_owned()] };
        assert!(tl.render(&unknown).unwrap_err().message.contains("unknown track"));
    }

    #[test]
    fn missing_or_broken_assets_refuse_delivery_with_location() {
        let mut missing = timeline(Vec::new(), vec![track("voice", vec![clip("take-1", "a1", 0, 0, 10)])]);
        let error = missing.render(&TimelineMixOptions::default()).unwrap_err();
        assert!(error.message.contains("voice") && error.message.contains("take-1") && error.message.contains("a1"), "{}", error.message);
        assert!(missing.export_wav().is_err());

        let broken = asset("a1", b"not a wav".to_vec());
        missing.assets = vec![broken];
        let error = missing.render(&TimelineMixOptions::default()).unwrap_err();
        assert!(error.message.contains("cannot use asset `a1`"), "{}", error.message);

        let short = asset("a1", stereo_constant(48_000, 100, 0.5));
        let too_long = timeline(vec![short], vec![track("voice", vec![clip("take-1", "a1", 0, 0, 101)])]);
        let error = too_long.render(&TimelineMixOptions::default()).unwrap_err();
        assert!(error.message.contains("exceeds asset `a1` with 100 frames"), "{}", error.message);
    }

    #[test]
    fn insert_frames_moves_unlocked_clips_and_keeps_locked_ones() {
        let following_asset = asset("follow", stereo_constant(48_000, 1, 0.5));
        let locked_asset = asset("lock", stereo_constant(48_000, 1, 0.25));
        let following = clip("follow", "follow", 48, 0, 1);
        let locked = AudioClip { locked: true, ..clip("locked", "lock", 48, 0, 1) };
        let mut tl = timeline(vec![following_asset, locked_asset], vec![track("voice", vec![following, locked])]);
        let before = tl.render(&TimelineMixOptions::default()).unwrap();
        assert!((before[96_000 * 2] - 0.75).abs() < 1e-6, "both clips sound at frame 48 = sample 96000");
        assert_eq!(before[108_000 * 2], 0.0);

        tl.insert_frames(48, 6).unwrap();
        assert_eq!(tl.duration_frames, 198);
        assert_eq!(tl.sample_at_frame(54).unwrap(), 108_000);
        let following = &tl.tracks[0].clips[0];
        let locked = &tl.tracks[0].clips[1];
        assert_eq!((following.start_frame, locked.start_frame), (54, 48));
        let after = tl.render(&TimelineMixOptions::default()).unwrap();
        assert!((after[96_000 * 2] - 0.25).abs() < 1e-6, "locked clip stayed at sample 96000");
        assert!((after[108_000 * 2] - 0.5).abs() < 1e-6, "unlocked clip sounds at frame 54 = sample 108000");
        assert!(tl.insert_frames(48, 0).is_err());
        assert!(tl.insert_frames(500, 1).is_err());
    }

    #[test]
    fn assets_resample_to_the_timeline_rate_without_implicit_truncation() {
        let low = asset("low", stereo_constant(24_000, 24_000, 0.5));
        let placed = clip("c1", "low", 0, 0, 24_000);
        let mut tl = timeline(vec![low], vec![track("voice", vec![placed])]);
        tl.duration_frames = 24;
        let mixed = tl.render(&TimelineMixOptions::default()).unwrap();
        assert_eq!(mixed.len(), 48_000 * 2, "one second at 24000 Hz fills one second of the 48000 Hz timeline");
        assert!((mixed[1000 * 2] - 0.5).abs() < 0.02, "middle keeps level after resampling: {}", mixed[1000 * 2]);
        assert!((mixed[47_000 * 2] - 0.5).abs() < 0.02, "end of the converted clip keeps level: {}", mixed[47_000 * 2]);
        assert_eq!(tl.total_samples().unwrap(), 48_000);
    }

    #[test]
    fn waveform_bins_and_digest_follow_the_source_bytes() {
        let bytes = stereo_constant(48_000, 4, 0.25);
        let tone = asset("tone", bytes.clone());
        let wave = tone.waveform(2).unwrap();
        assert_eq!(wave.sample_rate, 48_000);
        assert_eq!(wave.frames, 4);
        assert_eq!(wave.peaks.len(), 2);
        assert!((wave.peaks[0] - 0.25).abs() < 1e-6 && (wave.peaks[1] - 0.25).abs() < 1e-6);
        let ramp = asset("ramp", stereo_ramp(48_000, 4));
        let wave = ramp.waveform(2).unwrap();
        assert!(wave.peaks[1] > wave.peaks[0]);
        assert!(tone.waveform(0).is_err());
        assert_eq!(tone.digest(), media_types::digest(&bytes));
        assert_ne!(tone.digest(), ramp.digest());
    }

    #[test]
    fn frame_and_sample_windows_match_the_full_mix_exactly() {
        let tone = asset("tone", stereo_constant(48_000, 48_000, 0.5));
        let mut placed = clip("c1", "tone", 24, 0, 20_000);
        placed.fade_in = 500;
        placed.fade_out = 500;
        let mut tl = timeline(vec![tone], vec![track("voice", vec![placed])]);
        tl.duration_frames = 96;
        let full = tl.render(&TimelineMixOptions::default()).unwrap();
        let options = TimelineMixOptions::default();
        let frames = tl.render_frames(24, 36, &options).unwrap();
        let start = tl.sample_at_frame(24).unwrap();
        let end = tl.sample_at_frame(36).unwrap();
        assert_eq!(frames, full[start * 2..end * 2]);
        let window = tl.render_samples(start + 17..start + 433, &options).unwrap();
        assert_eq!(window, full[(start + 17) * 2..(start + 433) * 2]);
        assert!(tl.render_frames(36, 24, &options).is_err());
        assert!(tl.render_frames(0, 193, &options).is_err());
    }

    #[test]
    fn delivery_wav_round_trips_and_clips_only_at_quantization() {
        let loud = asset("loud", stereo_constant(48_000, 48_000, 0.75));
        let mut tl = timeline(vec![loud], vec![track("bed", vec![clip("c1", "loud", 0, 0, 1000)])]);
        tl.tracks[0].clips.push(clip("c2", "loud", 0, 0, 1000));
        tl.duration_frames = 24;
        let mixed = tl.render(&TimelineMixOptions::default()).unwrap();
        assert!(mixed[0] > 1.0, "float mix keeps headroom above full scale: {}", mixed[0]);
        let wav = tl.export_wav().unwrap();
        let parsed = parse_wav_pcm16(&wav).expect("delivery wav parses");
        assert_eq!(parsed.sample_rate, 48_000);
        assert_eq!(parsed.frames.len(), 48_000);
        assert!(parsed.frames[0][0] > 0.999, "quantized at full scale: {}", parsed.frames[0][0]);
        let expected = quantize_pcm16(&mixed);
        assert_eq!(parsed.frames[0][0], f32::from(expected[0]) / 32_768.0);
    }

    #[test]
    fn validation_names_the_broken_reference() {
        let tone = asset("tone", stereo_constant(48_000, 100, 0.5));
        let mut tl = timeline(vec![tone.clone()], vec![track("voice", vec![clip("c1", "tone", 0, 10, 20)])]);
        assert!(tl.validate().is_ok());
        tl.tracks[0].gain = -1.0;
        assert!(tl.validate().unwrap_err().message.contains("gain"));
        tl.tracks[0].gain = 1.0;
        tl.tracks[0].clips[0].start_frame = 192;
        assert!(tl.validate().unwrap_err().message.contains("outside the 192 frame timeline"));
        tl.tracks[0].clips[0].start_frame = 0;
        tl.tracks[0].clips[0].source_in = 20;
        assert!(tl.validate().unwrap_err().message.contains("non-empty"));
        tl.tracks[0].clips[0].source_in = 10;
        tl.tracks.push(track("voice", Vec::new()));
        assert!(tl.validate().unwrap_err().message.contains("duplicate audio track id"));
        let mut empty = timeline(Vec::new(), Vec::new());
        empty.sample_rate = 0;
        assert!(empty.validate().unwrap_err().message.contains("sample rate"));
    }

    #[test]
    fn track_kind_names_round_trip() {
        for kind in [AudioTrackKind::Dialogue, AudioTrackKind::Sfx, AudioTrackKind::Ambience, AudioTrackKind::Music] {
            assert_eq!(AudioTrackKind::parse(kind.as_str()).unwrap(), kind);
        }
        assert!(AudioTrackKind::parse("foley").is_err());
    }
}
