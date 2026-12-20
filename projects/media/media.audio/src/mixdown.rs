//! 离线多轨混音：把已经渲染好的分轨交给调音台，混成一条立体声。
//!
//! 这里只做三件事——把作者写下的秒换算成采样帧、按声明建出调音台、把分轨
//! 交给 [`Console`] 混音。推子、声像、自动化、两架架式均衡、侧链闪避、发送、
//! 总线与房间返回全部由 `media.audio::bus` 实现，本模块不重新实现任何一条
//! DSP 规则，也不静默钳制或跳过：越界声明、找不到的轨道与父总线都是
//! `invalid_input`，声明的分轨读不出来直接失败，而不是留一条静音轨。

use std::collections::BTreeSet;

use media_codec::{DecodeLimits, MediaLibrary};
use media_synthesis::{MasterReport, SfxMaster};
use media_types::{Error, SAMPLE_RATE, TimeBase};

use crate::audio::{AudioPlan, ClipPlacement};
use crate::bus::{Bus, Console, Source, Strip};

/// 一条声明最多多少条分轨。
pub const MAX_MIX_STEMS: usize = 64;
/// 一条声明最多多少条轨道。
pub const MAX_MIX_TRACKS: usize = 32;
/// 一条声明最多多少条中间总线。
pub const MAX_MIX_BUSES: usize = 16;
/// 一次混音最长多少秒。
pub const MAX_MIX_SECONDS: f32 = 600.0;

fn one() -> f32 {
    1.0
}

fn room_size() -> f32 {
    0.5
}

fn room_tail() -> f32 {
    1.2
}

fn master() -> String {
    "master".to_string()
}

/// 一条分轨：一个已渲染的立体声 WAV，落位后交给调音台。
#[derive(data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct StemSpec {
    /// 分轨文件路径。
    pub src: String,
    /// 目标轨道名；缺省直连母带，不经过任何轨道处理。
    #[serde(default)]
    pub track: Option<String>,
    /// 落位时刻（秒），缺省 0。
    #[serde(default)]
    pub at: f32,
    /// 播放时长（秒）；缺省一直播到文件结尾。
    #[serde(default)]
    pub duration: Option<f32>,
    /// 从文件开头跳过的秒数，缺省 0。
    #[serde(default)]
    pub offset: f32,
    /// 线性增益，缺省 1。
    #[serde(default = "one")]
    pub volume: f32,
    /// 淡入秒数，缺省 0。
    #[serde(default)]
    pub fade_in: f32,
    /// 淡出秒数，缺省 0。
    #[serde(default)]
    pub fade_out: f32,
}

/// 干声侧链：用另一条轨道的电平压这条轨道。
#[derive(data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct DuckSpec {
    /// 触发轨道名，必须是同一份声明里声明的轨道。
    pub track: String,
    /// 最大衰减（dB），0..=24。
    pub depth: f32,
}

/// 一条轨道（推子条）：电平、声像、自动化、发送、均衡与侧链。
#[derive(data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct MixTrackSpec {
    /// 轨道名，与分轨的 `track` 对应。
    pub name: String,
    /// 线性增益，缺省 1。
    #[serde(default = "one")]
    pub gain: f32,
    /// 声像，-1 全左到 1 全右，缺省居中。
    #[serde(default)]
    pub pan: f32,
    /// 绝对增益点，`[秒, 值]`，按时间严格递增。
    #[serde(default)]
    pub gain_points: Vec<(f32, f32)>,
    /// 绝对声像点，`[秒, 值]`，按时间严格递增。
    #[serde(default)]
    pub pan_points: Vec<(f32, f32)>,
    /// 房间发送量 0..=1，缺省 0。
    #[serde(default)]
    pub send: f32,
    /// 发送取自推子之前。
    #[serde(default)]
    pub pre_fader: bool,
    /// 干声侧链，缺省不压。
    #[serde(default)]
    pub duck: Option<DuckSpec>,
    /// 目标总线，缺省母带。
    #[serde(default = "master")]
    pub bus: String,
    /// 两架架式均衡（低频架 220 Hz、高频架 4 kHz）的 dB 增益，缺省直通。
    #[serde(default)]
    pub eq: Option<[f32; 2]>,
    /// 延迟补偿（毫秒），用来对齐并行链路。
    #[serde(default)]
    pub delay_ms: f32,
}

