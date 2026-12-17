//! Instrument and groove export: the authoritative synthesis-plus-codec
//! composition for the playable instruments and drum patterns.
//!
//! One hit is rendered by `media.synthesis::render_instrument` and one groove
//! by `render_pattern`; both are quantized to PCM16 and written by
//! `media.codec`. The sample rate is an explicit input contract on every entry
//! — nothing is resampled behind the caller's back. File IO is gated behind
//! the `sfx-export` feature, the same gate the sound-effect export uses.

use crate::write_wav_file as write_wav;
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

/// 渲染一整条乐句（跨音符连奏/换弓）并写出 PCM16 立体声 WAV。
///
/// 乐句合同本身住在 `media.synthesis::render_phrase`：首音符必须重触发、
/// 不支持延音的乐器拒绝连奏类 articulation，这里只组合合成与编码。
///
/// # Errors
/// 非法乐句、非法采样率是 `invalid_input`；写文件失败保持 `io`。
pub fn write_phrase(
    instrument: media_synthesis::Instrument,
    seed: u32,
    notes: &[media_synthesis::PhraseNote],
    path: &str,
    sample_rate: u32,
) -> Result<(), Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("phrase export: sample rate must be positive"));
    }
    let samples = media_synthesis::render_phrase(instrument, seed, sample_rate as f32, notes)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use data_binary_wav::WavPcm16Reader;
    use media_synthesis::{Articulation, Instrument, PhraseNote};

    /// 乐句导出必须真实成立：读回采样率与帧数和合同逐一对得上。
    #[test]
    fn a_phrase_export_decodes_at_the_declared_rate() {
        let notes = [
            PhraseNote { at: 0.0, duration: 0.2, note: 60, velocity: 0.9, articulation: Articulation::Retrigger, glide: 0.0 },
            PhraseNote { at: 0.2, duration: 0.2, note: 62, velocity: 0.8, articulation: Articulation::Legato, glide: 0.05 },
            PhraseNote { at: 0.4, duration: 0.3, note: 64, velocity: 0.7, articulation: Articulation::Legato, glide: 0.05 },
        ];
        let path = std::env::temp_dir().join(format!("media-render-phrase-{}.wav", std::process::id()));
        let path_str = path.to_str().expect("utf8 temp path");
        write_phrase(Instrument::Strings, 7, &notes, path_str, 48_000).expect("write phrase");
        let reader = WavPcm16Reader::open(&path).expect("decode phrase");
        assert_eq!(reader.sample_rate(), 48_000);
        let expected = media_synthesis::phrase_frame_count(48_000.0, &notes).expect("frame count");
        assert_eq!(reader.frame_count(), expected);
        std::fs::remove_file(&path).ok();
    }

    /// 不支持延音的乐器必须显式拒绝连奏，而不是静默退化成重触发。
    #[test]
    fn a_percussive_phrase_rejects_legato_before_writing() {
        let notes = [
            PhraseNote { at: 0.0, duration: 0.2, note: 36, velocity: 0.9, articulation: Articulation::Retrigger, glide: 0.0 },
            PhraseNote { at: 0.2, duration: 0.2, note: 38, velocity: 0.9, articulation: Articulation::Legato, glide: 0.0 },
        ];
        let err = write_phrase(Instrument::Kick, 1, &notes, "unused.wav", 48_000).expect_err("kick cannot sustain across notes");
        assert!(err.to_string().contains("sustain"), "explicit refusal expected, got: {err}");
    }
}
