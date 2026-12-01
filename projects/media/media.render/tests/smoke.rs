//! The media smoke gate.
//!
//! This is the only media test left in Boost after the detailed suites moved
//! down to the product repositories. It stays deliberately short and local:
//! no network, no real GPU, no host font package, no large corpus. It covers
//! one minimal success path (paint, synthesize, encode) and one required
//! failure path (a project that cannot be read).

use std::path::PathBuf;

use media_render::render::{RenderOptions, render_project, render_project_with};

fn out_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("media-smoke");
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// A four-frame film with a procedural background, a glow and a synthesized
/// bed. Shapes only: no glyphs, so the gate does not depend on host fonts.
#[test]
fn renders_a_tiny_film_with_a_bed() {
    let out = out_dir().join("smoke.mp4");
    let film = serde_json::json!({
        "width": 64, "height": 64, "fps": 10, "duration_frames": 4,
        "scenes": [{
            "start": 0, "duration": 4,
            "background": { "kind": "v-gradient", "colors": ["#05070f", "#7aa2ff"] },
            "items": [
                { "kind": "glow", "at": 0, "dur": 4, "x": 0.5, "y": 0.5,
                  "radius": 0.3, "color": "#ffffff", "intensity": 1.0 }
            ]
        }],
        "audio": { "sfx": [{ "at": 0, "kind": "tick", "volume": 0.9 }] }
    });
    let stats = render_project(&film.to_string(), &out, &mut |_, _| {}).expect("smoke render");
    assert_eq!(stats.frames, 4);
    assert!(stats.audio, "the smoke film carries a synthesized bed");
    let level = stats.audio_level.expect("the bed is measured");
    assert!(level.peak_db > -60.0, "bed too quiet: {} dBFS", level.peak_db);
    assert!(std::fs::metadata(&out).expect("output").len() > 100, "the delivery is not empty");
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
