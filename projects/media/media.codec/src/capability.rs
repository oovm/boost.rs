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
/// Windows firmware and macOS sessions are probed, so a host without a usable
/// H.264 encoder reports `false` instead of failing mid-delivery; the portable
/// MP4 path is always available as the last resort.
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
    /// macOS: ImageIO images, AVFoundation video frames and audio, and
    /// VideoToolbox H.264 when the machine can open a compression session.
    /// Linux: images, video frames and audio through the system GStreamer
    /// runtime, probed at runtime — a host without it reports `false` and the
    /// portable MP4 path still encodes.
    #[must_use]
    pub fn of_current_platform() -> Self {
        let import = system_import_available();
        Self {
            image_decode: import,
            video_decode: import,
            audio_decode: import,
            h264_encode: system_h264_available(),
            aac_encode: cfg!(windows),
            portable_encode: true,
        }
    }
}

/// Whether this host can import images, video frames, and audio right now.
///
/// Windows and macOS always declare their wired import paths; Linux only when
/// the GStreamer runtime is actually present, so a bare server reports the
/// truth instead of failing on the first frame.
fn system_import_available() -> bool {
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

/// Whether a system H.264 encoder can be opened on this host right now.
///
/// Probed once, because opening a session is not free and the answer does not
/// change during a run.
fn system_h264_available() -> bool {
    use std::sync::OnceLock;
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        #[cfg(windows)]
        {
            true
        }
        #[cfg(target_os = "macos")]
        {
            crate::macos::h264_encoder_available()
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            false
        }
    })
}
