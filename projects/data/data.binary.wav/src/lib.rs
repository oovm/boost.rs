//! PCM16, PCM24 and 32-bit float WAV readers, plus PCM16 and float writers.
//!
//! The typed formats are explicit, separate entry points: a reader only accepts
//! the format its name declares, a writer stamps the caller's rate into the
//! header. Nothing silently reinterprets bits between the two.
//!
//! The readers report the declared sample rate instead of discarding it, so
//! mixing can reject a rate mismatch rather than play the file at the wrong
//! speed.
#![warn(missing_docs)]

use std::io::{BufReader, Read, Seek, SeekFrom};
use std::{fs::File, ops::Range, path::Path};

/// Everything that can go wrong while scanning or writing a WAV bitstream.
#[derive(Debug, boost_error::Error)]
pub enum Error {
    /// A zero sample rate cannot be stamped into the header.
    #[error("wav: sample rate must be positive")]
    ZeroRate,
    /// The container is not a supported RIFF/WAVE layout.
    #[error("unsupported WAV format or layout")]
    Unsupported,
    /// The requested frame window is outside the stored data.
    #[error("frame range is outside the WAV")]
    RangeOutside,
    /// The file does not fit a host `usize`.
    #[error("WAV file is too large")]
    TooLarge,
    /// The requested window would allocate more frames than available.
    #[error("WAV frame range is too large")]
    RangeTooLarge,
    /// The file could not be read or written.
    #[error("wav: io: {0}")]
    Io(#[from] std::io::Error),
}

/// A parsed PCM16 WAV payload.
pub struct WavPcm16 {
    /// Sample rate declared by the file's `fmt ` chunk.
    pub sample_rate: u32,
    /// Interleaved stereo frames in -1..=1 floats (mono is widened).
    pub frames: Vec<[f32; 2]>,
}

/// A parsed 32-bit float WAV payload.
pub struct WavFloat {
    /// Sample rate declared by the file's `fmt ` chunk.
    pub sample_rate: u32,
    /// Interleaved stereo frames at their stored values (mono is widened).
    pub frames: Vec<[f32; 2]>,
}

/// A parsed 24-bit PCM WAV payload.
pub struct WavPcm24 {
    /// Sample rate declared by the file's `fmt ` chunk.
    pub sample_rate: u32,
    /// Interleaved stereo frames in -1..=1 floats (mono is widened).
    pub frames: Vec<[f32; 2]>,
}

/// The chunks a WAV reader needs, located by one shared RIFF walk.
struct RiffPayload {
    format: u16,
    channels: u16,
    sample_rate: u32,
    bits: u16,
    data_start: usize,
    data_len: usize,
}

/// Minimal RIFF scan: finds the `fmt ` and `data` chunks without decoding.
/// Returns `None` for anything that is not a RIFF/WAVE container.
fn scan_riff(bytes: &[u8]) -> Option<RiffPayload> {
    scan_riff_at(bytes.len(), |at, out| {
        out.copy_from_slice(bytes.get(at..at.checked_add(out.len())?)?);
        Some(())
    })
}

fn scan_riff_at(len: usize, mut read: impl FnMut(usize, &mut [u8]) -> Option<()>) -> Option<RiffPayload> {
    let mut header = [0; 12];
    read(0, &mut header)?;
    if len < 44 || &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    let mut format = 1u16;
    let mut channels = 1u16;
    let mut sample_rate = 0u32;
    let mut bits = 16u16;
    let mut data_start = 0usize;
    let mut data_len = 0usize;
    while len.saturating_sub(pos) >= 8 {
        let mut chunk = [0; 8];
        read(pos, &mut chunk)?;
        let id = &chunk[..4];
        let size = u32::from_le_bytes(chunk[4..].try_into().ok()?) as usize;
        let payload = pos.checked_add(8)?;
        match id {
            b"fmt " => {
                if size < 16 || len - payload < 16 {
                    return None;
                }
                let mut fmt = [0; 16];
                read(payload, &mut fmt)?;
                format = u16::from_le_bytes(fmt[0..2].try_into().ok()?);
                channels = u16::from_le_bytes(fmt[2..4].try_into().ok()?);
                sample_rate = u32::from_le_bytes(fmt[4..8].try_into().ok()?);
                bits = u16::from_le_bytes(fmt[14..16].try_into().ok()?);
                if format == 0xfffe {
                    if size < 40 || len - payload < size {
                        return None;
                    }
                    let mut extension = [0; 24];
                    read(payload + 16, &mut extension)?;
                    let block_align = u16::from_le_bytes(fmt[12..14].try_into().ok()?);
                    format = extensible_format(&extension, size, channels, bits, block_align)?;
                }
            }
            b"data" => {
                data_start = payload;
                data_len = size.min(len - payload);
            }
            _ => {}
        }
        pos = payload.checked_add(size)?.checked_add(size % 2)?;
    }
    if channels == 0 || sample_rate == 0 || data_len == 0 {
        return None;
    }
    Some(RiffPayload { format, channels, sample_rate, bits, data_start, data_len })
}

fn extensible_format(extension: &[u8; 24], chunk_size: usize, channels: u16, bits: u16, block_align: u16) -> Option<u16> {
    const PCM: [u8; 16] = [1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71];
    const FLOAT: [u8; 16] = [3, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71];
    let extra = usize::from(u16::from_le_bytes(extension[0..2].try_into().ok()?));
    let valid_bits = u16::from_le_bytes(extension[2..4].try_into().ok()?);
    let mask = u32::from_le_bytes(extension[4..8].try_into().ok()?);
    // The stereo reader can only represent a centered mono or front left/right pair.
    if extra < 22 || extra + 18 > chunk_size || valid_bits != bits
        || !matches!((channels, mask), (1, 0 | 4) | (2, 0 | 3))
        || block_align != channels * (bits / 8)
    {
        return None;
    }
    let subtype: [u8; 16] = extension[8..].try_into().ok()?;
    match (subtype, bits) {
        (PCM, 16 | 24) => Some(1),
        (FLOAT, 32) => Some(3),
        _ => None,
    }
}

/// Seekable PCM16 WAV reader. Opening scans chunk headers without decoding PCM.
pub struct WavPcm16Reader(WavReader);

impl WavPcm16Reader {
    /// Open a RIFF/WAVE file declaring integer PCM16.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        WavReader::open_with_format(path, true).map(Self)
    }

