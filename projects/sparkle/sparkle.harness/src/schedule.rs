//! 多游戏任务调度、进程隔离与百任务容量报告。
//!
//! 调度器只负责发现顺序、依赖、有界槽位、子进程隔离、超时与汇总；真正的场景执行由外部 worker
//! （例如 `spark` 的 `spark test` 子命令或测试夹具进程）通过 [`WorkerLauncher`] 提供命令。

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::{
    json,
    protocol::{PROTOCOL_SCHEMA, PROTOCOL_VERSION, WorkerRequest},
    report::RunStatus,
    scenario::{HarnessError, TestMode},
    window::WindowObserver,
};

/// 队列分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueClass {
    /// CPU 无头队列（sim/frame/audio），默认 4 槽。
    Cpu,
    /// 离屏 GPU 队列，每设备 1 槽。
    Gpu,
    /// 实机专项队列（desktop/device/install），默认 0 槽。
    Device,
}

impl QueueClass {
    /// 稳定名称。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
            Self::Device => "device",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Cpu => 0,
            Self::Gpu => 1,
            Self::Device => 2,
        }
    }
}

/// 测试模式对应的队列分类。
pub const fn queue_class(mode: TestMode) -> QueueClass {
    match mode {
        TestMode::Sim | TestMode::Frame | TestMode::Audio => QueueClass::Cpu,
        TestMode::Offscreen => QueueClass::Gpu,
        TestMode::Desktop | TestMode::Device | TestMode::Install => QueueClass::Device,
    }
}

/// 调度器槽位配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleConfig {
    /// CPU 无头队列槽位，默认 4。
    pub cpu_slots: usize,
    /// 离屏 GPU 队列每设备槽位，默认 1。
    pub gpu_slots_per_device: usize,
    /// 实机专项队列槽位，默认 0（不开窗口）。
    pub device_slots: usize,
    /// 轮询子进程状态的间隔（毫秒）。
    pub poll_interval_ms: u64,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self { cpu_slots: 4, gpu_slots_per_device: 1, device_slots: 0, poll_interval_ms: 5 }
    }
}

impl ScheduleConfig {
    fn slots_for(&self, class: QueueClass) -> usize {
        match class {
            QueueClass::Cpu => self.cpu_slots,
            QueueClass::Gpu => self.gpu_slots_per_device,
            QueueClass::Device => self.device_slots,
        }
    }
}

/// 单个调度任务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    /// 产品内唯一任务 ID。
    pub id: String,
    /// 产品标识。
    pub product: String,
    /// 用例标识（也供 worker 选择夹具）。
    pub case: String,
    /// 测试模式。
    pub mode: TestMode,
    /// 随机种子。
    pub seed: u64,
    /// 超时毫秒；超时后子进程被杀死并合成 `timed_out` 报告。
    pub timeout_ms: u64,
    /// 前置任务 ID；前置任务未通过时本任务显式跳过。
    pub depends_on: Vec<String>,
    /// 产品构建身份，随协议请求交给 worker 校验。
    pub build: String,
    /// worker 协议版本；与当前协议不一致时在建会话前拒绝为 `unsupported`。
    pub protocol_version: u32,
    /// 用例前置输入要求，随协议请求交给 worker；缺失时由用例报告 `blocked`。
    pub requires: Vec<String>,
}

impl TaskSpec {
    /// 构造默认 30 秒超时、无依赖、当前协议版本的任务。
    pub fn new(id: impl Into<String>, product: impl Into<String>, case: impl Into<String>, mode: TestMode) -> Self {
        Self {
            id: id.into(),
            product: product.into(),
            case: case.into(),
            mode,
            seed: 0,
            timeout_ms: 30_000,
            depends_on: Vec::new(),
            build: "local".to_string(),
            protocol_version: PROTOCOL_VERSION,
            requires: Vec::new(),
        }
    }

    /// 所属队列。
    pub fn queue_class(&self) -> QueueClass {
        queue_class(self.mode)
    }
}

/// worker 启动器：为任务构造独立子进程命令。
///
/// 调度器会先写入版本化请求文件 `request_path`，强制 stdout/stderr 重定向为空，
/// 并负责 `spawn`、超时杀死与回收。worker 从请求读取 `report_path` 并校验协议。
pub trait WorkerLauncher: Send + Sync {
    /// 构造子进程命令；请求文件位于 `request_path`，报告应写入 `report_path`。
    fn command(&self, task: &TaskSpec, request_path: &Path, report_path: &Path) -> Command;
}

