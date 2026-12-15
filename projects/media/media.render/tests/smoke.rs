//! The media smoke gate.
//!
//! This is the only media test left in Boost after the detailed suites moved
//! down to the product repositories. It stays deliberately short and local:
//! no network, no real GPU, no host font package, no large corpus. It covers
//! one minimal success path (synthesize and encode a delivery) and one
//! required failure path (a delivery that must not be written).

use std::path::PathBuf;

use media_render::render::{RenderOptions, render_project_with};
use media_render::{write_sfx_catalogue, write_sfx_mix};
use media_synthesis::{Family, SfxMix, SfxSpec};

fn out_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("media-smoke-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// Synthesize the preset catalogue and encode it as WAV. This exercises the
/// shared synthesis and codec path the audio hosts consume without asking for
/// glyphs, a device or any downloaded asset.
#[test]
fn synthesizes_a_decodable_delivery() {
    let dir = out_dir().join("catalogue");
    let written = write_sfx_catalogue(dir.to_str().expect("utf-8 temp path"), 44_100).expect("catalogue");
    assert!(!written.is_empty(), "the catalogue is empty");
    for path in &written {
        let bytes = std::fs::read(path).expect("written wav");
        assert!(bytes.len() > 44, "{path} has no payload");
        assert_eq!(&bytes[..4], b"RIFF", "{path} is not a wav container");
    }
}

/// A layered mix reaches the same synthesis and codec path as a single spec:
/// the last event decides the length, and a zero rate fails before writing.
#[test]
fn encodes_a_layered_mix() {
    let out = out_dir().join("mix.wav");
    let mix = SfxMix::new()
        .with(0.0, SfxSpec::new(Family::Impact, 0.2))
        .with(0.1, SfxSpec::new(Family::Sparkle, 0.2));
    let path = out.to_str().expect("utf-8 temp path");
    assert!(write_sfx_mix(&mix, path, 0).is_err(), "a zero rate must fail");
    write_sfx_mix(&mix, path, 44_100).expect("mix");
    let bytes = std::fs::read(&out).expect("written wav");
    assert_eq!(&bytes[..4], b"RIFF");
    // 0.3 s of stereo PCM16 plus the 44-byte header: the offset second layer sets the end.
    assert_eq!(bytes.len(), 44 + 13_230 * 4, "the mix ran for the wrong length");
}

/// A delivery that cannot be produced must fail before anything is written.
#[test]
fn rejects_a_delivery_it_cannot_produce() {
    let dir = out_dir().join("rejected");
    let error = write_sfx_catalogue(dir.to_str().expect("utf-8 temp path"), 0).expect_err("a zero rate must fail");
    assert_eq!(error.code(), "invalid_input", "{error}");
}

/// A project that does not parse must fail before an artifact appears.
#[test]
fn rejects_a_project_it_cannot_read() {
    let out = out_dir().join("unreadable.mp4");
    let _ = std::fs::remove_file(&out);
    let error = render_project_with("{}", &out, &RenderOptions::default(), &mut |_, _| {}).expect_err("a broken project must fail");
    assert_eq!(error.code(), "invalid_scene", "{error}");
    assert!(!out.exists(), "a failed render publishes nothing");
}
