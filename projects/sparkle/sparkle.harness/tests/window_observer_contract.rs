//! 进程树外窗口观察的负例与子进程验收。

#![cfg(windows)]

use sparkle_harness::{WindowEventKind, WindowObserver};
use std::{
    process::Command,
    time::{Duration, Instant},
};

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *mut core::ffi::c_void,
    ) -> isize;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn ShowWindow(hwnd: isize, cmd_show: i32) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wait_for<F: Fn(&[sparkle_harness::WindowEvent]) -> bool>(observer: &WindowObserver, deadline: Duration, check: F) -> bool {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if check(&observer.events()) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    check(&observer.events())
}

#[test]
fn observes_own_hidden_visible_and_transient_windows() {
    let observer = WindowObserver::start(std::process::id()).expect("observer starts");
    let class_name = wide("STATIC");
    let title = wide("sparkle-harness-window-probe");
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;

    // SAFETY: 使用系统内置 `STATIC` 类创建隐藏弹出窗口，不注册自定义窗口类。
    let hidden = unsafe { CreateWindowExW(0, class_name.as_ptr(), title.as_ptr(), WS_POPUP, 80, 80, 160, 90, 0, 0, 0, std::ptr::null_mut()) };
    assert_ne!(hidden, 0, "hidden probe window creation failed");
    let created_hidden = wait_for(&observer, Duration::from_secs(3), |events| {
        events.iter().any(|event| event.kind == WindowEventKind::Create && event.hwnd == hidden as u64 && !event.visible)
    });
    assert!(created_hidden, "observer did not report hidden window creation: {:?}", observer.events());

    // SAFETY: 显示同一窗口，触发可见状态与 Show 事件。
    unsafe {
        ShowWindow(hidden, 5);
    }
    let shown = wait_for(&observer, Duration::from_secs(3), |events| {
        events.iter().any(|event| event.hwnd == hidden as u64 && event.visible && event.kind != WindowEventKind::Destroy)
    });
    assert!(shown, "observer did not report visible window state: {:?}", observer.events());

    // SAFETY: 销毁窗口，随后创建并立即销毁一个瞬时可见窗口。
    unsafe {
        DestroyWindow(hidden);
    }
    // SAFETY: 瞬时窗口使用同一内置类，销毁前只保持极短时间。
    let transient = unsafe {
        CreateWindowExW(0, class_name.as_ptr(), title.as_ptr(), WS_POPUP | WS_VISIBLE, 90, 90, 120, 70, 0, 0, 0, std::ptr::null_mut())
    };
    assert_ne!(transient, 0, "transient probe window creation failed");
    let created_transient = wait_for(&observer, Duration::from_secs(3), |events| {
        events.iter().any(|event| event.kind == WindowEventKind::Create && event.hwnd == transient as u64)
    });
    // SAFETY: 与创建配对销毁。
    unsafe {
        DestroyWindow(transient);
    }

    let events = observer.stop();
    assert!(created_transient, "transient={transient} events={events:?}");
    let own_pid = std::process::id();
    assert!(events.iter().any(|event| event.pid == own_pid && event.hwnd == hidden as u64));
    assert!(events.iter().any(|event| event.pid == own_pid && event.hwnd == transient as u64));
}

#[test]
fn observes_child_process_window() {
    let observer = WindowObserver::start(std::process::id()).expect("observer starts");
    let script = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object System.Windows.Forms.Form; $f.Text = 'sparkle-child-window'; $f.Width = 140; $f.Height = 90; $f.Show(); [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 900; $f.Close()";
    let child = Command::new("powershell.exe").args(["-NoProfile", "-Command", script]).spawn().expect("powershell child starts");
    let child_pid = child.id();
    let found = wait_for(&observer, Duration::from_secs(10), |events| {
        events.iter().any(|event| event.kind == WindowEventKind::Create && event.pid == child_pid)
    });
    let mut child = child;
    let _ = child.wait();
    let events = observer.stop();
    assert!(found, "observer did not report child window for pid {child_pid}: {events:?}");
    assert!(events.iter().any(|event| event.pid == child_pid && event.kind == WindowEventKind::Create));
}
