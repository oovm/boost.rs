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

/// One named track's post-fader send and optional dry sidechain.
pub struct Strip {
    /// Name of the track.
    pub name: String,
    /// Linear gain.
    pub gain: f32,
    /// Post-fader room send.
    pub send: f32,
    /// Dry detector track and maximum attenuation in dB.
    pub duck: Option<(String, f32)>,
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
    fn validate(&self) -> Result<(), Error> {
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
                || !(0.0..=1.0).contains(&s.send)
            {
                return Err(Error::invalid_input(format!("invalid or duplicate mix track {}", s.name)));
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
        self.validate()?;
        let mut render = |track| build_audio_with(&self.select(plan, track), media, limits, cancel);
        let mut dry = render(None)?;
        let mut send = vec![0.0; dry.len()];
        for strip in &self.strips {
            let stem = render(Some(&strip.name))?;
            let mut side = match &strip.duck {
                Some((key, depth)) => Some((render(Some(key))?, Duck::new(plan.sample_rate, *depth, 3.0, 105.0))),
                None => None,
            };
            for i in (0..dry.len()).step_by(2) {
                if i % 8192 == 0 && cancel() {
                    return Err(Error::cancelled("track mix cancelled"));
                }
                let gain = strip.gain * side.as_mut().map_or(1.0, |(key, duck)| duck.gain(key[i], key[i + 1]));
                for j in [i, i + 1] {
                    let value = stem[j] * gain;
                    dry[j] += value;
                    send[j] += value * strip.send;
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
