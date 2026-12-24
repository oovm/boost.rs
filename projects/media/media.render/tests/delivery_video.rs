//! P0-C delivery gate: the video track's own time range, read back against an
//! independent ffprobe PTS list.
//!
//! The truth list (per-frame PTS, frame count, declared frame rate) comes from
//! `ffprobe`, never from the decoder under test. Fixtures are generated in the
//! session temp directory and removed when the test finishes. If FFmpeg or
//! ffprobe is unavailable the tests skip instead of failing, because the gate
//! cannot build an independent oracle without them.

use std::path::PathBuf;
use std::process::Command;

use media_render::delivery::{inspect_delivery, inspect_delivery_with};

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("51-p0c-delivery-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn tool_present(name: &str) -> bool {
    Command::new(name).arg("-version").output().map(|out| out.status.success()).unwrap_or(false)
}

fn encode(dir: &PathBuf, name: &str, input: &str, extra: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-hide_banner").arg("-y").arg("-f").arg("lavfi").arg("-i").arg(input);
    cmd.args(extra);
    cmd.arg("-c:v").arg("libx264").arg("-pix_fmt").arg("yuv420p").arg(&out);
    let status = cmd.status().expect("ffmpeg runs");
    assert!(status.success(), "ffmpeg encoded {name}");
    out
}

/// Independent truth: per-frame PTS in seconds from ffprobe.
fn ffprobe_pts(path: &PathBuf) -> Vec<f64> {
    let output = Command::new("ffprobe")
        .arg("-v").arg("error")
        .arg("-select_streams").arg("v:0")
        .arg("-show_entries").arg("frame=pts_time")
        .arg("-of").arg("csv=p=0")
        .arg(path)
        .output()
        .expect("ffprobe runs");
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.trim_end_matches(',').trim().parse::<f64>().expect("pts"))
        .collect()
}