/// 一条中间总线：轨道与母带之间的混音节点。
#[derive(data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct MixBusSpec {
    /// 总线名，不能是 `master`。
    pub name: String,
    /// 父级总线或母带，缺省母带。
    #[serde(default = "master")]
    pub parent: String,
    /// 线性增益，缺省 1。
    #[serde(default = "one")]
    pub gain: f32,
    /// 本总线自有房间的发送量 0..=1，缺省 0。
    #[serde(default)]
    pub send: f32,
    /// 本总线房间尺寸 0..=1。
    #[serde(default = "room_size")]
    pub size: f32,
    /// 本总线房间的 RT60 秒。
    #[serde(default = "room_tail")]
    pub tail: f32,
}

/// 一份可渲染的多轨混音声明。
///
/// 声明的分轨是已经渲染好的 WAV，所以这份合同与合成器无关：任何产品都能
/// 用它把分轨过一遍调音台，而不必把合成参数搬进混音器。
#[derive(data_model::FromData, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct ConsoleMixSpec {
    /// 采样率；缺省取项目默认值。
    #[serde(default)]
    pub sample_rate: Option<u32>,
    /// 混音时长（秒），超过它的分轨尾巴会被切掉，所以声明必须自己站得住。
    pub duration: f32,
    /// 分轨，从下到上按声明顺序叠放。
    pub stems: Vec<StemSpec>,
    /// 轨道设置；每条声明的轨道都必须至少有一条分轨。
    #[serde(default)]
    pub tracks: Vec<MixTrackSpec>,
    /// 中间总线。
    #[serde(default)]
    pub buses: Vec<MixBusSpec>,
    /// 交付母带；缺省只做调音台混音，不做响度与真峰值处理。
    #[serde(default)]
    pub master: Option<SfxMaster>,
    /// 全局房间尺寸 0..=1。
    #[serde(default = "room_size")]
    pub size: f32,
    /// 全局房间 RT60 秒。
    #[serde(default = "room_tail")]
    pub tail: f32,
}

fn finite_within(value: f32, min: f32, max: f32) -> bool {
    value.is_finite() && (min..=max).contains(&value)
}

impl ConsoleMixSpec {
    /// 本次混音实际使用的采样率，缺省取项目默认值。
    #[must_use]
    pub fn resolved_rate(&self) -> u32 {
        self.sample_rate.unwrap_or(SAMPLE_RATE)
    }

    /// 解析采样率，越界即拒绝。
    fn rate(&self) -> Result<u32, Error> {
        let rate = self.resolved_rate();
        if !(8_000..=192_000).contains(&rate) {
            return Err(Error::invalid_input(format!("mix sample rate {rate} must be within 8000..=192000")));
        }
        Ok(rate)
    }

    /// 把秒换算成采样帧；调用前必须已经校验过有限且非负。
    fn frames(&self, rate: u32, seconds: f32) -> u32 {
        (f64::from(seconds) * f64::from(rate)).round() as u32
    }

