//! Sound-effect export: the authoritative synthesis-plus-codec composition.
//!
//! A voice is rendered by `media.synthesis`, quantized to PCM16 and written
//! by `media.codec`. The sample rate is an explicit input contract on every
//! entry — the OpenSFX core's fixed 44.1 kHz default lives in `media.types`
//! as a project default, and hosts pass it (or another rate) here. File IO
//! is gated behind the `sfx-export` feature, mirroring how the scene and
//! image-pipeline entries gate theirs.

use media_codec::write_wav;
use media_synthesis::{PRESETS, SfxSpec, render};
use media_types::Error;

/// Renders `spec` at `sample_rate` and writes it as a PCM16 stereo WAV.
pub fn write_sfx(spec: &SfxSpec, path: &str, sample_rate: u32) -> Result<(), Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("sfx export: sample rate must be positive"));
    }
    let samples = render(spec, sample_rate as f32)?;
    let pcm: Vec<i16> =
        samples.iter().flat_map(|frame| frame.iter().map(|sample| (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)).collect();
    write_wav(path, &pcm, sample_rate)
}

/// Renders every shipped preset into `directory`, one WAV per preset.
///
/// Returns the written paths in catalogue order.
pub fn write_sfx_catalogue(directory: &str, sample_rate: u32) -> Result<Vec<String>, Error> {
    std::fs::create_dir_all(directory).map_err(|e| Error::io(format!("{directory}: {e}")))?;
    let mut written = Vec::new();
    for entry in PRESETS {
        let path = format!("{directory}/{}.wav", entry.name);
        write_sfx(&entry.spec, &path, sample_rate)?;
        written.push(path);
    }
    Ok(written)
}

