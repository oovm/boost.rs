//! 阶段进出点计时（仅诊断用途，默认关闭）。
//!
//! 当环境变量 `VALKYRIE_STAGE_TRACE` 指向一个文件路径时，每个阶段在进入与退出时
//! 立即追加一行并刷新，进程被外部硬超时终止时仍保留最后进入与完成的阶段。

use std::{
    io::Write,
    sync::OnceLock,
    time::{Duration, Instant},
};

static ENABLED: OnceLock<bool> = OnceLock::new();
static PROCESS_START: OnceLock<Instant> = OnceLock::new();

fn trace_path() -> Option<&'static str> {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| std::env::var("VALKYRIE_STAGE_TRACE").ok().filter(|value| !value.trim().is_empty()))
        .as_deref()
}

fn enabled() -> bool {
    *ENABLED.get_or_init(|| trace_path().is_some())
}

fn write_line(line: &str) {
    let Some(path) = trace_path() else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
        let _ = file.write_all(b"\n");
        let _ = file.flush();
    }
}

/// 进程启动以来的单调毫秒数，用于跨阶段对齐。
pub fn elapsed_ms() -> u128 {
    PROCESS_START.get_or_init(Instant::now).elapsed().as_millis()
}

/// 阶段进入；关闭时零成本返回 `None`。
pub fn begin(name: &str) -> Option<Instant> {
    if !enabled() {
        return None;
    }
    write_line(&format!("pid={} t_ms={} stage={} event=begin", std::process::id(), elapsed_ms(), name));
    Some(Instant::now())
}

/// 阶段退出，附本次耗时；`start` 为 `None` 表示未启用。
pub fn end(name: &str, start: Option<Instant>) -> Duration {
    let elapsed = start.map(|start| start.elapsed()).unwrap_or_default();
    if enabled() {
        write_line(&format!(
            "pid={} t_ms={} stage={} event=end duration_ms={}",
            std::process::id(),
            elapsed_ms(),
            name,
            elapsed.as_millis()
        ));
    }
    elapsed
}

/// 记录一个无返回值阶段。
pub fn record(name: &str, start: Option<Instant>, extra: &str) {
    let elapsed = end(name, start);
    if enabled() && !extra.is_empty() {
        write_line(&format!(
            "pid={} t_ms={} stage={} event=note duration_ms={} detail={}",
            std::process::id(),
            elapsed_ms(),
            name,
            elapsed.as_millis(),
            extra
        ));
    }
}
