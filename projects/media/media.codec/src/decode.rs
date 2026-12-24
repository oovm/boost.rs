//! Media import: still images, video frames and audio files decoded through
//! the codecs the host already provides.
//!
//! Images go through WIC on Windows and ImageIO on macOS; video and audio go
//! through a Media Foundation source reader on Windows, AVFoundation on macOS,
//! and the system GStreamer runtime on Linux. Every decoder produces
//! the renderer's own RGBA8 / f32 representations, so nothing downstream knows
//! what produced the pixels. Decoded results are cached per path and video
//! keeps its decoder position, so playing a clip forward decodes each sample
//! exactly once. A host without a wired path fails with
//! [`Error::unsupported`](media_types::Error::unsupported) and says so in
//! [`Capabilities`](crate::Capabilities) before the first frame.

use std::{borrow::Cow, collections::HashMap, ops::Range, rc::Rc};

use media_digital_signal_processing::resample::StereoResampler;
use media_image::Bitmap;
use media_types::Error;

use data_binary_wav::WavReader;

fn wav_error(error: data_binary_wav::Error) -> Error {
    Error::invalid_input(error.to_string())
}

#[cfg(windows)]
mod pcm_spool;

/// Upper bounds one decode call may allocate.
///
/// The project layer passes these explicitly; `unbounded` matches the
/// historical behaviour where the decoder trusts the container's own size.
/// The cache assumes one set of limits per render (the values a render passes
/// never change mid-run).
#[derive(Clone, Copy, Debug)]
pub struct DecodeLimits {
    /// Maximum decoded pixel count (width × height) for image and video frames.
    pub max_pixels: usize,
    /// Maximum decoded audio sample frames.
    pub max_audio_frames: usize,
}

impl DecodeLimits {
    /// No cap: the container's declared size is trusted, as before limits existed.
    #[must_use]
    pub const fn unbounded() -> Self {
        Self { max_pixels: usize::MAX, max_audio_frames: usize::MAX }
    }

    /// The project-layer budget: bounded, but generous enough for real films.
    ///
    /// One decoded frame may hold `8192 × 8192` pixels and one audio track up to
    /// 20 minutes at 44.1 kHz. These are explicit caps, not container trust:
    /// anything larger fails with the codec's decode-limit error instead of
    /// exhausting memory mid-render.
    #[must_use]
    pub const fn project_default() -> Self {
        Self { max_pixels: 8192 * 8192, max_audio_frames: 44_100 * 60 * 20 }
    }
}

/// How the video track's own time range was obtained.
///
/// The delivery gate judges the encoded file from the video track itself; the
/// audio track is a separate measurement and must not set the visual span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrajectoryBasis {
    /// Container/index metadata: the presentation descriptor or sample table.
    ContainerIndex,
    /// A sequential decode pass walked every video sample to read PTS and sample
    /// durations.
    SequentialDecode,
    /// Neither the index nor a reliable sequential read gave a range; the
    /// duration stays unknown instead of being clamped to the last frame.
    Unknown,
}

/// Facts the video track reports about its own time range, independent of audio.
///
/// `span_seconds` is the last sample's PTS plus its own duration, read back from
/// the video track. It is never inferred from an audio track, and a missing index
/// leaves the optional fields `None` rather than clamping the last frame.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoTrajectory {
    /// Number of decoded video samples, when the walk counted them.
    pub frame_count: Option<u64>,
    /// Declared frame rate as rational numerator/denominator, when known.
    pub frame_rate: Option<(u32, u32)>,
    /// PTS of the first video sample, in seconds, when known.
    pub first_pts: Option<f64>,
    /// PTS of the last video sample, in seconds, when known.
    pub last_pts: Option<f64>,
    /// Duration of the last video sample, in seconds, when known.
    pub last_duration: Option<f64>,
    /// Measured visual span: last PTS plus last sample duration, when derivable.
    pub span_seconds: Option<f64>,
    /// How this trajectory was obtained.
    pub basis: TrajectoryBasis,
}

impl VideoTrajectory {
    /// A trajectory with no reliable range; the host reports "unknown".
    pub fn unknown() -> Self {
        Self { frame_count: None, frame_rate: None, first_pts: None, last_pts: None, last_duration: None, span_seconds: None, basis: TrajectoryBasis::Unknown }
    }
}

/// Per-render cache of imported media.
#[derive(Default)]
pub struct MediaLibrary {
    images: HashMap<String, Rc<Bitmap>>,
    audio: HashMap<(String, u32), Rc<Vec<[f32; 2]>>>,
    videos: HashMap<String, Box<dyn crate::platform::VideoSource>>,
    wav_filter: Option<((u32, u32), Rc<StereoResampler>)>,
    #[cfg(windows)]
    audio_spools: HashMap<(String, u32), Rc<pcm_spool::PcmSpool>>,
    #[cfg(windows)]
    pcm_spool_budget: Option<u64>,
}

/// Stereo samples at the requested rate, seekable by absolute source frame.
pub struct AudioSource(AudioStorage);

enum AudioStorage {
    Wav(WavReader),
    ResampledWav { wav: WavReader, filter: Rc<StereoResampler>, frames: usize },
    #[cfg(not(windows))]
    Decoded(Rc<Vec<[f32; 2]>>),
    #[cfg(windows)]
    Spooled(Rc<pcm_spool::PcmSpool>),
}

impl AudioSource {
    /// Number of stereo frames available at the requested rate.
    pub fn frame_count(&self) -> usize {
        match &self.0 {
            AudioStorage::Wav(wav) => wav.frame_count(),
            AudioStorage::ResampledWav { frames, .. } => *frames,
            #[cfg(not(windows))]
            AudioStorage::Decoded(pcm) => pcm.len(),
            #[cfg(windows)]
            AudioStorage::Spooled(pcm) => pcm.frame_count(),
        }
    }

