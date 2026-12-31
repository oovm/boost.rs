//! P1-C 安装态设备宿主合同：自有场景、真实 DX12/音频设备、重复创建拒绝、创建失败回收、关闭重开与无残留。

use sparkle_ra3::{
    DEVICE_CHAIN, DeviceError, HostFault, SparkleDeviceHost, run_installed_audio_cycle, run_installed_self_check,
};

const SCENE_JSON: &str = r#"{
  "schema": "ra3.sparkle-scene/v4",
  "map": {
    "width": 4,
    "height": 4,
    "borderWidth": 1,
    "cellWorldSize": 10,
    "axes": {
      "gridX": "x", "gridY": "y", "imageX": "ix", "imageY": "iy", "verticalRule": "im"
    }
  },
  "terrain": {"encoding": "hex-rows-lsb", "width": 4, "height": 4, "rowStride": 1, "impassability": "00000000", "trueCount": 0},
  "objects": [
    {"typeName": "SelfCheckTank", "worldX": 10, "worldY": 20, "worldZ": 12.5, "angle": 0.5, "gameplay": {"owner": "Allied01", "team": "teamAllied01", "uniqueId": "SelfCheckTank 1", "initialHealth": 120, "enabled": true, "powered": true, "targetable": true, "sleeping": false, "recruitableAI": true, "indestructible": false, "unsellable": false, "basePriority": 40, "basePhase": 1}}
  ]
}"#;

#[test]
fn installed_self_check_runs_own_scene_render_duplicate_and_reopen() {
    let report = run_installed_self_check(SCENE_JSON, HostFault::None);
    assert!(report.ok, "self-check failed: stage={} reason={} detail={:?}", report.stage, report.reason, report.detail);
    assert_eq!(report.reason, "ok");
    let run = report.scene_run.as_ref().expect("scene run");
    assert_eq!(run.objects, 1);
    assert_eq!(run.steps, 3);
    assert_eq!(run.windows_created, 0);
    assert_eq!(run.selected_index, 0);
    assert_eq!(run.selected_type, "SelfCheckTank");
    let render = report.render.as_ref().expect("render check");
    assert!(render.passes(), "unexpected render readback: {render:?}");
    assert_eq!(render.foreground_pixel, [25, 229, 51, 255]);
    assert_eq!(render.background_pixel, [217, 25, 25, 255]);
    assert_eq!(render.foreground_id, 1);
    assert_eq!(render.background_id, 2);
    assert_eq!(render.pick_foreground, Some(1));
    assert_eq!(render.pick_background, Some(2));
    assert_eq!(render.pick_blank, None);
    assert!(!render.device.is_empty());
    assert!(report.duplicate_rejected, "second render device creation must be rejected");
    assert!(report.reopen_succeeded, "render device must reopen after close");
    assert!(report.status.counters.fully_closed());
    assert!(!report.status.render_open && !report.status.audio_open);
    assert_eq!(report.status.windows_created, 0);
    assert!(!report.status.input_attached);
    assert_eq!(report.status.device_chain, DEVICE_CHAIN);
    assert_eq!(report.counters.render_duplicate_rejects, 1);
    assert_eq!(report.counters.render_create_failures, 0);
    assert_eq!(report.counters.render_open_successes, report.counters.render_closes);
}

#[test]
fn render_create_fault_is_owned_and_recovered_without_leaking_slot() {
    let report = run_installed_self_check(SCENE_JSON, HostFault::RenderCreate);
    assert!(!report.ok, "injected create failure must fail closed");
    assert_eq!(report.reason, "device_create_failed");
    assert_eq!(report.stage, "open_render");
    let fault = report.fault.as_ref().expect("fault outcome");
    assert_eq!(fault.owner, "sparkle.ra3.device");
    assert_eq!(fault.expected_code, "device_create_failed");
    assert_eq!(fault.observed_code, "device_create_failed");
    assert!(fault.reopened_after_failure);
    assert!(!fault.leaked_slot);
    assert_eq!(report.counters.render_create_failures, 1);
    assert!(report.render.is_some(), "post-fault recovery must still render the controlled blocks");
    assert!(report.counters.fully_closed());
    assert!(!report.status.render_open);
    assert_eq!(report.status.windows_created, 0);
}

