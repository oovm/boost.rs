//! What the codecs of this host can actually do.
//!
//! A render pipeline must not discover a missing codec by watching a file
//! come out empty, so the platform declares its abilities up front and every
//! other entry point keeps the promise: anything `false` fails with
//! [`Error::unsupported`](media_types::Error::unsupported) instead of
//! quietly succeeding.

/// The encoding and decoding abilities of the current platform.
///
/// The struct is the honest answer to "can I run here": a caller checks the
/// fields it needs once, and the rest of the crate never surprises it.
/// Fields describe what the *library build* wires up, not whether a
/// particular machine happens to have a driver — a Windows host without the
/// Media Foundation H.264 encoder still reports the MF path and surfaces the
/// concrete failure when the encoder is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Still images can be decoded to RGBA8 ([`Error::unsupported`] otherwise).
    pub image_decode: bool,
    /// Video frames can be decoded to RGBA8.
    pub video_decode: bool,
    /// Audio files can be decoded to stereo f32.
    pub audio_decode: bool,
    /// H.264 video can be encoded through a system codec (Windows Media
    /// Foundation, macOS VideoToolbox).
    pub h264_encode: bool,
    /// AAC audio can be encoded through a system codec.
    pub aac_encode: bool,
    /// The always-available portable MP4 muxer: MJPEG video and PCM16 audio,
    /// written by this crate alone, on every platform.
    pub portable_encode: bool,
}

impl Capabilities {
    /// The abilities of the platform this binary was built for.
    ///
    /// Windows: WIC images, Media Foundation video/audio, MF H.264 and AAC.
    /// macOS: ImageIO images and VideoToolbox H.264. Video/audio import there
    /// would need AVFoundation's Objective-C surface and is reported `false`
    /// rather than failing on the first frame.
    #[must_use]
    pub const fn of_current_platform() -> Self {
        Self {
            image_decode: cfg!(windows) || cfg!(target_os = "macos"),
            video_decode: cfg!(windows),
            audio_decode: cfg!(windows),
            h264_encode: cfg!(windows) || cfg!(target_os = "macos"),
            aac_encode: cfg!(windows),
            portable_encode: true,
        }
    }
}