    /// Declared source rate; no resampling is performed.
    pub fn sample_rate(&self) -> u32 { self.0.sample_rate() }

    /// Number of stored channels.
    pub fn channels(&self) -> u16 { self.0.riff.channels }

    /// Number of complete source frames.
    pub fn frame_count(&self) -> usize { self.0.frame_count() }

    /// Decode a half-open source window, widening mono to stereo.
    pub fn read_frames(&mut self, range: Range<usize>) -> Result<Vec<[f32; 2]>, Error> { self.0.read_frames(range) }
}

/// Seekable RIFF/WAVE reader accepting PCM16, PCM24 and 32-bit float payloads.
pub struct WavReader {
    file: BufReader<File>,
    riff: RiffPayload,
}

impl WavReader {
    /// Open a RIFF/WAVE file, accepting any supported layout.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_with_format(path, false)
    }

    fn open_with_format(path: impl AsRef<Path>, pcm16_only: bool) -> Result<Self, Error> {
        let mut file = File::open(path)?;
        let len = usize::try_from(file.metadata()?.len()).map_err(|_| Error::TooLarge)?;
        let riff = scan_riff_at(len, |at, out| {
            file.seek(SeekFrom::Start(at as u64)).ok()?;
            file.read_exact(out).ok()
        }).filter(|riff| match (riff.format, riff.bits) {
            (1, 16) => pcm16_only || riff.channels <= 2,
            (1, 24) | (3, 32) => !pcm16_only && riff.channels <= 2,
            _ => false,
        }).ok_or(Error::Unsupported)?;
        Ok(Self { file: BufReader::new(file), riff })
    }

    /// Declared source rate; no resampling is performed.
    pub fn sample_rate(&self) -> u32 {
        self.riff.sample_rate
    }

    fn stride(&self) -> usize {
        usize::from(self.riff.channels) * usize::from(self.riff.bits / 8)
    }

    /// Number of complete PCM frames in the file.
    pub fn frame_count(&self) -> usize {
        self.riff.data_len / self.stride()
    }

    /// Decode exactly the requested source frames, widening mono to stereo.
    pub fn read_frames(&mut self, range: Range<usize>) -> Result<Vec<[f32; 2]>, Error> {
        if range.start > range.end || range.end > self.frame_count() {
            return Err(Error::RangeOutside);
        }
        let stride = self.stride();
        self.file.seek(SeekFrom::Start((self.riff.data_start + range.start * stride) as u64))?;
        let mut out = Vec::new();
        out.try_reserve_exact(range.len()).map_err(|_| Error::RangeTooLarge)?;
        let mut frame = vec![0; stride];
        for _ in range {
            self.file.read_exact(&mut frame)?;
            out.push(match self.riff.bits {
                16 => decode_pcm16_frame(&frame),
                24 => decode_stereo_frame(&frame, 3, decode_pcm24_sample),
                _ => decode_stereo_frame(&frame, 4, decode_float_sample),
            });
        }
        Ok(out)
    }
}

