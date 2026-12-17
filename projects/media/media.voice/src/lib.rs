//! Formant singing-voice synthesis — the vocal half of the synthesis pair.
//!
//! Voice synthesis is deliberately separate from [`media_synthesis`]'s
//! parameterized sound effects (contract 03 §3.1): a sung word is a syllable
//! sequence ([`spec::Syllable`]) with pitch, duration and onset classes, not
//! an eight-family noise design. This crate owns the minimal honest engine:
//! deterministic formant synthesis with explicit, real control (pitch,
//! duration, vowel quality, onset class, vibrato, breath) and no hidden
//! parameter names pretending to be speaker models or neural vocoders.
//!
//! Contracts owned here:
//! - vowel and onset names are kebab-case ([`Vowel::as_str`] /
//!   [`Vowel::parse`], [`Onset::as_str`] / [`Onset::parse`]) — the same
//!   authoritative resolution rule the sfx families use;
//! - the range contract lives in Rust ([`VoiceSpec::validate`]); bindings
//!   only map errors, never clamp;
//! - the breath random stream is `media.digital-signal-processing::Rng` with the spec seed
//!   (default 1), the single house audio randomness contract;
//! - same spec + seed reproduces byte-identical samples.
//!
//! File IO lives elsewhere: `media.render` composes this render with
//! `media.codec` behind its `voice-export` feature.
#![warn(missing_docs)]

pub mod backend;
pub mod bank;
pub mod bridge;
pub mod convert;
pub mod formant;
pub mod lf;
pub mod narration;
pub mod readaloud;
pub mod routing;
pub mod script;
pub mod spec;
pub mod timing;
pub mod tract;

pub use backend::{
    BackendCapability, CostModel, Execution, Timing, VoiceArtifact, VoiceFeature, VoiceRequest, check_request, request_fingerprint,
};
pub use bank::{STYLES, VoiceStyle, style, style_names};
pub use bridge::{BridgeCommand, PlacedWord, WordTiming, parse_word_srt, run_bridge};
pub use convert::{ConvertSpec, convert_take};
pub use formant::render;
pub use narration::{NarrationLimits, NarrationPlan, NarrationSegment, plan_narration};
pub use routing::{RouteCandidate, RoutePolicy, RouteReport, pick, route};
pub use script::{LongSynthesis, ScriptLimits, SynthChunk, mp3_duration_ms, replace_chunk, split_script, synthesize_long};
pub use spec::{Coda, Onset, Rest, Section, Syllable, Vibrato, VoiceSpec, Vowel};
pub use timing::{AlignedWord, Alignment, SyllableTiming, WordSpan};
