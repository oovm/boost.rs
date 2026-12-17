//! Parallel sends and dry-key ducking. Process one stem at a time, keeping
//! working storage independent of the number of tracks.
use crate::{AudioPlan, build_audio_with};
use crate::audio::build_audio_range_with;
use media_codec::{DecodeLimits, MediaLibrary};
use media_digital_signal_processing::space::{Duck, Room};
use media_types::Error;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroUsize;
use std::ops::Range;

/// Address of a placement in a lowered plan.
#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Debug)]
pub enum Source {
    /// Procedural music.
    Bed,
    /// Spoken word.
    Narration,
    /// Instrument.
    Note(usize),
    /// Performed phrase.
    Phrase(usize),
    /// Synthesized sound effect.
    Effect(usize),
    /// Synthesized song.
    Song(usize),
    /// Groove.
    Pattern(usize),
    /// Imported or embedded audio.
    Clip(usize),
}

/// 总线：轨道与母带之间的中间混音节点。每个总线可以有自己的房间返回
/// （独立于全局共享混响），父级指向母带或另一条总线。
pub struct Bus {
    /// 总线名。
    pub name: String,
    /// 父级总线；`"master"` 是根。
    pub parent: String,
    /// 线性增益。
    pub gain: f32,
    /// 本总线自有房间的发送量（独立返回）。
    pub send: f32,
    /// 本总线房间的尺寸 0..=1。
    pub size: f32,
    /// 本总线房间的 RT60 秒。
    pub tail: f32,
}

impl Bus {
    /// 直连母带的干净总线。
    #[must_use]
    pub fn new(name: &str) -> Self {
        Self { name: name.into(), parent: "master".into(), gain: 1.0, send: 0.0, size: 0.5, tail: 1.2 }
    }
}

/// One named track's fader, room send and optional dry sidechain.
pub struct Strip {
    /// Name of the track.
    pub name: String,
    /// Linear gain.
    pub gain: f32,
    /// Stereo balance, -1 (left) to 1 (right).
    pub pan: f32,
    /// Absolute gain points at stereo sample frames.
    pub gain_points: Vec<(usize, f32)>,
    /// Absolute balance points at stereo sample frames.
    pub pan_points: Vec<(usize, f32)>,
    /// Room send.
    pub send: f32,
    /// Tap the balanced signal before gain and ducking.
    pub pre_fader: bool,
    /// Dry detector track and maximum attenuation in dB.
    pub duck: Option<(String, f32)>,
    /// 目标总线；缺省 `"master"` 保持旧工程逐字节行为。
    pub bus: String,
    /// 两架均衡（低频架 220 Hz、高频架 4 kHz，dB）。`None` 直通。
    pub eq: Option<(f32, f32)>,
    /// 延迟补偿（毫秒）：对齐近讲过近或并行链路的相位差。
    pub delay_ms: f32,
}

fn valid_curve(points: &[(usize, f32)], end: usize, min: f32, max: f32) -> bool {
    points.iter().all(|&(at, value)| at <= end && (min..=max).contains(&value))
        && points.windows(2).all(|pair| pair[0].0 < pair[1].0)
}

/// Absolute values with the static control as an implicit point at zero.
/// Explicit zero overrides it. Hold the last point through the end.
struct Curve<'a> {
    start: (usize, f32),
    remaining: &'a [(usize, f32)],
}

impl<'a> Curve<'a> {
    fn new(base: f32, points: &'a [(usize, f32)]) -> Self {
        Self { start: (0, base), remaining: points }
    }

    fn value(&mut self, at: usize) -> f32 {
        while let Some((&point, rest)) = self.remaining.split_first() {
            if point.0 > at {
                let t = (at - self.start.0) as f64 / (point.0 - self.start.0) as f64;
                return (f64::from(self.start.1) + t * (f64::from(point.1) - f64::from(self.start.1))) as f32;
            }
            self.start = point;
            self.remaining = rest;
        }
        self.start.1
    }
}

/// Track routing and room parameters.
pub struct Console {
    /// Source-to-track assignment, including unprocessed sources.
    pub routes: BTreeMap<Source, String>,
    /// Named overrides.
    pub strips: Vec<Strip>,
    /// Room size from zero to one.
    pub size: f32,
    /// Nominal RT60 in seconds.
    pub tail: f32,
    /// 中间总线。缺省为空——所有轨道直连母带。
    pub buses: Vec<Bus>,
}

#[derive(Clone)]
struct MixState {
    detectors: Vec<Option<Duck>>,
    /// 每轨道一对架式滤波器；无 EQ 的轨道为 `None`。
    eq: Vec<Option<(media_digital_signal_processing::Biquad, media_digital_signal_processing::Biquad)>>,
    room: Room,
    /// 每条声明了独立返回的总线一个房间——返回彼此不共享。
    bus_rooms: BTreeMap<String, Room>,
}

