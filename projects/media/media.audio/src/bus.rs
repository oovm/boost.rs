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
    plan: AudioPlan,
    total: usize,
    media: MediaLibrary,
    limits: DecodeLimits,
    checkpoints: VecDeque<(usize, MixState)>,
    seek_index: Vec<(usize, MixState)>,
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
        let mut state = MixState::new(&self.console, self.plan.sample_rate);
        let mut at = 0;
        for i in 1..=count {
            let checkpoint = i * stride;
            while at < checkpoint {
                if cancel() {
                    return Err(Error::cancelled("audition seek preparation cancelled"));
                }
                let end = at.saturating_add(block_frames).min(checkpoint);
                self.console.mix_span(&self.plan, &mut self.media, self.limits, Some(at..end), &mut state, cancel)?;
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
        (self.plan.sample_rate as usize).saturating_mul(REPLAY_BLOCK_SECONDS)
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
            .map_or_else(|| (0, MixState::new(&self.console, self.plan.sample_rate)), |(at, state)| (*at, state.clone()));
        let processed = start..range.end;
        let block_frames = self.block_frames();
        let output_len = range.len().checked_mul(2).ok_or_else(|| Error::invalid_input("stereo audition is too large"))?;
        let mut samples = Vec::new();
        samples.try_reserve_exact(output_len).map_err(|_| Error::invalid_input("stereo audition is too large"))?;
        let mut max_block_frames = 0;
        let mut at = start;
        while at < range.end {
            let end = at.saturating_add(block_frames).min(range.end);
            let block = self.console.mix_span(&self.plan, &mut self.media, self.limits, Some(at..end), &mut state, cancel)?;
            if end > range.start {
                let skip = range.start.saturating_sub(at) * 2;
                samples.extend_from_slice(&block[skip..]);
            }
            max_block_frames = max_block_frames.max(end - at);
            at = end;
        }
        if cancel() {
            return Err(Error::cancelled("console audition cancelled"));
        }
        self.checkpoints.retain(|(at, _)| *at != range.end);
        if self.checkpoints.len() == MAX_CHECKPOINTS {
            self.checkpoints.pop_front();
        }
        self.checkpoints.push_back((range.end, state));
        Ok(ConsoleAudition { samples, processed, max_block_frames })
    }
}

impl Console {
    /// Open an audition session for a fixed project and decode budget.
    pub fn into_session(self, plan: AudioPlan, limits: DecodeLimits) -> Result<ConsoleSession, Error> {
        let total = self.validate_plan(&plan)?;
        Ok(ConsoleSession {
            console: self, plan, total, media: MediaLibrary::new(), limits, checkpoints: VecDeque::new(), seek_index: Vec::new(),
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

    fn select(&self, plan: &AudioPlan, track: Option<&str>) -> AudioPlan {
        let selected = |source| {
            let name = self.routes.get(&source).map(String::as_str);
            match track {
                Some(t) => name == Some(t),
                None => !self.strips.iter().any(|strip| Some(strip.name.as_str()) == name),
            }
        };
        let mut stem = plan.clone();
        if !selected(Source::Bed) {
            stem.bgm = None;
        }
        if !selected(Source::Narration) {
            stem.narration = None;
        }
        macro_rules! filter {
            ($field:ident, $kind:ident) => {{
                let mut i = 0;
                stem.$field.retain(|_| {
                    let keep = selected(Source::$kind(i));
                    i += 1;
                    keep
                });
            }};
        }
        filter!(notes, Note);
        filter!(sfx, Effect);
        filter!(voice, Song);
        filter!(patterns, Pattern);
        filter!(clips, Clip);
        stem
    }

    /// Sum tracks and a shared stereo return before mastering. Keys always
    /// read dry placements, so cross-keying cannot create a feedback path.
    pub fn mix(&self, plan: &AudioPlan, media: &mut MediaLibrary, limits: DecodeLimits, cancel: &dyn Fn() -> bool) -> Result<Vec<f32>, Error> {
        self.mix_until(plan, media, limits, None, cancel)
    }

    /// Replay room and dry-key history through the end of an absolute sample
    /// interval, then return only that interval. Prefix mixing starts at zero;
    /// source decoding and synthesis may still run to completion.
    pub fn mix_range(
        &self,
        plan: &AudioPlan,
        media: &mut MediaLibrary,
        limits: DecodeLimits,
        range: Range<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<f32>, Error> {
        if range.start > range.end {
            return Err(Error::invalid_input("mix range starts after its end"));
        }
        let audio = self.mix_until(plan, media, limits, Some(range.end), cancel)?;
        let start = range.start * 2;
        Ok(if start == 0 { audio } else { audio[start..].to_vec() })
    }

    fn mix_until(
        &self,
        plan: &AudioPlan,
        media: &mut MediaLibrary,
        limits: DecodeLimits,
        end: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<f32>, Error> {
        let total = self.validate_plan(plan)?;
        if end.is_some_and(|end| end > total) {
            return Err(Error::invalid_input("mix range is outside the audio bed"));
        }
        let mut state = MixState::new(self, plan.sample_rate);
        self.mix_span(plan, media, limits, end.map(|end| 0..end), &mut state, cancel)
    }

    fn mix_span(
        &self,
        plan: &AudioPlan,
        media: &mut MediaLibrary,
        limits: DecodeLimits,
        span: Option<Range<usize>>,
        state: &mut MixState,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<f32>, Error> {
        let origin = span.as_ref().map_or(0, |range| range.start);
        let mut render = |track| {
            let stem = self.select(plan, track);
            if let Some(range) = &span {
                build_audio_range_with(&stem, media, limits, range.clone(), cancel)
            } else {
                build_audio_with(&stem, media, limits, cancel)
            }
        };
        let mut dry = render(None)?;
        let mut send = vec![0.0; dry.len()];
        for (strip, detector) in self.strips.iter().zip(&mut state.detectors) {
            let stem = render(Some(&strip.name))?;
            let side = strip.duck.as_ref().map(|(key, _)| render(Some(key))).transpose()?;
            let mut fader = Curve::new(strip.gain, &strip.gain_points);
            let mut pan = Curve::new(strip.pan, &strip.pan_points);
            for i in (0..dry.len()).step_by(2) {
                if i % 8192 == 0 && cancel() {
                    return Err(Error::cancelled("track mix cancelled"));
                }
                let at = origin + i / 2;
                let gain = fader.value(at) * detector.as_mut().zip(side.as_ref()).map_or(1.0, |(duck, key)| duck.gain(key[i], key[i + 1]));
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
