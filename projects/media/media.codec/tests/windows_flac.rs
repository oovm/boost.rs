#![cfg(windows)]

use media_codec::Encoder;
use std::{path::PathBuf, process::Command};

struct Output(PathBuf);

impl Drop for Output {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
#[ignore = "requires Windows native FLAC in MP4 and independent FFmpeg tools"]
fn native_flac_preserves_pcm_and_frame_timestamps_across_chunks() {
    let probe = std::env::var_os("OPENX_TEST_FFPROBE").expect("set OPENX_TEST_FFPROBE");
    let ffmpeg = std::env::var_os("OPENX_TEST_FFMPEG").expect("set OPENX_TEST_FFMPEG");
    for rate in [44_100_u32, 48_000] {
        let total = rate as usize * 2 + 123;
        let pcm: Vec<i16> = (0..total).flat_map(|i| {
            let tone = ((i * 37) % 8192) as i16 - 4096;
            [tone, -tone / 2]
        }).collect();
        let expected: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        for (case, chunks) in [
            ("seconds", [rate as usize, rate as usize, 123, 0]),
            ("blocks", [4096, 9001, 521, total - 13_618]),
        ] {
            let file = Output(std::env::temp_dir().join(format!("media-codec-flac-{rate}-{case}-{}.mp4", std::process::id())));
            let mut encoder = Encoder::open_with_audio_codec(
                &file.0,
                64,
                64,
                media_types::TimeBase::from_fps(24),
                2_000_000,
                rate,
                true,
                Some("flac"),
            )
            .unwrap();
            let mut video = vec![128; 64 * 64 * 3 / 2];
            video[..64 * 64].fill(32);
            let mut start = 0;
            let mut frame = 0;
            for size in chunks.into_iter().filter(|&size| size != 0) {
                let end = start + size;
                while frame as usize * (rate as usize) < end * 24 {
                    encoder.write_video(&video, frame).unwrap();
                    frame += 1;
                }
                encoder.write_audio(&pcm[start * 2..end * 2], start as u64).unwrap();
                start = end;
            }
            encoder.finish().unwrap();
            let decoded = Command::new(&ffmpeg).args(["-v", "error", "-i"]).arg(&file.0)
                .args(["-map", "0:a:0", "-f", "s16le", "-"]).output().unwrap();
            assert!(decoded.status.success(), "{}", String::from_utf8_lossy(&decoded.stderr));
            assert_eq!(decoded.stdout.len(), expected.len(), "{rate}/{case}: PCM byte count");
            assert!(decoded.stdout == expected, "{rate}/{case}: PCM changed");
            let frames = Command::new(&probe).args(["-v", "error", "-select_streams", "a:0", "-show_frames",
                "-show_entries", "frame=pts,nb_samples", "-of", "csv=p=0"]).arg(&file.0).output().unwrap();
            assert!(frames.status.success(), "{}", String::from_utf8_lossy(&frames.stderr));
            let mut next = 0_u64;
            for line in std::str::from_utf8(&frames.stdout).unwrap().lines() {
                let (pts, samples) = line.split_once(',').unwrap();
                let pts: u64 = pts.parse().unwrap();
                assert!(pts.abs_diff(next) <= 1, "{rate}/{case}: expected PTS {next}, got {pts}");
                next += samples.parse::<u64>().unwrap();
            }
            assert_eq!(next, total as u64, "{rate}/{case}: decoded frame count");
            eprintln!("native FLAC {rate}/{case}: {next} stereo frames match");
        }
    }
}
