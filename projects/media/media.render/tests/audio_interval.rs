use media_codec::DecodeLimits;
use media_render::{
    AudioSelection,
    render::{FrameRange, RenderOptions, open_audio_audition, render_audio_with},
};
use data_model::data_json as json;

#[test]
fn dry_audition_matches_full_bed_at_absolute_offsets() {
    let dir = std::env::temp_dir().join(format!("media-audio-interval-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join("source.wav");
    let source: Vec<i16> = (0..44_100).map(|i| ((i % 1021) * 27 - 13_500) as i16).collect();
    data_binary_wav::write_wav(input.to_str().unwrap(), &source, 44_100).unwrap();
    let mut project = json!({
        "width": 320, "height": 180, "fps": 24, "duration_frames": 13,
        "scenes": [{"start": 0, "duration": 13}],
        "audio": {
            "bgm": {"volume": 0.12},
            "narration": {"wav": input, "delay_frames": 2, "volume": 0.25},
            "sfx": [{"at": 0, "onset": -0.02, "kind": "whoosh", "duration": 0.2}],
            "clips": [{"src": input, "at": 1, "offset_frames": 1,
                       "fade_in": 5, "fade_out": 5, "required": true}]
        }
    });
    let out = dir.join("mix.wav");
    let render = |project: &data_model::DataValue, range| {
        let frames = render_audio_with(&project.to_string(), &out, &RenderOptions { range, ..Default::default() }).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(bytes.len(), 44 + frames * 8);
        bytes[44..].to_vec()
    };
    let full = render(&project, None);
    assert!(full.iter().any(|&byte| byte != 0));
    for (start, end) in [(11, 13), (0, 1), (3, 5), (1, 2)] {
        let offset = |f: u32| (f as usize * 44_100 / 24) * 8;
        assert_eq!(render(&project, Some(FrameRange { start, end })), full[offset(start)..offset(end)], "{start}..{end}");
    }
    project["audio"]["narration"]["track"] = json!("voice");
    project["audio"]["clips"][0]["track"] = json!("music");
    project["audio"]["clips"][0]["dur"] = json!(6);
    project["audio"]["sfx"][0]["track"] = json!("key");
    let dry = render(&project, None);
    project["audio"]["mix"] = json!({
        "size": 0.5, "tail": 0.6,
        "tracks": [{"track": "music", "send": 0.7}, {"track": "voice", "duck": ["key", 12.0]}]
    });
    let mixed = render(&project, None);
    let offset = |f: u32| (f as usize * 44_100 / 24) * 8;
    let mut room_only = project.clone();
    room_only["audio"]["mix"]["tracks"][1].as_object_mut().unwrap().remove("duck");
    let room = render(&room_only, None);
    assert_ne!(room[offset(10)..offset(12)], dry[offset(10)..offset(12)], "room tail after the source clip");
    assert_ne!(mixed[offset(5)..offset(7)], room[offset(5)..offset(7)], "duck release after the dry key ends");
    for (start, end) in [(10, 12), (4, 6), (0, 2), (7, 8)] {
        assert_eq!(render(&project, Some(FrameRange { start, end })), mixed[offset(start)..offset(end)], "{start}..{end}");
    }
    let mut session = open_audio_audition(&project.to_string(), &AudioSelection::default(), DecodeLimits::project_default()).unwrap();
    assert_eq!(session.sample_rate(), 44_100);
    for (start, end, replay) in [(0, 4, 0), (8, 11, 4), (5, 7, 4), (11, 13, 11)] {
        let excerpt = session.audition(FrameRange { start, end }, &|| false).unwrap();
        assert_eq!(excerpt.processed, offset(replay) / 8..offset(end) / 8);
        let bytes: Vec<u8> = excerpt.samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        assert_eq!(bytes, mixed[offset(start)..offset(end)]);
    }
    assert!(session.audition(FrameRange { start: 12, end: 14 }, &|| false).is_err());
    let before = std::fs::read(&out).unwrap();
    project["audio"]["clips"][0]["src"] = json!(dir.join("missing.wav"));
    project["audio"]["clips"][0]["at"] = json!(12);
    let range = Some(FrameRange { start: 0, end: 1 });
    let error = render_audio_with(&project.to_string(), &out, &RenderOptions { range, ..Default::default() }).unwrap_err();
    assert!(error.to_string().contains("missing.wav"), "{error}");
    assert_eq!(std::fs::read(&out).unwrap(), before);
    std::fs::remove_file(input).unwrap();
    std::fs::remove_file(out).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