    /// Read a half-open window, borrowing cached PCM when available.
    pub fn read_frames(&mut self, range: Range<usize>) -> Result<Cow<'_, [[f32; 2]]>, Error> {
        match &mut self.0 {
            AudioStorage::Wav(wav) => wav.read_frames(range).map(Cow::Owned).map_err(wav_error),
            AudioStorage::ResampledWav { wav, filter, .. } => {
                let frames = wav.frame_count();
                let span = filter.input_range(frames, range.clone())
                    .ok_or_else(|| Error::invalid_input("audio frame range is outside the source"))?;
                let mut output = Vec::new();
                output.try_reserve_exact(range.len()).map_err(|_| Error::invalid_input("WAV output range is too large"))?;
                output.resize(range.len(), [0.0; 2]);
                let input = wav.read_frames(span).map_err(wav_error)?;
                filter.convert(frames, range, &input, &mut output)
                    .ok_or_else(|| Error::invalid_input("WAV filter window does not match the source"))?;
                Ok(Cow::Owned(output))
            }
            #[cfg(not(windows))]
            AudioStorage::Decoded(pcm) => pcm.get(range).map(Cow::Borrowed)
                .ok_or_else(|| Error::invalid_input("audio frame range is outside the source")),
            #[cfg(windows)]
            AudioStorage::Spooled(pcm) => pcm.read_frames(range).map(Cow::Owned),
        }
    }
}

impl MediaLibrary {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Open an audio source for interval reads. Supported mono/stereo WAV
    /// formats and rate conversions bypass the full decoded audio cache.
    /// Other files and unsupported rate ratios use the host decoder. On
    /// Windows its sequential output is stored in a temporary seekable file.
    pub fn open_audio(&mut self, path: &str, sample_rate: u32, limits: DecodeLimits) -> Result<AudioSource, Error> {
        self.open_audio_with_cancel(path, sample_rate, limits, &|| false)
    }

    /// Create a task cache with a custom cap on total temporary PCM payload bytes.
    #[cfg(windows)]
    pub fn with_pcm_spool_budget(bytes: u64) -> Self {
        Self { pcm_spool_budget: Some(bytes), ..Self::default() }
    }

    /// Open a source with a cancellation check at entry and between Windows decode batches.
    pub fn open_audio_with_cancel(
        &mut self, path: &str, sample_rate: u32, limits: DecodeLimits, cancelled: &dyn Fn() -> bool,
    ) -> Result<AudioSource, Error> {
        if cancelled() {
            return Err(Error::cancelled("audio source preparation cancelled"));
        }
        if let Ok(wav) = WavReader::open(path) {
            if wav.frame_count() != 0 {
                let input_rate = wav.sample_rate();
                let filter = if input_rate == sample_rate {
                    None
                } else {
                    let key = (input_rate, sample_rate);
                    if self.wav_filter.as_ref().is_none_or(|(cached, _)| *cached != key) {
                        self.wav_filter = StereoResampler::new(input_rate, sample_rate).map(|filter| (key, Rc::new(filter)));
                    }
                    self.wav_filter.as_ref().map(|(_, filter)| Rc::clone(filter))
                };
                let frames = match &filter {
                    Some(filter) => filter.output_frames(wav.frame_count()).ok_or_else(|| Error::media("resampled WAV frame count overflows"))?,
                    None => wav.frame_count(),
                };
                if (input_rate == sample_rate || filter.is_some()) && frames > limits.max_audio_frames {
                    return Err(Error::media(format!("audio source exceeds the {} frame decode limit", limits.max_audio_frames)));
                }
                if let Some(filter) = filter {
                    return Ok(AudioSource(AudioStorage::ResampledWav { wav, filter, frames }));
                }
                if input_rate == sample_rate {
                    return Ok(AudioSource(AudioStorage::Wav(wav)));
                }
            }
        }
        #[cfg(windows)]
        {
            let key = (path.to_string(), sample_rate);
            let spool = if let Some(spool) = self.audio_spools.get(&key) {
                if spool.frame_count() > limits.max_audio_frames {
                    return Err(Error::invalid_input("cached audio exceeds the frame decode limit"));
                }
                Rc::clone(spool)
            } else {
                let budget = self.pcm_spool_budget.unwrap_or(1024 * 1024 * 1024);
                let used = self.audio_spools.values().map(|spool| spool.byte_count()).sum::<u64>();
                let spool = Rc::new(pcm_spool::PcmSpool::prepare(path, sample_rate, limits, budget - used, cancelled)?);
                self.audio_spools.insert(key, Rc::clone(&spool));
                spool
            };
            Ok(AudioSource(AudioStorage::Spooled(spool)))
        }
        #[cfg(not(windows))]
        self.audio_pcm(path, sample_rate, limits).map(|pcm| AudioSource(AudioStorage::Decoded(pcm)))
    }

    /// Decodes a still image once and returns the cached bitmap.
    pub fn image(&mut self, path: &str, limits: DecodeLimits) -> Result<Rc<Bitmap>, Error> {
        if let Some(hit) = self.images.get(path) {
            return Ok(Rc::clone(hit));
        }
        let bitmap = Rc::new(crate::platform::image(path, limits)?);
        self.images.insert(path.to_string(), Rc::clone(&bitmap));
        Ok(bitmap)
    }

    /// Returns the frame of `path` covering `seconds` from the start of the file.
    ///
    /// The file is opened once and kept: the system reader is what makes
    /// forward playback decode each sample once instead of seeking per frame.
    pub fn video_frame(&mut self, path: &str, seconds: f64, limits: DecodeLimits) -> Result<Rc<Bitmap>, Error> {
        if !self.videos.contains_key(path) {
            let source = crate::platform::open_video(path)?;
            self.videos.insert(path.to_string(), source);
        }
        self.videos.get_mut(path).expect("video source just inserted").frame(seconds, limits)
    }

