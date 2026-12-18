//! Audio track planning and mixing.
//!
//! The mixer consumes a neutral [`AudioPlan`]: an explicit sample rate,
//! channel count, duration and placements in project frames. It knows nothing
//! about scenes — the scene audio bed IR is lowered into a plan by the caller.
//!
//! Sound effects are rendered by `media.synthesis` (the single formal synth
//! core, OpenSFX semantics) and voice songs arrive already rendered by the
//! production side (`media.voice`, the vocal half); the mixer owns neither
//! algorithm, it only resolves placements and mixes. The
//! BGM pad and plucks stay here as orchestration, and every random choice in
//! this crate consumes the same `media.digital-signal-processing::Rng` stream as the voices — one
//! formal random contract for all sound paths. Narration is a reserved slot:
//! if the plan points at a PCM WAV file it is decoded and mixed in; otherwise
//! the slot stays silent. Sample rate and channels are input contracts:
//! nothing is resampled implicitly between synthesis and the written buffer.
//! An unknown `sfx` family or preset is an explicit `invalid_input` error,
//! never a silent skip.

use data_binary_wav::WavPcm16Reader;
use media_codec::{DecodeLimits, MediaLibrary};
use media_digital_signal_processing::Rng;
use media_synthesis::{instruments::stroke_frame_count, voices::render_frame_count as sfx_frame_count};
use media_synthesis::{
    DrumPattern, Family, Instrument, InstrumentSpec, PatternTrack, SfxSpec, pattern_preset, preset as shared_preset, render as render_sfx,
    render_pattern_range, render_stroke,
};
pub use media_synthesis::ExpressionPoint;
pub use media_synthesis::spec::{RoomSpec, SoundPosition, StylusLayers};
use media_types::{Error, TimeBase};

/// One synthesized effect placed on the track.
///
/// The authoring pair — family name *or* preset name — is resolved here
/// through the shared domains (`media_synthesis::Family::parse` and the
/// preset catalogue), and explicit parameter overrides are applied on top.
/// Providing both is an input-contract violation, never a silent priority
/// rule; an unknown family or preset is an explicit `invalid_input` error.
#[derive(Clone, Debug)]
pub struct SfxRequest {
    /// Position in listener space, in seconds from onset.
    pub path: Vec<SoundPosition>,
    /// 显式声明的反射空间；缺省关闭，声音保持既有声像与距离处理。
    pub room: Option<RoomSpec>,
    /// Optional stylus component gains.
    pub layers: Option<StylusLayers>,
    /// Contact surface name (`wood`, `metal`, …). Only `impact` and `tick`
    /// accept it; the shared spec validates the pairing.
    pub material: Option<String>,
    /// Canonical family name, e.g. `whoosh`.
    pub family: Option<String>,
    /// Named catalogue preset, e.g. `impact-deep`.
    pub preset: Option<String>,
    pub duration: Option<f32>,
    pub pitch: Option<f32>,
    pub brightness: Option<f32>,
    pub intensity: Option<f32>,
    pub pan: Option<f32>,
    pub seed: Option<u32>,
}

impl SfxRequest {
    /// A request that names only a family and takes every other default.
    #[must_use]
    pub fn family(name: &str) -> Self {
        Self {
            family: Some(name.to_owned()),
            path: Vec::new(),
            room: None,
            layers: None,
            material: None,
            preset: None,
            duration: None,
            pitch: None,
            brightness: None,
            intensity: None,
            pan: None,
            seed: None,
        }
    }

    /// Resolves the request to a renderable spec.
    ///
    /// # Errors
    /// Exactly one of `family`/`preset` is required; unknown names, unknown
    /// catalogue entries and out-of-range overrides are `invalid_input`.
    pub fn resolve(&self) -> Result<SfxSpec, Error> {
        let base = match (&self.family, &self.preset) {
            (Some(_), Some(_)) => {
                return Err(Error::invalid_input("sfx placement must name either `kind` or `preset`, not both"));
            }
            (None, None) => {
                return Err(Error::invalid_input("sfx placement must name `kind` or `preset`"));
            }
            (Some(family), None) => {
                let family = Family::parse(family).ok_or_else(|| Error::invalid_input(format!("unknown sfx kind {family}")))?;
                SfxSpec::new(family, sfx_placement_duration(family))
            }
            (None, Some(name)) => shared_preset(name).ok_or_else(|| Error::invalid_input(format!("unknown sfx preset {name}")))?,
        };
        let spec = SfxSpec {
            path: self.path.clone(),
            room: self.room.or(base.room),
            layers: self.layers,
            material: match &self.material {
                Some(name) => Some(
                    media_synthesis::spec::Material::parse(name)
                        .ok_or_else(|| Error::invalid_input(format!("unknown sfx material {name}")))?,
                ),
                None => base.material,
            },
            duration: self.duration.unwrap_or(base.duration),
            pitch: self.pitch.unwrap_or(base.pitch),
            brightness: self.brightness.unwrap_or(base.brightness),
            intensity: self.intensity.unwrap_or(base.intensity),
            pan: self.pan.unwrap_or(base.pan),
            seed: self.seed.unwrap_or(base.seed),
            ..base
        };
        spec.validate()?;
        Ok(spec)
    }
}

/// One synthesized effect placed at `at_frames`.
#[derive(Clone, Debug)]
pub struct SfxPlacement {
    /// Optional performed onset in seconds, independent of the picture grid.
    pub onset: Option<f64>,
    pub request: SfxRequest,
    pub at_frames: u32,
    pub volume: f32,
}

/// One finished voice render placed at `at_frames`.
///
/// The song contract and its formant render live in `media.voice`; this mixer
/// only consumes the finished stereo frames so audio consumption never drags
/// the production (and cloud) side into every consumer. The production side
/// renders at the plan's sample rate before placing.
#[derive(Clone, Debug)]
pub struct VoicePlacement {
    /// Finished stereo frames, rendered at the plan's sample rate.
    pub samples: Vec<[f32; 2]>,
    pub at_frames: u32,
    /// Track gain on top of the render's own `volume`.
    pub volume: f32,
}