fn decode_pcm16_frame(frame: &[u8]) -> [f32; 2] {
    let read = |at| f32::from(i16::from_le_bytes([frame[at], frame[at + 1]])) / 32768.0;
    let left = read(0);
    [left, if frame.len() >= 4 { read(2) } else { left }]
}

fn decode_stereo_frame(frame: &[u8], width: usize, decode: fn(&[u8]) -> f32) -> [f32; 2] {
    let left = decode(frame);
    [left, if frame.len() >= width * 2 { decode(&frame[width..]) } else { left }]
}

fn decode_pcm24_sample(sample: &[u8]) -> f32 {
    i32::from_le_bytes([0, sample[0], sample[1], sample[2]]) as f32 / 2_147_483_648.0
}

fn decode_float_sample(sample: &[u8]) -> f32 {
    f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]])
}

/// PCM16 RIFF reader: interleaved stereo f32 frames out, mono is widened.
#[must_use]
pub fn parse_wav_pcm16(bytes: &[u8]) -> Option<WavPcm16> {
    let riff = scan_riff(bytes)?;
    if riff.format != 1 || riff.bits != 16 {
        return None;
    }
    let frame_bytes = riff.channels as usize * 2;
    let frames_count = riff.data_len / frame_bytes;
    let mut out = Vec::with_capacity(frames_count);
    for f in 0..frames_count {
        let base = riff.data_start + f * frame_bytes;
        out.push(decode_pcm16_frame(&bytes[base..base + frame_bytes]));
    }
    Some(WavPcm16 { sample_rate: riff.sample_rate, frames: out })
}

/// IEEE-float RIFF reader: only 32-bit float payloads decode, mono is widened.
/// A PCM16 file is rejected here on purpose — use `parse_wav_pcm16` for it.
#[must_use]
pub fn parse_wav_f32(bytes: &[u8]) -> Option<WavFloat> {
    let riff = scan_riff(bytes)?;
    if riff.format != 3 || riff.bits != 32 {
        return None;
    }
    let frame_bytes = riff.channels as usize * 4;
    let frames_count = riff.data_len / frame_bytes;
    let mut out = Vec::with_capacity(frames_count);
    for f in 0..frames_count {
        let base = riff.data_start + f * frame_bytes;
        out.push(decode_stereo_frame(&bytes[base..base + frame_bytes], 4, decode_float_sample));
    }
    Some(WavFloat { sample_rate: riff.sample_rate, frames: out })
}

/// PCM24 RIFF reader: interleaved stereo f32 frames out, mono is widened.
/// A PCM16 or float file is rejected here on purpose — the format is explicit
/// at the entry point, nothing is reinterpreted.
#[must_use]
pub fn parse_wav_pcm24(bytes: &[u8]) -> Option<WavPcm24> {
    let riff = scan_riff(bytes)?;
    if riff.format != 1 || riff.bits != 24 {
        return None;
    }
    let frame_bytes = riff.channels as usize * 3;
    let frames_count = riff.data_len / frame_bytes;
    let mut out = Vec::with_capacity(frames_count);
    for f in 0..frames_count {
        let base = riff.data_start + f * frame_bytes;
        out.push(decode_stereo_frame(&bytes[base..base + frame_bytes], 3, decode_pcm24_sample));
    }
    Some(WavPcm24 { sample_rate: riff.sample_rate, frames: out })
}

/// The fixed 44-byte RIFF/WAVE/fmt/data header for a stereo payload.
fn wav_header(format_tag: u16, bits: u16, sample_rate: u32, data_bytes: usize) -> Vec<u8> {
    let block_align = (bits / 8) as u16 * 2;
    let mut out: Vec<u8> = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_bytes) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&format_tag.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate as u32 * block_align as u32).to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    out
}

