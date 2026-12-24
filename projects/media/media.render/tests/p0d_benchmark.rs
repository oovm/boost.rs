//! P0-D GPU 图层路径基准夹具（51 号任务书）。
//!
//! 这个夹具不是签收用例：P0-A（身份/装包）与 P0-B（先变换后裁切）尚未合入，
//! 这里的读数一律标为基线/预测量。它回答：当前选定后端把哪类绘制接走了、
//! 哪些仍是 CPU 软件岛、纹理/上传/读回/驻留/设备丢失计数是多少、CPU 与 GPU
//! 在同一小工程上的整段耗时如何分布。
//!
//! 运行（需要硬件 D3D12 与系统编解码器）：
//!
//! ```text
//! cargo +nightly-2026-11-07 test --all-features -p media-render --test p0d_benchmark -- --nocapture --ignored
//! ```
//!
//! 报告写到 `P0D_REPORT_DIR`（未设置时落到临时目录）。

use std::env;
use std::path::PathBuf;
use std::time::Instant;

use media_render::render::{RenderOptions, RenderStats, render_project_with};

/// 整段跑的重复次数（预热后 CPU/GPU 交错各 5 次）。
const WARM_REPEAT: usize = 5;

fn report_dir() -> PathBuf {
    env::var("P0D_REPORT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("51-p0d-benchmark"))
}

/// 最小可渲染工程：竖渐变底、两个几何块、一张重复出现 12 帧的位图、一个暗角。
/// 几何块/文本/转场/后处理仍是 CPU 软件岛；位图走 GPU 纹理四边形直绘，缓存命中
/// 应在热帧大于 0（首帧 miss，后续帧命中驻留纹理）。
fn fixture(src: &str) -> String {
    serde_json::json!({
        "width": 160,
        "height": 96,
        "fps": 24,
        "duration_frames": 12,
        "supersample": 1.0,
        "post": { "vignette": 0.4 },
        "scenes": [{
            "start": 0,
            "duration": 12,
            "items": [
                { "kind": "image", "at": 0, "dur": 12, "fade_in": 0, "fade_out": 0, "required": true,
                  "src": src, "x": 0.3, "y": 0.4, "w": 0.4, "h": 0.5, "fit": "stretch", "opacity": 1.0 },
                { "kind": "shape", "shape": "rect", "at": 0, "dur": 12, "fade_in": 0, "fade_out": 0,
                  "color": "#4080ff", "x": 0.7, "y": 0.5, "w": 0.25, "h": 0.5, "opacity": 1.0 },
                { "kind": "shape", "shape": "circle", "at": 0, "dur": 12, "fade_in": 0, "fade_out": 0,
                  "color": "#ff8040", "x": 0.7, "y": 0.2, "w": 0.2, "h": 0.3, "opacity": 0.8 }
            ]
        }]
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

fn median(values: &[u64]) -> u64 {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

/// 整段逐帧 p95：当前 `RenderStats` 不暴露逐帧计时器，这里只能给整段中位，
/// 逐帧 p95 待逐帧计时接入后再报；此处如实留空，不拿整段均值冒充。
fn p95(_values: &[u64]) -> Option<u64> {
    None
}

#[test]
#[cfg(all(target_os = "windows", feature = "gpu-compositor"))]
#[ignore = "requires a hardware D3D12 adapter and native codecs"]
fn p0d_gpu_layer_path_baseline() {
    use media_gpu_compositor::probe_gpu;
    let dir = report_dir();
    std::fs::create_dir_all(&dir).expect("report dir");

    let probe = probe_gpu();

    // 合成一张 64×64 渐变位图作为重复出现 12 帧的图像层。
    let png = dir.join("fixture-64x64.png");
    let mut rgba = vec![0u8; (64 * 64 * 4) as usize];
    for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
        let y = (i / 64) as u8;
        let x = (i % 64) as u8;
        px.copy_from_slice(&[x, y, 128, 255]);
    }
    data_binary_png::write_png(&png, 64, 64, &rgba).expect("fixture png");
    let src = png.to_string_lossy().replace('\\', "/");

    let project = fixture(&src);
    let cpu_out = dir.join("fixture-cpu.mp4");
    let gpu_out = dir.join("fixture-gpu.mp4");

    // 冷启动单列：每个后端首次打开设备/解码的代价。
    let (cpu_cold, cpu_cold_micros) = run(&project, "cpu", &cpu_out);
    let (gpu_cold, gpu_cold_micros) = run(&project, "gpu", &gpu_out);

    // 预热后交错：CPU、GPU 各 5 次，避免冷热与顺序混在一起。
    let mut cpu_warm: Vec<u64> = Vec::new();
    let mut gpu_warm: Vec<u64> = Vec::new();
    for _ in 0..WARM_REPEAT {
        let (_, micros) = run(&project, "cpu", &cpu_out);
        cpu_warm.push(micros);
        let (_, micros) = run(&project, "gpu", &gpu_out);
        gpu_warm.push(micros);
    }

    // 奇偶一致性：同一帧 CPU 与 GPU 成片解码后像素应在容差内。GPU 只接走渐变/暗角，
    // 几何块仍是 CPU 岛，两端参考一致是基线底线。逐帧从成片解码，走与交付相同的路径。
    let mut media = media_codec::MediaLibrary::new();
    let limits = media_codec::DecodeLimits::project_default();
    let cpu_frame = media.video_frame(cpu_out.to_str().expect("cpu path"), 0.0, limits).expect("cpu decoded frame 0");
    let gpu_frame = media.video_frame(gpu_out.to_str().expect("gpu path"), 0.0, limits).expect("gpu decoded frame 0");
    let max_diff = cpu_frame
        .rgba
        .iter()
        .zip(gpu_frame.rgba.iter())
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0);

    let report = serde_json::json!({
        "probe": {
            "status": format!("{:?}", probe.status),
            "preferred": format!("{:?}", probe.preferred),
            "adapter_name": probe.adapter_name,
            "backend": probe.backend,
            "device_type": probe.device_type,
            "message": probe.message,
        },
        "fixture": { "width": 160, "height": 96, "frames": 12, "fps": 24 },
        "cold": {
            "cpu": { "wall_micros": cpu_cold_micros, "timings": cpu_cold.timings, "gpu": cpu_cold.gpu },
            "gpu": { "wall_micros": gpu_cold_micros, "timings": gpu_cold.timings, "gpu": gpu_cold.gpu,
                     "compositor": gpu_cold.compositor, "degraded_reason": gpu_cold.degraded_reason },
        },
        "warm": {
            "cpu": { "runs": cpu_warm.clone(), "median_micros": median(&cpu_warm), "p95_micros": p95(&cpu_warm) },
            "gpu": { "runs": gpu_warm.clone(), "median_micros": median(&gpu_warm), "p95_micros": p95(&gpu_warm) },
        },
        "parity": { "frame": 0, "max_channel_diff": max_diff },
        "gpu_routing": gpu_cold.draw_routing,
        "software_islands": gpu_cold.software_islands,
        "telemetry": {
            "texture_hits": gpu_cold.gpu.texture_hits,
            "texture_misses": gpu_cold.gpu.texture_misses,
            "upload_calls": gpu_cold.gpu.upload_calls,
            "upload_bytes": gpu_cold.gpu.upload_bytes,
            "readback_calls": gpu_cold.gpu.readback_calls,
            "readback_bytes": gpu_cold.gpu.readback_bytes,
            "sync_wait_micros": gpu_cold.gpu.sync_wait_micros,
            "vram_peak_bytes": gpu_cold.gpu.vram_peak_bytes,
            "device_loss_count": gpu_cold.gpu.device_loss_count,
        },
        "encode": {
            "backend": gpu_cold.backend,
            "note": "编码器消费主机侧 NV12 字节；当前未把 GPU 表面交给硬编码器，整帧在编码前回读。硬编/软编区分与 GPU 表面交接待验。"
        },
        "note": "身份以宿主侧干净 release sidecar 新进程加载的实际摘要为准；本夹具在 Boost 测量工作树运行，未代表宿主包已切换。P0-A 合入后再补宿主加载摘要复测。"
    });

    let report_path = dir.join("p0d-benchmark-report.json");
    std::fs::write(&report_path, serde_json::to_string_pretty(&report).expect("report json")).expect("write report");
    eprintln!("P0-D report: {}", report_path.display());
    eprintln!("CPU warm median {} µs, GPU warm median {} µs, parity max diff {}",
        median(&cpu_warm), median(&gpu_warm), max_diff);
    eprintln!("GPU texture hits={} misses={} upload={}/{}B readback={}/{}B",
        gpu_cold.gpu.texture_hits, gpu_cold.gpu.texture_misses,
        gpu_cold.gpu.upload_calls, gpu_cold.gpu.upload_bytes,
        gpu_cold.gpu.readback_calls, gpu_cold.gpu.readback_bytes);
    assert!(gpu_cold.gpu.texture_hits > 0, "热帧纹理缓存必须命中，不得每帧重传");
}
