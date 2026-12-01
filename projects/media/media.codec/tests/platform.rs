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
    assert_eq!(caps.image_decode, cfg!(windows) || cfg!(target_os = "macos"));
    assert_eq!(caps.h264_encode, cfg!(windows) || cfg!(target_os = "macos"));
    assert_eq!(caps.video_decode, cfg!(windows));
    assert_eq!(caps.audio_decode, cfg!(windows));
    assert_eq!(caps.aac_encode, cfg!(windows));
}

/// Encode two NV12 frames and one chunk of stereo PCM through whichever
/// system backend this host wired up, then check the container is real.
#[test]
fn encodes_a_short_delivery_on_this_host() {
    let dir = std::env::temp_dir().join(format!("media-codec-platform-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("platform.mp4");

    let (width, height, fps) = (320u32, 240u32, 30u32);
    let mut encoder = Encoder::open(&out, width, height, fps, 1_000_000, 44_100, true).expect("open encoder");
    let audio_codec = encoder.audio_codec().to_string();

    let nv12 = vec![128u8; (width * height * 3 / 2) as usize];
    encoder.write_video(&nv12, 0, fps).expect("frame 0");
    encoder.write_video(&nv12, 1, fps).expect("frame 1");
    let pcm = vec![0i16; 1024];
    encoder.write_audio(&pcm, 0).expect("audio");
    encoder.finish().expect("finish");

    let bytes = std::fs::metadata(&out).expect("delivery exists").len();
    assert!(bytes > 0, "the delivery is empty");
    assert!(!audio_codec.is_empty(), "the container declares no audio codec");

    #[cfg(windows)]
    assert!(audio_codec == "aac" || audio_codec == "flac", "windows negotiated {audio_codec}");
    #[cfg(target_os = "macos")]
    assert_eq!(audio_codec, "pcm", "macOS has no system AAC encoder wired up");
    #[cfg(not(any(windows, target_os = "macos")))]
    assert_eq!(audio_codec, "pcm", "the portable backend writes PCM");

    let _ = std::fs::remove_dir_all(&dir);
}