    /// 校验整份声明，返回实际使用的采样率。
    ///
    /// # Errors
    /// 采样率、时长、分轨、轨道、总线与自动化越界，名字重复或缺失，
    /// 找不到的轨道与父总线，总线成环——都是 `invalid_input`。
    pub fn validate(&self) -> Result<u32, Error> {
        let rate = self.rate()?;
        if !self.duration.is_finite() || self.duration <= 0.0 || self.duration > MAX_MIX_SECONDS {
            return Err(Error::invalid_input(format!(
                "mix duration {} must be finite, positive and at most {MAX_MIX_SECONDS} seconds",
                self.duration
            )));
        }
        if self.stems.is_empty() {
            return Err(Error::invalid_input("a console mix needs at least one stem"));
        }
        if self.stems.len() > MAX_MIX_STEMS {
            return Err(Error::invalid_input(format!(
                "console mix holds {} stems, at most {MAX_MIX_STEMS} are allowed",
                self.stems.len()
            )));
        }
        if self.tracks.len() > MAX_MIX_TRACKS {
            return Err(Error::invalid_input(format!(
                "console mix holds {} tracks, at most {MAX_MIX_TRACKS} are allowed",
                self.tracks.len()
            )));
        }
        if self.buses.len() > MAX_MIX_BUSES {
            return Err(Error::invalid_input(format!(
                "console mix holds {} buses, at most {MAX_MIX_BUSES} are allowed",
                self.buses.len()
            )));
        }
        if !(0.0..=1.0).contains(&self.size) || !(0.05..=8.0).contains(&self.tail) {
            return Err(Error::invalid_input("mix room size must be within 0..=1 and its tail within 0.05..=8 seconds"));
        }
        if let Some(master) = &self.master {
            master.validate()?;
        }
        let mut bus_names = BTreeSet::new();
        for bus in &self.buses {
            if bus.name.trim().is_empty() || bus.name == "master" || !bus_names.insert(bus.name.as_str()) {
                return Err(Error::invalid_input(format!("invalid or duplicate mix bus `{}`", bus.name)));
            }
            if !finite_within(bus.gain, 0.0, 4.0)
                || !finite_within(bus.send, 0.0, 1.0)
                || !finite_within(bus.size, 0.0, 1.0)
                || !finite_within(bus.tail, 0.05, 8.0)
            {
                return Err(Error::invalid_input(format!("mix bus `{}` carries an out-of-range value", bus.name)));
            }
            if bus.parent != "master" && !self.buses.iter().any(|other| other.name == bus.parent) {
                return Err(Error::invalid_input(format!("mix bus `{}` references unknown parent `{}`", bus.name, bus.parent)));
            }
        }
        // 沿父级往上走，走不出已知总线就说明成环。
        for bus in &self.buses {
            let mut parent = bus.parent.as_str();
            for _ in 0..=self.buses.len() {
                match self.buses.iter().find(|other| other.name == parent) {
                    Some(next) => parent = next.parent.as_str(),
                    None => break,
                }
                if parent == bus.name {
                    return Err(Error::invalid_input(format!("mix bus routing contains a cycle at `{}`", bus.name)));
                }
            }
        }
        let end = self.frames(rate, self.duration) as usize;
        let mut track_names = BTreeSet::new();
        for track in &self.tracks {
            if track.name.trim().is_empty() || track.name == "master" || !track_names.insert(track.name.as_str()) {
                return Err(Error::invalid_input(format!("invalid or duplicate mix track `{}`", track.name)));
            }
            if !finite_within(track.gain, 0.0, 4.0) || !finite_within(track.pan, -1.0, 1.0) || !finite_within(track.send, 0.0, 1.0) {
                return Err(Error::invalid_input(format!("mix track `{}` carries an out-of-range fader, pan or send", track.name)));
            }
            if track.bus != "master" && !bus_names.contains(track.bus.as_str()) {
                return Err(Error::invalid_input(format!("mix track `{}` targets unknown bus `{}`", track.name, track.bus)));
            }
            if let Some(duck) = &track.duck {
                if duck.track == track.name || !self.tracks.iter().any(|other| other.name == duck.track) {
                    return Err(Error::invalid_input(format!("mix track `{}` sides into unknown track `{}`", track.name, duck.track)));
                }
                if !finite_within(duck.depth, 0.0, 24.0) {
                    return Err(Error::invalid_input(format!("mix track `{}` sidechain depth must be within 0..=24 dB", track.name)));
                }
            }
            if let Some([low, high]) = track.eq {
                if !finite_within(low, -24.0, 24.0) || !finite_within(high, -24.0, 24.0) {
                    return Err(Error::invalid_input(format!("mix track `{}` shelf gains must be within -24..=24 dB", track.name)));
                }
            }
            if !finite_within(track.delay_ms, -1000.0, 1000.0) {
                return Err(Error::invalid_input(format!("mix track `{}` delay must be within -1000..=1000 ms", track.name)));
            }
            for (label, points, min, max) in
                [("gain", &track.gain_points, 0.0, 4.0), ("pan", &track.pan_points, -1.0, 1.0)]
            {
                let mut previous = None;
                for (seconds, value) in points {
                    if !seconds.is_finite() || *seconds < 0.0 || !finite_within(*value, min, max) {
                        return Err(Error::invalid_input(format!("mix track `{}` {label} automation is out of range", track.name)));
                    }
                    let frame = self.frames(rate, *seconds) as usize;
                    if frame > end || previous.is_some_and(|last| frame <= last) {
                        return Err(Error::invalid_input(format!(
                            "mix track `{}` {label} automation must be strictly increasing and inside the mix",
                            track.name
                        )));
                    }
                    previous = Some(frame);
                }
            }
        }
        for (index, stem) in self.stems.iter().enumerate() {
            if stem.src.trim().is_empty() {
                return Err(Error::invalid_input(format!("mix stem {index} has an empty source")));
            }
            if !stem.at.is_finite() || stem.at < 0.0 || self.frames(rate, stem.at) as usize >= end {
                return Err(Error::invalid_input(format!("mix stem {index} starts outside the mix at {} seconds", stem.at)));
            }
            if !stem.offset.is_finite() || stem.offset < 0.0 {
                return Err(Error::invalid_input(format!("mix stem {index} offset must be finite and non-negative")));
            }
            if !finite_within(stem.volume, 0.0, 4.0) {
                return Err(Error::invalid_input(format!("mix stem {index} volume {} must be within 0..=4", stem.volume)));
            }
            if !stem.fade_in.is_finite() || stem.fade_in < 0.0 || !stem.fade_out.is_finite() || stem.fade_out < 0.0 {
                return Err(Error::invalid_input(format!("mix stem {index} fades must be finite and non-negative")));
            }
            if let Some(duration) = stem.duration {
                if !duration.is_finite() || duration <= 0.0 {
                    return Err(Error::invalid_input(format!("mix stem {index} duration {duration} must be finite and positive")));
                }
                if !stem.at.is_finite() || stem.at + duration > self.duration {
                    return Err(Error::invalid_input(format!(
                        "mix stem {index} runs {}..{} past the {} second mix",
                        stem.at,
                        stem.at + duration,
                        self.duration
                    )));
                }
            }
            if let Some(track) = &stem.track {
                if !track_names.contains(track.as_str()) {
                    return Err(Error::invalid_input(format!("mix stem {index} targets undeclared track `{track}`")));
                }
            }
        }
        for track in &self.tracks {
            if !self.stems.iter().any(|stem| stem.track.as_deref() == Some(track.name.as_str())) {
                return Err(Error::invalid_input(format!("mix track `{}` has no stems", track.name)));
            }
        }
        Ok(rate)
    }

