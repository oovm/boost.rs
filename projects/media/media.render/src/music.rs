//! Instrument and groove export: the authoritative synthesis-plus-codec
//! composition for the playable instruments and drum patterns.
//!
//! One hit is rendered by `media.synthesis::render_instrument` and one groove
//! by `render_pattern`; both are quantized to PCM16 and written by
//! `media.codec`. The sample rate is an explicit input contract on every entry
//! — nothing is resampled behind the caller's back. File IO is gated behind
//! the `sfx-export` feature, the same gate the sound-effect export uses.

use media_codec::write_wav;
use media_synthesis::{DrumPattern, INSTRUMENT_PRESETS, InstrumentSpec, pattern_presets, render_pattern};
use media_types::Error;

fn to_pcm(samples: &[[f32; 2]]) -> Vec<i16> {
    samples.iter().flat_map(|frame| frame.iter().map(|sample| (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)).collect()
}

/// Renders one instrument hit at `sample_rate` and writes it as PCM16 stereo WAV.
///
/// # Errors
/// An invalid spec or rate is `invalid_input`; write failures keep `io`.
pub fn write_instrument(spec: &InstrumentSpec, path: &str, sample_rate: u32) -> Result<(), Error> {
    write_stroke(spec, &[], path, sample_rate)
}

/// Export one continuous stroke with the same articulation as a film track.
///
/// # Errors
/// Reject invalid targets, instruments or rates and propagate write failures.
pub fn write_stroke(spec: &InstrumentSpec, expression: &[media_synthesis::ExpressionPoint], path: &str, sample_rate: u32) -> Result<(), Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("instrument export: sample rate must be positive"));
    }
    let samples = media_synthesis::render_stroke(spec, expression, sample_rate as f32)?;
    write_wav(path, &to_pcm(&samples), sample_rate)
}

/// Renders every shipped instrument preset into `directory`, one WAV per preset.
///
/// # Errors
/// Invalid rate or write failures are explicit; returns the written paths in
/// catalogue order.
pub fn write_instrument_catalogue(directory: &str, sample_rate: u32) -> Result<Vec<String>, Error> {
    std::fs::create_dir_all(directory).map_err(|e| Error::io(format!("{directory}: {e}")))?;
    let mut written = Vec::new();
    for entry in INSTRUMENT_PRESETS {
        let path = format!("{directory}/{}.wav", entry.name);
        write_instrument(&entry.spec, &path, sample_rate)?;
        written.push(path);
    }
    Ok(written)
}

/// Renders one drum groove at `sample_rate` and writes it as PCM16 stereo WAV.
///
/// # Errors
/// An invalid pattern or rate is `invalid_input`; write failures keep `io`.
pub fn write_pattern(pattern: &DrumPattern, path: &str, sample_rate: u32) -> Result<(), Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("pattern export: sample rate must be positive"));
    }
    let samples = render_pattern(pattern, sample_rate as f32)?;
    write_wav(path, &to_pcm(&samples), sample_rate)
}

/// Renders every shipped groove preset into `directory`, one WAV per preset.
///
/// # Errors
/// Invalid rate or write failures are explicit; returns the written paths in
/// catalogue order.
pub fn write_pattern_catalogue(directory: &str, sample_rate: u32) -> Result<Vec<String>, Error> {
    std::fs::create_dir_all(directory).map_err(|e| Error::io(format!("{directory}: {e}")))?;
    let mut written = Vec::new();
    for entry in pattern_presets() {
        let path = format!("{directory}/{}.wav", entry.name);
        write_pattern(&entry.pattern, &path, sample_rate)?;
        written.push(path);
    }
    Ok(written)
}