    /// Reads the video track's own time range without touching the audio track.
    ///
    /// The trajectory is what the delivery gate spreads its samples over; audio
    /// duration stays a separate measurement.
    pub fn video_trajectory(&mut self, path: &str, limits: DecodeLimits) -> Result<VideoTrajectory, Error> {
        if !self.videos.contains_key(path) {
            let source = crate::platform::open_video(path)?;
            self.videos.insert(path.to_string(), source);
        }
        self.videos.get_mut(path).expect("video source just inserted").probe(limits)
    }

    /// Sample index and PTS of the frame the most recent [`video_frame`] call
    /// returned, when the backend tracks that.
    pub fn last_video_hit(&self, path: &str) -> Option<(u64, f64)> {
        self.videos.get(path).and_then(|source| source.last_hit())
    }

    /// Decodes an audio file to stereo f32 samples at the requested rate.
    ///
    /// The rate is an input contract: the decoder is told which rate to
    /// produce, so the mixer never has to guess where samples came from.
    pub fn audio_pcm(&mut self, path: &str, sample_rate: u32, limits: DecodeLimits) -> Result<Rc<Vec<[f32; 2]>>, Error> {
        let key = (path.to_string(), sample_rate);
        if let Some(hit) = self.audio.get(&key) {
            return Ok(Rc::clone(hit));
        }
        let samples = Rc::new(crate::platform::audio(path, sample_rate, limits)?);
        self.audio.insert(key, Rc::clone(&samples));
        Ok(samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampled_wav_windows_preserve_absolute_phase_and_reject_aliases() {
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let file = Temp(std::env::temp_dir().join(format!("media-resampled-window-{}.wav", std::process::id())));
        let path = file.0.to_str().unwrap();
        let signal = |at: usize, hz: f64, rate: u32| (std::f64::consts::TAU * at as f64 * hz / f64::from(rate)).sin();
        let mut media = MediaLibrary::new();
        for (from, to, high) in [(48_000u32, 44_100u32, 23_800.0), (44_100, 48_000, 0.0), (96_000, 48_000, 32_000.0)] {
            let frames = from as usize / 8 + 1;
            let pcm: Vec<i16> = (0..frames).flat_map(|i| [
                (16_384.0 * signal(i, 1200.0, from)).round() as i16,
                (16_384.0 * signal(i, high, from)).round() as i16,
            ]).collect();
            data_binary_wav::write_wav(path, &pcm, from).unwrap();
            let mut source = media.open_audio(path, to, DecodeLimits::project_default()).unwrap();
            let len = (frames * to as usize).div_ceil(from as usize);
            assert_eq!(source.frame_count(), len);
            let all = source.read_frames(0..len).unwrap().into_owned();
            for range in [len - 79..len, 0..83, 301..624, len..len] {
                assert_eq!(source.read_frames(range.clone()).unwrap().as_ref(), &all[range]);
            }
            assert!(source.read_frames(len..len + 1).is_err());
            for (i, f) in all.iter().enumerate().take(len - 200).skip(200) {
                assert!((f64::from(f[0]) - 0.5 * signal(i, 1200.0, to)).abs() < 0.0001, "passband at {from}/{to}, frame {i}");
                assert!(f[1].abs() < 0.0005, "alias at {from}/{to}, frame {i}");
            }
            let limits = DecodeLimits { max_audio_frames: len - 1, ..DecodeLimits::project_default() };
            assert!(media.open_audio(path, to, limits).is_err());
            assert!(media.audio.is_empty());
        }
    }

    #[test]
    fn same_rate_wav_windows_do_not_populate_full_pcm_cache() {
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let file = Temp(std::env::temp_dir().join(format!("media-window-source-{}.wav", std::process::id())));
        let path = file.0.to_str().unwrap();
        let pcm: Vec<i16> = (0..96_000).flat_map(|i| {
            let n = (i % 32768) as i16;
            [n, -n]
        }).collect();
        data_binary_wav::write_wav(path, &pcm, 48_000).unwrap();
        let mut media = MediaLibrary::new();
        let mut source = media.open_audio(path, 48_000, DecodeLimits::project_default()).unwrap();
        assert_eq!(source.frame_count(), 96_000);
        for at in [95_998, 17] {
            let samples = source.read_frames(at..at + 2).unwrap();
            for (actual, pair) in samples.iter().zip(pcm[at * 2..].chunks_exact(2)) {
                assert_eq!(*actual, [f32::from(pair[0]) / 32768.0, f32::from(pair[1]) / 32768.0]);
            }
        }
        assert!(source.read_frames(95_999..96_001).is_err());
        assert!(media.audio.is_empty());
        let limits = DecodeLimits { max_audio_frames: 95_999, ..DecodeLimits::project_default() };
        assert!(media.open_audio(path, 48_000, limits).is_err());
    }

    #[test]
    fn wide_wav_windows_preserve_integer_sign_float_headroom_and_channel_layout() {
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let file = Temp(std::env::temp_dir().join(format!("media-wide-window-source-{}.wav", std::process::id())));
        let path = file.0.to_str().unwrap();
        let frames = 96_000usize;
        for (tag, bits, first, last) in [
            (1u16, 24u16, [128, 0, 64, 0], [0, 0, 128, 0]),
            (3, 32, 0.25f32.to_le_bytes(), 1.25f32.to_le_bytes()),
        ] {
            let width = usize::from(bits / 8);
            let near = if tag == 1 { 0.5000152587890625 } else { 0.25 };
            let far = if tag == 1 { -1.0 } else { 1.25 };
            for channels in [1u16, 2] {
                let stride = channels * (bits / 8);
                let payload_len = frames * usize::from(stride);
                let mut bytes = b"RIFF".to_vec();
                bytes.extend_from_slice(&((36 + payload_len) as u32).to_le_bytes());
                bytes.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00");
                bytes.extend_from_slice(&tag.to_le_bytes());
                bytes.extend_from_slice(&channels.to_le_bytes());
                bytes.extend_from_slice(&48_000u32.to_le_bytes());
                bytes.extend_from_slice(&(48_000 * u32::from(stride)).to_le_bytes());
                bytes.extend_from_slice(&stride.to_le_bytes());
                bytes.extend_from_slice(&bits.to_le_bytes());
                bytes.extend_from_slice(b"data");
                bytes.extend_from_slice(&(payload_len as u32).to_le_bytes());
                bytes.resize(44 + payload_len, 0);
                for (at, value) in [(17, first), (frames - 1, last)] {
                    let base = 44 + at * usize::from(stride);
                    bytes[base..base + width].copy_from_slice(&value[..width]);
                }
                std::fs::write(path, bytes).unwrap();

                assert!(data_binary_wav::WavPcm16Reader::open(path).is_err());
                let mut media = MediaLibrary::new();
                let mut source = media.open_audio(path, 48_000, DecodeLimits::project_default()).unwrap();
                assert_eq!(source.frame_count(), frames);
                for (index, expected) in [(frames - 1, far), (17, near)] {
                    let right = if channels == 1 { expected } else { 0.0 };
                    assert_eq!(source.read_frames(index..index + 1).unwrap().as_ref(), &[[expected, right]]);
                }
                assert!(source.read_frames(frames..frames + 1).is_err());
                assert!(media.audio.is_empty());
                let limits = DecodeLimits { max_audio_frames: frames - 1, ..DecodeLimits::project_default() };
                assert!(media.open_audio(path, 48_000, limits).is_err());
            }
        }
    }

    #[test]
    fn extensible_wav_keeps_supported_layouts_seekable_and_rejects_ambiguous_headers() {
        let fixture = |tag: u8, bits: u16, channels: u16, mask: u32| {
            let stride = channels * (bits / 8);
            let mut bytes = b"RIFF".to_vec();
            bytes.extend_from_slice(&(60 + u32::from(stride) * 2).to_le_bytes());
            bytes.extend_from_slice(b"WAVEfmt (\x00\x00\x00");
            bytes.extend_from_slice(&0xfffeu16.to_le_bytes());
            bytes.extend_from_slice(&channels.to_le_bytes());
            bytes.extend_from_slice(&48_000u32.to_le_bytes());
            bytes.extend_from_slice(&(48_000 * u32::from(stride)).to_le_bytes());
            bytes.extend_from_slice(&stride.to_le_bytes());
            bytes.extend_from_slice(&bits.to_le_bytes());
            bytes.extend_from_slice(&22u16.to_le_bytes());
            bytes.extend_from_slice(&bits.to_le_bytes());
            bytes.extend_from_slice(&mask.to_le_bytes());
            bytes.extend_from_slice(&[tag, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]);
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&(u32::from(stride) * 2).to_le_bytes());
            bytes.resize(68 + usize::from(stride) * 2, 0);
            bytes
        };
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let file = Temp(std::env::temp_dir().join(format!("media-extensible-window-{}.wav", std::process::id())));
        let path = file.0.to_str().unwrap();
        let mut media = MediaLibrary::new();
        for (tag, bits, channels, mask, frame, expected) in [
            (1, 16, 2, 3, [0, 128, 0, 64, 0, 0, 0, 0], [-1.0, 0.5]),
            (1, 24, 1, 4, [0, 0, 128, 0, 0, 0, 0, 0], [-1.0, -1.0]),
            (3, 32, 2, 0, [0, 0, 160, 63, 0, 0, 0, 191], [1.25, -0.5]),
        ] {
            let mut bytes = fixture(tag, bits, channels, mask);
            let stride = usize::from(channels * (bits / 8));
            bytes[68 + stride..].copy_from_slice(&frame[..stride]);
            let decoded = match bits {
                16 => data_binary_wav::parse_wav_pcm16(&bytes).unwrap().frames,
                24 => data_binary_wav::parse_wav_pcm24(&bytes).unwrap().frames,
                _ => data_binary_wav::parse_wav_f32(&bytes).unwrap().frames,
            };
            assert_eq!(decoded, [[0.0; 2], expected]);
            std::fs::write(path, bytes).unwrap();
            let mut source = media.open_audio(path, 48_000, DecodeLimits::project_default()).unwrap();
            assert_eq!(source.read_frames(1..2).unwrap().as_ref(), &[expected]);
            assert_eq!(source.read_frames(0..1).unwrap().as_ref(), &[[0.0; 2]]);
        }
        assert!(media.audio.is_empty());
        for (offset, value) in [(32, 7), (36, 23), (38, 20), (40, 4), (59, 0)] {
            let mut bytes = fixture(1, 24, 2, 3);
            bytes[offset] = value;
            assert!(data_binary_wav::parse_wav_pcm24(&bytes).is_none(), "malformed field at {offset}");
            std::fs::write(path, bytes).unwrap();
            assert!(WavReader::open(path).is_err());
        }
    }
}

#[cfg(windows)]
pub(crate) mod win {
    use std::{rc::Rc, sync::Once};