#[test]
fn audio_gate_rejects_duplicate_releases_and_reopens_real_device() {
    let mut host = SparkleDeviceHost::new();
    let info = host.open_audio(false).expect("real default audio output device must open");
    assert!(!info.name.is_empty());
    assert!(info.channels >= 1);
    assert!(info.sample_rate >= 8_000);
    assert!(!info.sample_format.is_empty());
    assert_eq!(host.open_audio(false), Err(DeviceError::AlreadyOpen { kind: "audio" }));
    assert!(host.status().audio_open, "duplicate rejection must keep original device open");
    assert_eq!(host.open_audio(false), Err(DeviceError::AlreadyOpen { kind: "audio" }));
    host.play_tone(880.0, 80, 0.02).expect("tone on open device");
    host.focus_lost();
    assert!(!host.status().focused);
    assert!(host.status().audio_open, "losing focus must not close audio device");
    host.focus_restored();
    assert!(host.status().focused);
    assert!(host.status().audio_open);
    host.play_tone(1320.0, 80, 0.02).expect("tone after focus restore");
    assert!(host.close_audio());
    assert!(!host.close_audio());
    assert!(!host.status().audio_open);
    let reopened = host.open_audio(false).expect("audio device must reopen after release");
    assert_eq!(reopened.name, info.name);
    host.play_tone(660.0, 60, 0.02).expect("tone on reopened device");
    assert!(host.close_audio());
    let status = host.status();
    assert!(status.counters.fully_closed());
    assert_eq!(status.counters.audio_open_successes, 2);
    assert_eq!(status.counters.audio_closes, 2);
    assert_eq!(status.counters.audio_duplicate_rejects, 2);
    assert_eq!(status.counters.audio_create_failures, 0);
    assert!(!status.audio_open);
    assert_eq!(status.windows_created, 0);
    assert!(!status.input_attached);
    let names: Vec<&str> = host.events().iter().map(|event| event.name).collect();
    assert_eq!(
        names,
        vec![
            "audio_open",
            "audio_duplicate_rejected",
            "audio_duplicate_rejected",
            "tone",
            "focus",
            "focus",
            "tone",
            "audio_close",
            "audio_open",
            "tone",
            "audio_close"
        ]
    );
}

#[test]
fn audio_create_fault_does_not_leak_slot_and_reopens() {
    let mut host = SparkleDeviceHost::new();
    let error = host.open_audio(true).expect_err("injected audio create failure");
    assert!(matches!(error, DeviceError::CreateFailed { kind: "audio", .. }));
    assert_eq!(error.code(), "device_create_failed");
    assert!(!host.status().audio_open, "failed creation must not occupy the single slot");
    assert_eq!(host.counters_value().audio_create_failures, 1);
    let info = host.open_audio(false).expect("slot must still be available after failure");
    assert!(!info.name.is_empty());
    assert!(host.close_audio());
    assert!(host.status().counters.fully_closed());
    assert_eq!(host.status().counters.audio_create_failures, 1);
    assert_eq!(host.status().counters.audio_open_successes, 1);
    assert_eq!(host.status().counters.audio_closes, 1);
}

#[test]
fn repeated_render_cycles_leave_no_new_windows_or_handle_growth() {
    let mut host = SparkleDeviceHost::new();
    // 预热一次，排除驱动首次初始化缓存。
    host.open_render(false).expect("warm-up render device");
    host.render_visual_check().expect("warm-up render");
    host.close_render();
    let windows_before = process_window_count();
    let handles_before = process_handle_count();
    for cycle in 0..6 {
        host.open_render(false).unwrap_or_else(|error| panic!("cycle {cycle} open failed: {error}"));
        host.render_visual_check().unwrap_or_else(|error| panic!("cycle {cycle} render failed: {error}"));
        assert!(host.close_render());
    }
    let windows_after = process_window_count();
    let handles_after = process_handle_count();
    assert_eq!(windows_after, windows_before, "offscreen device cycles must not create native windows");
    assert_eq!(host.status().windows_created, 0);
    assert!(handles_after <= handles_before + 8, "handle growth after cycles: {handles_before} -> {handles_after}");
    assert!(host.status().counters.fully_closed());
    assert_eq!(host.status().counters.render_open_successes, 7);
    assert_eq!(host.status().counters.render_closes, 7);
}

