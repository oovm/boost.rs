//! Voice export: the authoritative singing-voice-plus-codec composition.
//!
//! A song is rendered by `media.voice`, quantized to PCM16 and written by
//! `media.codec`. The sample rate is an explicit input contract; file IO is
//! gated behind the `voice-export` feature, mirroring `sfx-export`.

use crate::write_wav_file as write_wav;
use media_types::Error;
use media_voice::VoiceSpec;

/// Renders `spec` into interleaved stereo float frames without writing a file.
///
/// This is the single synthesis entry for exports and for hosts that need the
/// samples themselves (level metering, DSP checks); [`write_voice`] reuses it,
/// so no caller renders the same song twice.
///
/// # Errors
/// An invalid spec or a zero rate is `invalid_input`.
pub fn voice_samples(spec: &VoiceSpec, sample_rate: u32) -> Result<Vec<[f32; 2]>, Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("voice export: sample rate must be positive"));
    }
    media_voice::render(spec, sample_rate as f32)
}

/// Writes already-rendered frames as a PCM16 stereo WAV.
///
/// # Errors
/// A zero rate is `invalid_input`; write failures keep `io`.
pub fn write_voice_frames(frames: &[[f32; 2]], path: &str, sample_rate: u32) -> Result<(), Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("voice export: sample rate must be positive"));
    }
    let pcm: Vec<i16> = frames.iter().flat_map(|frame| frame.iter().map(|sample| (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)).collect();
    write_wav(path, &pcm, sample_rate)
}

/// Renders `spec` at `sample_rate` and writes it as a PCM16 stereo WAV.
///
/// # Errors
/// An invalid spec or rate is `invalid_input`; write failures keep `io`.
pub fn write_voice(spec: &VoiceSpec, path: &str, sample_rate: u32) -> Result<(), Error> {
    let samples = voice_samples(spec, sample_rate)?;
    write_voice_frames(&samples, path, sample_rate)
}
