//! 人工配合的设备断开/恢复探针：周期性播放短音并报告总线状态。
//!
//! 用法：`audio_recovery_probe --seconds 30 --interval-ms 200 --freq 660`
//! 仅用于显式 opt-in 的硬件专项，不进默认回归。

use std::{io::Write, time::{Duration, Instant}};
use sparkle_audio::{AudioBus, Tone};

fn arg(args: &[String], name: &str, default: &str) -> String {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| default.to_string())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seconds: f32 = arg(&args, "--seconds", "30").parse().unwrap_or(30.0);
    let interval_ms: u64 = arg(&args, "--interval-ms", "200").parse().unwrap_or(200).max(20);
    let freq: f32 = arg(&args, "--freq", "660").parse().unwrap_or(660.0);
    let bus = AudioBus::try_open();
    let started = Instant::now();
    let mut tick = 0u64;
    while started.elapsed().as_secs_f32() < seconds {
        bus.play_tone(Tone::new(freq, 120, 0.12));
        let info = bus.device_info();
        let device = info.as_ref().map(|d| format!("{}:{}:{}:{}", d.name, d.channels, d.sample_rate, d.sample_format)).unwrap_or_else(|| "none".to_string());
        println!("RECOVERY_TICK ms={} tick={} opens={} muted={} device={}", started.elapsed().as_millis(), tick, bus.open_count(), bus.is_muted(), device);
        let _ = std::io::stdout().flush();
        tick += 1;
        std::thread::sleep(Duration::from_millis(interval_ms));
    }
    let info = bus.device_info();
    println!("RECOVERY_END ticks={} opens={} muted={} device={}", tick, bus.open_count(), bus.is_muted(), info.as_ref().map(|d| d.name.as_str()).unwrap_or("none"));
}
