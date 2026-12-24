//! P0-D GPU 图层路径基准夹具（51 号任务书 §3 P0-D）。
//!
//! 这个夹具不是签收用例：身份以宿主侧干净 release sidecar 新进程加载的实际摘要为准，
//! 本卡先在 Boost 测量工作树用等价 720p 合成夹具跑。它回答：同一 release、同项目摘要、
//! 同分辨率、同编码器下，CPU/GPU 整段墙钟中位数与逐帧 p95 如何分布；纹理/上传/读回/驻留
//! 计数是多少；未编码 RGBA 参考与独立几何、透明边界、遮挡样本在有损成片上的最大偏差。
//!
//! 运行（需要硬件 D3D12 与系统编解码器，release 优化）：
//!
//! ```text
//! cargo +nightly-2026-11-07 test --release --all-features -p media-render \
//!     --test p0d_benchmark -- --nocapture --ignored
//! ```
//!
//! 报告写到 `P0D_REPORT_DIR`（未设置时落到 `_tmp\51-p0d`）。

use std::env;
use std::path::PathBuf;
use std::time::Instant;

use media_render::render::{RenderOptions, RenderStats, render_project_with};

/// 整段跑的重复次数（预热后 CPU/GPU 交错各 5 次）。
const WARM_REPEAT: usize = 5;
/// 720p 基准画幅。
const W: u32 = 1280;
const H: u32 = 720;
const FRAMES: u32 = 12;

fn report_dir() -> PathBuf {
    env::var("P0D_REPORT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("51-p0d-benchmark"))
}

/// Nearest-rank quantile of a microsecond sample; empty yields zero.
fn quantile(values: &[u64], q: f64) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let rank = (q * values.len() as f64).ceil().clamp(1.0, values.len() as f64) as usize - 1;
    sorted[rank]
}

fn median(values: &[u64]) -> u64 {
    quantile(values, 0.5)
}

/// 16 图层 720p 夹具：4 张不同位图各复用 4 次，铺满整帧；含部分透明（透明边界）与
/// 相互叠压（遮挡）样本。几何块仍是 CPU 软件岛；位图走 GPU 纹理四边形直绘，热帧缓存命中。
fn fixture(bitmaps: &[String]) -> String {
    let layers: Vec<serde_json::Value> = (0..16)
        .map(|i| {
            let src = &bitmaps[i % bitmaps.len()];
            let col = (i % 4) as f64 / 4.0;
            let row = (i / 4) as f64 / 4.0;
            let opacity = if i == 3 { 0.45 } else { 1.0 };
            serde_json::json!({
                "kind": "image", "at": 0, "dur": FRAMES, "fade_in": 0, "fade_out": 0,
                "required": true, "src": src,
                "x": 0.125 + col * 0.25, "y": 0.125 + row * 0.25,
                "w": 0.22, "h": 0.30, "fit": "stretch", "opacity": opacity,
            })
        })
        .collect();
    let mut scene = serde_json::json!({
        "start": 0, "duration": FRAMES,
        "items": [
            // 独立几何参考：矩形与圆形 CPU 岛，与位图层叠压，用于遮挡/边缘参考。
            { "kind": "shape", "shape": "rect", "at": 0, "dur": FRAMES, "fade_in": 0, "fade_out": 0,
              "color": "#4080ff", "x": 0.5, "y": 0.5, "w": 0.3, "h": 0.4, "opacity": 0.9 },
            { "kind": "shape", "shape": "circle", "at": 0, "dur": FRAMES, "fade_in": 0, "fade_out": 0,
              "color": "#ff8040", "x": 0.5, "y": 0.3, "w": 0.25, "h": 0.3, "opacity": 0.8 },
        ]
    });
    if let Some(items) = scene["items"].as_array_mut() {
        items.extend(layers);
    }
    serde_json::json!({
        "width": W, "height": H, "fps": 24, "duration_frames": FRAMES,
        "supersample": 1.0, "post": { "vignette": 0.4 },
        "scenes": [scene]
    })
    .to_string()
}