/// One instrument hit request: a canonical instrument name plus overrides.
///
/// The name is resolved through `media_synthesis::Instrument::parse` — the
/// single owner of the kebab-case spelling. Unknown names, out-of-range notes,
/// velocity or durations are explicit `invalid_input` errors.
#[derive(Clone, Debug)]
pub struct InstrumentRequest {
    /// Targets within the same attack, in seconds from onset.
    pub expression: Vec<ExpressionPoint>,
    pub instrument: String,
    pub note: Option<u8>,
    pub duration: Option<f32>,
    /// Hit gain, 0..1.
    pub velocity: f32,
    pub tone: Option<f32>,
    pub decay: Option<f32>,
    pub pan: Option<f32>,
    pub seed: Option<u32>,
}

impl InstrumentRequest {
    /// A request that names only an instrument and takes every other default.
    #[must_use]
    pub fn named(instrument: &str) -> Self {
        Self { expression: Vec::new(), instrument: instrument.to_owned(), note: None, duration: None, velocity: 1.0, tone: None, decay: None, pan: None, seed: None }
    }

    /// Resolves to a renderable instrument spec.
    ///
    /// # Errors
    /// Unknown instrument, out-of-range note/velocity/duration or non-finite
    /// values are `invalid_input`.
    pub fn resolve(&self) -> Result<InstrumentSpec, Error> {
        let instrument = Instrument::parse(&self.instrument).ok_or_else(|| {
            Error::invalid_input(format!(
                "unknown instrument {} ({})",
                self.instrument, Instrument::ALL.map(Instrument::as_str).join("|")
            ))
        })?;
        let base = InstrumentSpec::new(instrument, self.note.unwrap_or(60));
        let spec = InstrumentSpec {
            duration: self.duration.unwrap_or(base.duration),
            tone: self.tone.unwrap_or(base.tone),
            decay: self.decay.unwrap_or(base.decay),
            gain: self.velocity,
            pan: self.pan.unwrap_or(base.pan),
            seed: self.seed.unwrap_or(base.seed),
            ..base
        };
        spec.validate()?;
        Ok(spec)
    }
}

/// One instrument hit placed at `at_frames`.
#[derive(Clone, Debug)]
pub struct NotePlacement {
    /// Optional performed onset in seconds, independent of the picture grid.
    pub onset: Option<f64>,
    pub request: InstrumentRequest,
    pub at_frames: u32,
    pub volume: f32,
}

/// One note of a phrase request. Times are seconds from the phrase start.
#[derive(Clone, Debug)]
pub struct PhraseNoteRequest {
    pub at: f32,
    pub duration: f32,
    pub note: u8,
    pub velocity: f32,
    /// Canonical kebab-case spelling, resolved by `media_synthesis::Articulation::parse`.
    pub articulation: Option<String>,
    pub glide: f32,
}

/// A phrase request: a canonical instrument name and its performed notes.
#[derive(Clone, Debug)]
pub struct PhraseRequest {
    pub instrument: String,
    pub seed: Option<u32>,
    pub notes: Vec<PhraseNoteRequest>,
}

/// 解析后的乐句：乐器、种子与逐音符合同都已落到域类型。
#[derive(Clone, Debug)]
pub struct ResolvedPhrase {
    pub instrument: media_synthesis::Instrument,
    pub seed: u32,
    pub notes: Vec<media_synthesis::PhraseNote>,
}

