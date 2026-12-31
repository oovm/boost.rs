//! Windows WASAPI loopback 采集探针：独立于播放进程记录默认输出设备的实际混音，
//! 输出每个时间窗的 RMS 与目标频率幅度，供安装态音频证据对齐使用。
//!
//! 用法：
//! `audio_loopback_probe --seconds 2.5 --out capture.json --ready ready.json --freqs 880,1320,660`

use std::{fs, path::PathBuf, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

fn value_after(args: &[String], name: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == name)?;
    args.get(index + 1).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seconds: f32 = value_after(&args, "--seconds").and_then(|v| v.parse().ok()).unwrap_or(2.5);
    let Some(out) = value_after(&args, "--out").map(PathBuf::from)
    else {
        eprintln!("usage: audio_loopback_probe --seconds <s> --out <json> [--ready <json>] [--freqs 880,1320,660] [--window-ms 40]");
        std::process::exit(2);
    };
    let ready = value_after(&args, "--ready").map(PathBuf::from);
    let window_ms: u32 = value_after(&args, "--window-ms").and_then(|v| v.parse().ok()).unwrap_or(40).max(10);
    let freqs: Vec<f32> = value_after(&args, "--freqs")
        .unwrap_or_else(|| "880,1320,660".to_string())
        .split(',')
        .filter_map(|item| item.trim().parse::<f32>().ok())
        .filter(|freq| *freq > 0.0)
        .collect();
    if freqs.is_empty() {
        eprintln!("--freqs 至少需要一个正频率");
        std::process::exit(2);
    }
    #[cfg(windows)]
    {
        if let Err(error) = run_windows(seconds.max(0.1), window_ms, &freqs, &out, ready.as_deref()) {
            eprintln!("loopback capture failed: {error}");
            std::process::exit(1);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (seconds, window_ms, &freqs, &out, ready);
        eprintln!("audio_loopback_probe 仅支持 Windows WASAPI");
        std::process::exit(2);
    }
}

#[cfg(windows)]
fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_millis() as u64).unwrap_or(0)
}

