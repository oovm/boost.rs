//! Sound-effect export: the authoritative synthesis-plus-codec composition.
//!
//! A voice is rendered by `media.synthesis`, quantized to PCM16 and written
//! by `media.codec`. The sample rate is an explicit input contract on every
//! entry — the OpenSFX core's fixed 44.1 kHz default lives in `media.types`
//! as a project default, and hosts pass it (or another rate) here. File IO
//! is gated behind the `sfx-export` feature, mirroring how the scene and
//! image-pipeline entries gate theirs.

use media_audio::ConsoleMixSpec;
use crate::write_wav_file as write_wav;
use media_synthesis::{MasterReport, PRESETS, SfxMix, SfxSpec, render};
use media_types::Error;

/// Renders `spec` at `sample_rate` and writes it as a PCM16 stereo WAV.
pub fn write_sfx(spec: &SfxSpec, path: &str, sample_rate: u32) -> Result<(), Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("sfx export: sample rate must be positive"));
    }
    let samples = render(spec, sample_rate as f32)?;
    write_pcm(&samples, path, sample_rate)
}

/// Renders a layered mix at `sample_rate` and writes the sum as one PCM16
/// stereo WAV.
///
/// Returns the mastering report when the declaration asks for one, so a caller
/// can record what the delivery actually measured instead of what it requested.
pub fn write_sfx_mix(mix: &SfxMix, path: &str, sample_rate: u32) -> Result<Option<MasterReport>, Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("sfx export: sample rate must be positive"));
    }
    let (samples, report) = mix.render_with_report(sample_rate as f32)?;
    write_pcm(&samples, path, sample_rate)?;
    Ok(report)
}

/// The single quantisation path every sound-effect export shares.
fn write_pcm(samples: &[[f32; 2]], path: &str, sample_rate: u32) -> Result<(), Error> {
    let pcm: Vec<i16> =
        samples.iter().flat_map(|frame| frame.iter().map(|sample| (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)).collect();
    write_wav(path, &pcm, sample_rate)
}

/// 写出一条调音台混音之后的事实。
#[derive(Clone, Copy, Debug)]
pub struct ConsoleMixReport {
    /// 写出的立体声采样帧数。
    pub frames: usize,
    /// 声明了母带时，交付实测到的响度与真峰值。
    pub master: Option<MasterReport>,
}

/// 把一份多轨混音声明过一遍调音台，写成一条 PCM16 立体声 WAV。
///
/// 轨道、总线、均衡与侧链全部由 `media.audio` 的调音台实现，这里只共享同一
/// 条量化路径；任何一条分轨读不出来都整体失败，不会留下一条静音轨。声明了
/// 母带时返回的是一份实测报告，而不是声明的副本。
pub fn write_console_mix(spec: &ConsoleMixSpec, path: &str) -> Result<ConsoleMixReport, Error> {
    let (samples, master) = spec.render_with_report()?;
    let pcm: Vec<i16> = samples.iter().map(|sample| (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).collect();
    write_wav(path, &pcm, spec.resolved_rate())?;
    Ok(ConsoleMixReport { frames: samples.len() / 2, master })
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
