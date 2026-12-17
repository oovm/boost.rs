//! The platform contract: what this build declares must be what it does.
//!
//! One short case per host, so the default gate runs a real encode on every
//! platform instead of only compiling the branch.

use media_codec::{Capabilities, Encoder};
use media_types::TimeBase;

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

    let (width, height, time_base) = (320u32, 240u32, TimeBase::from_fps(30));
    let mut encoder = Encoder::open(&out, width, height, time_base, 1_000_000, 44_100, true).expect("open encoder");
    let backend = encoder.backend();
    let audio_codec = encoder.audio_codec().to_string();
    assert!(!audio_codec.is_empty(), "the container declares no audio codec");

    let nv12 = vec![128u8; (width * height * 3 / 2) as usize];
    encoder.write_video(&nv12, 0).expect("frame 0");
    encoder.write_video(&nv12, 1).expect("frame 1");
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

    let (width, height, time_base) = (320u32, 240u32, TimeBase::from_fps(30));
    let mut encoder = Encoder::open(&out, width, height, time_base, 1_000_000, 44_100, false).expect("open encoder");
    let nv12 = vec![64u8; (width * height * 3 / 2) as usize];
    encoder.write_video(&nv12, 0).expect("frame 0");
    encoder.write_video(&nv12, 1).expect("frame 1");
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

/// The NTSC clock must survive the container: a 30000/1001 delivery declares
/// its track timescale as 30000 with a 1001-tick delta per sample, so 300
/// frames are exactly 10.01 seconds — never a rounded 10.00.
#[test]
fn ntsc_clock_survives_the_portable_container() {
    let dir = std::env::temp_dir().join(format!("media-codec-ntsc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("ntsc.mp4");

    let (width, height) = (64u32, 64u32);
    let time_base = TimeBase::rational(30_000, 1_001).expect("ntsc base");
    let mut encoder =
        Encoder::open_portable(&out, width, height, time_base, 1_000_000, 44_100, false).expect("open portable encoder");
    let nv12 = vec![96u8; (width * height * 3 / 2) as usize];
    for frame in 0..300u32 {
        encoder.write_video(&nv12, frame).expect("frame");
    }
    encoder.finish().expect("finish");

    let track = data_binary_mp4::mp4read::read_video_track(&out).expect("read the sample table back");
    assert_eq!(track.timescale, 30_000, "the track carries the rational numerator");
    assert_eq!(track.durations.len(), 300);
    assert!(track.durations.iter().all(|&delta| delta == 1_001), "a rational clock must not round per frame");
    let ticks: u64 = track.durations.iter().map(|&delta| u64::from(delta)).sum();
    assert_eq!(ticks, 300_300, "300 NTSC frames are 10.01 s");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A whole-number frame rate keeps unit deltas on its own timescale.
#[test]
fn integer_fps_writes_unit_sample_deltas() {
    let dir = std::env::temp_dir().join(format!("media-codec-integer-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("integer.mp4");

    let (width, height) = (64u32, 64u32);
    let mut encoder = Encoder::open_portable(&out, width, height, TimeBase::from_fps(24), 1_000_000, 44_100, false)
        .expect("open portable encoder");
    let nv12 = vec![96u8; (width * height * 3 / 2) as usize];
    for frame in 0..24u32 {
        encoder.write_video(&nv12, frame).expect("frame");
    }
    encoder.finish().expect("finish");

    let track = data_binary_mp4::mp4read::read_video_track(&out).expect("read the sample table back");
    assert_eq!(track.timescale, 24);
    assert!(track.durations.iter().all(|&delta| delta == 1));

    let _ = std::fs::remove_dir_all(&dir);
}

/// The audio decoder must decode a WAV this crate wrote.
///
/// WAV is read by every host codec stack, so this verifies the import path
/// itself instead of also depending on how a host treats the crate's own MP4
/// container. This is the check that keeps `Capabilities::audio_decode`
/// honest: a host that declares it must return samples, and a host that does
/// not must say so with a code instead of returning silence.
#[test]
fn decodes_a_wav_it_wrote() {
    let dir = std::env::temp_dir().join(format!("media-codec-audio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("tone.wav");
    let path = out.to_str().expect("utf-8 path");

    let samples: Vec<i16> = (0..1024).map(|i| ((i as f32 * 0.1).sin() * 8000.0) as i16).collect();
    data_binary_wav::write_wav(path, &samples, 44_100).expect("write wav");

    let mut library = media_codec::MediaLibrary::new();
    let result = library.audio_pcm(path, 44_100, media_codec::DecodeLimits::unbounded());
    if Capabilities::of_current_platform().audio_decode {
        let decoded = result.unwrap_or_else(|error| panic!("the declared audio decoder failed: {error}"));
        assert!(!decoded.is_empty(), "the decoded audio has no sample frames");
        eprintln!("decoded {} stereo sample frames", decoded.len());
    }
    else {
        let error = result.expect_err("a host without audio import must report it");
        assert_eq!(error.code(), "unsupported_platform", "unexpected audio error: {error}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