    use super::{TrajectoryBasis, VideoTrajectory};

    use windows::{
        Win32::{
            Foundation::GENERIC_READ,
            Graphics::Imaging::{
                CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICFormatConverter, IWICImagingFactory, WICBitmapDitherTypeNone,
                WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICRect,
            },
            Media::MediaFoundation as mf,
            System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
        },
        core::PCWSTR,
    };

    use media_image::Bitmap;
    use media_types::Error;

    use super::DecodeLimits;

    static MF_ONCE: Once = Once::new();
    /// `MF_SOURCE_READERF_ENDOFSTREAM`
    const FLAG_END_OF_STREAM: u32 = 2;

    fn media_error(context: &str, error: windows::core::Error) -> Error {
        Error::media(format!("{context}: {error}"))
    }

    fn wide(path: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Media Foundation resolves URLs, not shell-relative paths, so relative
    /// script paths are made absolute first.
    fn absolute(path: &str) -> String {
        std::path::absolute(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string())
    }

    fn ensure_com() {
        // COM apartments are per-thread: a process-wide `Once` left every
        // thread but the first uninitialized, so WIC calls from later threads
        // failed with CO_E_NOTINITIALIZED. Initialize once per thread instead;
        // a thread already initialized in another apartment keeps its model.
        thread_local! {
            static COM_INITIALIZED: () = unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            };
        }
        COM_INITIALIZED.with(|()| ());
    }