/// 单个任务的调度结果。
#[derive(Debug, Clone, PartialEq)]
pub struct TaskResult {
    /// 任务 ID。
    pub task_id: String,
    /// 产品标识。
    pub product: String,
    /// 用例标识。
    pub case: String,
    /// 测试模式。
    pub mode: TestMode,
    /// 随机种子。
    pub seed: u64,
    /// 最终结论。
    pub status: RunStatus,
    /// 是否由调度器合成（崩溃现场、超时或跳过没有 worker 报告）。
    pub synthetic: bool,
    /// 结构化报告 JSON（worker 原始报告或调度器合成报告；始终非空）。
    pub report_json: String,
    /// 子进程退出码。
    pub exit_code: Option<i32>,
    /// 是否因超时被终止。
    pub timed_out: bool,
    /// 是否被调度器杀死。
    pub killed: bool,
    /// 相对调度开始的启动毫秒。
    pub started_ms: u64,
    /// 相对调度开始的完成毫秒。
    pub finished_ms: u64,
    /// 失败现场保存路径。
    pub saved_failure_path: Option<String>,
    /// 调度/失败说明。
    pub detail: Option<String>,
}

/// 一次调度的汇总与逐任务结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleOutcome {
    /// 按提交顺序排列的逐任务结果。
    pub results: Vec<TaskResult>,
    /// 全部报告声明的窗口创建总数（默认无头调度必须为 0）。
    pub windows_created: u32,
    /// 调度结束后仍存活的子进程数（正常必须为 0）。
    pub leftover_child_processes: usize,
    /// 没有报告记录的任务数（正常必须为 0）。
    pub lost_reports: usize,
    /// 缺少 worker 原生报告而由调度器合成的任务数（崩溃/超时在预期内）。
    pub missing_worker_reports: usize,
    /// 失败现场文件数。
    pub failure_artifacts: usize,
    /// 总并发峰值。
    pub peak_concurrency: usize,
    /// CPU 队列并发峰值。
    pub peak_cpu_concurrency: usize,
    /// GPU 队列并发峰值。
    pub peak_gpu_concurrency: usize,
    /// 实机队列并发峰值。
    pub peak_device_concurrency: usize,
    /// 调度总耗时（毫秒）。
    pub elapsed_ms: u64,
}

impl ScheduleOutcome {
    /// 统计某状态的任务数。
    pub fn count(&self, status: RunStatus) -> usize {
        self.results.iter().filter(|result| result.status == status).count()
    }

    /// 通过任务数。
    pub fn passed(&self) -> usize {
        self.count(RunStatus::Passed)
    }

    /// 失败（非通过且非跳过）任务数。
    pub fn failed(&self) -> usize {
        self.results.iter().filter(|result| !result.status.is_success() && result.status != RunStatus::Skipped).count()
    }

    /// 人类可读摘要。
    pub fn summary(&self) -> String {
        format!(
            "total={} passed={} assertion_failed={} crashed={} timed_out={} blocked={} unsupported={} skipped={} windows={} leftover={} lost_reports={} peak={}",
            self.results.len(),
            self.count(RunStatus::Passed),
            self.count(RunStatus::AssertionFailed),
            self.count(RunStatus::Crashed),
            self.count(RunStatus::TimedOut),
            self.count(RunStatus::Blocked),
            self.count(RunStatus::Unsupported),
            self.count(RunStatus::Skipped),
            self.windows_created,
            self.leftover_child_processes,
            self.lost_reports,
            self.peak_concurrency
        )
    }