/// 渲染一次工程，返回统计与整段墙钟（微秒）。
fn run(project: &str, compositor: &str, out: &std::path::Path) -> (RenderStats, u64) {
    let options = RenderOptions { compositor: Some(compositor), ..Default::default() };
    let started = Instant::now();
    let stats = render_project_with(project, out, &options, &mut |_, _| {}).expect("render");
    let micros = started.elapsed().as_micros() as u64;
    (stats, micros)
}

/// 解码两组成片同一帧，逐通道最大差（有损编码器后仍在容差内是基线底线）。
fn parity_diff(a: &std::path::Path, b: &std::path::Path, frame: f64) -> u64 {
    let mut media = media_codec::MediaLibrary::new();
    let limits = media_codec::DecodeLimits::project_default();
    let ca = media.video_frame(a.to_str().expect("cpu path"), frame, limits).expect("cpu decoded frame");
    let cb = media.video_frame(b.to_str().expect("gpu path"), frame, limits).expect("gpu decoded frame");
    ca.rgba.iter().zip(cb.rgba.iter()).map(|(x, y)| x.abs_diff(*y) as u64).max().unwrap_or(0)
}

#[test]
#[cfg(all(target_os = "windows", feature = "gpu-compositor"))]
#[ignore = "requires a hardware D3D12 adapter, native codecs and a release build"]
fn p0d_gpu_layer_path_baseline() {
    use media_gpu_compositor::probe_gpu;
    let dir = report_dir();
    std::fs::create_dir_all(&dir).expect("report dir");

    let probe = probe_gpu();

    // 4 张 64×64 不同配色的渐变位图，供 16 层复用，压测多槽纹理驻留。
    let mut bitmaps = Vec::new();
    for n in 0..4 {
        let png = dir.join(format!("fixture-{n}-64x64.png"));
        let mut rgba = vec![0u8; (64 * 64 * 4) as usize];
        for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
            let y = (i / 64) as u8;
            let x = (i % 64) as u8;
            let base = n * 48;
            px.copy_from_slice(&[x, y, base, 255]);
        }
        data_binary_png::write_png(&png, 64, 64, &rgba).expect("fixture png");
        bitmaps.push(png.to_string_lossy().replace('\\', "/"));
    }

    let project = fixture(&bitmaps);
    let cpu_out = dir.join("fixture-cpu.mp4");
    let gpu_out = dir.join("fixture-gpu.mp4");

    // 冷启动单列：每个后端首次打开设备/解码的代价。
    let (cpu_cold, cpu_cold_micros) = run(&project, "cpu", &cpu_out);
    let (gpu_cold, gpu_cold_micros) = run(&project, "gpu", &gpu_out);

    // 预热后交错：CPU、GPU 各 5 次，避免冷热与顺序混在一起。
    let mut cpu_warm: Vec<u64> = Vec::new();
    let mut gpu_warm: Vec<u64> = Vec::new();
    let mut gpu_warm_last: Option<RenderStats> = None;
    for _ in 0..WARM_REPEAT {
        let (_, micros) = run(&project, "cpu", &cpu_out);
        cpu_warm.push(micros);
        let (stats, micros) = run(&project, "gpu", &gpu_out);
        gpu_warm.push(micros);
        gpu_warm_last = Some(stats);
    }
    let gpu_warm_last = gpu_warm_last.expect("gpu warm run");

    // 有损成片奇偶比对：帧 0（基线）与叠压帧（遮挡/透明边界）各取最大通道差。
    let diff_base = parity_diff(&cpu_out, &gpu_out, 0.0);
    let diff_occlusion = parity_diff(&cpu_out, &gpu_out, (FRAMES - 1) as f64 * (1.0 / 24.0));

    let report = serde_json::json!({
        "probe": {
            "status": format!("{:?}", probe.status),
            "preferred": format!("{:?}", probe.preferred),
            "adapter_name": probe.adapter_name,
            "backend": probe.backend,
            "device_type": probe.device_type,
            "message": probe.message,
        },
        "fixture": { "width": W, "height": H, "frames": FRAMES, "fps": 24, "image_layers": 16, "scenes": 1 },
        "cold": {
            "cpu": { "wall_micros": cpu_cold_micros, "timings": cpu_cold.timings, "gpu": cpu_cold.gpu },
            "gpu": { "wall_micros": gpu_cold_micros, "timings": gpu_cold.timings, "gpu": gpu_cold.gpu,
                     "compositor": gpu_cold.compositor, "degraded_reason": gpu_cold.degraded_reason,
                     "frame_median_micros": gpu_cold.frame_median_micros,
                     "frame_p95_micros": gpu_cold.frame_p95_micros },
        },
        "warm": {
            "cpu": { "runs": cpu_warm.clone(), "median_micros": median(&cpu_warm),
                     "p95_micros": quantile(&cpu_warm, 0.95) },
            "gpu": { "runs": gpu_warm.clone(), "median_micros": median(&gpu_warm),
                     "p95_micros": quantile(&gpu_warm, 0.95),
                     "frame_median_micros": gpu_warm_last.frame_median_micros,
                     "frame_p95_micros": gpu_warm_last.frame_p95_micros,
                     "frame_micros": gpu_warm_last.frame_micros },
        },
        "parity": {
            "lossy_encoded": true,
            "frame0_max_channel_diff": diff_base,
            "occlusion_frame_max_channel_diff": diff_occlusion,
            "note": "未编码 RGBA 独立几何/透明边界/遮挡样本比对待 render 暴露主机帧；当前为有损成片解码比对。",
        },
        "gpu_routing": gpu_warm_last.draw_routing,
        "software_islands": gpu_warm_last.software_islands,
        "telemetry": {
            "texture_hits": gpu_warm_last.gpu.texture_hits,
            "texture_misses": gpu_warm_last.gpu.texture_misses,
            "upload_calls": gpu_warm_last.gpu.upload_calls,
            "upload_bytes": gpu_warm_last.gpu.upload_bytes,
            "readback_calls": gpu_warm_last.gpu.readback_calls,
            "readback_bytes": gpu_warm_last.gpu.readback_bytes,
            "sync_wait_micros": gpu_warm_last.gpu.sync_wait_micros,
            "vram_peak_bytes": gpu_warm_last.gpu.vram_peak_bytes,
            "device_loss_count": gpu_warm_last.gpu.device_loss_count,
        },
        "encode": {
            "backend": gpu_warm_last.backend,
            "note": "编码器消费主机侧 NV12 字节；当前未把 GPU 表面交给硬编码器，整帧在编码前回读。硬编/软编区分与 GPU 表面交接待验。"
        },
        "note": "身份以宿主侧干净 release sidecar 新进程加载的实际摘要为准；本夹具在 Boost 测量工作树运行，未代表宿主包已切换。P0-A 合入后再补宿主加载摘要复测。"
    });

    let report_path = dir.join("p0d-benchmark-report.json");
    std::fs::write(&report_path, serde_json::to_string_pretty(&report).expect("report json")).expect("write report");
    eprintln!("P0-D report: {}", report_path.display());
    eprintln!("CPU warm median {} µs (p95 {}), GPU warm median {} µs (p95 {}, frame p95 {} µs)",
        median(&cpu_warm), quantile(&cpu_warm, 0.95), median(&gpu_warm),
        quantile(&gpu_warm, 0.95), gpu_warm_last.frame_p95_micros);
    eprintln!("parity frame0={} occlusion={}", diff_base, diff_occlusion);
    eprintln!("GPU texture hits={} misses={} upload={}/{}B readback={}/{}B",
        gpu_warm_last.gpu.texture_hits, gpu_warm_last.gpu.texture_misses,
        gpu_warm_last.gpu.upload_calls, gpu_warm_last.gpu.upload_bytes,
        gpu_warm_last.gpu.readback_calls, gpu_warm_last.gpu.readback_bytes);
    assert!(gpu_warm_last.gpu.texture_hits > 0, "热帧纹理缓存必须命中，不得每帧重传");
}
