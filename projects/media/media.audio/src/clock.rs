//! Absolute musical timing. Audio onsets and picture accents are independent
//! projections, so changing the frame rate never requantizes a performance.

use media_types::{Error, TimeBase};

/// A constant-tempo segment starting at an absolute quarter-note position.
#[derive(Clone, Copy, Debug, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct Tempo {
    /// First quarter-note position, beginning at zero.
    pub beat: f64,
    /// Quarter notes per minute.
    pub bpm: f64,
}

/// A score accent and the performance timing relative to it.
#[derive(Clone, Copy, Debug, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct Accent {
    /// Absolute quarter-note position.
    pub beat: f64,
    /// Signed time adjustment for the musician, in milliseconds.
    #[serde(default)]
    pub offset_ms: f64,
    /// Time from sample onset to the perceptual attack, in milliseconds.
    #[serde(default)]
    pub attack_ms: f64,
}

/// An absolute picture contact and the corresponding audio onset.
#[derive(Clone, Copy, Debug, data_model::ToData)]
#[serde(rename_all = "camelCase")]
pub struct Timing {
    /// Unquantized score time in film seconds.
    pub contact: f64,
    /// Onset in film seconds, including any pre-roll.
    pub onset: f64,
    /// Nearest picture frame to the score accent.
    pub frame: i64,
    /// Nearest audio sample to the performed onset.
    pub sample: i64,
}

/// Convert absolute seconds to a signed sample offset. Negative starts
/// preserve the part of a note that rings across the beginning of a film.
pub fn sample_at(seconds: f64, rate: u32) -> Result<i64, Error> {
    let sample = (seconds * f64::from(rate)).round();
    if rate == 0 || !sample.is_finite() || sample.abs() > 9_007_199_254_740_991.0 {
        return Err(Error::invalid_input("invalid sample time or rate"));
    }
    Ok(sample as i64)
}

/// Map a batch in arbitrary order, integrating once per tempo change.
/// Phase is the time of beat zero relative to the start of the film.
pub fn project_accents(tempo: &[Tempo], phase: f64, accents: &[Accent], base: TimeBase, rate: u32) -> Result<Vec<Timing>, Error> {
    if !phase.is_finite() || base.numerator() == 0 || rate == 0 || tempo.first().is_none_or(|t| t.beat != 0.0) {
        return Err(Error::invalid_input("a score needs a valid clock and a tempo at beat zero"));
    }
    let mut times = Vec::with_capacity(tempo.len());
    let mut time = phase;
    for (i, point) in tempo.iter().enumerate() {
        if !point.beat.is_finite() || !point.bpm.is_finite() || point.bpm <= 0.0 {
            return Err(Error::invalid_input("invalid tempo point"));
        }
        if i > 0 {
            let prev = tempo[i - 1];
            if point.beat <= prev.beat {
                return Err(Error::invalid_input("tempo points must be strictly increasing"));
            }
            time += (point.beat - prev.beat) * 60.0 / prev.bpm;
        }
        if !time.is_finite() {
            return Err(Error::invalid_input("tempo map exceeds the clock range"));
        }
        times.push(time);
    }
    accents
        .iter()
        .map(|a| {
            if !a.beat.is_finite() || !a.offset_ms.is_finite() || !a.attack_ms.is_finite() || a.attack_ms < 0.0 {
                return Err(Error::invalid_input("invalid accent or attack time"));
            }
            let i = tempo.partition_point(|point| point.beat <= a.beat).saturating_sub(1);
            let contact = times[i] + (a.beat - tempo[i].beat) * 60.0 / tempo[i].bpm;
            let onset = contact + (a.offset_ms - a.attack_ms) / 1000.0;
            let frame = (contact * base.fps()).round();
            if !frame.is_finite() || frame.abs() > 9_007_199_254_740_991.0 {
                return Err(Error::invalid_input("invalid picture time"));
            }
            Ok(Timing { contact, onset, frame: frame as i64, sample: sample_at(onset, rate)? })
        })
        .collect()
}
