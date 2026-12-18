//! Neutral word-alignment values shared by the voice production side and the
//! audio consumption side.
//!
//! These are pure measured data: an engine reports [`WordTiming`] boundaries,
//! and the picture clock projects them into [`PlacedWord`] ranges. Neither type
//! knows about synthesis backends, cloud services or devices, so timeline,
//! subtitle and mixing consumers can depend on this crate alone.

use crate::TimeBase;
use serde::{Deserialize, Serialize};

/// One resolved word or phrase boundary reported by the engine.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct WordTiming {
    /// Start in milliseconds from the beginning of the audio.
    pub start_ms: u64,
    /// End in milliseconds.
    pub end_ms: u64,
    /// Text the engine aligned.
    pub text: String,
}

impl WordTiming {
    /// Absolute frame range at `fps`, rounded to the nearest frame.
    #[must_use]
    pub fn frame_range(&self, fps: u32) -> [u32; 2] {
        self.frame_range_base(TimeBase::from_fps(fps.max(1)))
    }

    /// Absolute frame range on an exact rational time base, rounded to the
    /// nearest frame. Integer fps hints and rational rates must project through
    /// this one path so every entry lands the same word on the same frame.
    #[must_use]
    pub fn frame_range_base(&self, base: TimeBase) -> [u32; 2] {
        let num = u128::from(base.numerator());
        let den = u128::from(base.denominator()) * 1000;
        let start = (u128::from(self.start_ms) * num * 2 + den) / (den * 2);
        let end = (u128::from(self.end_ms) * num * 2 + den) / (den * 2);
        [start as u32, end.max(start + 1) as u32]
    }
}

/// One measured word placed on the project frame clock.
///
/// `range` is the authoritative half-open absolute frame interval after any
/// arrangement (such as inserted pauses). Cues, karaoke highlights and picture
/// timing consume this placed record instead of projecting milliseconds again.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PlacedWord {
    /// Measured word text, unchanged by arrangement.
    pub text: String,
    /// Absolute half-open project frame range `[start, end)`.
    pub range: [u32; 2],
}
