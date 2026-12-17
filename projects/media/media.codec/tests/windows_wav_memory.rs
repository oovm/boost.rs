#![cfg(windows)]

use data_binary_wav::parse_wav_pcm16;
use media_codec::{DecodeLimits, MediaLibrary};
use std::{fs, io::{BufWriter, Write}, path::{Path, PathBuf}, process::Command, time::Instant};
use windows::Win32::System::{
    ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
    Threading::GetCurrentProcess,
};

const RATE: u32 = 48_000;
const WINDOW: usize = 36_000;
const FIXTURE: &str = "OPENX_WAV_MEMORY_FIXTURE";
const MODE: &str = "OPENX_WAV_MEMORY_MODE";
const COMPRESSED_TEST: &str = "long_compressed_seek_vs_full_decode";

fn sample(frame: usize) -> i16 {
    ((frame * 37) % 32_749) as i16 - 16_000
}

fn make_fixture(path: &Path, frames: usize) {
    let len = (frames * 4) as u32;
    let mut out = BufWriter::new(fs::File::create(path).unwrap());
    out.write_all(b"RIFF").unwrap();
    out.write_all(&(len + 36).to_le_bytes()).unwrap();
    out.write_all(b"WAVEfmt ").unwrap();
    out.write_all(&16_u32.to_le_bytes()).unwrap();
    for field in [1_u16, 2] {
        out.write_all(&field.to_le_bytes()).unwrap();
    }
    out.write_all(&RATE.to_le_bytes()).unwrap();
    out.write_all(&(RATE * 4).to_le_bytes()).unwrap();
    for field in [4_u16, 16] {
        out.write_all(&field.to_le_bytes()).unwrap();
    }
    out.write_all(b"data").unwrap();
    out.write_all(&len.to_le_bytes()).unwrap();
    let mut block = [0; 16_384];
    for start in (0..frames).step_by(block.len() / 4) {
        let count = (frames - start).min(block.len() / 4);
        for (offset, pair) in block[..count * 4].chunks_exact_mut(4).enumerate() {
            let s = sample(start + offset);
            pair[..2].copy_from_slice(&s.to_le_bytes());
            pair[2..].copy_from_slice(&(-s).to_le_bytes());
        }
        out.write_all(&block[..count * 4]).unwrap();
    }
    out.flush().unwrap();
}

fn peak_kib() -> usize {
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS { cb: size, ..Default::default() };
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) }.unwrap();
    counters.PeakWorkingSetSize / 1024
}

fn verify(samples: &[[f32; 2]], start: usize) {
    assert_eq!(samples.len(), WINDOW);
    for (offset, actual) in samples.iter().enumerate() {
        let expected = f32::from(sample(start + offset)) / 32768.0;
        assert_eq!(*actual, [expected, -expected]);
    }
}

fn measure(path: &Path, mode: &str) {
    let frames = (path.metadata().unwrap().len() as usize - 44) / 4;
    if mode == "resampled" {
        measure_resampled(path, frames);
        return;
    }
    let start = frames - WINDOW - 11;
    let baseline = peak_kib();
    let t = Instant::now();
    let elapsed = if mode == "window" {
        let mut library = MediaLibrary::new();
        let mut source = library.open_audio(path.to_str().unwrap(), RATE, DecodeLimits::project_default()).unwrap();
        assert_eq!(source.frame_count(), frames);
        let samples = source.read_frames(start..start + WINDOW).unwrap();
        let elapsed = t.elapsed();
        verify(&samples, start);
        verify(&source.read_frames(17..17 + WINDOW).unwrap(), 17);
        elapsed
    } else {
        assert_eq!(mode, "full");
        let bytes = fs::read(path).unwrap();
        let wav = parse_wav_pcm16(&bytes).unwrap();
        let elapsed = t.elapsed();
        assert_eq!(wav.frames.len(), frames);
        verify(&wav.frames[start..start + WINDOW], start);
        verify(&wav.frames[17..17 + WINDOW], 17);
        elapsed
    };
    println!("{mode} frames={frames} first_ms={:.3} baseline_kib={baseline} peak_kib={}", elapsed.as_secs_f64() * 1000.0, peak_kib());
}

fn measure_resampled(path: &Path, input_frames: usize) {
    const OUTPUT_RATE: u32 = 44_100;
    const CHUNK: usize = OUTPUT_RATE as usize / 4;
    const CHUNKS: usize = 80;
    let frames = (input_frames as u64 * u64::from(OUTPUT_RATE)).div_ceil(u64::from(RATE)) as usize;
    let window = CHUNK * 3;
    let start = frames - window - 11;
    let baseline = peak_kib();
    let t = Instant::now();
    let mut library = MediaLibrary::new();
    let mut source = library.open_audio(path.to_str().unwrap(), OUTPUT_RATE, DecodeLimits::project_default()).unwrap();
    assert_eq!(source.frame_count(), frames);
    let first = source.read_frames(start..start + window).unwrap().into_owned();
    let first_elapsed = t.elapsed();
    assert!(first.iter().any(|sample| sample[0].abs() > 0.1));
    assert!(first.iter().all(|sample| sample[0].is_finite() && sample[0] == -sample[1]));
    let middle = start - CHUNK * CHUNKS;
    let t = Instant::now();
    for at in (middle..start).step_by(CHUNK) {
        let samples = source.read_frames(at..at + CHUNK).unwrap();
        assert_eq!(samples.len(), CHUNK);
        std::hint::black_box(samples.as_ref());
    }
    let throughput = (CHUNK * CHUNKS) as f64 / f64::from(OUTPUT_RATE) / t.elapsed().as_secs_f64();
    for (offset, expected) in first.chunks_exact(CHUNK).enumerate().rev() {
        let at = start + offset * CHUNK;
        assert_eq!(source.read_frames(at..at + CHUNK).unwrap().as_ref(), expected);
    }
    println!("resampled frames={frames} first_ms={:.3} baseline_kib={baseline} peak_kib={} throughput_x={throughput:.2}",
        first_elapsed.as_secs_f64() * 1000.0, peak_kib());
}