    /// 校验并混出整条立体声，返回交织的采样。
    ///
    /// # Errors
    /// 见 [`ConsoleMixSpec::validate`]；分轨读不出来或解码失败是显式错误，
    /// 调音台自己的合同也在混音前再拒一次。
    pub fn render(&self) -> Result<Vec<f32>, Error> {
        self.render_with_report().map(|(samples, _)| samples)
    }

    /// 混音并跑交付母带，返回交织采样与母带实测报告。
    ///
    /// 声明了 `master` 时，调音台输出先被拉到目标响度、再压到真峰值上限，
    /// 报告回报实测值；没有声明就不做任何处理，报告是 `None`。母带复用
    /// [`SfxMaster::apply`]，所以调音台路径与叠层路径的交付合同是同一条。
    ///
    /// # Errors
    /// 同 [`ConsoleMixSpec::render`]；越界的母带在混音前就拒绝。
    pub fn render_with_report(&self) -> Result<(Vec<f32>, Option<MasterReport>), Error> {
        let rate = self.validate()?;
        let plan = AudioPlan {
            sample_rate: rate,
            channels: 2,
            time_base: TimeBase::from_fps(rate),
            duration_frames: self.frames(rate, self.duration),
            bgm: None,
            narration: None,
            sfx: Vec::new(),
            voice: Vec::new(),
            notes: Vec::new(),
            phrases: Vec::new(),
            patterns: Vec::new(),
            clips: self
                .stems
                .iter()
                .map(|stem| ClipPlacement {
                    src: stem.src.clone(),
                    at_frames: self.frames(rate, stem.at),
                    duration_frames: stem.duration.map(|duration| self.frames(rate, duration)),
                    offset_frames: self.frames(rate, stem.offset),
                    speed: 1.0,
                    volume: stem.volume,
                    fade_in_frames: self.frames(rate, stem.fade_in),
                    fade_out_frames: self.frames(rate, stem.fade_out),
                    required: true,
                })
                .collect(),
        };
        let mut routes = std::collections::BTreeMap::new();
        for (index, stem) in self.stems.iter().enumerate() {
            if let Some(track) = &stem.track {
                routes.insert(Source::Clip(index), track.clone());
            }
        }
        let console = Console {
            routes,
            strips: self
                .tracks
                .iter()
                .map(|track| Strip {
                    name: track.name.clone(),
                    gain: track.gain,
                    pan: track.pan,
                    gain_points: track
                        .gain_points
                        .iter()
                        .map(|(seconds, value)| (self.frames(rate, *seconds) as usize, *value))
                        .collect(),
                    pan_points: track
                        .pan_points
                        .iter()
                        .map(|(seconds, value)| (self.frames(rate, *seconds) as usize, *value))
                        .collect(),
                    send: track.send,
                    pre_fader: track.pre_fader,
                    duck: track.duck.as_ref().map(|duck| (duck.track.clone(), duck.depth)),
                    bus: track.bus.clone(),
                    eq: track.eq.map(|[low, high]| (low, high)),
                    delay_ms: track.delay_ms,
                })
                .collect(),
            size: self.size,
            tail: self.tail,
            buses: self
                .buses
                .iter()
                .map(|bus| Bus {
                    name: bus.name.clone(),
                    parent: bus.parent.clone(),
                    gain: bus.gain,
                    send: bus.send,
                    size: bus.size,
                    tail: bus.tail,
                })
                .collect(),
        };
        let mut media = MediaLibrary::new();
        let mixed = console.mix(&plan, &mut media, DecodeLimits::unbounded(), &|| false)?;
        let Some(master) = self.master else {
            return Ok((mixed, None));
        };
        let mut frames: Vec<[f32; 2]> = mixed.chunks_exact(2).map(|pair| [pair[0], pair[1]]).collect();
        let report = master.apply(&mut frames, rate as f32);
        Ok((frames.into_iter().flatten().collect(), Some(report)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("media-mixdown-{}-{name}", std::process::id()))
    }

    fn write_tone(path: &std::path::Path, rate: u32, seconds: f32, hz: f32, amplitude: f32) {
        let frames = (seconds * rate as f32).round() as usize;
        // `write_wav` 写的是交织立体声，所以每个采样都要写两个声道。
        let mut pcm = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            let phase = std::f32::consts::TAU * hz * index as f32 / rate as f32;
            let value = (phase.sin() * amplitude * f32::from(i16::MAX)) as i16;
            pcm.push(value);
            pcm.push(value);
        }
        data_binary_wav::write_wav(path.to_str().unwrap(), &pcm, rate).unwrap();
    }