    fn ensure_mf() {
        ensure_com();
        MF_ONCE.call_once(|| unsafe {
            let _ = mf::MFStartup(mf::MF_VERSION, mf::MFSTARTUP_FULL);
        });
    }

    pub(crate) fn decode_image(path: &str, limits: DecodeLimits) -> Result<Bitmap, Error> {
        ensure_com();
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(|e| media_error("CoCreateInstance(WIC)", e))?;
            let path_w = wide(&absolute(path));
            let decoder = factory
                .CreateDecoderFromFilename(PCWSTR(path_w.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
                .map_err(|e| media_error(&format!("decode image {path}"), e))?;
            let frame = decoder.GetFrame(0).map_err(|e| media_error("WIC GetFrame", e))?;

            let mut width = 0u32;
            let mut height = 0u32;
            frame.GetSize(&mut width, &mut height).map_err(|e| media_error("WIC GetSize", e))?;
            if width == 0 || height == 0 {
                return Err(Error::media(format!("image {path} has zero size")));
            }
            if (width as usize) * (height as usize) > limits.max_pixels {
                return Err(Error::invalid_input(format!("image {path} is {width}x{height}, above the decode limit")));
            }

            let converter: IWICFormatConverter = factory.CreateFormatConverter().map_err(|e| media_error("WIC CreateFormatConverter", e))?;
            converter
                .Initialize(&frame, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
                .map_err(|e| media_error("WIC Initialize", e))?;

            let stride = (width as usize) * 4;
            let mut pixels = vec![0u8; stride * height as usize];
            let rect = WICRect { X: 0, Y: 0, Width: width as i32, Height: height as i32 };
            converter.CopyPixels(&rect, stride as u32, &mut pixels).map_err(|e| media_error("WIC CopyPixels", e))?;
            Ok(Bitmap::new(width, height, pixels))
        }
    }

    /// One open video source plus the position it last decoded.
    pub(crate) struct VideoReader {
        reader: mf::IMFSourceReader,
        stream: u32,
        path: String,
        /// Frame size the file declares; decoded buffers may be padded larger.
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
        fps: f64,
        last_time: f64,
        last_frame: Option<Rc<Bitmap>>,
        /// Index and PTS of the sample [`frame_at`](Self::frame_at) last returned.
        hit_index: u64,
        hit_pts: f64,
    }

    impl VideoReader {
        pub(crate) fn open(path: &str) -> Result<Self, Error> {
            ensure_mf();
            let (reader, width, height, fps_num, fps_den) = Self::configure(path)?;
            let fps = if fps_num > 0 && fps_den > 0 { f64::from(fps_num) / f64::from(fps_den) } else { 30.0 };
            Ok(Self {
                reader,
                stream: mf::MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                path: path.to_string(),
                width,
                height,
                fps_num,
                fps_den,
                fps,
                last_time: -1.0,
                last_frame: None,
                hit_index: 0,
                hit_pts: -1.0,
            })
        }

        /// Opens a source reader and pins the video output to RGB32.
        fn configure(path: &str) -> Result<(mf::IMFSourceReader, u32, u32, u32, u32), Error> {
            let path_w = wide(&absolute(path));
            // The reader only converts NV12 to RGB32 when video processing is
            // enabled, which is what inserts the video processor MFT.
            let attributes = unsafe {
                let mut attributes: Option<mf::IMFAttributes> = None;
                mf::MFCreateAttributes(&mut attributes, 1).map_err(|e| media_error("MFCreateAttributes", e))?;
                let attributes = attributes.ok_or_else(|| Error::media("MFCreateAttributes returned nothing"))?;
                attributes
                    .SetUINT32(&mf::MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
                    .map_err(|e| media_error("enable video processing", e))?;
                attributes
            };
            let reader = unsafe {
                mf::MFCreateSourceReaderFromURL(PCWSTR(path_w.as_ptr()), &attributes)
                    .map_err(|e| media_error(&format!("open video {path}"), e))?
            };
            let stream = mf::MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            unsafe {
                let _ = reader.SetStreamSelection(mf::MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
                reader.SetStreamSelection(stream, true).map_err(|e| media_error(&format!("video {path} has no video stream"), e))?;
            }
            let native = unsafe { reader.GetNativeMediaType(stream, 0) }.map_err(|e| media_error("video native media type", e))?;
            let size = unsafe { native.GetUINT64(&mf::MF_MT_FRAME_SIZE) }.unwrap_or(0);
            let width = (size >> 32) as u32;
            let height = (size & 0xffff_ffff) as u32;
            // Rational frame rate, packed as numerator << 32 | denominator.
            let rate = unsafe { native.GetUINT64(&mf::MF_MT_FRAME_RATE) }.unwrap_or(0);
            let numerator = (rate >> 32) as u32;
            let denominator = (rate & 0xffff_ffff) as u32;
            if width == 0 || height == 0 {
                return Err(Error::media(format!("video {path} reports no frame size")));
            }

            let target = unsafe { mf::MFCreateMediaType().map_err(|e| media_error("MFCreateMediaType", e))? };
            unsafe {
                target.SetGUID(&mf::MF_MT_MAJOR_TYPE, &mf::MFMediaType_Video).map_err(|e| media_error("video major", e))?;
                target.SetGUID(&mf::MF_MT_SUBTYPE, &mf::MFVideoFormat_RGB32).map_err(|e| media_error("video subtype", e))?;
                target
                    .SetUINT64(&mf::MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)
                    .map_err(|e| media_error("video frame size", e))?;
                reader
                    .SetCurrentMediaType(stream, None, &target)
                    .map_err(|e| media_error(&format!("video {path} cannot be decoded as RGB32"), e))?;
            }
            Ok((reader, width, height, numerator, denominator))
        }

        /// Frame covering `seconds`. Requests that move forward reuse the decoder
        /// position; moving backwards reopens the source and skips ahead.
        pub(crate) fn frame_at(&mut self, seconds: f64, limits: DecodeLimits) -> Result<Rc<Bitmap>, Error> {
            let frame_span = 1.0 / self.fps;
            if self.last_time >= 0.0 && seconds < self.last_time {
                let (reader, _, _, _, _) = Self::configure(&self.path)?;
                self.reader = reader;
                self.last_time = -1.0;
                self.last_frame = None;
                self.hit_index = 0;
                self.hit_pts = -1.0;
            }
            // Fast path: the frame we already hold still covers this request.
            if let Some(frame) = &self.last_frame {
                if self.last_time >= 0.0 && seconds - self.last_time < frame_span * 0.98 {
                    return Ok(Rc::clone(frame));
                }
            }

            loop {
                let mut flags = 0u32;
                let mut timestamp = 0i64;
                let mut sample: Option<mf::IMFSample> = None;
                unsafe {
                    self.reader
                        .ReadSample(self.stream, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample))
                        .map_err(|e| media_error("ReadSample(video)", e))?;
                }
                if flags & FLAG_END_OF_STREAM != 0 {
                    // Hold the last decoded frame rather than emitting nothing.
                    return self.last_frame.clone().ok_or_else(|| Error::media(format!("video {} has no decodable frames", self.path)));
                }
                let Some(sample) = sample
                else {
                    continue;
                };
                let bitmap = Rc::new(self.to_bitmap(&sample, limits)?);
                self.last_time = timestamp as f64 / 10_000_000.0;
                self.hit_index = self.hit_index.saturating_add(1);
                self.hit_pts = self.last_time;
                self.last_frame = Some(Rc::clone(&bitmap));
                if self.last_time + frame_span > seconds {
                    return Ok(bitmap);
                }
            }
        }

        /// Walks every video sample once and records PTS and sample duration.
        ///
        /// The walk is the sequential-decode readback the delivery gate uses when
        /// the container exposes no reliable index: the visual span is last PTS
        /// plus the last sample's own duration, never clamped from a held frame.
        pub(crate) fn probe(&mut self, _limits: DecodeLimits) -> Result<VideoTrajectory, Error> {
            let (reader, _, _, fps_num, fps_den) = Self::configure(&self.path)?;
            let mut pts: Vec<f64> = Vec::new();
            let mut last_duration: Option<f64> = None;
            loop {
                let mut flags = 0u32;
                let mut timestamp = 0i64;
                let mut sample: Option<mf::IMFSample> = None;
                unsafe {
                    reader
                        .ReadSample(self.stream, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample))
                        .map_err(|e| media_error("ReadSample(video probe)", e))?;
                }
                if flags & FLAG_END_OF_STREAM != 0 {
                    break;
                }
                let Some(sample) = sample
                else {
                    continue;
                };
                let secs = timestamp as f64 / 10_000_000.0;
                let duration = unsafe { sample.GetSampleDuration() }
                    .ok()
                    .map(|ticks| ticks as f64 / 10_000_000.0);
                pts.push(secs);
                last_duration = duration;
            }
            if pts.is_empty() {
                return Ok(VideoTrajectory::unknown());
            }
            let first_pts = pts[0];
            let last_pts = pts[pts.len() - 1];
            let last_duration = last_duration.unwrap_or(0.0);
            let span = last_pts + last_duration;
            let frame_rate = (fps_num > 0 && fps_den > 0).then_some((fps_num, fps_den));
            Ok(VideoTrajectory {
                frame_count: Some(pts.len() as u64),
                frame_rate,
                first_pts: Some(first_pts),
                last_pts: Some(last_pts),
                last_duration: Some(last_duration),
                span_seconds: Some(span),
                basis: TrajectoryBasis::SequentialDecode,
            })
        }

        pub(crate) fn last_hit(&self) -> Option<(u64, f64)> {
            (self.hit_pts >= 0.0).then_some((self.hit_index.saturating_sub(1), self.hit_pts))
        }

        fn to_bitmap(&self, sample: &mf::IMFSample, limits: DecodeLimits) -> Result<Bitmap, Error> {
            let current = unsafe { self.reader.GetCurrentMediaType(self.stream) }.map_err(|e| media_error("video current type", e))?;
            let size = unsafe { current.GetUINT64(&mf::MF_MT_FRAME_SIZE) }.unwrap_or(0);
            let width = (size >> 32) as u32;
            let height = (size & 0xffff_ffff) as u32;
            if (width as usize) * (height as usize) > limits.max_pixels {
                return Err(Error::invalid_input(format!("video {} frame {width}x{height}, above the decode limit", self.path)));
            }
            let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| media_error("video buffer", e))?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            unsafe {
                buffer.Lock(&mut ptr, None, Some(&mut len)).map_err(|e| media_error("Lock(video)", e))?;
            }
            let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
            // RGB32 buffers are BGRA and may be padded per row.
            let stride = if height > 0 && len as usize >= (width as usize) * (height as usize) * 4 {
                len as usize / height as usize
            }
            else {
                (width as usize) * 4
            };
            let bitmap = Bitmap::from_bgra(width, height, slice, stride);
            unsafe {
                let _ = buffer.Unlock();
            }
            Ok(self.crop(bitmap))
        }

        /// Trims macroblock padding: decoded buffers are aligned up to 16 rows,
        /// so a 120-row frame arrives with 128 rows.
        fn crop(&self, bitmap: Bitmap) -> Bitmap {
            if bitmap.width == self.width && bitmap.height == self.height {
                return bitmap;
            }
            let row = (self.width as usize) * 4;
            let mut rgba = Vec::with_capacity(row * self.height as usize);
            for y in 0..self.height as usize {
                let start = y * (bitmap.width as usize) * 4;
                let end = start + row.min(bitmap.rgba.len().saturating_sub(start));
                rgba.extend_from_slice(&bitmap.rgba[start..end]);
                // Pad short rows so the buffer always matches the declared size.
                rgba.resize(row * (y + 1), 0);
            }
            Bitmap::new(self.width, self.height, rgba)
        }
    }

    fn open_audio_reader(path: &str, sample_rate: u32) -> Result<mf::IMFSourceReader, Error> {
        ensure_mf();
        let path_w = wide(&absolute(path));
        let reader = unsafe {
            mf::MFCreateSourceReaderFromURL(PCWSTR(path_w.as_ptr()), None::<&mf::IMFAttributes>)
                .map_err(|e| media_error(&format!("open audio {path}"), e))?
        };
        let stream = mf::MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        unsafe {
            let _ = reader.SetStreamSelection(mf::MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        }
        unsafe {
            reader.SetStreamSelection(stream, true).map_err(|e| media_error(&format!("audio {path} has no audio stream"), e))?;
        }

        let target = unsafe { mf::MFCreateMediaType().map_err(|e| media_error("MFCreateMediaType(audio)", e))? };
        unsafe {
            target.SetGUID(&mf::MF_MT_MAJOR_TYPE, &mf::MFMediaType_Audio).map_err(|e| media_error("audio major", e))?;
            target.SetGUID(&mf::MF_MT_SUBTYPE, &mf::MFAudioFormat_Float).map_err(|e| media_error("audio subtype", e))?;
            target.SetUINT32(&mf::MF_MT_AUDIO_NUM_CHANNELS, 2).map_err(|e| media_error("audio channels", e))?;
            target.SetUINT32(&mf::MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate).map_err(|e| media_error("audio rate", e))?;
            target.SetUINT32(&mf::MF_MT_AUDIO_BITS_PER_SAMPLE, 32).map_err(|e| media_error("audio bits", e))?;
            target.SetUINT32(&mf::MF_MT_AUDIO_BLOCK_ALIGNMENT, 8).map_err(|e| media_error("audio block align", e))?;
            target.SetUINT32(&mf::MF_MT_AUDIO_AVG_BYTES_PER_SECOND, sample_rate * 8).map_err(|e| media_error("audio avg bytes", e))?;
            reader.SetCurrentMediaType(stream, None, &target).map_err(|e| media_error(&format!("audio {path} cannot be decoded to PCM"), e))?;
        }
        Ok(reader)
    }

    /// Decodes the first audio stream at the requested rate, stereo float.
    pub(crate) fn decode_audio(path: &str, sample_rate: u32, limits: DecodeLimits) -> Result<Vec<[f32; 2]>, Error> {
        let mut out = Vec::new();
        decode_audio_blocks(path, sample_rate, limits, &|| false, |bytes| {
            out.extend(bytes.as_chunks::<8>().0.iter().map(super::pcm_spool::decode_frame));
            Ok(())
        })?;
        Ok(out)
    }

    pub(super) fn decode_audio_blocks(
        path: &str, sample_rate: u32, limits: DecodeLimits, cancelled: &dyn Fn() -> bool,
        mut consume: impl FnMut(&[u8]) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        let reader = open_audio_reader(path, sample_rate)?;
        let stream = mf::MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        let mut frames = 0;
        loop {
            if cancelled() {
                return Err(Error::cancelled("audio decoding cancelled"));
            }
            let mut flags = 0u32;
            let mut sample: Option<mf::IMFSample> = None;
            unsafe {
                reader
                    .ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))
                    .map_err(|e| media_error("ReadSample(audio)", e))?;
            }
            if cancelled() {
                return Err(Error::cancelled("audio decoding cancelled"));
            }
            if flags & FLAG_END_OF_STREAM != 0 {
                break;
            }
            let Some(sample) = sample
            else {
                continue;
            };
            let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| media_error("audio buffer", e))?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            unsafe {
                buffer.Lock(&mut ptr, None, Some(&mut len)).map_err(|e| media_error("Lock(audio)", e))?;
            }
            let count = len as usize / 8;
            let result = if count > limits.max_audio_frames.saturating_sub(frames) {
                Err(Error::invalid_input(format!("audio {path} exceeds the {} frame decode limit", limits.max_audio_frames)))
            } else if count != 0 {
                consume(unsafe { std::slice::from_raw_parts(ptr, count * 8) })
            } else {
                Ok(())
            };
            let unlock = unsafe { buffer.Unlock() };
            result?;
            unlock.map_err(|e| media_error("Unlock(audio)", e))?;
            frames += count;
        }
        Ok(frames)
    }