impl Console {
    /// 总线自底向上的求值顺序（父先于子求值输出，即子先算）。
    /// 返回 `None` 表示路由有环——`validate` 同样会拒绝。
    fn bus_order(&self) -> Option<Vec<usize>> {
        let mut order = Vec::with_capacity(self.buses.len());
        let mut done = vec![false; self.buses.len()];
        loop {
            let mut progressed = false;
            for (index, bus) in self.buses.iter().enumerate() {
                if done[index] {
                    continue;
                }
                // 父级不是已知的中间总线（validate 保证只剩 master）时可直接求值。
                let ready = match self.buses.iter().position(|other| other.name == bus.parent) {
                    None => true,
                    Some(parent) => done[parent],
                };
                if ready {
                    done[index] = true;
                    order.push(index);
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
        (order.len() == self.buses.len()).then_some(order)
    }
}

impl MixState {
    fn new(console: &Console, rate: u32) -> Self {
        Self {
            detectors: console.strips.iter().map(|strip| {
                strip.duck.as_ref().map(|(_, depth)| Duck::new(rate, *depth, 3.0, 105.0))
            }).collect(),
            eq: console.strips.iter().map(|strip| {
                strip.eq.map(|(low, high)| (media_digital_signal_processing::Biquad::low_shelf(220.0, low, rate as f32), media_digital_signal_processing::Biquad::high_shelf(4000.0, high, rate as f32)))
            }).collect(),
            room: Room::new(rate, console.size, console.tail),
            bus_rooms: console.buses.iter().filter(|bus| bus.send > 0.0).map(|bus| (bus.name.clone(), Room::new(rate, bus.size, bus.tail))).collect(),
        }
    }
}

const MAX_CHECKPOINTS: usize = 8;
const MAX_PREPARED_CHECKPOINTS: usize = 64;
const REPLAY_BLOCK_SECONDS: usize = 4;

/// Reusable pre-mastering audition for one immutable lowered plan. Recreate
/// the session when the project or source assets change.
pub struct ConsoleSession {
    console: Console,
    stems: PreparedStems,
    total: usize,
    media: MediaLibrary,
    limits: DecodeLimits,
    checkpoints: VecDeque<(usize, MixState)>,
    seek_index: Vec<(usize, MixState)>,
}

struct PreparedStems {
    dry: AudioPlan,
    tracks: BTreeMap<String, AudioPlan>,
}

/// Work and replay bound for a successfully prepared audition seek index.
#[derive(Debug, PartialEq, Eq)]
pub struct SeekPreparation {
    /// Number of saved DSP states, excluding the implicit state at zero.
    pub checkpoints: usize,
    /// Sample frames mixed from zero during preparation. Excludes source work.
    pub processed_frames: usize,
    /// Maximum number of history sample frames mixed before any valid start.
    pub max_history_frames: usize,
}

/// One successful audition and the absolute span actually mixed to produce it.
pub struct ConsoleAudition {
    /// Interleaved stereo samples for the requested interval only.
    pub samples: Vec<f32>,
    /// Sample frames processed by the mixer, including any history replay.
    /// This does not count source decoding or synthesis.
    pub processed: Range<usize>,
    /// Largest mix block in sample frames. Excludes cached sources, DSP
    /// state and the requested output buffer.
    pub max_block_frames: usize,
}

impl ConsoleSession {
    /// Mix a prefix once to index exact pre-mastering state at each stride.
    /// Stride is measured in sample frames. At most 64 states can be retained;
    /// use a larger stride for longer projects. Failure or cancellation leaves
    /// the prior index in place. Source caching is governed by the media library.
    pub fn prepare_seek_index(&mut self, stride: NonZeroUsize, cancel: &dyn Fn() -> bool) -> Result<SeekPreparation, Error> {
        let stride = stride.get();
        let count = self.total.saturating_sub(1) / stride;
        if count > MAX_PREPARED_CHECKPOINTS {
            return Err(Error::invalid_input("audition seek stride requires more than 64 checkpoints"));
        }
        let mut index = Vec::with_capacity(count);
        let block_frames = self.block_frames();
        let mut state = MixState::new(&self.console, self.stems.dry.sample_rate);
        let mut at = 0;
        for i in 1..=count {
            let checkpoint = i * stride;
            while at < checkpoint {
                if cancel() {
                    return Err(Error::cancelled("audition seek preparation cancelled"));
                }
                let end = at.saturating_add(block_frames).min(checkpoint);
                self.console.mix_span(&self.stems, &mut self.media, self.limits, Some(at..end), &mut state, cancel)?;
                at = end;
            }
            index.push((at, state.clone()));
        }
        if cancel() {
            return Err(Error::cancelled("audition seek preparation cancelled"));
        }
        self.seek_index = index;
        Ok(SeekPreparation {
            checkpoints: count,
            processed_frames: at,
            max_history_frames: stride.min(self.total).saturating_sub(1),
        })
    }

    fn block_frames(&self) -> usize {
        (self.stems.dry.sample_rate as usize).saturating_mul(REPLAY_BLOCK_SECONDS)
    }

    /// Resume from the latest retained checkpoint at or before the requested
    /// start. A failed or cancelled request never publishes a checkpoint.
    pub fn audition(&mut self, range: Range<usize>, cancel: &dyn Fn() -> bool) -> Result<ConsoleAudition, Error> {
        if range.start >= range.end || range.end > self.total {
            return Err(Error::invalid_input("audition range is empty or outside the audio bed"));
        }
        let indexed = self.seek_index.partition_point(|(at, _)| *at <= range.start);
        let (start, mut state) = self.checkpoints.iter().filter(|(at, _)| *at <= range.start)
            .chain(self.seek_index[..indexed].last()).max_by_key(|(at, _)| *at)
            .map_or_else(|| (0, MixState::new(&self.console, self.stems.dry.sample_rate)), |(at, state)| (*at, state.clone()));
        let result = self.console.mix_window(&self.stems, &mut self.media, self.limits, range.clone(), start, &mut state, cancel)?;
        self.checkpoints.retain(|(at, _)| *at != range.end);
        if self.checkpoints.len() == MAX_CHECKPOINTS {
            self.checkpoints.pop_front();
        }
        self.checkpoints.push_back((range.end, state));
        Ok(result)
    }
}

impl Console {
    fn mix_window(
        &self, stems: &PreparedStems, media: &mut MediaLibrary, limits: DecodeLimits,
        range: Range<usize>, start: usize, state: &mut MixState, cancel: &dyn Fn() -> bool,
    ) -> Result<ConsoleAudition, Error> {
        let processed = start..range.end;
        let block_frames = (stems.dry.sample_rate as usize).saturating_mul(REPLAY_BLOCK_SECONDS);
        let output_len = range.len().checked_mul(2).ok_or_else(|| Error::invalid_input("stereo audition is too large"))?;
        let mut samples = Vec::new();
        samples.try_reserve_exact(output_len).map_err(|_| Error::invalid_input("stereo audition is too large"))?;
        let mut max_block_frames = 0;
        let mut at = start;
        while at < range.end {
            let end = at.saturating_add(block_frames).min(range.end);
            let block = self.mix_span(stems, media, limits, Some(at..end), state, cancel)?;
            if end > range.start {
                let skip = range.start.saturating_sub(at) * 2;
                samples.extend_from_slice(&block[skip..]);
            }
            max_block_frames = max_block_frames.max(end - at);
            at = end;
        }
        if cancel() {
            return Err(Error::cancelled("console range mix cancelled"));
        }
        Ok(ConsoleAudition { samples, processed, max_block_frames })
    }
    /// Open an audition session for a fixed project and decode budget.
    pub fn into_session(self, plan: AudioPlan, limits: DecodeLimits) -> Result<ConsoleSession, Error> {
        let total = self.validate_plan(&plan)?;
        let stems = self.prepare_stems(&plan);
        Ok(ConsoleSession {
            console: self, stems, total, media: MediaLibrary::new(), limits, checkpoints: VecDeque::new(), seek_index: Vec::new(),
        })
    }

    fn validate_plan(&self, plan: &AudioPlan) -> Result<usize, Error> {
        if plan.sample_rate == 0 || plan.time_base.numerator() == 0 {
            return Err(Error::invalid_input("sample_rate and the time base must be positive"));
        }
        let total = plan.time_base.to_samples_ceil(plan.duration_frames, plan.sample_rate);
        self.validate(total)?;
        Ok(total)
    }

    fn validate(&self, end: usize) -> Result<(), Error> {
        if !(0.0..=1.0).contains(&self.size) || !(0.05..=8.0).contains(&self.tail) {
            return Err(Error::invalid_input("invalid room size or decay"));
        }
        let mut assigned = BTreeSet::new();
        let tracks: BTreeSet<_> = self.routes.values().collect();
        // 总线合同：名字唯一、父级存在或为 master、路由无环。
        let mut bus_names = BTreeSet::new();
        for bus in &self.buses {
            if bus.name.trim().is_empty() || bus.name == "master" || !bus_names.insert(&bus.name)
                || !(0.0..=4.0).contains(&bus.gain) || !(0.0..=1.0).contains(&bus.send)
                || !(0.0..=1.0).contains(&bus.size) || !(0.05..=8.0).contains(&bus.tail)
            {
                return Err(Error::invalid_input(format!("invalid mix bus {}", bus.name)));
            }
            if bus.parent != "master" && !self.buses.iter().any(|other| other.name == bus.parent) {
                return Err(Error::invalid_input(format!("bus {} references unknown parent {}", bus.name, bus.parent)));
            }
        }
        if self.bus_order().is_none() {
            return Err(Error::invalid_input("bus routing contains a cycle"));
        }
        for s in &self.strips {
            if s.name.trim().is_empty()
                || !tracks.contains(&s.name)
                || !assigned.insert(&s.name)
                || !(0.0..=4.0).contains(&s.gain)
                || !(-1.0..=1.0).contains(&s.pan)
                || !(0.0..=1.0).contains(&s.send)
                || (s.bus != "master" && !bus_names.contains(&s.bus))
            {
                return Err(Error::invalid_input(format!("invalid or duplicate mix track {}", s.name)));
            }
            for (name, points, min, max) in [("gain", &s.gain_points, 0.0, 4.0), ("pan", &s.pan_points, -1.0, 1.0)] {
                if !valid_curve(points, end, min, max) {
                    return Err(Error::invalid_input(format!("invalid {name} automation on track {}", s.name)));
                }
            }
            if let Some((key, depth)) = &s.duck {
                if key == &s.name || !tracks.contains(key) || !(0.0..=24.0).contains(depth) {
                    return Err(Error::invalid_input(format!("invalid sidechain {} -> {}", key, s.name)));
                }
            }
            if s.eq.is_some_and(|(low, high)| !(low.is_finite() && high.is_finite()) || !(-24.0..=24.0).contains(&low) || !(-24.0..=24.0).contains(&high)) {
                return Err(Error::invalid_input(format!("invalid shelf gains on track {}", s.name)));
            }
            if !s.delay_ms.is_finite() || !(-1000.0..=1000.0).contains(&s.delay_ms) {
                return Err(Error::invalid_input(format!("invalid delay on track {}", s.name)));
            }
        }
        Ok(())
    }

    fn prepare_stems(&self, plan: &AudioPlan) -> PreparedStems {
        let empty = || AudioPlan {
            sample_rate: plan.sample_rate, channels: plan.channels, time_base: plan.time_base,
            duration_frames: plan.duration_frames, bgm: None, narration: None,
            sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![], clips: vec![],
        };
        let mut dry = empty();
        let mut tracks = BTreeMap::new();
        let processed: BTreeSet<_> = self.strips.iter().map(|strip| strip.name.as_str()).collect();
        for strip in &self.strips {
            for name in std::iter::once(&strip.name).chain(strip.duck.iter().map(|(key, _)| key)) {
                tracks.entry(name.clone()).or_insert_with(empty);
            }
        }
        macro_rules! route {
            ($source:expr, $field:ident, $method:ident, $item:expr) => {{
                let name = self.routes.get(&$source).map(String::as_str);
                // An unprocessed key remains audible dry and also feeds its detectors.
                if !name.is_some_and(|name| processed.contains(name)) {
                    dry.$field.$method($item.clone());
                }
                if let Some(stem) = name.and_then(|name| tracks.get_mut(name)) {
                    stem.$field.$method($item.clone());
                }
            }};
        }
        if let Some(bed) = &plan.bgm { route!(Source::Bed, bgm, replace, bed); }
        if let Some(narration) = &plan.narration { route!(Source::Narration, narration, replace, narration); }
        macro_rules! placements {
            ($field:ident, $kind:ident) => {
                for (i, item) in plan.$field.iter().enumerate() {
                    route!(Source::$kind(i), $field, push, item);
                }
            };
        }
        placements!(notes, Note);
        placements!(phrases, Phrase);
        placements!(sfx, Effect);
        placements!(voice, Song);
        placements!(patterns, Pattern);
        placements!(clips, Clip);
        PreparedStems { dry, tracks }
    }

    /// Sum tracks and a shared stereo return before mastering. Keys always
    /// read dry placements, so cross-keying cannot create a feedback path.
    pub fn mix(&self, plan: &AudioPlan, media: &mut MediaLibrary, limits: DecodeLimits, cancel: &dyn Fn() -> bool) -> Result<Vec<f32>, Error> {
        self.validate_plan(plan)?;
        let mut state = MixState::new(self, plan.sample_rate);
        self.mix_span(&self.prepare_stems(plan), media, limits, None, &mut state, cancel)
    }

    /// Replay room and dry-key history through the end of an absolute sample
    /// interval in bounded blocks, retaining only requested PCM. Replay starts
    /// at zero; source decoding and synthesis may still run to completion.
    pub fn mix_range(
        &self,
        plan: &AudioPlan,
        media: &mut MediaLibrary,
        limits: DecodeLimits,
        range: Range<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<f32>, Error> {
        let total = self.validate_plan(plan)?;
        if range.start > range.end || range.end > total {
            return Err(Error::invalid_input("mix range is outside the audio bed"));
        }
        let mut state = MixState::new(self, plan.sample_rate);
        Ok(self.mix_window(&self.prepare_stems(plan), media, limits, range, 0, &mut state, cancel)?.samples)
    }

    fn mix_span(
        &self,
        stems: &PreparedStems,
        media: &mut MediaLibrary,
        limits: DecodeLimits,
        span: Option<Range<usize>>,
        state: &mut MixState,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<f32>, Error> {
        let origin = span.as_ref().map_or(0, |range| range.start);
        let mut render = |stem: &AudioPlan| {
            if let Some(range) = &span {
                build_audio_range_with(stem, media, limits, range.clone(), cancel)
            } else {
                build_audio_with(stem, media, limits, cancel)
            }
        };
        let mut dry = render(&stems.dry)?;
        let mut send = vec![0.0; dry.len()];
        // 总线输入：轨道贡献按目标总线累积。
        let mut bus_in: BTreeMap<&str, Vec<f32>> = BTreeMap::new();
        let mut bus_send: BTreeMap<&str, Vec<f32>> = BTreeMap::new();
        let mut side_cache: Option<(&str, Vec<f32>)> = None;
        let sample_rate = stems.dry.sample_rate;
        for (strip, (detector, filters)) in self.strips.iter().zip(state.detectors.iter_mut().zip(state.eq.iter_mut())) {
            let mut stem = render(&stems.tracks[&strip.name])?;
            // 延迟补偿：整段前移，头部补零。
            let delay = (f64::from(strip.delay_ms.max(0.0)) * 0.001 * f64::from(sample_rate)).round() as usize;
            if delay > 0 {
                for j in (2 * delay..stem.len()).rev() {
                    stem[j] = stem[j - 2 * delay];
                }
                let head = (2 * delay).min(stem.len());
                stem[..head].fill(0.0);
            }
            if strip.eq.is_some() {
                if let Some((low, high)) = filters.as_mut() {
                    for sample in stem.iter_mut() {
                        *sample = high.process(low.process(*sample));
                    }
                }
            }
            let side = if let Some((key, _)) = &strip.duck {
                let key = key.as_str();
                if side_cache.as_ref().is_none_or(|(cached, _)| *cached != key) {
                    // Release the old buffer before rendering a different key.
                    drop(side_cache.take());
                    side_cache = Some((key, render(&stems.tracks[key])?));
                }
                side_cache.as_ref().map(|(_, samples)| samples.as_slice())
            } else {
                None
            };
            let mut fader = Curve::new(strip.gain, &strip.gain_points);
            let mut pan = Curve::new(strip.pan, &strip.pan_points);
            let on_master = strip.bus == "master";
            let target = if on_master { None } else { Some(strip.bus.as_str()) };
            for i in (0..dry.len()).step_by(2) {
                if i % 8192 == 0 && cancel() {
                    return Err(Error::cancelled("track mix cancelled"));
                }
                let at = origin + i / 2;
                let gain = fader.value(at) * detector.as_mut().zip(side).map_or(1.0, |(duck, key)| duck.gain(key[i], key[i + 1]));
                let balance = pan.value(at);
                for (j, weight) in [(i, 1.0 - balance.max(0.0)), (i + 1, 1.0 + balance.min(0.0))] {
                    let input = stem[j] * weight;
                    let value = input * gain;
                    match target {
                        None => dry[j] += value,
                        Some(bus) => bus_in.entry(bus).or_insert_with(|| vec![0.0; dry.len()])[j] += value,
                    }
                    // 轨道发送落到所在总线的房间；母带轨道保留全局房间。
                    let tapped = (if strip.pre_fader { input } else { value }) * strip.send;
                    match target {
                        None => send[j] += tapped,
                        Some(bus) => bus_send.entry(bus).or_insert_with(|| vec![0.0; dry.len()])[j] += tapped,
                    }
                }
            }
        }
        // 总线自底向上归并：先算最深层，输出带自己的增益与独立房间返回。
        let mut order = self.bus_order().unwrap_or_default();
        order.reverse();
        for index in order {
            let bus = &self.buses[index];
            let input = bus_in.remove(bus.name.as_str()).unwrap_or_else(|| vec![0.0; dry.len()]);
            let mut wet = bus_send.remove(bus.name.as_str());
            let mut out = vec![0.0; dry.len()];
            let mut send = wet.as_mut();
            let mut room = state.bus_rooms.get_mut(&bus.name);
            for i in (0..dry.len()).step_by(2) {
                if i % 8192 == 0 && cancel() {
                    return Err(Error::cancelled("bus mix cancelled"));
                }
                out[i] = input[i] * bus.gain;
                out[i + 1] = input[i + 1] * bus.gain;
                if let (Some(send), Some(room)) = (send.as_mut(), room.as_mut()) {
                    let return_frame = room.process(send[i], send[i + 1]);
                    out[i] += return_frame[0] * bus.send;
                    out[i + 1] += return_frame[1] * bus.send;
                }
            }
            if bus.parent == "master" {
                for (j, value) in out.into_iter().enumerate() {
                    dry[j] += value;
                }
            }
            else {
                let parent = bus_in.entry(bus.parent.as_str()).or_insert_with(|| vec![0.0; dry.len()]);
                for (slot, value) in parent.iter_mut().zip(out) {
                    *slot += value;
                }
            }
        }
        for i in (0..dry.len()).step_by(2) {
            if i % 8192 == 0 && cancel() {
                return Err(Error::cancelled("room mix cancelled"));
            }
            let wet = state.room.process(send[i], send[i + 1]);
            dry[i] += wet[0];
            dry[i + 1] += wet[1];
        }
        Ok(dry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NarrationPlacement;
    use media_types::TimeBase;

    #[cfg(windows)]
    #[test]
    #[ignore = "requires FFmpeg to generate a long AAC fixture"]
    fn benchmark_compressed_audition_replay() {
        use std::{path::PathBuf, process::Command, time::Instant};
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let file = Fixture(std::env::temp_dir().join(format!("openx-audition-{}.m4a", std::process::id())));
        let output = Command::new(std::env::var_os("OPENX_TEST_FFMPEG").expect("set OPENX_TEST_FFMPEG"))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i",
                "aevalsrc=0.2*sin(2*PI*317*t)|0.3*sin(2*PI*563*t):s=48000:d=122", "-c:a", "aac", "-b:a", "192k"])
            .arg(&file.0).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let rate = 48_000usize;
        let path = file.0.to_str().unwrap();
        let plan = AudioPlan {
            sample_rate: rate as u32, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 120 * 24,
            bgm: None, narration: None, voice: vec![], notes: vec![], phrases: vec![], patterns: vec![],
            clips: vec![crate::audio::ClipPlacement {
                src: path.into(), at_frames: 0, offset_frames: 24, duration_frames: None, speed: 1.0, volume: 0.8,
                fade_in_frames: 1000, fade_out_frames: 0, required: true,
            }],
            sfx: (0..119).map(|second| crate::audio::SfxPlacement {
                at_frames: second * 24 + 23, onset: None, volume: 0.8,
                request: crate::audio::SfxRequest { duration: Some(0.1), ..crate::audio::SfxRequest::family("whoosh") },
            }).collect(),
        };
        let console = || Console {
            routes: std::iter::once((Source::Clip(0), "music".into()))
                .chain((0..plan.sfx.len()).map(|i| (Source::Effect(i), "key".into()))).collect(),
            size: 0.5, tail: 0.7,
            strips: vec![Strip {
                name: "music".into(), gain: 1.0, pan: 0.0, gain_points: vec![(50 * rate, 0.8), (118 * rate, 1.2)],
                pan_points: vec![(119 * rate, 0.3)], send: 0.5, pre_fader: false, duck: Some(("key".into(), 12.0)),
                bus: "master".into(), eq: None, delay_ms: 0.0,
            }],
            buses: vec![],
        };
        let limits = DecodeLimits::project_default();
        let mut cold = console().into_session(plan.clone(), limits).unwrap();
        let mut warm = console().into_session(plan.clone(), limits).unwrap();
        let range = (119 * rate + 97)..(119 * rate + 97 + rate / 2);
        let ms = |start: Instant| start.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        let a = cold.audition(range.clone(), &|| false).unwrap();
        let cold_ms = ms(t);
        drop(cold);
        let t = Instant::now();
        warm.media.open_audio(path, rate as u32, limits).unwrap();
        let source_ms = ms(t);
        let t = Instant::now();
        let b = warm.audition(range.clone(), &|| false).unwrap();
        let replay_ms = ms(t);
        let t = Instant::now();
        let index = warm.prepare_seek_index(NonZeroUsize::new(4 * rate).unwrap(), &|| false).unwrap();
        let index_ms = ms(t);
        let t = Instant::now();
        let c = warm.audition(range.clone(), &|| false).unwrap();
        let indexed_ms = ms(t);
        assert_eq!(a.processed, 0..range.end);
        assert_eq!(b.processed, a.processed);
        assert_eq!(a.max_block_frames, 4 * rate);
        assert_eq!(index.processed_frames, 116 * rate);
        assert_eq!(c.processed, 116 * rate..range.end);
        assert!(a.samples.iter().any(|s| s.abs() > 0.01));
        assert_eq!(a.samples, b.samples);
        assert_eq!(a.samples, c.samples);
        eprintln!("cold={cold_ms:.2} ms source={source_ms:.2} ms replay={replay_ms:.2} ms index={index_ms:.2} ms indexed={indexed_ms:.2} ms");
        eprintln!("replayed_frames={} indexed_frames={} checkpoints={}", a.processed.len(), c.processed.len(), index.checkpoints);
    }

    #[test]
    fn cold_audition_replays_in_bounded_blocks() {
        let rate = 48_000usize;
        let plan = AudioPlan {
            sample_rate: rate as u32, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 240,
            bgm: Some(crate::audio::BgmPlan { volume: 0.25, mood: "pad".into() }),
            narration: None, voice: vec![], notes: vec![], phrases: vec![], patterns: vec![], clips: vec![],
            sfx: vec![crate::audio::SfxPlacement {
                onset: Some(7.95), at_frames: 0, volume: 1.0,
                request: crate::audio::SfxRequest { duration: Some(0.08), ..crate::audio::SfxRequest::family("whoosh") },
            }],
        };
        let console = Console {
            routes: [(Source::Bed, "bed".into()), (Source::Effect(0), "key".into())].into(), size: 0.5, tail: 0.6,
            strips: vec![Strip {
                name: "bed".into(), gain: 1.0, pan: 0.0, gain_points: vec![(7 * rate, 0.8), (9 * rate, 1.2)],
                pan_points: vec![], send: 0.7, pre_fader: false, duck: Some(("key".into(), 12.0)),
                bus: "master".into(), eq: None, delay_ms: 0.0,
            }],
            buses: vec![],
        };
        let limits = DecodeLimits::project_default();
        let full = console.mix(&plan, &mut MediaLibrary::new(), limits, &|| false).unwrap();
        let mut session = console.into_session(plan, limits).unwrap();
        let start = 8 * rate - 50;
        let end = 8 * rate + 8_000;
        let result = session.audition(start..end, &|| false).unwrap();
        assert_eq!(result.processed, 0..end);
        assert_eq!(result.max_block_frames, 4 * rate);
        assert_eq!(result.samples, full[2 * start..2 * end]);
        let next = session.audition(end..end + 128, &|| false).unwrap();
        assert_eq!(next.max_block_frames, 128);
        assert_eq!(next.processed, end..end + 128);
        assert_eq!(next.samples, full[2 * end..2 * (end + 128)]);

        let stride = NonZeroUsize::new(2 * rate).unwrap();
        assert_eq!(session.prepare_seek_index(stride, &|| false).unwrap(), SeekPreparation {
            checkpoints: 4, processed_frames: 8 * rate, max_history_frames: 2 * rate - 1,
        });
        assert!(session.prepare_seek_index(NonZeroUsize::MIN, &|| false).is_err());
        let polls = std::cell::Cell::new(0);
        let cancelled = session.prepare_seek_index(NonZeroUsize::new(rate).unwrap(), &|| {
            polls.set(polls.get() + 1);
            polls.get() >= 120
        });
        assert_eq!(cancelled.err().unwrap().code(), "cancelled");
        for (at, checkpoint) in [(8 * rate, 8 * rate), (3 * rate, 2 * rate), (7 * rate, 6 * rate), (2 * rate, 2 * rate)] {
            let read = session.audition(at..at + 128, &|| false).unwrap();
            assert_eq!(read.processed, checkpoint..at + 128);
            assert_eq!(read.samples, full[2 * at..2 * (at + 128)]);
        }
    }

    #[test]
    fn a_sidechain_key_is_audible_once_and_tapped_before_its_fader() {
        let rate = 48_000;
        let path = std::env::temp_dir().join(format!("boost-routing-{}.wav", std::process::id()));
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let file = Fixture(path);
        let wav = file.0.to_str().unwrap();
        data_binary_wav::write_wav(wav, &[8192; 2 * 1500], rate).unwrap();
        let plan = AudioPlan {
            sample_rate: rate, channels: 2, time_base: TimeBase::from_fps(32), duration_frames: 1,
            bgm: None, narration: None, sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![],
            clips: [0.125, 0.25, 1.0, 0.5].into_iter().map(|volume| crate::audio::ClipPlacement {
                src: wav.into(), at_frames: 0, duration_frames: None, offset_frames: 0,
                speed: 1.0, volume, fade_in_frames: 0, fade_out_frames: 0, required: true,
            }).collect(),
        };
        let strip = |name: &str, gain, duck| Strip {
            name: name.into(), gain, pan: 0.0, gain_points: vec![], pan_points: vec![],
            send: 0.0, pre_fader: false, duck, bus: "master".into(), eq: None, delay_ms: 0.0,
        };
        let limits = DecodeLimits::project_default();
        for key_gain in [None, Some(0.5)] {
            let mut console = Console {
                routes: [(Source::Clip(1), "dry".into()), (Source::Clip(2), "key".into()),
                         (Source::Clip(3), "target".into())].into(),
                strips: vec![strip("target", 1.0, Some(("key".into(), 12.0)))],
                size: 0.5, tail: 0.6, buses: vec![],
            };
            if let Some(gain) = key_gain { console.strips.push(strip("key", gain, None)); }
            let actual = console.mix(&plan, &mut MediaLibrary::new(), limits, &|| false).unwrap();
            let mut detector = Duck::new(rate, 12.0, 3.0, 105.0);
            let expected: Vec<_> = (0..1500).flat_map(|_| {
                let dry = 0.03125 + 0.0625;
                let target = 0.125 * detector.gain(0.25, 0.25);
                let sample = if let Some(gain) = key_gain {
                    (dry + target) + 0.25 * gain
                } else {
                    (dry + 0.25) + target
                };
                [sample; 2]
            }).collect();
            assert_eq!(actual.len(), expected.len());
            assert_ne!(expected[0], *expected.last().unwrap());
            for (i, (&actual, &expected)) in actual.iter().zip(&expected).enumerate() {
                assert_eq!(actual, expected, "key gain {key_gain:?}, sample {i}");
            }
        }
    }

    #[test]
    fn shelf_eq_and_delay_compensation_follow_the_analytic_curve() {
        let rate = 48_000;
        let dir = std::env::temp_dir();
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let tone = |hz: f32, name: &str| -> Fixture {
            let path = dir.join(format!("boost-eq-{name}-{}.wav", std::process::id()));
            let frames = 4800;
            let samples: Vec<i16> = (0..frames * 2)
                .map(|i| ((std::f32::consts::TAU * hz * (i / 2) as f32 / rate as f32).sin() * 12000.0) as i16)
                .collect();
            data_binary_wav::write_wav(path.to_str().unwrap(), &samples, rate).unwrap();
            Fixture(path)
        };
        let plan_for = |src: &str| AudioPlan {
            sample_rate: rate, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 10,
            bgm: None, narration: None, sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![],
            clips: vec![crate::audio::ClipPlacement {
                src: src.into(), at_frames: 0, offset_frames: 0, duration_frames: None, speed: 1.0,
                volume: 1.0, fade_in_frames: 0, fade_out_frames: 0, required: true,
            }],
        };
        let strip = |eq: Option<(f32, f32)>, delay_ms| Strip {
            name: "tone".into(), gain: 1.0, pan: 0.0, gain_points: vec![], pan_points: vec![],
            send: 0.0, pre_fader: false, duck: None, bus: "master".into(), eq, delay_ms,
        };
        let console = |eq: Option<(f32, f32)>, delay_ms| Console {
            routes: [(Source::Clip(0), "tone".into())].into(), strips: vec![strip(eq, delay_ms)], size: 0.5, tail: 0.6, buses: vec![],
        };
        let limits = DecodeLimits::project_default();
        let peak = |samples: &[f32], from: usize| samples[from..].iter().fold(0.0_f32, |acc, x| acc.max(x.abs()));
        // 低频架 +6 dB：100 Hz 抬到约两倍，10 kHz 不受影响。
        let bass = tone(100.0, "bass");
        let bright = tone(10_000.0, "bright");
        let plain_bass = console(None, 0.0).mix(&plan_for(bass.0.to_str().unwrap()), &mut MediaLibrary::new(), limits, &|| false).unwrap();
        let boosted_bass = console(Some((6.0, 0.0)), 0.0).mix(&plan_for(bass.0.to_str().unwrap()), &mut MediaLibrary::new(), limits, &|| false).unwrap();
        let plain_bright = console(None, 0.0).mix(&plan_for(bright.0.to_str().unwrap()), &mut MediaLibrary::new(), limits, &|| false).unwrap();
        let shelfed_bright = console(Some((6.0, 0.0)), 0.0).mix(&plan_for(bright.0.to_str().unwrap()), &mut MediaLibrary::new(), limits, &|| false).unwrap();
        let ratio = peak(&boosted_bass, 2400) / peak(&plain_bass, 2400);
        assert!((ratio - 2.0).abs() < 0.15, "low shelf gave {ratio}x at 100 Hz");
        let far = peak(&shelfed_bright, 2400) / peak(&plain_bright, 2400);
        assert!((far - 1.0).abs() < 0.1, "low shelf moved 10 kHz by {far}x");
        // 高频架 +6 dB：10 kHz 抬升，100 Hz 不动。
        let near = console(Some((0.0, 6.0)), 0.0).mix(&plan_for(bass.0.to_str().unwrap()), &mut MediaLibrary::new(), limits, &|| false).unwrap();
        let ratio = peak(&near, 2400) / peak(&plain_bass, 2400);
        assert!((ratio - 1.0).abs() < 0.1, "high shelf moved 100 Hz by {ratio}x");
        let lifted = console(Some((0.0, 6.0)), 0.0).mix(&plan_for(bright.0.to_str().unwrap()), &mut MediaLibrary::new(), limits, &|| false).unwrap();
        let ratio = peak(&lifted, 2400) / peak(&plain_bright, 2400);
        assert!((ratio - 2.0).abs() < 0.15, "high shelf gave {ratio}x at 10 kHz");
        // 延迟补偿：20 ms 把脉冲从帧 600 推到帧 1560。
        let pulse_path = dir.join(format!("boost-delay-{}.wav", std::process::id()));
        let _pulse_guard = Fixture(pulse_path.clone());
        let mut pulse = vec![0_i16; 2 * 4800];
        pulse[1200] = 16384;
        pulse[1201] = 16384;
        data_binary_wav::write_wav(pulse_path.to_str().unwrap(), &pulse, rate).unwrap();
        let delayed = console(None, 20.0).mix(&plan_for(pulse_path.to_str().unwrap()), &mut MediaLibrary::new(), limits, &|| false).unwrap();
        assert!(delayed[1200].abs() < 1e-6, "the pulse must vacate its original slot");
        assert!((delayed[2 * (600 + 960)] - 0.5).abs() < 1e-6, "the pulse must land 960 frames later");
        let out_of_range = console(None, 2000.0).mix(&plan_for(bass.0.to_str().unwrap()), &mut MediaLibrary::new(), limits, &|| false);
        assert!(out_of_range.is_err());
    }

    #[test]
    fn buses_route_gain_and_reject_feedback() {
        let rate = 48_000;
        let path = std::env::temp_dir().join(format!("boost-bus-{}.wav", std::process::id()));
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let file = Fixture(path);
        let wav = file.0.to_str().unwrap();
        // 单脉冲素材：路由与增益可以在样本级断言。0.5 满刻度 = 16384。
        let mut pulse = vec![0_i16; 2 * 2400];
        for slot in [1200, 1201] {
            pulse[slot] = 16384;
        }
        data_binary_wav::write_wav(wav, &pulse, rate).unwrap();
        let plan = AudioPlan {
            sample_rate: rate, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 5,
            bgm: None, narration: None, sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![],
            clips: vec![crate::audio::ClipPlacement {
                src: wav.into(), at_frames: 0, offset_frames: 0, duration_frames: None, speed: 1.0,
                volume: 1.0, fade_in_frames: 0, fade_out_frames: 0, required: true,
            }],
        };
        let strip = |name: &str, bus: &str| Strip {
            name: name.into(), gain: 1.0, pan: 0.0, gain_points: vec![], pan_points: vec![],
            send: 0.0, pre_fader: false, duck: None, bus: bus.into(), eq: None, delay_ms: 0.0,
        };
        let bus = |name: &str, parent: &str, gain| Bus { name: name.into(), parent: parent.into(), gain, send: 0.0, size: 0.5, tail: 0.6 };
        let console = |strips: Vec<Strip>, buses: Vec<Bus>| Console {
            routes: [(Source::Clip(0), "drums".into())].into(), strips, size: 0.5, tail: 0.6, buses,
        };
        let limits = DecodeLimits::project_default();
        let mixed = |strips: Vec<Strip>, buses: Vec<Bus>| console(strips, buses).mix(&plan, &mut MediaLibrary::new(), limits, &|| false);
        // 直连母带与经一条 0.5 增益总线，脉冲幅度按路由缩放。
        let direct = mixed(vec![strip("drums", "master")], vec![]).unwrap();
        let routed = mixed(vec![strip("drums", "perc")], vec![bus("perc", "master", 0.5)]).unwrap();
        assert!((direct[1200] - 0.5).abs() < 1e-6, "direct pulse landed on {}", direct[1200]);
        assert!((routed[1200] - 0.25).abs() < 1e-6, "bus gain must scale the routed pulse");
        // 两级总线串联：0.5 * 0.25。
        let nested = mixed(vec![strip("drums", "kit")], vec![bus("kit", "perc", 0.5), bus("perc", "master", 0.5)]).unwrap();
        assert!((nested[1200] - 0.125).abs() < 1e-6);
        // 反馈拒绝：环、自环、未知总线、未知父级。
        assert!(mixed(vec![strip("drums", "a")], vec![bus("a", "b", 1.0), bus("b", "a", 1.0)]).is_err(), "cycle");
        assert!(mixed(vec![strip("drums", "a")], vec![bus("a", "a", 1.0)]).is_err(), "self loop");
        assert!(mixed(vec![strip("drums", "ghost")], vec![]).is_err(), "unknown bus");
        assert!(mixed(vec![strip("drums", "a")], vec![bus("a", "ghost", 1.0)]).is_err(), "unknown parent");
    }

    #[test]
    fn bus_room_returns_are_independent_of_the_shared_room() {
        let rate = 48_000;
        let path = std::env::temp_dir().join(format!("boost-bus-room-{}.wav", std::process::id()));
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let file = Fixture(path);
        let wav = file.0.to_str().unwrap();
        // 100 ms 短促噪声：输入结束后仍可测尾音。
        let mut burst = vec![0_i16; 2 * 4800];
        let mut rng = 7_u32;
        for sample in burst.iter_mut().take(2 * 4800) {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            *sample = ((rng >> 16) as i16) / 4;
        }
        data_binary_wav::write_wav(wav, &burst, rate).unwrap();
        let plan = AudioPlan {
            sample_rate: rate, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 10,
            bgm: None, narration: None, sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![],
            clips: vec![crate::audio::ClipPlacement {
                src: wav.into(), at_frames: 0, offset_frames: 0, duration_frames: None, speed: 1.0,
                volume: 1.0, fade_in_frames: 0, fade_out_frames: 0, required: true,
            }],
        };
        let strip = |send: f32, bus: &str| Strip {
            name: "drums".into(), gain: 1.0, pan: 0.0, gain_points: vec![], pan_points: vec![],
            send, pre_fader: false, duck: None, bus: bus.into(), eq: None, delay_ms: 0.0,
        };
        let limits = DecodeLimits::project_default();
        // 总线独立房间：输入结束后尾音延续，且与全局房间互不共享状态。
        let wet_bus = Console {
            routes: [(Source::Clip(0), "drums".into())].into(),
            strips: vec![strip(0.9, "room")],
            size: 0.5, tail: 0.6,
            buses: vec![Bus { name: "room".into(), parent: "master".into(), gain: 1.0, send: 1.0, size: 0.9, tail: 2.0 }],
        };
        let with_return = wet_bus.mix(&plan, &mut MediaLibrary::new(), limits, &|| false).unwrap();
        let mut dry_bus = wet_bus;
        dry_bus.buses[0].send = 0.0;
        dry_bus.strips[0].send = 0.0;
        let without = dry_bus.mix(&plan, &mut MediaLibrary::new(), limits, &|| false).unwrap();
        let after = 4800 * 2;
        let energy = |samples: &[f32]| samples[after..].iter().map(|x| x * x).sum::<f32>();
        assert!(energy(&with_return) > energy(&without) * 10.0, "the bus return must add its own tail");
        assert!(energy(&without) < 1e-6, "a muted routing chain leaves no shared-room residue");
    }

    #[test]
    fn mix_automates_pcm_and_pre_fader_send_survives_mute() {
        for sample_rate in [44_100, 48_000] {
            let path = std::env::temp_dir().join(format!("boost-mix-{}-{sample_rate}.wav", std::process::id()));
            let wav = path.to_str().unwrap();
            data_binary_wav::write_wav(wav, &[8192; 1024], sample_rate).unwrap();
            let plan = AudioPlan {
                sample_rate, channels: 2, time_base: TimeBase::from_fps(30), duration_frames: 12,
                narration: Some(NarrationPlacement { wav: wav.to_owned(), delay_frames: 0, volume: 1.0 }),
                bgm: None, sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![], clips: vec![],
            };
            let mut console = Console {
                routes: [(Source::Narration, "voice".into())].into(), size: 0.5, tail: 0.6,
                strips: vec![Strip {
                    name: "voice".into(), gain: 1.0, pan: 0.0, gain_points: vec![(0, 0.0), (256, 1.0)],
                    pan_points: vec![(256, 1.0)], send: 0.0, pre_fader: false, duck: None,
                    bus: "master".into(), eq: None, delay_ms: 0.0,
                }],
                buses: vec![],
            };
            let mix = |console: &Console| console.mix(&plan, &mut MediaLibrary::new(), DecodeLimits::project_default(), &|| false);
            let dry = mix(&console).unwrap();
            for (i, expected) in [(0, [0.0, 0.0]), (128, [0.0625, 0.125]), (256, [0.0, 0.25]), (257, [0.0, 0.25])] {
                assert_eq!(&dry[2 * i..2 * i + 2], &expected);
            }
            console.strips[0].gain_points.push((256, 0.5));
            assert!(mix(&console).is_err());
            console.strips[0].gain_points = vec![(0, 0.0)];
            console.strips[0].pan_points.clear();
            console.strips[0].send = 1.0;
            assert!(mix(&console).unwrap().iter().all(|&x| x == 0.0));
            console.strips[0].pre_fader = true;
            let wet = mix(&console).unwrap();
            assert!(wet[1024..].iter().any(|x| x.abs() > 0.0001));

            let mut plan = plan;
            plan.sfx.push(crate::audio::SfxPlacement {
                onset: Some(-0.01), request: crate::audio::SfxRequest { duration: Some(0.04), ..crate::audio::SfxRequest::family("whoosh") },
                at_frames: 0, volume: 1.0,
            });
            console.routes.insert(Source::Effect(0), "key".into());
            console.strips[0].duck = Some(("key".into(), 12.0));
            console.strips[0].gain_points = vec![(180, 0.4), (850, 1.0)];
            let limits = DecodeLimits::project_default();
            let full = console.mix(&plan, &mut MediaLibrary::new(), limits, &|| false).unwrap();
            let mut shared_plan = plan.clone();
            shared_plan.bgm = Some(crate::audio::BgmPlan { volume: 0.5, mood: "pad".into() });
            let render_shared = |voice: bool, bed: bool| {
                let strip = |name: &str, gain, depth| Strip {
                    name: name.into(), gain, pan: 0.0, gain_points: vec![], pan_points: vec![],
                    send: 0.0, pre_fader: false, duck: Some(("key".into(), depth)), bus: "master".into(), eq: None, delay_ms: 0.0,
                };
                let mut key = strip("key", 0.0, 0.0);
                key.duck = None;
                let setup = Console {
                    routes: [(Source::Narration, "voice".into()), (Source::Bed, "bed".into()),
                        (Source::Effect(0), "key".into())].into(), size: 0.5, tail: 0.6,
                    strips: vec![strip("voice", f32::from(u8::from(voice)), 12.0),
                        strip("bed", f32::from(u8::from(bed)), 6.0), key],
                    buses: vec![],
                };
                if voice && bed {
                    setup.into_session(shared_plan.clone(), limits).unwrap().audition(0..2400, &|| false).unwrap().samples
                } else {
                    let mut isolated = shared_plan.clone();
                    if !voice { isolated.narration = None; }
                    if !bed { isolated.bgm = None; }
                    // Evaluate each detector in its own mix for the reference.
                    let mut setup = setup;
                    setup.strips.remove(if voice { 1 } else { 0 });
                    setup.mix(&isolated, &mut MediaLibrary::new(), limits, &|| false).unwrap()
                }
            };
            let shared = render_shared(true, true);
            let voice = render_shared(true, false);
            let bed = render_shared(false, true);
            assert_eq!(shared.len(), 4800);
            for (i, (actual, (a, b))) in shared.into_iter().zip(voice.into_iter().zip(bed)).enumerate() {
                assert_eq!(actual, a + b, "sample {i} at {sample_rate} Hz");
            }
            let mut session = console.into_session(plan, limits).unwrap();
            for (start, end, replay) in [(0, 377, 0), (400, 950, 377), (510, 800, 377), (1000, 1300, 950), (1600, 2400, 1300)] {
                let excerpt = session.audition(start..end, &|| false).unwrap();
                assert_eq!(excerpt.processed, replay..end);
                assert_eq!(excerpt.samples, full[start * 2..end * 2]);
            }
            assert_eq!(session.audition(2400..3000, &|| true).err().unwrap().code(), "cancelled");
            let retry = session.audition(3100..3200, &|| false).unwrap();
            assert_eq!(retry.processed, 2400..3200);
            assert_eq!(retry.samples, full[6200..6400]);
            for start in 3200..3210 {
                session.audition(start..start + 1, &|| false).unwrap();
            }
            assert_eq!(session.checkpoints.len(), MAX_CHECKPOINTS);
            assert_eq!(session.audition(400..500, &|| false).unwrap().processed, 0..500);
            std::fs::remove_file(path).unwrap();
        }
    }
}