    fn peak(samples: &[f32], rate: u32, from: f32, to: f32) -> f32 {
        let start = ((from * rate as f32).round() as usize) * 2;
        let end = (((to * rate as f32).round() as usize) * 2).min(samples.len());
        samples[start.min(end)..end].iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
    }

    /// 单个声道的峰值，用来把被压的床声从键声里分离出来。
    fn peak_channel(samples: &[f32], rate: u32, from: f32, to: f32, channel: usize) -> f32 {
        let start = ((from * rate as f32).round() as usize) * 2;
        let end = (((to * rate as f32).round() as usize) * 2).min(samples.len());
        samples[start.min(end)..end]
            .iter()
            .skip(channel)
            .step_by(2)
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
    }

    fn stem(src: &std::path::Path) -> StemSpec {
        StemSpec {
            src: src.display().to_string(),
            track: None,
            at: 0.0,
            duration: None,
            offset: 0.0,
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
        }
    }

    fn track(name: &str) -> MixTrackSpec {
        MixTrackSpec {
            name: name.to_string(),
            gain: 1.0,
            pan: 0.0,
            gain_points: Vec::new(),
            pan_points: Vec::new(),
            send: 0.0,
            pre_fader: false,
            duck: None,
            bus: "master".to_string(),
            eq: None,
            delay_ms: 0.0,
        }
    }

    fn spec(duration: f32, stems: Vec<StemSpec>, tracks: Vec<MixTrackSpec>) -> ConsoleMixSpec {
        ConsoleMixSpec {
            sample_rate: Some(44_100),
            duration,
            stems,
            tracks,
            buses: Vec::new(),
            master: None,
            size: 0.5,
            tail: 1.2,
        }
    }