trait HostCounters {
    fn counters_value(&self) -> sparkle_ra3::DeviceGateCounters;
}

impl HostCounters for SparkleDeviceHost {
    fn counters_value(&self) -> sparkle_ra3::DeviceGateCounters {
        self.status().counters
    }
}

#[cfg(windows)]
fn process_handle_count() -> u32 {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count = 0u32;
    unsafe {
        GetProcessHandleCount(GetCurrentProcess(), &mut count).expect("GetProcessHandleCount");
    }
    count
}

#[cfg(not(windows))]
fn process_handle_count() -> u32 {
    0
}

#[cfg(windows)]
struct WindowCountState {
    pid: u32,
    count: u32,
}

#[cfg(windows)]
unsafe extern "system" fn count_window_for_pid(hwnd: windows::Win32::Foundation::HWND, lparam: windows::Win32::Foundation::LPARAM) -> windows::core::BOOL {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let state = unsafe { &mut *(lparam.0 as *mut WindowCountState) };
    let mut pid = 0u32;
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == state.pid {
        state.count += 1;
    }
    windows::core::BOOL(1)
}

#[cfg(windows)]
fn process_window_count() -> u32 {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
    let mut state = WindowCountState { pid: unsafe { GetCurrentProcessId() }, count: 0 };
    unsafe {
        let _ = EnumWindows(Some(count_window_for_pid), LPARAM(&mut state as *mut WindowCountState as isize));
    }
    state.count
}

#[cfg(not(windows))]
fn process_window_count() -> u32 {
    0
}


#[test]
fn installed_audio_cycle_emits_tones_focus_cycle_releases_and_reopens() {
    let check = run_installed_audio_cycle(HostFault::None, true);
    println!("AUDIO_CYCLE_JSON={}", check.to_json());
    assert!(check.ok, "audio cycle failed: stage={} reason={} detail={:?}", check.stage, check.reason, check.detail);
    assert_eq!(check.reason, "ok");
    assert!(check.duplicate_rejected);
    assert!(check.focus_lost_preserved_open);
    assert!(check.focus_restored_preserved_open);
    assert!(check.reopen_device_matches);
    assert!(check.closed_released);
    assert!(check.second_close_released_nothing);
    assert!(check.fault.is_none());
    assert!(check.status.counters.fully_closed());
    assert_eq!(check.status.counters.audio_open_successes, 2);
    assert_eq!(check.status.counters.audio_closes, 2);
    assert_eq!(check.status.counters.audio_duplicate_rejects, 1);
    assert_eq!(check.status.windows_created, 0);
    assert!(!check.status.input_attached);
    let names: Vec<&str> = check.events.iter().map(|event| event.name).collect();
    assert_eq!(
        names,
        vec![
            "audio_open",
            "audio_duplicate_rejected",
            "tone",
            "focus",
            "tone",
            "focus",
            "tone",
            "audio_close",
            "audio_open",
            "tone",
            "audio_close"
        ]
    );
    let parsed = check.to_json();
    assert!(parsed.contains("\"ok\":true"));
    assert!(parsed.contains("\"deviceChain\":\"sparkle.ra3.device::SparkleDeviceHost\""));
}

#[test]
fn installed_audio_cycle_create_fault_recovers_slot_and_reports_failure() {
    let check = run_installed_audio_cycle(HostFault::AudioCreate, false);
    assert!(!check.ok);
    assert_eq!(check.stage, "open_audio");
    assert_eq!(check.reason, "device_create_failed");
    let fault = check.fault.as_ref().expect("fault outcome");
    assert_eq!(fault.observed_code, "device_create_failed");
    assert!(fault.reopened_after_failure);
    assert!(!fault.leaked_slot);
    assert!(check.closed_released);
    assert!(check.second_close_released_nothing);
    assert!(check.status.counters.fully_closed());
    assert_eq!(check.status.counters.audio_create_failures, 1);
    assert_eq!(check.status.counters.audio_open_successes, 1);
    assert_eq!(check.status.counters.audio_closes, 1);
    assert!(!check.status.audio_open);
    assert_eq!(check.status.windows_created, 0);
    assert!(!check.status.input_attached);
}