    /// 机器可读 JSON。
    pub fn report_json(&self) -> String {
        let results = self
            .results
            .iter()
            .map(|result| {
                format!(
                    "{{\"task_id\":{},\"product\":{},\"case\":{},\"mode\":{},\"seed\":{},\"status\":{},\"synthetic\":{},\"exit_code\":{},\"timed_out\":{},\"killed\":{},\"started_ms\":{},\"finished_ms\":{},\"saved_failure_path\":{},\"detail\":{},\"report\":{}}}",
                    json::escape(&result.task_id),
                    json::escape(&result.product),
                    json::escape(&result.case),
                    json::escape(result.mode.as_str()),
                    result.seed,
                    json::escape(result.status.as_str()),
                    json::bool_str(result.synthetic),
                    match result.exit_code {
                        Some(code) => code.to_string(),
                        None => "null".to_string(),
                    },
                    json::bool_str(result.timed_out),
                    json::bool_str(result.killed),
                    result.started_ms,
                    result.finished_ms,
                    json::opt_string(result.saved_failure_path.as_deref()),
                    json::opt_string(result.detail.as_deref()),
                    result.report_json
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let counts_sum = self.count(RunStatus::Passed)
            + self.count(RunStatus::AssertionFailed)
            + self.count(RunStatus::Crashed)
            + self.count(RunStatus::TimedOut)
            + self.count(RunStatus::Blocked)
            + self.count(RunStatus::Unsupported)
            + self.count(RunStatus::Skipped)
            + self.count(RunStatus::Cancelled);
        let other = self.results.len().saturating_sub(counts_sum);
        format!(
            "{{\"schema\":\"sparkle.harness.schedule/v1\",\"total\":{},\"passed\":{},\"assertion_failed\":{},\"crashed\":{},\"timed_out\":{},\"blocked\":{},\"unsupported\":{},\"skipped\":{},\"cancelled\":{},\"other\":{},\"windows_created\":{},\"leftover_child_processes\":{},\"lost_reports\":{},\"missing_worker_reports\":{},\"failure_artifacts\":{},\"peak_concurrency\":{},\"peak_cpu_concurrency\":{},\"peak_gpu_concurrency\":{},\"peak_device_concurrency\":{},\"elapsed_ms\":{},\"results\":[{}]}}",
            self.results.len(),
            self.count(RunStatus::Passed),
            self.count(RunStatus::AssertionFailed),
            self.count(RunStatus::Crashed),
            self.count(RunStatus::TimedOut),
            self.count(RunStatus::Blocked),
            self.count(RunStatus::Unsupported),
            self.count(RunStatus::Skipped),
            self.count(RunStatus::Cancelled),
            other,
            self.windows_created,
            self.leftover_child_processes,
            self.lost_reports,
            self.missing_worker_reports,
            self.failure_artifacts,
            self.peak_concurrency,
            self.peak_cpu_concurrency,
            self.peak_gpu_concurrency,
            self.peak_device_concurrency,
            self.elapsed_ms,
            results
        )
    }
}

struct RunningChild {
    index: usize,
    child: Child,
    spawned_at: Instant,
    started_ms: u64,
    timeout_ms: u64,
    report_path: PathBuf,
    class: QueueClass,
    window_observer: Option<WindowObserver>,
    window_observer_error: Option<String>,
}

/// 对外部窗口观测结果的统一提取，避免把“未观测”误当作“零窗口”。
fn stop_window_observer(observer: Option<WindowObserver>, error: Option<String>) -> Option<Result<u32, String>> {
    if let Some(message) = error {
        return Some(Err(message));
    }
    let observer = observer?;
    let creations = observer.stop().into_iter().filter(|event| event.kind == crate::window::WindowEventKind::Create).count();
    Some(Ok(u32::try_from(creations).unwrap_or(u32::MAX)))
}

fn start_window_observer(pid: u32) -> (Option<WindowObserver>, Option<String>) {
    if !cfg!(windows) {
        return (None, None);
    }
    match WindowObserver::start(pid) {
        Ok(observer) => (Some(observer), None),
        Err(error) => (None, Some(error.to_string())),
    }
}

/// 执行一批任务：按依赖与槽位启动独立子进程，保存失败现场并汇总结构化报告。
pub fn run_schedule(
    tasks: Vec<TaskSpec>,
    config: &ScheduleConfig,
    launcher: &dyn WorkerLauncher,
    work_dir: &Path,
) -> Result<ScheduleOutcome, HarnessError> {
    let schedule_start = Instant::now();
    let mut index_of: HashMap<String, usize> = HashMap::new();
    for (index, task) in tasks.iter().enumerate() {
        if task.id.is_empty() {
            return Err(HarnessError::InvalidSpec("task id must not be empty".to_string()));
        }
        if index_of.insert(task.id.clone(), index).is_some() {
            return Err(HarnessError::InvalidSpec(format!("duplicate task id `{}`", task.id)));
        }
    }
    for task in &tasks {
        for dep in &task.depends_on {
            if dep == &task.id {
                return Err(HarnessError::InvalidSpec(format!("task `{}` depends on itself", task.id)));
            }
            if !index_of.contains_key(dep) {
                return Err(HarnessError::InvalidSpec(format!("task `{}` depends on unknown task `{dep}`", task.id)));
            }
        }
    }
    let reports_dir = work_dir.join("reports");
    let failures_dir = work_dir.join("failures");
    let requests_dir = work_dir.join("requests");
    fs::create_dir_all(&reports_dir)
        .map_err(|err| HarnessError::Scenario(format!("cannot create reports dir {}: {err}", reports_dir.display())))?;
    fs::create_dir_all(&failures_dir)
        .map_err(|err| HarnessError::Scenario(format!("cannot create failures dir {}: {err}", failures_dir.display())))?;
    fs::create_dir_all(&requests_dir)
        .map_err(|err| HarnessError::Scenario(format!("cannot create requests dir {}: {err}", requests_dir.display())))?;

    let total = tasks.len();
    let mut results: Vec<Option<TaskResult>> = vec![None; total];
    let mut running: Vec<RunningChild> = Vec::new();
    let mut counts = [0usize; 3];
    let mut peaks = [0usize; 3];
    let mut peak_concurrency = 0usize;
    let mut failure_artifacts = 0usize;
    let mut missing_worker_reports = 0usize;
    let poll_interval = Duration::from_millis(config.poll_interval_ms.max(1));

    loop {
        // 1. 启动可运行任务，或把前置失败/队列禁用的任务显式跳过。
        let mut progressed = true;
        while progressed {
            progressed = false;
            for index in 0..total {
                if results[index].is_some() || running.iter().any(|running| running.index == index) {
                    continue;
                }
                let task = &tasks[index];
                let mut deps_done = true;
                let mut deps_ok = true;
                for dep in &task.depends_on {
                    let dep_index = index_of[dep];
                    match &results[dep_index] {
                        Some(result) => {
                            if !result.status.is_success() {
                                deps_ok = false;
                            }
                        }
                        None => {
                            deps_done = false;
                            break;
                        }
                    }
                }
                if !deps_done {
                    continue;
                }
                let now_ms = schedule_start.elapsed().as_millis() as u64;
                if !deps_ok {
                    let mut artifacts = failure_artifacts;
                    results[index] = Some(synthetic_result(
                        task,
                        RunStatus::Skipped,
                        "prerequisite task did not pass",
                        &failures_dir,
                        &mut artifacts,
                        &mut missing_worker_reports,
                        now_ms,
                        now_ms,
                        None,
                    ));
                    failure_artifacts = artifacts;
                    progressed = true;
                    continue;
                }
                if task.protocol_version != PROTOCOL_VERSION {
                    let mut artifacts = failure_artifacts;
                    results[index] = Some(synthetic_result(
                        task,
                        RunStatus::Unsupported,
                        &format!("worker protocol version {} is incompatible with supported version {PROTOCOL_VERSION}", task.protocol_version),
                        &failures_dir,
                        &mut artifacts,
                        &mut missing_worker_reports,
                        now_ms,
                        now_ms,
                        None,
                    ));
                    failure_artifacts = artifacts;
                    progressed = true;
                    continue;
                }
                let class = task.queue_class();
                let limit = config.slots_for(class);
                if limit == 0 {
                    let mut artifacts = failure_artifacts;
                    results[index] = Some(synthetic_result(
                        task,
                        RunStatus::Skipped,
                        "queue disabled by config (slots = 0)",
                        &failures_dir,
                        &mut artifacts,
                        &mut missing_worker_reports,
                        now_ms,
                        now_ms,
                        None,
                    ));
                    failure_artifacts = artifacts;
                    progressed = true;
                    continue;
                }
                let class_index = class.index();
                if counts[class_index] >= limit {
                    continue;
                }
                let report_path = reports_dir.join(format!("{:03}-{}.json", index, sanitize(&task.id)));
                let request_path = requests_dir.join(format!("{:03}-{}.json", index, sanitize(&task.id)));
                let request = WorkerRequest {
                    schema: PROTOCOL_SCHEMA.to_string(),
                    protocol_version: PROTOCOL_VERSION,
                    task_id: task.id.clone(),
                    product: task.product.clone(),
                    build: task.build.clone(),
                    case: task.case.clone(),
                    mode: task.mode,
                    seed: task.seed,
                    timeout_ms: task.timeout_ms,
                    requires: task.requires.clone(),
                    report_path: report_path.display().to_string(),
                };
                fs::write(&request_path, request.to_json())
                    .map_err(|err| HarnessError::Scenario(format!("cannot write request {}: {err}", request_path.display())))?;
                let mut command = launcher.command(task, &request_path, &report_path);
                command.stdout(Stdio::null()).stderr(Stdio::null());
                match command.spawn() {
                    Ok(child) => {
                        let (window_observer, window_observer_error) = start_window_observer(child.id());
                        counts[class_index] += 1;
                        peaks[class_index] = peaks[class_index].max(counts[class_index]);
                        peak_concurrency = peak_concurrency.max(running.len() + 1);
                        running.push(RunningChild {
                            index,
                            child,
                            spawned_at: Instant::now(),
                            started_ms: now_ms,
                            timeout_ms: task.timeout_ms,
                            report_path,
                            class,
                            window_observer,
                            window_observer_error,
                        });
                        progressed = true;
                    }
                    Err(err) => {
                        let mut artifacts = failure_artifacts;
                        results[index] = Some(synthetic_result(
                            task,
                            RunStatus::Crashed,
                            &format!("failed to spawn worker: {err}"),
                            &failures_dir,
                            &mut artifacts,
                            &mut missing_worker_reports,
                            now_ms,
                            now_ms,
                            None,
                        ));
                        failure_artifacts = artifacts;
                        progressed = true;
                    }
                }
            }
        }

        if running.is_empty() {
            let mut unresolved = false;
            for index in 0..total {
                if results[index].is_none() {
                    let now_ms = schedule_start.elapsed().as_millis() as u64;
                    let mut artifacts = failure_artifacts;
                    results[index] = Some(synthetic_result(
                        &tasks[index],
                        RunStatus::Skipped,
                        "dependency cycle or unresolved prerequisite",
                        &failures_dir,
                        &mut artifacts,
                        &mut missing_worker_reports,
                        now_ms,
                        now_ms,
                        None,
                    ));
                    failure_artifacts = artifacts;
                    unresolved = true;
                }
            }
            let _ = unresolved;
            break;
        }

        // 2. 回收已退出或超时的子进程。
        let mut i = 0;
        while i < running.len() {
            let status = running[i].child.try_wait();
            match status {
                Ok(Some(exit)) => {
                    let mut child = running.swap_remove(i);
                    counts[child.class.index()] -= 1;
                    let finished_ms = schedule_start.elapsed().as_millis() as u64;
                    let index = child.index;
                    let observed_windows =
                        stop_window_observer(child.window_observer.take(), child.window_observer_error.take());
                    let mut artifacts = failure_artifacts;
                    let mut missing = missing_worker_reports;
                    let result = classify_exit(
                        &tasks[index],
                        &child.report_path,
                        exit,
                        observed_windows,
                        &failures_dir,
                        &mut artifacts,
                        &mut missing,
                        child.started_ms,
                        finished_ms,
                    );
                    failure_artifacts = artifacts;
                    missing_worker_reports = missing;
                    results[index] = Some(result);
                }
                Ok(None) => {
                    let index = running[i].index;
                    let timeout_ms = running[i].timeout_ms;
                    if running[i].spawned_at.elapsed().as_millis() as u64 >= timeout_ms {
                        let mut child = running.swap_remove(i);
                        counts[child.class.index()] -= 1;
                        let _ = child.child.kill();
                        let _ = child.child.wait();
                        let _ = stop_window_observer(child.window_observer.take(), child.window_observer_error.take());
                        let finished_ms = schedule_start.elapsed().as_millis() as u64;
                        let mut artifacts = failure_artifacts;
                        let mut missing = missing_worker_reports;
                        let result = synthetic_result(
                            &tasks[index],
                            RunStatus::TimedOut,
                            &format!("worker exceeded {timeout_ms} ms timeout and was killed"),
                            &failures_dir,
                            &mut artifacts,
                            &mut missing,
                            child.started_ms,
                            finished_ms,
                            Some(true),
                        );
                        failure_artifacts = artifacts;
                        missing_worker_reports = missing;
                        results[index] = Some(result);
                    }
                    else {
                        i += 1;
                    }
                }
                Err(err) => {
                    let mut child = running.swap_remove(i);
                    counts[child.class.index()] -= 1;
                    let _ = child.child.kill();
                    let _ = child.child.wait();
                    let _ = stop_window_observer(child.window_observer.take(), child.window_observer_error.take());
                    let finished_ms = schedule_start.elapsed().as_millis() as u64;
                    let index = child.index;
                    let mut artifacts = failure_artifacts;
                    let mut missing = missing_worker_reports;
                    let result = synthetic_result(
                        &tasks[index],
                        RunStatus::Crashed,
                        &format!("worker wait failed: {err}"),
                        &failures_dir,
                        &mut artifacts,
                        &mut missing,
                        child.started_ms,
                        finished_ms,
                        None,
                    );
                    failure_artifacts = artifacts;
                    missing_worker_reports = missing;
                    results[index] = Some(result);
                }
            }
        }
        if !running.is_empty() {
            thread::sleep(poll_interval);
        }
    }

    let final_results: Vec<TaskResult> = results.into_iter().map(|result| result.expect("every scheduled task has a result")).collect();
    for task in &tasks {
        let _ = task;
    }
    let windows_created: u32 = final_results.iter().map(extract_windows).sum();
    let lost_reports = final_results.iter().filter(|result| result.report_json.trim().is_empty()).count();
    let leftover_child_processes = running.len();
    Ok(ScheduleOutcome {
        results: final_results,
        windows_created,
        leftover_child_processes,
        lost_reports,
        missing_worker_reports,
        failure_artifacts,
        peak_concurrency,
        peak_cpu_concurrency: peaks[0],
        peak_gpu_concurrency: peaks[1],
        peak_device_concurrency: peaks[2],
        elapsed_ms: schedule_start.elapsed().as_millis() as u64,
    })
}

fn extract_windows(result: &TaskResult) -> u32 {
    extract_report_windows(&result.report_json)
}

fn extract_report_windows(report_json: &str) -> u32 {
    let needle = "\"windows_created\":";
    report_json
        .find(needle)
        .and_then(|start| {
            let rest = &report_json[start + needle.len()..];
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            rest[..end].parse::<u32>().ok()
        })
        .unwrap_or(0)
}

fn extract_report_assertion_count(report_json: &str) -> Option<usize> {
    let needle = "\"assertions\":";
    let start = report_json.find(needle)? + needle.len();
    let rest = report_json[start..].trim_start();
    let rest = rest.strip_prefix('[')?;
    let rest = rest.trim_start();
    if rest.starts_with(']') {
        Some(0)
    }
    else {
        Some(1)
    }
}

fn classify_exit(
    task: &TaskSpec,
    report_path: &Path,
    exit: ExitStatus,
    observed_windows: Option<Result<u32, String>>,
    failures_dir: &Path,
    failure_artifacts: &mut usize,
    missing_worker_reports: &mut usize,
    started_ms: u64,
    finished_ms: u64,
) -> TaskResult {
    let raw = fs::read_to_string(report_path).ok();
    let parsed = raw.as_deref().and_then(parse_report_status);
    let (status, synthetic, report_json, detail) = match (raw, parsed) {
        (Some(text), Some(parsed_status)) => {
            let exit_code = exit.code();
            let reported_windows = extract_report_windows(&text);
            let observed_count = match &observed_windows {
                Some(Ok(count)) => *count,
                _ => 0,
            };
            let windows_created = reported_windows.max(observed_count);
            let assertions = extract_report_assertion_count(&text);
            let violation: Option<(RunStatus, String)> = if parsed_status == RunStatus::Passed && exit_code != Some(0) {
                Some((
                    RunStatus::Crashed,
                    format!(
                        "worker reported passed but exited with code {}",
                        exit_code.map(|c| c.to_string()).unwrap_or_else(|| "none".to_string())
                    ),
                ))
            }
            else if parsed_status == RunStatus::Passed && assertions == Some(0) {
                Some((RunStatus::AssertionFailed, "worker reported passed without any assertions".to_string()))
            }
            else if parsed_status == RunStatus::Passed && !task.mode.needs_window() && windows_created > 0 {
                Some((
                    RunStatus::AssertionFailed,
                    format!("headless worker created {windows_created} window(s) (externally observed: {observed_count}, self-reported: {reported_windows})"),
                ))
            }
            else if parsed_status == RunStatus::Passed && !task.mode.needs_window() && cfg!(windows) && observed_windows.is_none() {
                Some((RunStatus::AssertionFailed, "headless worker window observation unavailable".to_string()))
            }
            else if parsed_status == RunStatus::Passed && !task.mode.needs_window() && observed_windows.as_ref().is_some_and(|result| result.is_err()) {
                let reason = observed_windows
                    .as_ref()
                    .and_then(|result| result.as_ref().err().cloned())
                    .unwrap_or_else(|| "unknown observer error".to_string());
                Some((RunStatus::AssertionFailed, format!("headless worker window observation failed: {reason}")))
            }
            else {
                None
            };
            if let Some((forced_status, message)) = violation {
                let synthetic_report = synthetic_report_json(task, forced_status, &message, windows_created);
                (forced_status, true, synthetic_report, Some(message))
            }
            else {
                let detail = if parsed_status == RunStatus::Passed {
                    None
                }
                else {
                    Some(format!("worker reported {}", parsed_status.as_str()))
                };
                (parsed_status, false, text, detail)
            }
        }
        (Some(_text), None) => {
            *missing_worker_reports += 1;
            let detail = format!(
                "worker report has no readable status (exit code {})",
                exit.code().map(|c| c.to_string()).unwrap_or_else(|| "none".to_string())
            );
            (RunStatus::Crashed, true, synthetic_report_json(task, RunStatus::Crashed, &detail, 0), Some(detail))
        }
        (None, _) => {
            *missing_worker_reports += 1;
            let detail = format!(
                "worker exited without report (exit code {})",
                exit.code().map(|c| c.to_string()).unwrap_or_else(|| "signal/abort".to_string())
            );
            (RunStatus::Crashed, true, synthetic_report_json(task, RunStatus::Crashed, &detail, 0), Some(detail))
        }
    };
    let saved_failure_path = if status == RunStatus::Passed {
        let _ = fs::remove_file(report_path);
        None
    }
    else {
        let file_name = report_path.file_name().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("unknown.json"));
        let dest = failures_dir.join(file_name);
        let _ = fs::write(&dest, &report_json);
        let _ = fs::remove_file(report_path);
        *failure_artifacts += 1;
        Some(dest.display().to_string())
    };
    TaskResult {
        task_id: task.id.clone(),
        product: task.product.clone(),
        case: task.case.clone(),
        mode: task.mode,
        seed: task.seed,
        status,
        synthetic,
        report_json,
        exit_code: exit.code(),
        timed_out: false,
        killed: false,
        started_ms,
        finished_ms,
        saved_failure_path,
        detail,
    }
}

fn synthetic_result(
    task: &TaskSpec,
    status: RunStatus,
    reason: &str,
    failures_dir: &Path,
    failure_artifacts: &mut usize,
    missing_worker_reports: &mut usize,
    started_ms: u64,
    finished_ms: u64,
    killed: Option<bool>,
) -> TaskResult {
    *missing_worker_reports += 1;
    let report_json = synthetic_report_json(task, status, reason, 0);
    let dest = failures_dir.join(format!("{}-synthetic.json", sanitize(&task.id)));
    let _ = fs::write(&dest, &report_json);
    *failure_artifacts += 1;
    TaskResult {
        task_id: task.id.clone(),
        product: task.product.clone(),
        case: task.case.clone(),
        mode: task.mode,
        seed: task.seed,
        status,
        synthetic: true,
        report_json,
        exit_code: None,
        timed_out: status == RunStatus::TimedOut,
        killed: killed.unwrap_or(false),
        started_ms,
        finished_ms,
        saved_failure_path: Some(dest.display().to_string()),
        detail: Some(reason.to_string()),
    }
}

fn parse_report_status(json: &str) -> Option<RunStatus> {
    let needle = "\"status\":\"";
    let start = json.find(needle)? + needle.len();
    let rest = &json[start..];
    let end = rest.find('"')?;
    match &rest[..end] {
        "passed" => Some(RunStatus::Passed),
        "assertion_failed" => Some(RunStatus::AssertionFailed),
        "crashed" => Some(RunStatus::Crashed),
        "timed_out" => Some(RunStatus::TimedOut),
        "blocked" => Some(RunStatus::Blocked),
        "unsupported" => Some(RunStatus::Unsupported),
        "skipped" => Some(RunStatus::Skipped),
        "cancelled" => Some(RunStatus::Cancelled),
        _ => None,
    }
}

fn rerun_command(task: &TaskSpec) -> String {
    format!("spark test --game {} --case {} --seed {} --mode {}", task.product, task.case, task.seed, task.mode.as_str())
}

fn synthetic_report_json(task: &TaskSpec, status: RunStatus, reason: &str, windows: u32) -> String {
    let rerun = rerun_command(task);
    format!(
        "{{\"schema\":\"sparkle.harness.report/v1\",\"product\":{},\"case\":{},\"mode\":{},\"seed\":{},\"status\":{},\"assertions\":[],\"steps_committed\":0,\"frames_completed\":0,\"first_diff\":null,\"failure\":{{\"scenario\":{},\"seed\":{},\"last_committed_step\":0,\"last_phase\":null,\"first_diff\":null,\"timeline_tail\":[],\"rerun_command\":{},\"reason\":{}}},\"rerun_command\":{},\"windows_created\":{},\"observations\":0,\"dropped_observations\":0,\"pending_inputs\":0,\"runtime_error\":null,\"scheduler\":{{\"synthetic\":true}}}}",
        json::escape(&task.product),
        json::escape(&task.case),
        json::escape(task.mode.as_str()),
        task.seed,
        json::escape(status.as_str()),
        json::escape(&format!("{}/{}", task.product, task.case)),
        task.seed,
        json::escape(&rerun),
        json::escape(reason),
        json::escape(&rerun),
        windows
    )
}

fn sanitize(id: &str) -> String {
    id.chars().map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' }).collect()
}

/// 产品目录条目：用于按共享组件筛选受影响任务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameCatalogEntry {
    /// 游戏/产品短名。
    pub game: String,
    /// 产品标识。
    pub product: String,
    /// 依赖的共享组件名。
    pub components: Vec<String>,
    /// 该游戏的无头用例名。
    pub cases: Vec<String>,
}

/// 按代码依赖关系选择受影响游戏；共享运行时变更执行全量回归。
pub fn select_affected<'a>(
    entries: &'a [GameCatalogEntry],
    changed_components: &[String],
    shared_runtime_changed: bool,
) -> Vec<&'a GameCatalogEntry> {
    if shared_runtime_changed {
        return entries.iter().collect();
    }
    if changed_components.is_empty() {
        return Vec::new();
    }
    entries
        .iter()
        .filter(|entry| entry.components.iter().any(|component| changed_components.iter().any(|changed| changed == component)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exit_with(code: &str) -> ExitStatus {
        if cfg!(windows) {
            Command::new("cmd").args(["/C", "exit", code]).status().unwrap()
        }
        else {
            Command::new("sh").args(["-c", &format!("exit {code}")]).status().unwrap()
        }
    }

    fn temp_case_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sparkle-schedule-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("failures")).unwrap();
        dir
    }

    fn run_case(name: &str, report: Option<&str>, exit_code: &str, mode: TestMode) -> TaskResult {
        run_case_observed(name, report, exit_code, mode, Some(Ok(0)))
    }

    fn run_case_observed(
        name: &str,
        report: Option<&str>,
        exit_code: &str,
        mode: TestMode,
        observed_windows: Option<Result<u32, String>>,
    ) -> TaskResult {
        let dir = temp_case_dir(name);
        let report_path = dir.join("worker-report.json");
        if let Some(text) = report {
            fs::write(&report_path, text).unwrap();
        }
        let failures = dir.join("failures");
        let task = TaskSpec::new("case", "cs", name, mode);
        let mut failure_artifacts = 0;
        let mut missing = 0;
        let result = classify_exit(
            &task,
            &report_path,
            exit_with(exit_code),
            observed_windows,
            &failures,
            &mut failure_artifacts,
            &mut missing,
            0,
            1,
        );
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn passed_report_with_zero_exit_is_accepted() {
        let report = r#"{"status":"passed","assertions":[{"field":"x"}],"windows_created":0}"#;
        let result = run_case("ok", Some(report), "0", TestMode::Sim);
        assert_eq!(result.status, RunStatus::Passed);
        assert!(!result.synthetic);
    }

    #[test]
    fn passed_report_with_nonzero_exit_is_crashed() {
        let report = r#"{"status":"passed","assertions":[{"field":"x"}],"windows_created":0}"#;
        let result = run_case("nonzero", Some(report), "7", TestMode::Sim);
        assert_eq!(result.status, RunStatus::Crashed);
        assert!(result.synthetic);
        assert!(result.detail.unwrap_or_default().contains("exited with code 7"));
    }

    #[test]
    fn passed_report_without_assertions_is_rejected() {
        let report = r#"{"status":"passed","assertions":[],"windows_created":0}"#;
        let result = run_case("empty-assertions", Some(report), "0", TestMode::Sim);
        assert_eq!(result.status, RunStatus::AssertionFailed);
        assert!(result.synthetic);
    }

    #[test]
    fn headless_report_that_created_windows_is_rejected() {
        let report = r#"{"status":"passed","assertions":[{"field":"x"}],"windows_created":2}"#;
        let result = run_case("window-leak", Some(report), "0", TestMode::Sim);
        assert_eq!(result.status, RunStatus::AssertionFailed);
        assert!(result.synthetic);
        assert!(result.detail.unwrap_or_default().contains("2 window"));
    }

    #[test]
    fn headless_self_reported_zero_is_rejected_when_external_observer_sees_window() {
        let report = r#"{"status":"passed","assertions":[{"field":"x"}],"windows_created":0}"#;
        let result = run_case_observed("external-window-leak", Some(report), "0", TestMode::Sim, Some(Ok(1)));
        assert_eq!(result.status, RunStatus::AssertionFailed);
        assert!(result.synthetic);
        let detail = result.detail.unwrap_or_default();
        assert!(detail.contains("externally observed: 1"), "{detail}");
        assert!(detail.contains("self-reported: 0"), "{detail}");
    }

    #[test]
    fn headless_passed_without_window_observation_is_rejected_on_windows() {
        let report = r#"{"status":"passed","assertions":[{"field":"x"}],"windows_created":0}"#;
        let result = run_case_observed("unobserved", Some(report), "0", TestMode::Sim, None);
        if cfg!(windows) {
            assert_eq!(result.status, RunStatus::AssertionFailed);
            assert!(result.detail.unwrap_or_default().contains("observation unavailable"));
        }
        else {
            assert_eq!(result.status, RunStatus::Passed);
        }
    }

    #[test]
    fn missing_report_is_crashed() {
        let result = run_case("missing", None, "0", TestMode::Sim);
        assert_eq!(result.status, RunStatus::Crashed);
        assert!(result.synthetic);
    }
}