#[test]
#[ignore = "measures Windows process working set; run on demand"]
fn long_pcm16_wav_seek_vs_full_decode() {
    if let Some(path) = std::env::var_os(FIXTURE) {
        measure(Path::new(&path), &std::env::var(MODE).unwrap());
        return;
    }

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let file = Fixture(std::env::temp_dir().join(format!("openx-wav-memory-{}.wav", std::process::id())));
    for seconds in [60, 900] {
        make_fixture(&file.0, RATE as usize * seconds);
        for mode in ["window", "full", "resampled"] {
            let result = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "long_pcm16_wav_seek_vs_full_decode", "--nocapture"])
                .env(FIXTURE, &file.0)
                .env(MODE, mode)
                .output()
                .unwrap();
            let output = String::from_utf8_lossy(&result.stdout);
            assert!(result.status.success(), "{output}{}", String::from_utf8_lossy(&result.stderr));
            println!("{}", output.lines().find(|line| line.starts_with(mode)).unwrap());
        }
    }
}

fn compressed_measure(path: &Path, mode: &str) {
    use std::time::Duration;
    let path = path.to_str().unwrap();
    let mut media = MediaLibrary::new();
    let limits = DecodeLimits::project_default();
    let baseline = peak_kib();
    let start = Instant::now();
    if mode == "cancel" {
        let deadline = start + Duration::from_millis(100);
        let result = media.open_audio_with_cancel(path, RATE, limits, &|| Instant::now() >= deadline);
        let elapsed = deadline.elapsed();
        assert_eq!(result.err().expect("expected cancellation").code(), "cancelled");
        println!("cancel delay_ms={:.3} baseline_kib={baseline} peak_kib={}", elapsed.as_secs_f64() * 1000.0, peak_kib());
        return;
    }

    let (frames, prepared, read, tail, head) = if mode == "spool" {
        let mut source = media.open_audio(path, RATE, limits).unwrap();
        let frames = source.frame_count();
        let prepared = start.elapsed();
        let read = Instant::now();
        let tail = source.read_frames(frames - WINDOW..frames).unwrap().into_owned();
        let read = read.elapsed();
        let head = source.read_frames(17..17 + WINDOW).unwrap().into_owned();
        assert_eq!(source.read_frames(frames - WINDOW..frames).unwrap().as_ref(), tail);
        (frames, prepared, read, tail, head)
    } else {
        assert_eq!(mode, "ram");
        let pcm = media.audio_pcm(path, RATE, limits).unwrap();
        let frames = pcm.len();
        let prepared = start.elapsed();
        let read = Instant::now();
        let tail = pcm[frames - WINDOW..].to_vec();
        let read = read.elapsed();
        let head = pcm[17..17 + WINDOW].to_vec();
        (frames, prepared, read, tail, head)
    };
    assert!(frames.abs_diff(900 * RATE as usize) < RATE as usize);
    assert!(head.iter().chain(&tail).any(|s| s[0].abs() > 0.01));
    let digest = tail.iter().chain(&head).flatten().fold(0xcbf2_9ce4_8422_2325_u64, |hash, sample| {
        (hash ^ u64::from(sample.to_bits())).wrapping_mul(0x100_0000_01b3)
    });
    println!("{mode} frames={frames} prepare_ms={:.3} read_ms={:.3} baseline_kib={baseline} peak_kib={} digest={digest:016x}",
        prepared.as_secs_f64() * 1000.0, read.as_secs_f64() * 1000.0, peak_kib());
}

#[test]
#[ignore = "requires FFmpeg and measures Windows process working set"]
fn long_compressed_seek_vs_full_decode() {
    if let Some(path) = std::env::var_os(FIXTURE) {
        compressed_measure(Path::new(&path), &std::env::var(MODE).unwrap());
        return;
    }
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
    }
    let ffmpeg = std::env::var_os("OPENX_TEST_FFMPEG").expect("set OPENX_TEST_FFMPEG");
    for (ext, codec) in [("m4a", "aac"), ("mp3", "libmp3lame")] {
        let file = Fixture(std::env::temp_dir().join(format!("openx-compressed-memory-{}.{ext}", std::process::id())));
        let result = Command::new(&ffmpeg).args(["-v", "error", "-y", "-f", "lavfi", "-i",
            "aevalsrc=0.2*sin(2*PI*317*t)|0.3*sin(2*PI*563*t):s=48000:d=900", "-c:a", codec, "-b:a", "192k"])
            .arg(&file.0).output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let mut digest = None;
        for mode in ["spool", "ram", "cancel"] {
            let result = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", COMPRESSED_TEST, "--nocapture"])
                .env(FIXTURE, &file.0).env(MODE, mode).output().unwrap();
            let output = String::from_utf8_lossy(&result.stdout);
            assert!(result.status.success(), "{output}{}", String::from_utf8_lossy(&result.stderr));
            let line = output.lines().find(|line| line.starts_with(mode)).unwrap();
            println!("{ext} {line}");
            if mode != "cancel" {
                let value = line.rsplit_once("digest=").unwrap().1;
                if let Some(expected) = &digest { assert_eq!(value, expected); }
                else { digest = Some(value.to_owned()); }
            }
        }
    }
}