impl PhraseRequest {
    /// Resolves names and articulations.
    ///
    /// # Errors
    /// Unknown instrument or articulation and an empty note list are `invalid_input`;
    /// the phrase contract itself (first note retrigger, sustain support) is
    /// enforced by `media.synthesis` at render.
    pub fn resolve(&self) -> Result<ResolvedPhrase, Error> {
        let instrument = media_synthesis::Instrument::parse(&self.instrument).ok_or_else(|| {
            Error::invalid_input(format!(
                "unknown instrument {} ({})",
                self.instrument,
                media_synthesis::Instrument::ALL.map(media_synthesis::Instrument::as_str).join("|")
            ))
        })?;
        if self.notes.is_empty() {
            return Err(Error::invalid_input("a phrase needs at least one note".to_owned()));
        }
        let notes = self
            .notes
            .iter()
            .map(|note| {
                let articulation = match &note.articulation {
                    Some(name) => media_synthesis::Articulation::parse(name).ok_or_else(|| {
                        Error::invalid_input(format!("unknown articulation {name} (retrigger|legato|bow-change)"))
                    })?,
                    None => media_synthesis::Articulation::default(),
                };
                Ok(media_synthesis::PhraseNote { at: note.at, duration: note.duration, note: note.note, velocity: note.velocity, articulation, glide: note.glide })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        Ok(ResolvedPhrase { instrument, seed: self.seed.unwrap_or(1), notes })
    }
}

/// One performed phrase placed at `at_frames`.
#[derive(Clone, Debug)]
pub struct PhrasePlacement {
    pub request: PhraseRequest,
    pub at_frames: u32,
    pub volume: f32,
}

/// One custom groove track.
#[derive(Clone, Debug)]
pub struct PatternTrackRequest {
    pub instrument: String,
    pub note: Option<u8>,
    pub steps: Vec<f32>,
    pub tone: Option<f32>,
    pub decay: Option<f32>,
    pub pan: Option<f32>,
}

/// One groove request: a shipped preset **or** custom tracks.
#[derive(Clone, Debug)]
pub struct PatternRequest {
    pub preset: Option<String>,
    pub bpm: Option<f32>,
    pub bars: Option<u32>,
    pub tracks: Vec<PatternTrackRequest>,
}

impl PatternRequest {
    /// Resolves to a renderable groove.
    ///
    /// Exactly one of `preset`/`tracks` is required. A named preset owns its
    /// instrument choices and step grid; `bpm`/`bars` override its timing.
    /// Custom tracks use a 16-step bar and repeat single-bar step lists.
    ///
    /// # Errors
    /// Both or neither selector, unknown preset/instrument and any range
    /// violation are `invalid_input`.
    pub fn resolve(&self) -> Result<DrumPattern, Error> {
        match (&self.preset, self.tracks.is_empty()) {
            (Some(_), false) => Err(Error::invalid_input("pattern placement must name either `preset` or `tracks`, not both")),
            (None, true) => Err(Error::invalid_input("pattern placement must name `preset` or `tracks`")),
            (Some(name), true) => {
                let mut pattern = pattern_preset(name).ok_or_else(|| Error::invalid_input(format!("unknown pattern preset {name}")))?;
                if let Some(bpm) = self.bpm {
                    pattern.bpm = bpm;
                }
                if let Some(bars) = self.bars {
                    pattern.bars = bars;
                }
                pattern.validate()?;
                Ok(pattern)
            }
            (None, false) => {
                let steps_per_bar = 16_u32;
                let bars = self.bars.unwrap_or(1);
                let mut tracks = Vec::with_capacity(self.tracks.len());
                for track in &self.tracks {
                    let instrument = Instrument::parse(&track.instrument)
                        .ok_or_else(|| Error::invalid_input(format!("unknown instrument {} in pattern track", track.instrument)))?;
                    let mut steps = track.steps.clone();
                    let total = steps_per_bar as usize * bars as usize;
                    if steps.len() == steps_per_bar as usize && bars > 1 {
                        steps = steps.repeat(bars as usize);
                    }
                    else if steps.len() != total {
                        return Err(Error::invalid_input(format!(
                            "pattern track {} has {} steps, expected {steps_per_bar} (one bar, repeated) or {total}",
                            track.instrument,
                            steps.len()
                        )));
                    }
                    tracks.push(PatternTrack {
                        instrument,
                        note: track.note.unwrap_or(60),
                        steps,
                        tone: track.tone.unwrap_or(0.5),
                        decay: track.decay.unwrap_or(0.5),
                        pan: track.pan.unwrap_or(0.0),
                    });
                }
                let pattern = DrumPattern { bpm: self.bpm.unwrap_or(100.0), steps_per_bar, bars, tracks };
                pattern.validate()?;
                Ok(pattern)
            }
        }
    }
}

/// One groove placed at `at_frames`.
#[derive(Clone, Debug)]
pub struct PatternPlacement {
    pub request: PatternRequest,
    pub at_frames: u32,
    pub volume: f32,
}

/// Placement length in seconds per family when the plan carries no duration.
/// The six values the old built-ins used are preserved so existing films keep
/// their timing envelope; `ambience` and `sparkle` match their catalogue intent.
#[must_use]
pub fn sfx_placement_duration(family: Family) -> f32 {
    match family {
        Family::Whoosh => 0.55,
        Family::Impact => 0.35,
        Family::Riser => 1.6,
        Family::Tick => 0.06,
        Family::Glitch => 0.14,
        Family::Sub => 0.9,
        Family::Ambience => 8.0,
        Family::Sparkle => 1.6,
        Family::Wing => 0.7,
        Family::Flock => 1.45,
        Family::ValleyWind => 6.0,
        Family::Stylus => 0.28,
    }
}

/// One imported audio file placed at `at_frames`, playing from `offset_frames`.
#[derive(Clone, Debug)]
pub struct ClipPlacement {
    pub src: String,
    pub at_frames: u32,
    /// Length in frames; `None` means "until the file ends".
    pub duration_frames: Option<u32>,
    /// Source offset in frames skipped before playback starts.
    pub offset_frames: u32,
    /// Source playback multiplier. `1.0` is original speed; `0.5` stretches
    /// the source and `2.0` consumes it twice as fast.
    pub speed: f32,
    pub volume: f32,
    /// Linear fade-in over the first N stereo sample frames (0 means no fade).
    pub fade_in_frames: u32,
    /// Linear fade-out over the last N stereo sample frames (0 means no fade).
    pub fade_out_frames: u32,
    /// Project-declared contract slot: a missing or undecodable source is an
    /// explicit error. Reserved scene beds keep `false` (documented silence).
    pub required: bool,
}

/// The reserved narration slot: a PCM16 WAV mixed in at a frame offset.
#[derive(Clone, Debug)]
pub struct NarrationPlacement {
    pub wav: String,
    pub delay_frames: u32,
    pub volume: f32,
}

/// Background music bed parameters.
#[derive(Clone, Debug)]
pub struct BgmPlan {
    pub volume: f32,
    /// Reserved for future moods; only `pad` exists today.
    pub mood: String,
}

/// Neutral audio track plan: the mixer's only input contract.
///
/// The bed and picture anchors use project frames. A performed onset overrides
/// frame timing for notes and effects, at the actual output sample rate.
#[derive(Clone, Debug)]
pub struct AudioPlan {
    pub sample_rate: u32,
    pub channels: u16,
    pub time_base: TimeBase,
    pub duration_frames: u32,
    pub bgm: Option<BgmPlan>,
    pub narration: Option<NarrationPlacement>,
    pub sfx: Vec<SfxPlacement>,
    /// Finished voice renders placed on the timeline.
    pub voice: Vec<VoicePlacement>,
    /// One-shot instrument notes placed on the timeline.
    pub notes: Vec<NotePlacement>,
    /// Performed phrases placed on the timeline.
    pub phrases: Vec<PhrasePlacement>,
    /// Drum grooves placed on the timeline.
    pub patterns: Vec<PatternPlacement>,
    pub clips: Vec<ClipPlacement>,
}

/// Builds the full audio bed: synthesized BGM and effects, the reserved
/// narration slot, and every imported audio clip placed on the timeline.
///
/// `limits` bounds what one decode of an imported clip may allocate; the
/// project layer passes them explicitly to the codec.
pub fn build_audio(plan: &AudioPlan, media: &mut MediaLibrary, limits: DecodeLimits) -> Result<Vec<f32>, Error> {
    build_audio_with(plan, media, limits, &|| false)
}

/// Builds the bed like [`build_audio`] and polls `cancelled` while it mixes.
///
/// A host stop is observed before the buffer is allocated, between placements
/// and inside the long BGM and clip loops, so an aborted render returns the
/// shared `cancelled` error instead of finishing the whole film's audio first.
pub fn build_audio_with(
    plan: &AudioPlan,
    media: &mut MediaLibrary,
    limits: DecodeLimits,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<f32>, Error> {
    mix_bed(plan, media, limits, None, cancelled)
}

/// Mixes a half-open interval of absolute stereo sample frames without
/// allocating the full project bed. Individual sources may still be rendered
/// or decoded in full.
pub fn build_audio_range_with(
    plan: &AudioPlan,
    media: &mut MediaLibrary,
    limits: DecodeLimits,
    range: std::ops::Range<usize>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<f32>, Error> {
    mix_bed(plan, media, limits, Some(range), cancelled)
}

fn mix_bed(
    plan: &AudioPlan,
    media: &mut MediaLibrary,
    limits: DecodeLimits,
    range: Option<std::ops::Range<usize>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<f32>, Error> {
    if plan.channels != 2 {
        return Err(Error::invalid_input(format!("the mixer is stereo-only, got {} channels", plan.channels)));
    }
    if plan.sample_rate == 0 || plan.time_base.numerator() == 0 {
        return Err(Error::invalid_input("sample_rate and the time base must be positive"));
    }
    // Plan validation is instant; poll once before the bed buffer is allocated
    // so a host that already gave up does not pay for the whole film's memory.
    poll_cancel(cancelled, "the start of the mix")?;
    let frames = plan.time_base.to_samples_ceil(plan.duration_frames, plan.sample_rate);
    let range = range.unwrap_or(0..frames);
    if range.start > range.end || range.end > frames {
        return Err(Error::invalid_input("sample range is outside the audio bed"));
    }
    let channels = range.len().checked_mul(2).ok_or_else(|| Error::invalid_input("stereo audio bed is too large"))?;
    let mut buf = vec![0f32; channels];

    if let Some(bgm) = &plan.bgm {
        synth_pad(&mut buf, range.start, bgm.volume, plan.sample_rate, cancelled)?;
        synth_plucks(&mut buf, range.start, bgm.volume * 0.5, plan.sample_rate, cancelled)?;
    }
    for (index, sfx) in plan.sfx.iter().enumerate() {
        poll_cancel(cancelled, &format!("sound effect {index}"))?;
        let spec = sfx.request.resolve()?;
        let rate = plan.sample_rate as f32;
        let frames = sfx_frame_count(&spec, rate)?;
        if let Some((start, skip)) = event_overlap(&range, plan, sfx.at_frames, sfx.onset, frames)? {
            let samples = render_sfx(&spec, rate)?;
            mix_frames(&mut buf, range.start, start, &samples[skip..], sfx.volume);
        }
    }
    for (index, voice) in plan.voice.iter().enumerate() {
        poll_cancel(cancelled, &format!("voice {index}"))?;
        let start = plan.time_base.to_samples(voice.at_frames, plan.sample_rate);
        mix_frames(&mut buf, range.start, start, &voice.samples, voice.volume);
    }
    for (index, note) in plan.notes.iter().enumerate() {
        poll_cancel(cancelled, &format!("note {index}"))?;
        let spec = note.request.resolve()?;
        let rate = plan.sample_rate as f32;
        let expression = &note.request.expression;
        let frames = stroke_frame_count(&spec, expression, rate)?;
        if let Some((start, skip)) = event_overlap(&range, plan, note.at_frames, note.onset, frames)? {
            let samples = render_stroke(&spec, expression, rate)?;
            mix_frames(&mut buf, range.start, start, &samples[skip..], note.volume);
        }
    }
    for (index, pattern) in plan.patterns.iter().enumerate() {
        poll_cancel(cancelled, &format!("pattern {index}"))?;
        let groove = pattern.request.resolve()?;
        let start = plan.time_base.to_samples(pattern.at_frames, plan.sample_rate);
        let local = range.start.saturating_sub(start)..range.end.saturating_sub(start);
        let samples = render_pattern_range(&groove, plan.sample_rate as f32, local)?;
        mix_frames(&mut buf, range.start, start.max(range.start), &samples, pattern.volume);
    }
    for (index, phrase) in plan.phrases.iter().enumerate() {
        poll_cancel(cancelled, &format!("phrase {index}"))?;
        let resolved = phrase.request.resolve()?;
        let rate = plan.sample_rate as f32;
        let frames = media_synthesis::phrase_frame_count(rate, &resolved.notes)?;
        if let Some((start, skip)) = event_overlap(&range, plan, phrase.at_frames, None, frames)? {
            let samples = media_synthesis::render_phrase(resolved.instrument, resolved.seed, rate, &resolved.notes)?;
            mix_frames(&mut buf, range.start, start, &samples[skip..], phrase.volume);
        }
    }
    if let Some(narration) = &plan.narration {
        poll_cancel(cancelled, "the narration slot")?;
        mix_wav(&mut buf, range.start, narration, plan, cancelled)?;
    }
    for (index, clip) in plan.clips.iter().enumerate() {
        poll_cancel(cancelled, &format!("audio clip {index}"))?;
        let mut source = match media.open_audio_with_cancel(&clip.src, plan.sample_rate, limits, cancelled) {
            Ok(samples) => samples,
            Err(error) if error.code() == "cancelled" => return Err(error),
            Err(error) => {
                // Optional (reserved) imports must not abort the render: the
                // clip stays silent and the rest of the film still compiles.
                // A required slot is a declared contract — fail explicitly.
                if clip.required {
                    return Err(Error::invalid_input(format!("required audio clip `{}` cannot be decoded: {error}", clip.src)));
                }
                continue;
            }
        };
        let start = plan.time_base.to_samples(clip.at_frames, plan.sample_rate);
        let offset = plan.time_base.to_samples(clip.offset_frames, plan.sample_rate);
        if !clip.speed.is_finite() || clip.speed <= 0.0 {
            return Err(Error::invalid_input(format!("audio clip `{}` speed must be finite and greater than zero", clip.src)));
        }
        let speed = clip.speed as f64;
        let limit = clip.duration_frames.map(|d| plan.time_base.to_samples(d, plan.sample_rate)).unwrap_or(usize::MAX);
        let source_frames = source.frame_count();
        let available = (source_frames.saturating_sub(offset) as f64 / speed) as usize;
        let placed = limit.min(available).min(frames.saturating_sub(start));
        let first = range.start.saturating_sub(start);
        let end = placed.min(range.end.saturating_sub(start));
        // Bound both the output block and its source span at high speeds.
        let block_frames = ((CANCEL_POLL_FRAMES as f64 / speed) as usize).clamp(1, CANCEL_POLL_FRAMES);
        let position = |i: usize| (offset as f64 + i as f64 * speed).min(source_frames.saturating_sub(1) as f64);
        for block_start in (first..end).step_by(block_frames) {
            poll_cancel(cancelled, &format!("audio clip {index}"))?;
            let block_end = block_start.saturating_add(block_frames).min(end);
            let source_start = position(block_start).floor() as usize;
            let source_end = (position(block_end - 1).floor() as usize).saturating_add(2).min(source_frames);
            let samples = source.read_frames(source_start..source_end).map_err(|error| {
                Error::media(format!("audio clip '{}' source frames {source_start}..{source_end}: {error}", clip.src))
            })?;
            for i in block_start..block_end {
                let gain = clip.volume * clip_gain(i, placed, clip.fade_in_frames as usize, clip.fade_out_frames as usize);
                let source_pos = position(i);
                let source_index = source_pos.floor() as usize;
                let fraction = (source_pos - source_index as f64) as f32;
                let a = samples[source_index - source_start];
                let b = samples.get(source_index - source_start + 1).copied().unwrap_or(a);
                let sample = [a[0] + (b[0] - a[0]) * fraction, a[1] + (b[1] - a[1]) * fraction];
                let at = (start + i - range.start) * 2;
                buf[at] += sample[0] * gain;
                buf[at + 1] += sample[1] * gain;
            }
        }
    }
    poll_cancel(cancelled, "the final mix")?;

    // The mixer keeps host float headroom through the final sum. Clamping and
    // integer conversion belong to the delivery quantizer after gain and
    // limiting, not to every consumer that asks for an audio bed.
    Ok(buf)
}

/// Converts a processed float bed to the interleaved PCM16 encoder contract.
///
/// Values above full scale are clipped only at this explicit boundary. A
/// render that cares about oversampled peaks runs its limiter before this call.
#[must_use]
pub fn quantize_pcm16(samples: &[f32]) -> Vec<i16> {
    let mut out = Vec::with_capacity(samples.len());
    write_pcm16(samples, &mut out);
    out
}

/// Replaces the destination with quantized PCM, retaining its allocation for reuse.
pub fn write_pcm16(samples: &[f32], out: &mut Vec<i16>) {
    out.clear();
    out.extend(samples.iter().map(|sample| (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16));
}

/// Audio frames synthesized between two cancellation polls: short enough that
/// a stop is noticed within a fraction of a second of bed time.
const CANCEL_POLL_FRAMES: usize = 16_384;

/// Returns the shared `cancelled` error when the host has asked to stop.
fn poll_cancel(cancelled: &dyn Fn() -> bool, stage: &str) -> Result<(), Error> {
    if cancelled() {
        return Err(Error::cancelled(format!("audio bed cancelled at {stage}")));
    }
    Ok(())
}

fn frames_len(buf: &[f32]) -> usize {
    buf.len() / 2
}

/// Returns the bed start and source prefix to skip if the event intersects the range.
fn event_overlap(
    range: &std::ops::Range<usize>,
    plan: &AudioPlan,
    frame: u32,
    onset: Option<f64>,
    frames: usize,
) -> Result<Option<(usize, usize)>, Error> {
    let (start, skip) = if let Some(seconds) = onset {
        let start = crate::clock::sample_at(seconds, plan.sample_rate)?;
        if start < 0 {
            (0, start.unsigned_abs())
        } else {
            (start as u64, 0)
        }
    } else {
        (plan.time_base.to_samples(frame, plan.sample_rate) as u64, 0)
    };
    let (Ok(start), Ok(skip)) = (usize::try_from(start), usize::try_from(skip)) else {
        return Ok(None);
    };
    let placed = frames.saturating_sub(skip);
    if range.is_empty() || placed == 0 || start >= range.end || start.saturating_add(placed) <= range.start {
        return Ok(None);
    }
    Ok(Some((start, skip)))
}

fn mix_frames(buf: &mut [f32], origin: usize, start: usize, samples: &[[f32; 2]], volume: f32) {
    let source = samples.get(origin.saturating_sub(start)..).unwrap_or_default();
    let offset = start.saturating_sub(origin).min(frames_len(buf));
    for (out, frame) in buf[offset * 2..].chunks_exact_mut(2).zip(source) {
        out[0] += frame[0] * volume;
        out[1] += frame[1] * volume;
    }
}

/// Linear fade gain for placed sample `i` of a `placed`-long region.
///
/// The ramps run over the first `fade_in` and last `fade_out` frames of the
/// placement; a fade longer than the region simply never reaches unity.
#[must_use]
pub(crate) fn clip_gain(i: usize, placed: usize, fade_in: usize, fade_out: usize) -> f32 {
    let mut gain = 1.0f32;
    if fade_in > 0 {
        gain *= (i as f32 / fade_in as f32).min(1.0);
    }
    if fade_out > 0 {
        gain *= (((placed - 1 - i) as f32) / fade_out as f32).clamp(0.0, 1.0);
    }
    gain
}

/// Slow chord pad: four chords cycling, two detuned partials each.
fn synth_pad(buf: &mut [f32], origin: usize, volume: f32, sample_rate: u32, cancelled: &dyn Fn() -> bool) -> Result<(), Error> {
    // A minor bed: Am, F, C, G — root frequencies.
    let chords = [[110.0, 164.81, 220.0], [87.31, 130.81, 174.61], [130.81, 164.81, 196.0], [98.0, 123.47, 146.83]];
    let chord_seconds = 8.0;
    for i in 0..frames_len(buf) {
        if i % CANCEL_POLL_FRAMES == 0 {
            poll_cancel(cancelled, "the BGM pad")?;
        }
        let t = (origin + i) as f64 / sample_rate as f64;
        let chord = &chords[((t / chord_seconds) as usize) % chords.len()];
        let phase_in_chord = (t % chord_seconds) / chord_seconds;
        let env = (phase_in_chord * std::f64::consts::PI).sin().powf(0.6);
        let mut s = 0.0f64;
        for f in chord {
            let w = *f * t * std::f64::consts::TAU;
            s += w.sin() * 0.5 + (w * 2.0).sin() * 0.12;
            let detuned = (*f * 1.003) * t * std::f64::consts::TAU;
            s += detuned.sin() * 0.35;
        }
        let value = (s / (chord.len() as f64 * 1.2)) * env * volume as f64;
        // Gentle stereo width via alternating polarity of the detune.
        buf[i * 2] += value as f32;
        buf[i * 2 + 1] += value as f32 * 0.92;
    }
    Ok(())
}

/// Sparse pentatonic plucks seeded deterministically.
///
/// Each slot is a pure function of its index through the shared
/// `media.digital-signal-processing::Rng` stream — the same contract the synthesis voices use, so
/// the bed has exactly one formal source of randomness.
fn synth_plucks(buf: &mut [f32], origin: usize, volume: f32, sample_rate: u32, cancelled: &dyn Fn() -> bool) -> Result<(), Error> {
    let scale = [440.0, 523.25, 587.33, 659.25, 783.99];
    if buf.is_empty() {
        return Ok(());
    }
    let end = origin + frames_len(buf);
    let decay = (1.6 * sample_rate as f64) as usize;
    let mut slot = 0usize;
    let mut cursor = (sample_rate as usize) * 3; // start after 3s
    while cursor < end {
        poll_cancel(cancelled, "the BGM plucks")?;
        let first = origin.saturating_sub(cursor);
        let len = decay.min(end - cursor);
        if first < len {
            let note = scale[(Rng::new(slot as u32).next_u32() % scale.len() as u32) as usize];
            for i in first..len {
                let t = i as f64 / sample_rate as f64;
                let env = (-t * 3.2).exp();
                let s = (note * t * std::f64::consts::TAU).sin() * 0.7 + (note * 2.0 * t * std::f64::consts::TAU).sin() * 0.2;
                let v = (s * env * volume as f64 * 0.5) as f32;
                let at = (cursor + i - origin) * 2;
                buf[at] += v;
                buf[at + 1] += v * 0.9;
            }
        }
        slot += 1;
        let gap = 2.0 + (Rng::new(slot as u32 * 7 + 13).next_u32() % 40) as f64 / 10.0;
        cursor += (gap * sample_rate as f64) as usize;
    }
    Ok(())
}

// Decodes a PCM16 WAV file and mixes it at the given frame offset.
///
/// A declared narration slot is a contract: a missing file, undecodable bytes
/// or a foreign sample rate are all explicit errors. "This film has no
#[cfg(test)]
mod headroom_tests {
    use super::*;

    #[test]
    fn pcm16_block_overwrites_previous_tail_and_preserves_clipping() {
        let mut block = vec![99; 8];
        let storage = block.as_ptr();
        write_pcm16(&[-2.0, -0.5, 0.0, 0.5, 2.0], &mut block);
        assert_eq!(block, [-32767, -16384, 0, 16384, 32767]);
        write_pcm16(&[0.0, -1.0], &mut block);
        assert_eq!(block, [0, -32767]);
        assert_eq!(block.as_ptr(), storage);
    }

    #[test]
    fn the_contact_material_resolves_and_reaches_the_rendered_pcm() {
        let mut impact = SfxRequest::family("impact");
        impact.duration = Some(0.2);
        impact.seed = Some(7);
        let neutral = render_sfx(&impact.resolve().unwrap(), 44_100.0).unwrap();
        impact.material = Some("metal".to_owned());
        assert_eq!(impact.resolve().unwrap().material, Some(media_synthesis::spec::Material::Metal));
        let metal = render_sfx(&impact.resolve().unwrap(), 44_100.0).unwrap();
        assert_ne!(neutral, metal, "the declared surface must change the waveform");
        impact.material = Some("jelly".to_owned());
        assert!(impact.resolve().is_err(), "an unknown material name is refused");
        let mut whoosh = SfxRequest::family("whoosh");
        whoosh.material = Some("metal".to_owned());
        assert!(whoosh.resolve().is_err(), "a whoosh cannot wear a material");
    }

    #[test]
    fn placed_pattern_windows_preserve_project_offsets_and_tails() {
        let rate = 44_100;
        let request = PatternRequest {
            preset: Some(media_synthesis::pattern_preset_names().into_iter().next().unwrap().to_string()),
            bpm: Some(120.0),
            bars: Some(1),
            tracks: vec![],
        };
        let pcm = media_synthesis::render_pattern(&request.resolve().unwrap(), rate as f32).unwrap();
        let start = rate as usize / 2;
        let end = start + pcm.len();
        let plan = AudioPlan {
            sample_rate: rate, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 72,
            bgm: None, narration: None, voice: vec![], clips: vec![], sfx: vec![], notes: vec![], phrases: vec![],
            patterns: vec![PatternPlacement { request, at_frames: 12, volume: 0.5 }],
        };
        let mut media = MediaLibrary::new();
        for window in [end - 97..end + 19, start - 19..start + 97, start + 5531..start + 5631, 0..19, end..end + 19] {
            let expected: Vec<f32> = window.clone().flat_map(|i| {
                i.checked_sub(start).and_then(|offset| pcm.get(offset)).copied().unwrap_or_default().map(|sample| sample * 0.5)
            }).collect();
            assert_eq!(build_audio_range_with(&plan, &mut media, DecodeLimits::project_default(), window, &|| false).unwrap(), expected);
        }
    }

    /// 乐句必须真实混入音床；不支持延音的乐器在混音阶段显式拒绝。
    #[test]
    fn a_placed_phrase_is_audible_and_percussive_legato_is_rejected() {
        let rate = 48_000;
        let note = |at: f32, pitch: u8, articulation: Option<&str>| PhraseNoteRequest {
            at, duration: 0.2, note: pitch, velocity: 0.9, articulation: articulation.map(str::to_owned), glide: 0.04,
        };
        let mut plan = AudioPlan {
            sample_rate: rate, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 24,
            bgm: None, narration: None, sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![], clips: vec![],
        };
        plan.phrases.push(PhrasePlacement {
            request: PhraseRequest { instrument: "strings".to_owned(), seed: Some(7), notes: vec![note(0.0, 60, None), note(0.2, 62, Some("legato"))] },
            at_frames: 0,
            volume: 1.0,
        });
        let mut media = MediaLibrary::new();
        let pcm = build_audio_with(&plan, &mut media, DecodeLimits::project_default(), &|| false).unwrap();
        let peak = pcm.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak > 0.02, "placed phrase must be audible, got peak {peak}");
        plan.phrases = vec![PhrasePlacement {
            request: PhraseRequest { instrument: "kick".to_owned(), seed: None, notes: vec![note(0.0, 36, None), note(0.2, 38, Some("legato"))] },
            at_frames: 0,
            volume: 1.0,
        }];
        let err = build_audio_with(&plan, &mut media, DecodeLimits::project_default(), &|| false).expect_err("kick cannot sustain across notes");
        assert!(err.to_string().contains("sustain"), "explicit refusal expected, got: {err}");
    }

    #[test]
    fn synthesis_windows_clip_signed_onsets_and_validate_excluded_events() {        let rate = 48_000;
        let mut effect = SfxRequest::family("tick");
        effect.duration = Some(0.125);
        let mut note = InstrumentRequest::named("kick");
        note.duration = Some(0.125);
        let effect_pcm = render_sfx(&effect.resolve().unwrap(), rate as f32).unwrap();
        let note_pcm = render_stroke(&note.resolve().unwrap(), &[], rate as f32).unwrap();
        let mut plan = AudioPlan {
            sample_rate: rate, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 24,
            bgm: None, narration: None, voice: vec![], patterns: vec![], clips: vec![],
            sfx: vec![SfxPlacement { onset: Some(-0.0625), request: effect, at_frames: 0, volume: 1.0 }],
            notes: vec![NotePlacement { onset: None, request: note, at_frames: 12, volume: 1.0 }],
            phrases: vec![],
        };
        let mut media = MediaLibrary::new();
        let limits = DecodeLimits::project_default();
        for window in [0..1, 2999..3001, 3000..3002, 23999..24001, 24000..24000, 29999..30001] {
            let expected: Vec<f32> = window.clone().flat_map(|i| {
                if i < 3000 { effect_pcm[i + 3000] }
                else if (24000..30000).contains(&i) { note_pcm[i - 24000] }
                else { [0.0; 2] }
            }).collect();
            assert_eq!(build_audio_range_with(&plan, &mut media, limits, window, &|| false).unwrap(), expected);
        }
        plan.notes[0].request.expression.push(ExpressionPoint { at: 0.0, note: 60.0, pressure: 1.0 });
        assert!(build_audio_range_with(&plan, &mut media, limits, 0..1, &|| false)
            .unwrap_err().to_string().contains("does not support expression"));
        plan.notes[0].request.expression.clear();
        plan.sfx[0].onset = Some(f64::NAN);
        assert!(build_audio_range_with(&plan, &mut media, limits, 24000..24001, &|| false)
            .unwrap_err().to_string().contains("invalid sample time"));
    }

    #[test]
    fn procedural_bed_ranges_keep_absolute_phase_and_pluck_tails() {
        for sample_rate in [44_100, 48_000] {
            let plan = AudioPlan {
                sample_rate, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 240,
                bgm: Some(BgmPlan { volume: 0.25, mood: "pad".into() }),
                narration: None, sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![], clips: vec![],
            };
            let mut media = MediaLibrary::new();
            let limits = DecodeLimits::project_default();
            let full = build_audio(&plan, &mut media, limits).unwrap();
            let hz = sample_rate as usize;
            for start in [8 * hz - 61, 3 * hz - 61, 3 * hz + 491, 9 * hz + 103] {
                let end = start + 127;
                let part = build_audio_range_with(&plan, &mut media, limits, start..end, &|| false).unwrap();
                assert_eq!(part, full[start * 2..end * 2]);
                assert_eq!(part.capacity(), 254);
            }
        }
    }

    #[test]
    fn a_sfx_room_changes_the_rendered_bed_and_rejects_bad_values() {
        let rate = 48_000;
        let mut dry = SfxRequest::family("impact");
        dry.duration = Some(0.3);
        let mut wet = SfxRequest::family("impact");
        wet.duration = Some(0.3);
        wet.room = Some(RoomSpec { size: 0.8, damp: 0.2 });
        let dry_pcm = render_sfx(&dry.resolve().unwrap(), rate as f32).unwrap();
        let wet_pcm = render_sfx(&wet.resolve().unwrap(), rate as f32).unwrap();
        assert_eq!(dry_pcm.len(), wet_pcm.len(), "房间不改变事件时长");
        assert_ne!(dry_pcm, wet_pcm, "声明房间后早期反射必须进入样本");

        let mut invalid = SfxRequest::family("impact");
        invalid.room = Some(RoomSpec { size: 1.5, damp: 0.5 });
        let error = invalid.resolve().unwrap_err();
        assert!(error.message.contains("room"), "{}", error.message);
    }

    #[test]
    fn mixing_preserves_headroom_until_quantization() {
        let mut bed = vec![0.9f32, -0.9];
        mix_frames(&mut bed, 0, 0, &[[0.8, -0.8]], 1.0);
        assert!(bed[0] > 1.0 && bed[1] < -1.0, "the float sum must not be pre-clipped: {bed:?}");
        let pcm = quantize_pcm16(&bed);
        assert_eq!(pcm, vec![32_767, -32_767]);
    }

    #[test]
    fn placement_volume_scales_only_its_own_samples() {
        let samples = [[0.5, 0.25]; 1];
        let mut quiet = vec![0.0f32; 2];
        let mut loud = vec![0.0f32; 2];
        mix_frames(&mut quiet, 0, 0, &samples, 0.2);
        mix_frames(&mut loud, 0, 0, &samples, 0.8);
        assert!((quiet[0] - 0.1).abs() < 1e-6);
        assert!((loud[0] - 0.4).abs() < 1e-6);
    }

    #[test]
    fn clip_fades_are_linear_and_reach_silence_at_the_edges() {
        assert_eq!(clip_gain(0, 100, 20, 20), 0.0);
        assert!((clip_gain(10, 100, 20, 20) - 0.5).abs() < 1e-6);
        assert_eq!(clip_gain(99, 100, 20, 20), 0.0);
        assert_eq!(clip_gain(50, 100, 0, 0), 1.0);
    }

    #[test]
    fn range_keeps_fractional_source_phase_and_full_placement_fades() {
        for sample_rate in [44_100, 48_000] {
            let path = std::env::temp_dir().join(format!("boost-range-{}-{sample_rate}.wav", std::process::id()));
            let wav = path.to_str().unwrap();
            let source: Vec<i16> = (0..sample_rate).map(|i| ((i % 1021) as i32 * 27 - 13_500) as i16).collect();
            data_binary_wav::write_wav(wav, &source, sample_rate).unwrap();
            let plan = AudioPlan {
                sample_rate, channels: 2, time_base: TimeBase::from_fps(24), duration_frames: 10,
                bgm: None, narration: None, sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![],
                clips: vec![ClipPlacement {
                    src: wav.to_owned(), at_frames: 1, duration_frames: Some(4), offset_frames: 1, speed: 1.25,
                    volume: 0.8, fade_in_frames: sample_rate / 8, fade_out_frames: sample_rate / 8, required: true,
                }],
            };
            let mut media = MediaLibrary::new();
            let limits = DecodeLimits::project_default();
            let full = build_audio(&plan, &mut media, limits).unwrap();
            let end = full.len() / 2;
            let clip_end = plan.time_base.to_samples(1, sample_rate) + plan.time_base.to_samples(4, sample_rate);
            for (a, b) in [(end - 97, end), (clip_end - 97, clip_end), (1999, 2071), (0, 3)] {
                let slice = build_audio_range_with(&plan, &mut media, limits, a..b, &|| false).unwrap();
                assert_eq!(slice.capacity(), 2 * (b - a));
                assert_eq!(slice, full[a * 2..b * 2]);
            }
            assert_eq!(full[(clip_end - 1) * 2], 0.0);
            assert!(full[(clip_end - 97) * 2..clip_end * 2].iter().any(|&sample| sample != 0.0));
            std::fs::remove_file(path).unwrap();
        }
    }
}

// Decodes a PCM16 WAV file and mixes it at the given frame offset.
//
// A declared narration slot is a contract: a missing file, undecodable bytes
// or a foreign sample rate are all explicit errors. "This film has no
// narration" is expressed by omitting the slot, never by a broken file.
fn mix_wav(buf: &mut [f32], origin: usize, narration: &NarrationPlacement, plan: &AudioPlan, cancelled: &dyn Fn() -> bool) -> Result<(), Error> {
    let path = &narration.wav;
    let failure = |error| Error::invalid_input(format!("narration `{path}` cannot be read: {error}"));
    let mut wav = WavPcm16Reader::open(path).map_err(failure)?;
    if wav.sample_rate() != plan.sample_rate {
        return Err(Error::invalid_input(format!(
            "narration {path} is {} Hz but the plan is {} Hz, no implicit resample",
            wav.sample_rate(), plan.sample_rate
        )));
    }
    let start = plan.time_base.to_samples(narration.delay_frames, plan.sample_rate);
    let mut at = origin.saturating_sub(start);
    let end = (origin + buf.len() / 2).saturating_sub(start).min(wav.frame_count());
    while at < end {
        poll_cancel(cancelled, "reading narration")?;
        let next = at.saturating_add(CANCEL_POLL_FRAMES).min(end);
        let samples = wav.read_frames(at..next).map_err(failure)?;
        mix_frames(buf, origin, start + at, &samples, narration.volume);
        at = next;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn narration_range_reads_only_the_delayed_overlap() {
    let rate = 48_000;
    let count = 3 * rate as usize;
    let pcm: Vec<i16> = (0..count).flat_map(|i| {
        let value = (i % 16384) as i16;
        [value, -value]
    }).collect();
    struct TempWav(std::path::PathBuf);
    impl Drop for TempWav {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let file = TempWav(std::env::temp_dir().join(format!("media-narration-range-{}.wav", std::process::id())));
    let path = file.0.to_str().unwrap();
    data_binary_wav::write_wav(path, &pcm, rate).unwrap();
    let plan = AudioPlan {
        sample_rate: rate, channels: 2, time_base: media_types::TimeBase::from_fps(24), duration_frames: 120,
        narration: Some(NarrationPlacement { wav: path.into(), delay_frames: 24, volume: 0.5 }),
        bgm: None, sfx: vec![], voice: vec![], notes: vec![], phrases: vec![], patterns: vec![], clips: vec![],
    };
    let at = rate as usize;
    let mut media = MediaLibrary::new();
    for span in [at - 2..at + 3, at + 110_001..at + 110_017, at + count - 3..at + count + 2] {
        let expected: Vec<f32> = span.clone().flat_map(|i| {
            let Some(source) = i.checked_sub(at).filter(|&i| i < count) else { return [0.0; 2] };
            [pcm[source * 2], pcm[source * 2 + 1]].map(|sample| f32::from(sample) / 65536.0)
        }).collect();
        let actual = build_audio_range_with(&plan, &mut media, DecodeLimits::project_default(), span, &|| false).unwrap();
        assert_eq!(actual, expected);
    }
}