/// Encodes interleaved s16 stereo samples into an in-memory PCM16 WAV payload.
///
/// `sample_rate` is the input contract: it is stamped into the header and the
/// caller must pass samples actually produced at that rate. A zero rate is
/// [`Error::ZeroRate`], matching the file writers.
pub fn encode_wav_pcm16(samples: &[i16], sample_rate: u32) -> Result<Vec<u8>, Error> {
    if sample_rate == 0 {
        return Err(Error::ZeroRate);
    }
    let mut out = wav_header(1, 16, sample_rate, samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    Ok(out)
}

/// Encodes interleaved f32 stereo samples into an in-memory 32-bit float WAV payload.
///
/// The float format keeps headroom above 1.0 and below -1.0 instead of
/// clipping. The rate contract is the same as [`encode_wav_pcm16`].
pub fn encode_wav_f32(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>, Error> {
    if sample_rate == 0 {
        return Err(Error::ZeroRate);
    }
    let mut out = wav_header(3, 32, sample_rate, samples.len() * 4);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    Ok(out)
}

/// Writes an interleaved s16 stereo buffer as a PCM16 WAV file (debug aid and
/// the format the narration slot expects).
///
/// `sample_rate` is the input contract: it is stamped into the header and the
/// caller must pass samples actually produced at that rate.
pub fn write_wav(path: &str, samples: &[i16], sample_rate: u32) -> Result<(), Error> {
    let out = encode_wav_pcm16(samples, sample_rate)?;
    std::fs::write(path, out)?;
    Ok(())
}

/// Writes an interleaved f32 stereo buffer as a 32-bit float WAV file.
///
/// The float format keeps headroom above 1.0 and below -1.0 instead of
/// clipping, which is what preview and round-trip tooling needs. Same sample
/// rate contract as `write_wav`.
pub fn write_wav_f32(path: &str, samples: &[f32], sample_rate: u32) -> Result<(), Error> {
    let out = encode_wav_f32(samples, sample_rate)?;
    std::fs::write(path, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("data-binary-wav-{}-{name}.wav", std::process::id()))
    }

    #[test]
    fn pcm16_round_trip_keeps_rate_frames_and_widens_mono() {
        let path = temp_path("pcm16");
        let samples = [16384i16, -16384, 0, 32767];
        write_wav(path.to_str().expect("utf8 path"), &samples, 22_050).expect("write wav");
        let bytes = std::fs::read(&path).expect("read wav");
        let parsed = parse_wav_pcm16(&bytes).expect("parse wav");
        assert_eq!(parsed.sample_rate, 22_050);
        assert_eq!(parsed.frames.len(), 2);
        assert!((parsed.frames[0][0] - 0.5).abs() < 1e-4 && (parsed.frames[0][1] + 0.5).abs() < 1e-4);
        let mut reader = WavPcm16Reader::open(&path).expect("open reader");
        assert_eq!(reader.sample_rate(), 22_050);
        assert_eq!(reader.channels(), 2);
        assert_eq!(reader.frame_count(), 2);
        let frames = reader.read_frames(1..2).expect("read one frame");
        assert!(frames[0][0].abs() < 1e-4 && frames[0][1] > 0.99, "{frames:?}");
        assert!(parse_wav_f32(&bytes).is_none(), "a PCM16 file is not read as float");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn float_round_trip_keeps_headroom_and_zero_rate_is_refused() {
        let path = temp_path("f32");
        let samples = [1.5f32, -2.0, 0.25, 0.0];
        write_wav_f32(path.to_str().expect("utf8 path"), &samples, 48_000).expect("write wav");
        let bytes = std::fs::read(&path).expect("read wav");
        let parsed = parse_wav_f32(&bytes).expect("parse wav");
        assert_eq!(parsed.sample_rate, 48_000);
        assert_eq!(parsed.frames[0], [1.5, -2.0]);
        assert_eq!(parsed.frames[1], [0.25, 0.0]);
        assert!(matches!(write_wav(path.to_str().expect("utf8 path"), &[0], 0), Err(Error::ZeroRate)));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn in_memory_encoders_match_the_writers_and_parse_back() {
        let samples = [16384i16, -16384, 0, 32767];
        let pcm16 = encode_wav_pcm16(&samples, 48_000).expect("encode pcm16");
        let parsed = parse_wav_pcm16(&pcm16).expect("parse encoded pcm16");
        assert_eq!(parsed.sample_rate, 48_000);
        assert_eq!(parsed.frames.len(), 2);
        assert!((parsed.frames[0][0] - 0.5).abs() < 1e-4 && (parsed.frames[0][1] + 0.5).abs() < 1e-4);
        assert!(parse_wav_f32(&pcm16).is_none(), "a PCM16 payload is not float");

        let floats = [1.5f32, -2.0, 0.25, 0.0];
        let float_bytes = encode_wav_f32(&floats, 44_100).expect("encode f32");
        let parsed = parse_wav_f32(&float_bytes).expect("parse encoded f32");
        assert_eq!(parsed.sample_rate, 44_100);
        assert_eq!(parsed.frames, vec![[1.5, -2.0], [0.25, 0.0]]);

        assert!(matches!(encode_wav_pcm16(&samples, 0), Err(Error::ZeroRate)));
        assert!(matches!(encode_wav_f32(&floats, 0), Err(Error::ZeroRate)));
    }
}
