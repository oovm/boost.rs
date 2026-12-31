//! TR-9F 前置：DX12 离屏渲染反复出帧时回读资源生命周期的无窗口硬件合同。
//!
//! 共享离屏路径每帧新建驻留场景并在 `read_color` 里做整幅回读。若回读临时结构里的
//! COM 引用没有释放，每帧会留下一个 staging 缓冲与一个颜色目标，私有提交内存线性上涨。
//! 本文件是显式 `offscreen` 硬件专项：缺 DX12 适配器属于环境阻塞，直接 panic 判失败。

#![cfg(feature = "dx12")]

use sparkle_harness::{Dx12OffscreenRenderer, OffscreenError, OffscreenQuad, OffscreenRenderer, OffscreenScene, OffscreenTexture};

#[repr(C)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetProcessMemoryInfo(process: isize, counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
    fn GetCurrentProcess() -> isize;
    fn GetProcessHandleCount(process: isize, count: *mut u32) -> i32;
}

/// 返回（私有提交字节，页文件峰值字节，句柄数）。
fn sample() -> (u64, u64, u32) {
    unsafe {
        let mut counters = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
        };
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb);
        let mut handles = 0u32;
        GetProcessHandleCount(GetCurrentProcess(), &mut handles);
        (counters.pagefile_usage as u64, counters.peak_pagefile_usage as u64, handles)
    }
}

fn dx12() -> Dx12OffscreenRenderer {
    match Dx12OffscreenRenderer::new() {
        Ok(renderer) => renderer,
        Err(OffscreenError::NoAdapter(reason)) => {
            panic!("environment blocked: TR-9F offscreen resource lifetime contract requires a DX12 adapter, none available ({reason})")
        }
        Err(error) => panic!("DX12 device initialization failed: {error}"),
    }
}

fn scene() -> OffscreenScene {
    let texel = OffscreenTexture { width: 8, height: 8, rgba: vec![200, 120, 40, 255].repeat(64) };
    let quads = vec![
        OffscreenQuad::new([16.0, 16.0], [200.0, 120.0], [0.9, 0.2, 0.4, 1.0]),
        OffscreenQuad::textured([220.0, 160.0], [480.0, 320.0], [1.0; 4], texel).with_uv([0.0, 0.0, 1.0, 1.0]),
    ];
    OffscreenScene::new(640, 360, [0.02, 0.03, 0.05, 1.0], quads).expect("valid offscreen scene")
}

#[test]
fn repeated_frames_keep_readback_resources_bounded() {
    const WARMUP: u32 = 30;
    const MEASURE_END: u32 = 130;
    // 每帧回读的 staging 与颜色目标在 640x360 各约 0.92 MB；未释放时 100 帧会累积约 180 MB。
    const MAX_PRIVATE_GROWTH: u64 = 24 * 1024 * 1024;
    const MAX_HANDLE_GROWTH: i64 = 4;

    let mut renderer = dx12();
    let scene = scene();
    let mut at_warmup = None;
    let mut peak_growth = 0u64;
    let mut last = None;
    for frame in 1..=MEASURE_END {
        let rendered = renderer.render(&scene).expect("DX12 offscreen render must succeed");
        assert_eq!((rendered.width, rendered.height), (640, 360), "frame geometry");
        drop(rendered);
        let now = sample();
        if frame == WARMUP {
            at_warmup = Some(now);
        }
        if let Some(base) = at_warmup {
            let growth = now.0.saturating_sub(base.0);
            peak_growth = peak_growth.max(growth);
        }
        last = Some(now);
    }
    let base = at_warmup.expect("warmup sample");
    let end = last.expect("final sample");
    let growth = end.0.saturating_sub(base.0);
    let handle_growth = i64::from(end.2) - i64::from(base.2);
    eprintln!(
        "offscreen_lifetime warmup={WARMUP} end={MEASURE_END} private_base={} private_end={} growth={growth} peak_growth={peak_growth} handles_base={} handles_end={} handle_growth={handle_growth}",
        base.0, end.0, base.2, end.2
    );
    assert!(
        growth <= MAX_PRIVATE_GROWTH && peak_growth <= MAX_PRIVATE_GROWTH,
        "private commit grew by {growth} bytes (peak {peak_growth}) over {} frames; limit is {MAX_PRIVATE_GROWTH}",
        MEASURE_END - WARMUP
    );
    assert!(handle_growth <= MAX_HANDLE_GROWTH, "handle count grew by {handle_growth} over {} frames", MEASURE_END - WARMUP);
}