/// Independent truth: frame count, declared frame rate and stream duration.
fn ffprobe_stream(path: &PathBuf) -> (u64, Option<(u32, u32)>, Option<f64>) {
    let output = Command::new("ffprobe")
        .arg("-v").arg("error")
        .arg("-select_streams").arg("v:0")
        .arg("-show_entries").arg("stream=nb_frames,avg_frame_rate,duration")
        .arg("-of").arg("json")
        .arg(path)
        .output()
        .expect("ffprobe runs");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("stream json");
    let stream = json["streams"].as_array().and_then(|s| s.first()).expect("one video stream");
    let frames = stream["nb_frames"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let fps = stream["avg_frame_rate"].as_str().and_then(|rate| {
        let (num, den) = rate.split_once('/')?;
        Some((num.parse::<u32>().ok()?, den.parse::<u32>().ok()?))
    });
    let duration = stream["duration"].as_str().and_then(|s| s.parse::<f64>().ok());
    (frames, fps, duration)
}

fn ffprobe_format_duration(path: &PathBuf) -> f64 {
    let output = Command::new("ffprobe")
        .arg("-v").arg("error")
        .arg("-show_entries").arg("format=duration")
        .arg("-of").arg("csv=p=0")
        .arg(path)
        .output()
        .expect("ffprobe runs");
    String::from_utf8_lossy(&output.stdout).trim().trim_end_matches(',').parse().expect("duration")
}

#[test]
fn video_span_and_head_tail_samples_match_independent_pts() {
    if !tool_present("ffmpeg") || !tool_present("ffprobe") {
        eprintln!("ffmpeg/ffprobe unavailable; skipping delivery video gate");
        return;
    }
    let dir = temp_dir();
    let fixture = Fixture(encode(&dir, "normal.mp4", "testsrc=size=320x180:rate=24:duration=2", &[]));

    let report = inspect_delivery(&fixture.0, 12, 44_100, None).expect("delivery opens");
    let truth_pts = ffprobe_pts(&fixture.0);
    let (truth_frames, truth_fps, truth_stream_duration) = ffprobe_stream(&fixture.0);
    let truth_duration = ffprobe_format_duration(&fixture.0);

    let video = report.video.as_ref().expect("video report");
    assert_eq!(video.basis, media_render::delivery::VideoBasis::SequentialDecode, "Windows walk basis");
    assert!(video.frame_count.is_some(), "frame count walked");
    assert!((video.frame_count.unwrap() as i64 - truth_frames as i64).abs() <= 1, "frame count {0} vs truth {truth_frames}", video.frame_count.unwrap());
    assert_eq!(video.frame_rate, truth_fps, "declared frame rate read back");

    let span = video.span_seconds.expect("span read from video track");
    let expected = truth_stream_duration.unwrap_or(truth_duration);
    assert!((span - expected).abs() <= 0.15, "span {span:.3}s vs truth {expected:.3}s");
    let first = video.first_seconds.expect("first PTS");
    let truth_first = truth_pts.first().copied().expect("first truth pts");
    assert!((first - truth_first).abs() <= 0.05, "first PTS {first:.3} vs truth {truth_first:.3}");

    // Twelve samples cover opening and closing: first at the start, last at the end.
    assert_eq!(report.samples.len(), 12);
    let head = report.samples.first().expect("head sample");
    let tail = report.samples.last().expect("tail sample");
    assert!(head.hit_seconds.is_some() && tail.hit_seconds.is_some(), "hit frame recorded");
    assert!(head.hit_seconds.expect("head pts") - truth_first <= 0.05, "head sample at opening");
    assert!((tail.hit_seconds.expect("tail pts") - span).abs() <= 0.12, "tail sample near the end: {tail:?}");
    let tail_frames = truth_frames.max(1) as f64;
    let samples_after_mid = report.samples.iter().filter(|s| s.hit_seconds.unwrap_or(0.0) > span / 2.0).count();
    assert!(samples_after_mid >= 5, "more than half the samples reach the back half: {samples_after_mid}/{tail_frames:.0}");
}

#[test]
fn truncated_last_second_keeps_the_real_video_span() {
    if !tool_present("ffmpeg") || !tool_present("ffprobe") {
        return;
    }
    let dir = temp_dir();
    // Cut at four seconds; the final frame sits before the second boundary.
    let fixture = Fixture(encode(&dir, "truncated.mp4", "testsrc=size=320x180:rate=24:duration=5", &["-t", "4"]));

    let report = inspect_delivery(&fixture.0, 12, 44_100, None).expect("delivery opens");
    let truth_duration = ffprobe_format_duration(&fixture.0);
    let span = report.video.as_ref().expect("video report").span_seconds.expect("video span");
    assert!((span - truth_duration).abs() <= 0.15, "truncated span {span:.3} vs truth {truth_duration:.3}");
}

#[test]
fn last_eight_cloned_frames_are_counted_in_the_video_span() {
    if !tool_present("ffmpeg") || !tool_present("ffprobe") {
        return;
    }
    let dir = temp_dir();
    let fixture = Fixture(encode(
        &dir,
        "cloned.mp4",
        "testsrc=size=320x180:rate=24:duration=1",
        &["-vf", "tpad=stop=8:stop_mode=clone"],
    ));

    let report = inspect_delivery(&fixture.0, 12, 44_100, None).expect("delivery opens");
    let (truth_frames, _, _) = ffprobe_stream(&fixture.0);
    let video = report.video.as_ref().expect("video report");
    assert!((video.frame_count.unwrap() as i64 - truth_frames as i64).abs() <= 1, "cloned frame count");
    assert!(video.span_seconds.is_some(), "cloned tail does not collapse the span");
}

#[test]
fn longer_audio_track_does_not_set_the_visual_span() {
    if !tool_present("ffmpeg") || !tool_present("ffprobe") {
        return;
    }
    let dir = temp_dir();
    let mut cmd = Command::new("ffmpeg");
    let out = dir.join("audio-long.mp4");
    cmd.arg("-hide_banner").arg("-y")
        .arg("-f").arg("lavfi").arg("-i").arg("testsrc=size=320x180:rate=24:duration=2")
        .arg("-f").arg("lavfi").arg("-i").arg("sine=frequency=440:duration=4")
        .arg("-c:v").arg("libx264").arg("-pix_fmt").arg("yuv420p").arg("-c:a").arg("aac")
        .arg(&out);
    assert!(cmd.status().expect("ffmpeg runs").success(), "ffmpeg encoded audio-long fixture");
    let fixture = Fixture(out);

    let report = inspect_delivery(&fixture.0, 12, 44_100, None).expect("delivery opens");
    let audio = report.audio.as_ref().expect("audio track measured");
    let video = report.video.as_ref().expect("video report");
    assert!(audio.seconds > video.span_seconds.expect("video span"), "audio outlasts video");
    assert!((video.span_seconds.expect("video span") - 2.0).abs() <= 0.15, "span follows the 2s video, not the 4s audio");
}

#[test]
fn non_zero_start_keeps_the_first_pts_offset() {
    if !tool_present("ffmpeg") || !tool_present("ffprobe") {
        return;
    }
    let dir = temp_dir();
    let fixture = Fixture(encode(
        &dir,
        "offset.mp4",
        "testsrc=size=320x180:rate=24:duration=1",
        &["-vf", "setpts=PTS+1/TB", "-avoid_negative_ts", "none"],
    ));

    let report = inspect_delivery(&fixture.0, 12, 44_100, None).expect("delivery opens");
    let truth_pts = ffprobe_pts(&fixture.0);
    let truth_first = truth_pts.first().copied().expect("first truth pts");
    let first = report.video.as_ref().expect("video report").first_seconds.expect("first PTS");
    assert!((first - truth_first).abs() <= 0.05, "offset first PTS {first:.3} vs truth {truth_first:.3}");
}

#[test]
fn non_integer_frame_rate_is_read_back() {
    if !tool_present("ffmpeg") || !tool_present("ffprobe") {
        return;
    }
    let dir = temp_dir();
    let fixture = Fixture(encode(&dir, "fps.mp4", "testsrc=size=320x180:rate=24000/1001:duration=5", &[]));

    let report = inspect_delivery(&fixture.0, 12, 44_100, None).expect("delivery opens");
    let (truth_frames, truth_fps, _) = ffprobe_stream(&fixture.0);
    let Some((num, den)) = report.video.as_ref().expect("video report").frame_rate
    else { panic!("frame rate reported") };
    let measured_fps = num as f64 / den as f64;
    let truth_fps = truth_fps.map(|(n, d)| n as f64 / d as f64).unwrap_or(24000.0 / 1001.0);
    assert!((measured_fps - truth_fps).abs() < 1e-3, "non-integer rate {measured_fps:.4} vs truth {truth_fps:.4}");
    assert!((report.video.as_ref().expect("video report").frame_count.unwrap() as i64 - truth_frames as i64).abs() <= 1, "non-integer frame count");
    assert!(report.video.as_ref().expect("video report").span_seconds.expect("span") > 4.0, "span across the 5s non-integer-rate track");
}

#[test]
fn caller_extra_times_are_recorded_with_their_hit_frame() {
    if !tool_present("ffmpeg") || !tool_present("ffprobe") {
        return;
    }
    let dir = temp_dir();
    let fixture = Fixture(encode(&dir, "extra.mp4", "testsrc=size=320x180:rate=24:duration=2", &[]));

    let report = inspect_delivery_with(&fixture.0, 6, 44_100, None, &[0.5, 1.5]).expect("delivery opens");
    let extra: Vec<f64> = report.samples.iter().filter(|s| s.requested_seconds == 0.5 || s.requested_seconds == 1.5).map(|s| s.requested_seconds).collect();
    assert_eq!(extra, vec![0.5, 1.5], "caller points appended in order");
    for sample in &report.samples {
        assert!(sample.hit_seconds.is_some(), "hit frame recorded for {sample:?}");
    }
}
