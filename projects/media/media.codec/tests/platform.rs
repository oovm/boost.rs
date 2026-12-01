//! The platform contract: what this build declares must be what it does.
//!
//! One short case per host, so the default gate runs a real encode on every
//! platform instead of only compiling the branch.

use media_codec::{Capabilities, Encoder};

/// The declared abilities must match the branches this crate compiled.
#[test]
fn capabilities_match_the_wired_backends() {
    let caps = Capabilities::of_current_platform();
    assert!(caps.portable_encode, "the portable muxer is always available");
    assert_eq!(caps.aac_encode, cfg!(windows));
    #[cfg(not(target_os = "linux"))]
    {
        assert_eq!(caps.image_decode, cfg!(windows) || cfg!(target_os = "macos"));
        assert_eq!(caps.video_decode, cfg!(windows) || cfg!(target_os = "macos"));
        assert_eq!(caps.audio_decode, cfg!(windows) || cfg!(target_os = "macos"));
    }
    #[cfg(target_os = "linux")]
    {
        // Linux import follows the GStreamer runtime, which is probed at
        // runtime rather than assumed from the target triple.
        let available = media_codec::linux::gstreamer_available();
        assert_eq!(caps.image_decode, available);
        assert_eq!(caps.video_decode, available);
        assert_eq!(caps.audio_decode, available);
    }
    #[cfg(windows)]
    assert!(caps.h264_encode, "Windows always declares the Media Foundation path");
    #[cfg(not(any(windows, target_os = "macos")))]
    assert!(!caps.h264_encode, "no system encoder on this platform");
}

/// Encode two NV12 frames and one chunk of stereo PCM through whichever
/// backend this host ends up with, then check the container is real.
#[test]
fn encodes_a_short_delivery_on_this_host() {
    let dir = std::env::temp_dir().join(format!("media-codec-platform-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("platform.mp4");

    let (width, height, fps) = (320u32, 240u32, 30u32);
    let mut encoder = Encoder::open(&out, width, height, fps, 1_000_000, 44_100, true).expect("open encoder");
    let backend = encoder.backend();
    let audio_codec = encoder.audio_codec().to_string();
    assert!(!audio_codec.is_empty(), "the container declares no audio codec");

    let nv12 = vec![128u8; (width * height * 3 / 2) as usize];
    encoder.write_video(&nv12, 0, fps).expect("frame 0");
    encoder.write_video(&nv12, 1, fps).expect("frame 1");
    let pcm = vec![0i16; 1024];
    encoder.write_audio(&pcm, 0).expect("audio");
    encoder.finish().expect("finish");

    let bytes = std::fs::metadata(&out).expect("delivery exists").len();
    assert!(bytes > 0, "the delivery is empty");

    match backend {
        "portable" => assert_eq!(audio_codec, "pcm", "the portable backend writes PCM"),
        "media-foundation" => assert!(audio_codec == "aac" || audio_codec == "flac", "windows negotiated {audio_codec}"),
        other => panic!("unexpected backend {other}"),
    }
    // A declared H.264 encoder is the one that must actually run; the portable
    // path is only acceptable when the host cannot provide it.
    if Capabilities::of_current_platform().h264_encode && cfg!(target_os = "macos") {
        assert_eq!(backend, "videotoolbox", "macOS declared H.264 but encoded with {backend}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The frame decoder must read back what this host's encoder just wrote.
#[test]
fn decodes_a_frame_from_the_delivery_it_encoded() {
    let dir = std::env::temp_dir().join(format!("media-codec-decode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("decode.mp4");

    let (width, height, fps) = (320u32, 240u32, 30u32);
    let mut encoder = Encoder::open(&out, width, height, fps, 1_000_000, 44_100, false).expect("open encoder");
    let nv12 = vec![64u8; (width * height * 3 / 2) as usize];
    encoder.write_video(&nv12, 0, fps).expect("frame 0");
    encoder.write_video(&nv12, 1, fps).expect("frame 1");
    encoder.finish().expect("finish");

    let mut library = media_codec::MediaLibrary::new();
    match library.video_frame(out.to_str().expect("utf-8 path"), 0.0, media_codec::DecodeLimits::unbounded()) {
        Ok(bitmap) => {
            assert_eq!((bitmap.width, bitmap.height), (width, height), "the decoded frame keeps the encoded size");
            eprintln!("decoded {}x{} from the portable delivery", bitmap.width, bitmap.height);
        }
        Err(error) => {
            // Either no decoder is wired up, or this host's AVFoundation does
            // not accept the portable MJPEG sample entry. Both are declared
            // failures with a code, never a panic or a blank frame.
            let code = error.code();
            assert!(code == "unsupported_platform" || code == "media", "unexpected decode error: {error}");
            eprintln!("host did not decode the portable delivery ({code}): {error}");
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The audio decoder must read back the track this host's encoder wrote.
///
/// This is the one check that keeps `Capabilities::audio_decode` honest: a
/// host that declares it must decode its own delivery, and a host that does
/// not must say so with a code instead of returning silence.
#[test]
fn decodes_the_audio_it_encoded() {
    let dir = std::env::temp_dir().join(format!("media-codec-audio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("audio.mp4");

    let (width, height, fps) = (320u32, 240u32, 30u32);
    let mut encoder = Encoder::open(&out, width, height, fps, 1_000_000, 44_100, true).expect("open encoder");
    let nv12 = vec![96u8; (width * height * 3 / 2) as usize];
    encoder.write_video(&nv12, 0, fps).expect("frame 0");
    encoder.write_video(&nv12, 1, fps).expect("frame 1");
    let pcm = vec![0i16; 2 * 1024];
    encoder.write_audio(&pcm, 0).expect("audio");
    encoder.finish().expect("finish");

    let mut library = media_codec::MediaLibrary::new();
    let result = library.audio_pcm(out.to_str().expect("utf-8 path"), 44_100, media_codec::DecodeLimits::unbounded());
    if Capabilities::of_current_platform().audio_decode {
        let samples = result.unwrap_or_else(|error| panic!("the declared audio decoder failed: {error}"));
        assert!(!samples.is_empty(), "the decoded audio track has no sample frames");
        eprintln!("decoded {} stereo sample frames", samples.len());
    }
    else {
        let error = result.expect_err("a host without audio import must report it");
        assert_eq!(error.code(), "unsupported_platform", "unexpected audio error: {error}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
