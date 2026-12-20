//! The media smoke gate.
//!
//! This is the only media test left in Boost after the detailed suites moved
//! down to the product repositories. It stays deliberately short and local:
//! no network, no real GPU, no host font package, no large corpus. It covers
//! one minimal success path (synthesize and encode a delivery) and one
//! required failure path (a delivery that must not be written).

use std::path::PathBuf;

use media_render::{
    render::{RenderOptions, render_project_with},
    write_console_mix, write_sfx_catalogue, write_sfx_mix,
};
use media_synthesis::{Family, SfxMaster, SfxMix, SfxSpec};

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
/// the last event decides the length, a zero rate fails before writing, and a
/// declared master reports a delivery whose peak sits under its ceiling.
#[test]
fn encodes_a_layered_mix() {
    let out = out_dir().join("mix.wav");
    let mix = SfxMix::new().with(0.0, SfxSpec::new(Family::Impact, 0.2)).with(0.1, SfxSpec::new(Family::Sparkle, 0.2));
    let path = out.to_str().expect("utf-8 temp path");
    assert!(write_sfx_mix(&mix, path, 0).is_err(), "a zero rate must fail");
    assert!(write_sfx_mix(&mix, path, 44_100).expect("mix").is_none(), "未声明母带就没有报告");
    let bytes = std::fs::read(&out).expect("written wav");
    assert_eq!(&bytes[..4], b"RIFF");
    // 0.3 s of stereo PCM16 plus the 44-byte header: the offset second layer sets the end.
    assert_eq!(bytes.len(), 44 + 13_230 * 4, "the mix ran for the wrong length");

    let mastered = SfxMix { master: Some(SfxMaster::default()), ..mix };
    let report = write_sfx_mix(&mastered, path, 44_100).expect("mastered mix").expect("声明了母带就有报告");
    assert!(report.peak_db <= -0.9, "母带把真峰值压在上限之下: {}", report.peak_db);
    assert_eq!(std::fs::metadata(&out).expect("written wav").len() as usize, bytes.len(), "母带不改长度");
}

/// A delivery that cannot be produced must fail before anything is written.
#[test]
fn rejects_a_delivery_it_cannot_produce() {
    let dir = out_dir().join("rejected");
    let error = write_sfx_catalogue(dir.to_str().expect("utf-8 temp path"), 0).expect_err("a zero rate must fail");
    assert_eq!(error.code(), "invalid_input", "{error}");
}

/// 两条已渲染的分轨过一遍调音台，写出的仍是同一条可解码的交付；声明站不住
/// 时一个字节都不写。
#[test]
fn mixes_stems_through_the_console() {
    let dir = out_dir().join("console");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let bed = dir.join("bed.wav");
    let hit = dir.join("hit.wav");
    media_render::write_sfx(&SfxSpec::new(Family::Riser, 0.4), bed.to_str().expect("utf-8 temp path"), 44_100).expect("bed");
    media_render::write_sfx(&SfxSpec::new(Family::Impact, 0.2), hit.to_str().expect("utf-8 temp path"), 44_100).expect("hit");
    let quoted = |path: &std::path::Path| path.to_str().expect("utf-8 temp path").replace('\\', "/");
    let spec_text = format!(
        r#"{{"duration":0.6,"stems":[{{"src":"{}","track":"music"}},{{"src":"{}","track":"fx","at":0.1}}],"tracks":[{{"name":"music","gain":0.5}},{{"name":"fx","eq":[6.0,-6.0]}}],"buses":[{{"name":"drum","gain":0.8}}]}}"#,
        quoted(&bed),
        quoted(&hit)
    );
    let spec_value = data_text_json::data::parse_data(&spec_text).expect("console mix spec");
    let spec = <media_render::ConsoleMixSpec as data_model::FromData>::from_data(&spec_value).expect("console mix spec");
    let out = dir.join("mix.wav");
    let report = write_console_mix(&spec, out.to_str().expect("utf-8 temp path")).expect("console mix");
    assert_eq!(report.frames, (0.6 * 44_100.0) as usize, "混满声明的时长");
    assert!(report.master.is_none(), "未声明母带就没有报告");
    let bytes = std::fs::read(&out).expect("written wav");
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(bytes.len(), 44 + report.frames * 4, "立体声 PCM16 的长度");

    let broken = media_render::ConsoleMixSpec { tracks: Vec::new(), ..spec };
    let missing = dir.join("missing.wav");
    let error = write_console_mix(&broken, missing.to_str().expect("utf-8 temp path")).expect_err("分轨指向未声明的轨道");
    assert_eq!(error.code(), "invalid_input", "{error}");
    assert!(!missing.exists(), "被拒的混音不写文件");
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