    #[test]
    fn a_stem_lands_at_its_offset_and_stops_at_the_end() {
        let root = root("offset");
        std::fs::create_dir_all(&root).unwrap();
        let tone = root.join("tone.wav");
        write_tone(&tone, 44_100, 0.2, 440.0, 0.5);
        let mut placed = stem(&tone);
        placed.at = 0.1;
        let samples = spec(0.5, vec![placed], Vec::new()).render().unwrap();
        assert_eq!(samples.len(), (0.5 * 44_100.0) as usize * 2);
        assert!(peak(&samples, 44_100, 0.0, 0.08) < 0.01, "落位之前是静音");
        assert!(peak(&samples, 44_100, 0.12, 0.28) > 0.4, "落位之后出声");
        assert!(peak(&samples, 44_100, 0.35, 0.5) < 0.01, "文件结束之后恢复静音");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_fader_a_bus_and_a_pan_shape_the_stem() {
        let root = root("fader");
        std::fs::create_dir_all(&root).unwrap();
        let tone = root.join("tone.wav");
        write_tone(&tone, 44_100, 1.0, 440.0, 0.5);
        let plain = spec(1.0, vec![stem(&tone)], Vec::new()).render().unwrap();
        let full = peak(&plain, 44_100, 0.1, 0.9);
        assert!(full > 0.45, "满推子保住电平: {full}");

        let mut half = stem(&tone);
        half.track = Some("music".to_string());
        let mut music = track("music");
        music.gain = 0.5;
        let fader = spec(1.0, vec![half.clone()], vec![music.clone()]).render().unwrap();
        let scaled = peak(&fader, 44_100, 0.1, 0.9);
        assert!((scaled - full * 0.5).abs() < 0.03, "半推子把电平减半: {scaled} vs {full}");

        // 总线增益与推子串联：满推子过一条增益 0.5 的总线，电平减半。
        let mut bus_track = track("music");
        bus_track.bus = "drum".to_string();
        let mut mixed = spec(1.0, vec![half.clone()], vec![bus_track]);
        mixed.buses = vec![MixBusSpec { name: "drum".to_string(), parent: "master".to_string(), gain: 0.5, send: 0.0, size: 0.5, tail: 1.2 }];
        let bussed = mixed.render().unwrap();
        let through = peak(&bussed, 44_100, 0.1, 0.9);
        assert!((through - full * 0.5).abs() < 0.03, "总线增益把电平减半: {through} vs {full}");

        // 声像：全左只剩左声道。
        let mut panned = track("music");
        panned.pan = -1.0;
        let stereo = spec(1.0, vec![half], vec![panned]).render().unwrap();
        let left = peak(&stereo, 44_100, 0.1, 0.9);
        let right = stereo.iter().skip(1).step_by(2).fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(left > 0.45, "左声道保留: {left}");
        assert!(right < 0.01, "全左时右声道静音: {right}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_sidechain_ducks_the_bed_while_the_key_is_loud() {
        let root = root("duck");
        std::fs::create_dir_all(&root).unwrap();
        let bed = root.join("bed.wav");
        let key = root.join("key.wav");
        write_tone(&bed, 44_100, 1.0, 220.0, 0.4);
        write_tone(&key, 44_100, 0.25, 880.0, 1.0);
        let mut bed_stem = stem(&bed);
        bed_stem.track = Some("bed".to_string());
        let mut key_stem = stem(&key);
        key_stem.track = Some("key".to_string());
        key_stem.at = 0.25;
        key_stem.duration = Some(0.25);
        let mut bed_track = track("bed");
        // 床声全左、键声全右，于是左声道只剩被压的床声。
        bed_track.pan = -1.0;
        bed_track.duck = Some(DuckSpec { track: "key".to_string(), depth: 24.0 });
        let mut key_track = track("key");
        key_track.pan = 1.0;
        let ducked = spec(1.0, vec![bed_stem.clone(), key_stem.clone()], vec![bed_track.clone(), key_track.clone()])
            .render()
            .unwrap();
        let mut open_bed = track("bed");
        open_bed.pan = -1.0;
        let plain = spec(1.0, vec![bed_stem, key_stem], vec![open_bed, key_track]).render().unwrap();
        let loud = peak_channel(&ducked, 44_100, 0.3, 0.45, 0);
        let open = peak_channel(&plain, 44_100, 0.3, 0.45, 0);
        assert!(loud < open * 0.9, "键声在响时床声被压低: {loud} vs {open}");
        let after_loud = peak_channel(&ducked, 44_100, 0.7, 0.95, 0);
        let after_open = peak_channel(&plain, 44_100, 0.7, 0.95, 0);
        assert!((after_loud - after_open).abs() < 0.02, "键声停下之后回到同一电平: {after_loud} vs {after_open}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn gain_automation_moves_the_fader_over_time() {
        let root = root("automation");
        std::fs::create_dir_all(&root).unwrap();
        let tone = root.join("tone.wav");
        write_tone(&tone, 44_100, 1.0, 440.0, 0.5);
        let mut music = track("music");
        music.gain_points = vec![(0.0, 1.0), (0.8, 0.0)];
        let mut placed = stem(&tone);
        placed.track = Some("music".to_string());
        let samples = spec(1.0, vec![placed], vec![music]).render().unwrap();
        let start = peak(&samples, 44_100, 0.0, 0.1);
        let late = peak(&samples, 44_100, 0.7, 0.8);
        assert!(start > 0.4, "自动化起点仍是满电平: {start}");
        assert!(late < start * 0.25, "自动化把后半段压低: {late} vs {start}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_declared_master_lifts_the_mix_and_reports_it() {
        let root = root("master");
        std::fs::create_dir_all(&root).unwrap();
        let quiet = root.join("quiet.wav");
        write_tone(&quiet, 44_100, 1.0, 440.0, 0.02);
        let plain = spec(1.0, vec![stem(&quiet)], Vec::new());
        let (samples, report) = plain.render_with_report().unwrap();
        assert!(report.is_none(), "未声明母带就没有报告");
        let open = peak(&samples, 44_100, 0.1, 0.9);

        let mastered = ConsoleMixSpec { master: Some(SfxMaster { loudness: -14.0, peak: -1.0, release: 80.0 }), ..plain };
        let (samples, report) = mastered.render_with_report().unwrap();
        let report = report.expect("声明了母带就有报告");
        let lifted = peak(&samples, 44_100, 0.1, 0.9);
        assert!(lifted > open * 2.0, "母带把安静的总线抬起来: {lifted} vs {open}");
        assert!((report.after_lufs - (-14.0)).abs() < 1.0, "交付响度接近目标: {}", report.after_lufs);
        assert!(report.peak_db <= -0.9, "真峰值压在上限之下: {}", report.peak_db);

        let bad = ConsoleMixSpec { master: Some(SfxMaster { loudness: 6.0, peak: -1.0, release: 80.0 }), ..mastered };
        assert!(bad.validate().unwrap_err().message.contains("loudness"), "越界母带在混音前拒绝");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn declarations_are_rejected_before_any_audio_is_read() {
        let root = root("invalid");
        std::fs::create_dir_all(&root).unwrap();
        let tone = root.join("tone.wav");
        write_tone(&tone, 44_100, 0.5, 440.0, 0.5);
        let empty = spec(1.0, Vec::new(), Vec::new());
        assert!(empty.validate().unwrap_err().message.contains("at least one stem"));
        let mut undeclared = stem(&tone);
        undeclared.track = Some("ghost".to_string());
        assert!(spec(1.0, vec![undeclared], Vec::new()).validate().unwrap_err().message.contains("undeclared track"));
        assert!(spec(1.0, vec![stem(&tone)], vec![track("lonely")]).validate().unwrap_err().message.contains("has no stems"));
        assert!(spec(1.0, vec![{
            let mut placed = stem(&tone);
            placed.track = Some("music".to_string());
            placed.at = 1.2;
            placed
        }], vec![track("music")]).validate().unwrap_err().message.contains("outside the mix"));
        assert!(spec(1.0, vec![{
            let mut placed = stem(&tone);
            placed.track = Some("music".to_string());
            placed.duration = Some(0.8);
            placed.at = 0.4;
            placed
        }], vec![track("music")]).validate().unwrap_err().message.contains("past the"));
        let mut bus = spec(1.0, vec![{
            let mut placed = stem(&tone);
            placed.track = Some("music".to_string());
            placed
        }], vec![{
            let mut music = track("music");
            music.bus = "drum".to_string();
            music
        }]);
        bus.buses = vec![MixBusSpec { name: "drum".to_string(), parent: "ghost".to_string(), gain: 1.0, send: 0.0, size: 0.5, tail: 1.2 }];
        assert!(bus.validate().unwrap_err().message.contains("unknown parent"));
        bus.buses = vec![MixBusSpec { name: "drum".to_string(), parent: "drum".to_string(), gain: 1.0, send: 0.0, size: 0.5, tail: 1.2 }];
        assert!(bus.validate().unwrap_err().message.contains("cycle"));
        let mut bad_eq = track("music");
        bad_eq.eq = Some([0.0, 48.0]);
        let mut placed = stem(&tone);
        placed.track = Some("music".to_string());
        assert!(spec(1.0, vec![placed], vec![bad_eq]).validate().unwrap_err().message.contains("shelf"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}

