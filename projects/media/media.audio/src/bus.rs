//! Parallel sends and dry-key ducking. Process one stem at a time, keeping
//! working storage independent of the number of tracks.
use crate::{AudioPlan, build_audio_with};
use media_codec::{DecodeLimits, MediaLibrary};
use media_dsp::space::{Duck, Room};
use media_types::Error;
use std::collections::{BTreeMap, BTreeSet};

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

impl Console {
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
        if plan.sample_rate == 0 || plan.time_base.numerator() == 0 {
            return Err(Error::invalid_input("sample_rate and the time base must be positive"));
        }
        self.validate(plan.time_base.to_samples_ceil(plan.duration_frames, plan.sample_rate))?;
        let mut render = |track| build_audio_with(&self.select(plan, track), media, limits, cancel);
        let mut dry = render(None)?;
        let mut send = vec![0.0; dry.len()];
        for strip in &self.strips {
            let stem = render(Some(&strip.name))?;
            let mut side = match &strip.duck {
                Some((key, depth)) => Some((render(Some(key))?, Duck::new(plan.sample_rate, *depth, 3.0, 105.0))),
                None => None,
            };
            let mut fader = Curve::new(strip.gain, &strip.gain_points);
            let mut pan = Curve::new(strip.pan, &strip.pan_points);
            for i in (0..dry.len()).step_by(2) {
                if i % 8192 == 0 && cancel() {
                    return Err(Error::cancelled("track mix cancelled"));
                }
                let gain = fader.value(i / 2) * side.as_mut().map_or(1.0, |(key, duck)| duck.gain(key[i], key[i + 1]));
                let balance = pan.value(i / 2);
                for (j, weight) in [(i, 1.0 - balance.max(0.0)), (i + 1, 1.0 + balance.min(0.0))] {
                    let input = stem[j] * weight;
                    let value = input * gain;
                    dry[j] += value;
                    send[j] += (if strip.pre_fader { input } else { value }) * strip.send;
                }
            }
        }
        let mut room = Room::new(plan.sample_rate, self.size, self.tail);
        for i in (0..dry.len()).step_by(2) {
            if i % 8192 == 0 && cancel() {
                return Err(Error::cancelled("room mix cancelled"));
            }
            let wet = room.process(send[i], send[i + 1]);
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
            std::fs::remove_file(path).unwrap();
            assert!(wet[1024..].iter().any(|x| x.abs() > 0.0001));
        }
    }
}
