//! Parallel sends and dry-key ducking. Process one stem at a time, keeping
//! working storage independent of the number of tracks.
use crate::{AudioPlan, build_audio_with};
use crate::audio::build_audio_range_with;
use media_codec::{DecodeLimits, MediaLibrary};
use media_dsp::space::{Duck, Room};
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
    /// Synthesized sound effect.
    Effect(usize),
    /// Synthesized song.
    Song(usize),
    /// Groove.
    Pattern(usize),
    /// Imported or embedded audio.
    Clip(usize),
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
}

#[derive(Clone)]
struct MixState {
    detectors: Vec<Option<Duck>>,
    room: Room,
}

impl MixState {
    fn new(console: &Console, rate: u32) -> Self {
        Self {
            detectors: console.strips.iter().map(|strip| {
                strip.duck.as_ref().map(|(_, depth)| Duck::new(rate, *depth, 3.0, 105.0))
            }).collect(),
            room: Room::new(rate, console.size, console.tail),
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
        for s in &self.strips {
            if s.name.trim().is_empty()
                || !tracks.contains(&s.name)
                || !assigned.insert(&s.name)
                || !(0.0..=4.0).contains(&s.gain)
                || !(-1.0..=1.0).contains(&s.pan)
                || !(0.0..=1.0).contains(&s.send)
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
        }
        Ok(())
    }

    fn prepare_stems(&self, plan: &AudioPlan) -> PreparedStems {
        let empty = || AudioPlan {
            sample_rate: plan.sample_rate, channels: plan.channels, time_base: plan.time_base,
            duration_frames: plan.duration_frames, bgm: None, narration: None,
            sfx: vec![], voice: vec![], notes: vec![], patterns: vec![], clips: vec![],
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
        let mut side_cache: Option<(&str, Vec<f32>)> = None;
        for (strip, detector) in self.strips.iter().zip(&mut state.detectors) {
            let stem = render(&stems.tracks[&strip.name])?;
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
                    dry[j] += value;
                    send[j] += (if strip.pre_fader { input } else { value }) * strip.send;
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
            bgm: None, narration: None, voice: vec![], notes: vec![], patterns: vec![],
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
            }],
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
            narration: None, voice: vec![], notes: vec![], patterns: vec![], clips: vec![],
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
            }],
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
        media_codec::write_wav(wav, &[8192; 2 * 1500], rate).unwrap();
        let plan = AudioPlan {
            sample_rate: rate, channels: 2, time_base: TimeBase::from_fps(32), duration_frames: 1,
            bgm: None, narration: None, sfx: vec![], voice: vec![], notes: vec![], patterns: vec![],
            clips: [0.125, 0.25, 1.0, 0.5].into_iter().map(|volume| crate::audio::ClipPlacement {
                src: wav.into(), at_frames: 0, duration_frames: None, offset_frames: 0,
                speed: 1.0, volume, fade_in_frames: 0, fade_out_frames: 0, required: true,
            }).collect(),
        };
        let strip = |name: &str, gain, duck| Strip {
            name: name.into(), gain, pan: 0.0, gain_points: vec![], pan_points: vec![],
            send: 0.0, pre_fader: false, duck,
        };
        let limits = DecodeLimits::project_default();
        for key_gain in [None, Some(0.5)] {
            let mut console = Console {
                routes: [(Source::Clip(1), "dry".into()), (Source::Clip(2), "key".into()),
                         (Source::Clip(3), "target".into())].into(),
                strips: vec![strip("target", 1.0, Some(("key".into(), 12.0)))],
                size: 0.5, tail: 0.6,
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
    fn mix_automates_pcm_and_pre_fader_send_survives_mute() {
        for sample_rate in [44_100, 48_000] {
            let path = std::env::temp_dir().join(format!("boost-mix-{}-{sample_rate}.wav", std::process::id()));
            let wav = path.to_str().unwrap();
            media_codec::write_wav(wav, &[8192; 1024], sample_rate).unwrap();
            let plan = AudioPlan {
                sample_rate, channels: 2, time_base: TimeBase::from_fps(30), duration_frames: 12,
                narration: Some(NarrationPlacement { wav: wav.to_owned(), delay_frames: 0, volume: 1.0 }),
                bgm: None, sfx: vec![], voice: vec![], notes: vec![], patterns: vec![], clips: vec![],
            };
            let mut console = Console {
                routes: [(Source::Narration, "voice".into())].into(), size: 0.5, tail: 0.6,
                strips: vec![Strip {
                    name: "voice".into(), gain: 1.0, pan: 0.0, gain_points: vec![(0, 0.0), (256, 1.0)],
                    pan_points: vec![(256, 1.0)], send: 0.0, pre_fader: false, duck: None,
                }],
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
                    send: 0.0, pre_fader: false, duck: Some(("key".into(), depth)),
                };
                let mut key = strip("key", 0.0, 0.0);
                key.duck = None;
                let setup = Console {
                    routes: [(Source::Narration, "voice".into()), (Source::Bed, "bed".into()),
                        (Source::Effect(0), "key".into())].into(), size: 0.5, tail: 0.6,
                    strips: vec![strip("voice", f32::from(u8::from(voice)), 12.0),
                        strip("bed", f32::from(u8::from(bed)), 6.0), key],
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
