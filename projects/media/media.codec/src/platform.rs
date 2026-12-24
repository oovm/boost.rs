//! The seam between the renderer-facing API and the codecs the host provides.
//!
//! Everything above this module (the `MediaLibrary` cache and the renderer's
//! call sites) names only these calls; everything below it is one file per
//! system: [`crate::decode::win`] for WIC and Media Foundation, [`crate::macos`]
//! for ImageIO, AVFoundation and VideoToolbox, [`crate::linux`] for the
//! GStreamer runtime. None of them is a dependency of another, and the surface
//! stays identical whether the host decodes through a system framework or not
//! at all.
//!
//! Opening a video once and asking it for frames is deliberate: Windows keeps
//! its Media Foundation reader positioned so forward playback decodes each
//! sample once, macOS keeps the muxed sample table it had to parse anyway, and
//! a host without a video decoder still opens the file and fails on the first
//! frame with a code instead of a panic.

use std::rc::Rc;

use media_image::Bitmap;
use media_types::Error;

use crate::decode::{DecodeLimits, VideoTrajectory};

/// One opened video file that can be asked for frames out of order.
pub(crate) trait VideoSource {
    /// Returns the frame covering `seconds` from the start of the file.
    fn frame(&mut self, seconds: f64, limits: DecodeLimits) -> Result<Rc<Bitmap>, Error>;

    /// Reads the video track's own time range (PTS, last sample duration, span).
    ///
    /// Backends without an index read return [`VideoTrajectory::unknown`]; the
    /// caller reports "unknown" instead of clamping the last frame.
    fn probe(&mut self, limits: DecodeLimits) -> Result<VideoTrajectory, Error>;

    /// Sample index and PTS of the frame [`frame`](Self::frame) most recently
    /// returned, when this backend tracks the hit.
    fn last_hit(&self) -> Option<(u64, f64)> {
        None
    }
}

/// Opens `path` with whichever system codec stack this host has.
pub(crate) fn open_video(path: &str) -> Result<Box<dyn VideoSource>, Error> {
    #[cfg(windows)]
    {
        Ok(Box::new(crate::decode::win::VideoReader::open(path)?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(crate::macos::MacVideo::open(path)?))
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(crate::linux::LinuxVideo::open(path)?))
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err(Error::unsupported(format!("video import is unavailable on this platform: {path}")))
    }
}

/// Decodes a still image to RGBA8 through the host image decoder.
pub(crate) fn image(path: &str, limits: DecodeLimits) -> Result<Bitmap, Error> {
    #[cfg(windows)]
    {
        crate::decode::win::decode_image(path, limits)
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::decode_image(path, limits)
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::decode_image(path, limits)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = limits;
        Err(Error::unsupported(format!("image import is unavailable on this platform: {path}")))
    }
}

/// Decodes an audio file to interleaved stereo f32 at `sample_rate`.
pub(crate) fn audio(path: &str, sample_rate: u32, limits: DecodeLimits) -> Result<Vec<[f32; 2]>, Error> {
    #[cfg(windows)]
    {
        crate::decode::win::decode_audio(path, sample_rate, limits)
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::decode_audio(path, sample_rate, limits)
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::decode_audio(path, sample_rate, limits)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (sample_rate, limits);
        Err(Error::unsupported(format!("audio import is unavailable on this platform: {path}")))
    }
}

/// Whether this host can import images, video frames and audio right now.
///
/// Windows and macOS always declare their wired paths; Linux follows the
/// GStreamer runtime, which is probed rather than assumed from the triple.
pub(crate) fn available() -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::gstreamer_available()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

#[cfg(windows)]
impl VideoSource for crate::decode::win::VideoReader {
    fn frame(&mut self, seconds: f64, limits: DecodeLimits) -> Result<Rc<Bitmap>, Error> {
        crate::decode::win::VideoReader::frame_at(self, seconds, limits)
    }

    fn probe(&mut self, limits: DecodeLimits) -> Result<VideoTrajectory, Error> {
        crate::decode::win::VideoReader::probe(self, limits)
    }

    fn last_hit(&self) -> Option<(u64, f64)> {
        crate::decode::win::VideoReader::last_hit(self)
    }
}

#[cfg(target_os = "macos")]
impl VideoSource for crate::macos::MacVideo {
    fn frame(&mut self, seconds: f64, limits: DecodeLimits) -> Result<Rc<Bitmap>, Error> {
        crate::macos::MacVideo::frame_at(self, seconds, limits).map(Rc::new)
    }

    fn probe(&mut self, _limits: DecodeLimits) -> Result<VideoTrajectory, Error> {
        crate::macos::MacVideo::probe(self)
    }
}

#[cfg(target_os = "linux")]
impl VideoSource for crate::linux::LinuxVideo {
    fn frame(&mut self, seconds: f64, limits: DecodeLimits) -> Result<Rc<Bitmap>, Error> {
        crate::linux::LinuxVideo::frame_at(self, seconds, limits).map(Rc::new)
    }

    fn probe(&mut self, _limits: DecodeLimits) -> Result<VideoTrajectory, Error> {
        Ok(VideoTrajectory::unknown())
    }
}