    #[test]
    #[ignore = "requires FFmpeg to generate compressed fixtures"]
    fn probe_compressed_audio_seek_against_sequential_pcm() {
        use std::{fs, path::PathBuf, process::Command};
        use windows::{Win32::System::{Com::StructuredStorage::PROPVARIANT, Variant::VT_I8}, core::GUID};

        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
        }
        const RATE: u32 = 48_000;
        const STREAM: u32 = mf::MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        let ffmpeg = std::env::var_os("OPENX_TEST_FFMPEG").expect("set OPENX_TEST_FFMPEG");
        for (ext, codec) in [("m4a", "aac"), ("mp3", "libmp3lame")] {
            let file = Fixture(std::env::temp_dir().join(format!("media-audio-seek-{}.{ext}", std::process::id())));
            let result = Command::new(&ffmpeg).args(["-v", "error", "-y", "-f", "lavfi", "-i",
                "aevalsrc=0.2*sin(2*PI*(127*t+13*t*t))|0.3*sin(2*PI*(233*t+5*t*t)):s=48000:d=12",
                "-c:a", codec, "-b:a", "192k"]).arg(&file.0).output().unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
            let path = file.0.to_str().unwrap();
            let limits = DecodeLimits::project_default();
            let full = decode_audio(path, RATE, limits).unwrap();
            assert!(full.len() > RATE as usize * 11);
            let twin = Fixture(file.0.with_extension(format!("copy.{ext}")));
            fs::copy(path, &twin.0).unwrap();
            let twin_path = twin.0.to_str().unwrap();
            let mut bounded = super::MediaLibrary::with_pcm_spool_budget(full.len() as u64 * 8);
            let polls = std::cell::Cell::new(0);
            let cancelled = bounded.open_audio_with_cancel(path, RATE, limits, &|| {
                polls.set(polls.get() + 1);
                polls.get() >= 9
            });
            assert_eq!(cancelled.err().unwrap().code(), "cancelled");
            assert!(bounded.audio_spools.is_empty());
            let mut retained = bounded.open_audio(path, RATE, limits).unwrap();
            let exhausted = bounded.open_audio(twin_path, RATE, limits).err().unwrap();
            assert!(exhausted.to_string().contains("task disk budget"));
            assert_eq!(bounded.audio_spools.len(), 1);
            assert_eq!(bounded.open_audio(path, RATE, limits).unwrap().frame_count(), full.len());
            assert_eq!(retained.read_frames(19..29).unwrap().as_ref(), &full[19..29]);
            drop(bounded);
            drop(retained);
            assert!(decode_audio(path, RATE, DecodeLimits { max_audio_frames: 1, ..limits }).is_err());
            let mut library = super::MediaLibrary::new();
            let low = DecodeLimits { max_audio_frames: 1, ..limits };
            assert!(library.open_audio(path, RATE, low).is_err());
            assert!(library.audio_spools.is_empty());
            let mut source = library.open_audio(path, RATE, limits).unwrap();
            let mut reopened = library.open_audio(path, RATE, limits).unwrap();
            assert_eq!(library.audio_spools.len(), 1);
            assert!(library.audio.is_empty());
            assert!(library.open_audio(path, RATE, low).is_err());
            drop(library);
            assert_eq!(source.frame_count(), full.len());
            for at in [full.len() - 4096, 0, 415_327, 58_619] {
                let range = at..at + 4096;
                let samples = source.read_frames(range.clone()).unwrap();
                let other = reopened.read_frames(range.clone()).unwrap();
                for ((a, b), c) in samples.iter().zip(other.iter()).zip(&full[range]) {
                    assert_eq!(a.map(f32::to_bits), c.map(f32::to_bits));
                    assert_eq!(b.map(f32::to_bits), c.map(f32::to_bits));
                }
            }
            assert!(source.read_frames(full.len()..full.len() + 1).is_err());
            let reader = open_audio_reader(path, RATE).unwrap();
            for requested in [415_327_i64, 58_619, 317_251] {
                let mut position = PROPVARIANT::default();
                unsafe {
                    let fields = &mut *position.Anonymous.Anonymous;
                    fields.vt = VT_I8;
                    fields.Anonymous.hVal = requested * 10_000_000 / i64::from(RATE);
                    reader.SetCurrentPosition(&GUID::default(), &position).unwrap();
                }
                let mut first = None;
                let mut checked = 0;
                let mut squared = 0.0_f64;
                let mut exact = 0;
                for _ in 0..96 {
                    let mut timestamp = 0;
                    let mut flags = 0;
                    let mut sample = None;
                    unsafe { reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample)).unwrap(); }
                    assert_eq!(flags & (FLAG_END_OF_STREAM | mf::MF_SOURCE_READERF_ERROR.0 as u32), 0);
                    let Some(sample) = sample else { continue };
                    let at = (timestamp * i64::from(RATE) + 5_000_000).div_euclid(10_000_000);
                    first.get_or_insert(at);
                    let buffer = unsafe { sample.ConvertToContiguousBuffer().unwrap() };
                    let mut ptr = std::ptr::null_mut();
                    let mut len = 0;
                    unsafe { buffer.Lock(&mut ptr, None, Some(&mut len)).unwrap(); }
                    for (i, pcm) in unsafe { std::slice::from_raw_parts(ptr, len as usize) }.as_chunks::<8>().0.iter().enumerate() {
                        let index = at + i as i64;
                        if !(requested..requested + 4096).contains(&index) { continue; }
                        let a = f32::from_le_bytes(pcm[..4].try_into().unwrap());
                        let b = full[index as usize][0];
                        squared += (f64::from(a) - f64::from(b)).powi(2);
                        exact += usize::from(a.to_bits() == b.to_bits());
                        checked += 1;
                    }
                    unsafe { buffer.Unlock().unwrap(); }
                    if checked >= 4096 || at >= requested + 4096 { break; }
                }
                assert!(checked > 0);
                eprintln!("{ext} target={requested} first={} covered={checked}/4096 exact={exact} rms={:.6}",
                    first.unwrap(), (squared / checked as f64).sqrt());
            }
        }
    }
}