#[cfg(windows)]
fn run_windows(seconds: f32, window_ms: u32, freqs: &[f32], out: &PathBuf, ready: Option<&std::path::Path>) -> Result<(), String> {
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient, IAudioClient,
        IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};

    unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None::<&windows::core::IUnknown>, CLSCTX_ALL) }
        .map_err(|error| format!("CoCreateInstance(MMDeviceEnumerator): {error}"))?;
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .map_err(|error| format!("GetDefaultAudioEndpoint: {error}"))?;
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|error| format!("IMMDevice::Activate(IAudioClient): {error}"))?;
    let format_ptr = unsafe { client.GetMixFormat() }.map_err(|error| format!("GetMixFormat: {error}"))?;
    let format: WAVEFORMATEX = unsafe { *format_ptr };
    let channels = usize::from(format.nChannels);
    let sample_rate = format.nSamplesPerSec;
    let block_align = usize::from(format.nBlockAlign);
    let bits = format.wBitsPerSample;
    let format_tag = format.wFormatTag;
    let mut is_float = format_tag == 3;
    if format_tag == 0xFFFE && format.cbSize >= 22 {
        let extensible: WAVEFORMATEXTENSIBLE = unsafe { *(format_ptr as *const WAVEFORMATEXTENSIBLE) };
        let expected = windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
        let sub_format = unsafe { (std::ptr::addr_of!(extensible.SubFormat) as *const windows::core::GUID).read_unaligned() };
        is_float = sub_format == expected;
    }
    if channels == 0 || sample_rate == 0 || !is_float || bits != 32 || block_align != channels * 4 {
        unsafe { CoTaskMemFree(Some(format_ptr as *const core::ffi::c_void)); }
        return Err(format!(
            "unsupported mix format: tag=0x{:04x} channels={channels} rate={sample_rate} bits={bits} align={block_align} float={is_float}",
            format_tag
        ));
    }
    let init = unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, format_ptr, None) };
    unsafe { CoTaskMemFree(Some(format_ptr as *const core::ffi::c_void)); }
    init.map_err(|error| format!("IAudioClient::Initialize(loopback): {error}"))?;
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(|error| format!("GetService(IAudioCaptureClient): {error}"))?;
    let started_unix_ms = unix_ms();
    let started = Instant::now();
    let qpc_calibration = {
        let mut qpc = 0i64;
        let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceCounter(&mut qpc) };
        (started_unix_ms as f64) - (qpc as f64) / 10_000.0
    };
    let mut timeline: Vec<f32> = Vec::new();
    let mut timeline_start_ms: Option<u64> = None;
    let mut cursor_ms = 0u64;
    unsafe { client.Start() }.map_err(|error| format!("IAudioClient::Start: {error}"))?;
    if let Some(ready_path) = ready {
        let _ = fs::write(ready_path, format!("{{\"startedAtUnixMs\":{started_unix_ms},\"sampleRate\":{sample_rate},\"channels\":{channels}}}\n"));
    }
    while started.elapsed().as_secs_f32() < seconds {
        let mut packet = unsafe { capture.GetNextPacketSize() }.map_err(|error| format!("GetNextPacketSize: {error}"))?;
        while packet > 0 {
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            let mut qpc = 0u64;
            unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)) }
                .map_err(|error| format!("IAudioCaptureClient::GetBuffer: {error}"))?;
            let silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
            if frames > 0 {
                let packet_ms = if qpc == 0 { unix_ms() } else { ((qpc as f64) / 10_000.0 + qpc_calibration).max(0.0) as u64 };
                match timeline_start_ms {
                    None => {
                        timeline_start_ms = Some(packet_ms);
                        cursor_ms = packet_ms;
                    }
                    Some(_) if packet_ms > cursor_ms.saturating_add(2) => {
                        let gap_samples = ((packet_ms - cursor_ms) * u64::from(sample_rate) / 1000) as usize;
                        timeline.extend(std::iter::repeat_n(0.0f32, gap_samples));
                        cursor_ms = packet_ms;
                    }
                    Some(_) => {}
                }
                if silent {
                    timeline.extend(std::iter::repeat_n(0.0f32, frames as usize));
                } else {
                    let samples = unsafe { std::slice::from_raw_parts(data as *const f32, frames as usize * channels) };
                    for frame in samples.chunks_exact(channels) {
                        let sum: f32 = frame.iter().sum();
                        timeline.push((sum / channels as f32).clamp(-1.0, 1.0));
                    }
                }
                cursor_ms = cursor_ms.saturating_add((u64::from(frames) * 1000) / u64::from(sample_rate));
            }
            unsafe { capture.ReleaseBuffer(frames) }.map_err(|error| format!("IAudioCaptureClient::ReleaseBuffer: {error}"))?;
            packet = unsafe { capture.GetNextPacketSize() }.map_err(|error| format!("GetNextPacketSize: {error}"))?;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = unsafe { client.Stop() };
    let _ = unsafe { client.Reset() };

    let mono = &timeline;
    let window_start_ms = timeline_start_ms.unwrap_or(started_unix_ms);
    let peak = mono.iter().fold(0.0f32, |acc, sample| acc.max(sample.abs()));
    let rms = if mono.is_empty() { 0.0 } else { (mono.iter().map(|sample| (*sample as f64) * (*sample as f64)).sum::<f64>() / mono.len() as f64).sqrt() };
    let window_samples = ((sample_rate as u64 * u64::from(window_ms)) / 1000).max(64) as usize;
    let mut windows = Vec::new();
    for (index, chunk) in mono.chunks(window_samples).enumerate() {
        if chunk.len() < window_samples / 2 {
            break;
        }
        let rms = (chunk.iter().map(|sample| (*sample as f64) * (*sample as f64)).sum::<f64>() / chunk.len() as f64).sqrt();
        let mut amplitudes = String::new();
        for (freq_index, freq) in freqs.iter().enumerate() {
            if freq_index > 0 {
                amplitudes.push(',');
            }
            amplitudes.push_str(&format!("\"{}\":{:.6}", format_freq(*freq), goertzel_amplitude(chunk, sample_rate, *freq)));
        }
        windows.push(format!(
            "{{\"startUnixMs\":{},\"rms\":{:.6},{}}}",
            window_start_ms + (index as u64) * u64::from(window_ms),
            rms,
            amplitudes
        ));
    }
    let freq_json = freqs.iter().map(|freq| format!("\"{}\"", format_freq(*freq))).collect::<Vec<_>>().join(",");
    let json = format!(
        "{{\"schema\":\"sparkle.audio-loopback/v1\",\"ok\":true,\"device\":\"default-render-endpoint\",\"captureStartedAtUnixMs\":{started_unix_ms},\"windowStartUnixMs\":{window_start_ms},\"captureMs\":{},\"sampleRate\":{sample_rate},\"channels\":{channels},\"format\":\"f32\",\"windowMs\":{window_ms},\"frames\":{},\"peak\":{peak:.6},\"rms\":{rms:.6},\"frequencies\":[{freq_json}],\"windows\":[{}]}}\n",
        started.elapsed().as_millis(),
        mono.len(),
        windows.join(",")
    );
    fs::write(out, json).map_err(|error| format!("write {}: {error}", out.display()))?;
    println!("loopback captured {} frames, peak={peak:.4}, rms={rms:.4}", mono.len());
    Ok(())
}

#[cfg(windows)]
fn format_freq(freq: f32) -> String {
    if (freq.fract()).abs() < 1e-4 {
        format!("{}", freq as u64)
    } else {
        format!("{freq}")
    }
}

#[cfg(windows)]
fn goertzel_amplitude(samples: &[f32], sample_rate: u32, freq: f32) -> f64 {
    let n = samples.len().max(1);
    let omega = std::f64::consts::TAU * f64::from(freq) / f64::from(sample_rate);
    let coeff = 2.0 * omega.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for sample in samples {
        let s0 = f64::from(*sample) + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    power.max(0.0).sqrt() / (n as f64)
}
