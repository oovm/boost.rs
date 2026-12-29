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
    report::{REPORT_SCHEMA, RunStatus},
    scenario::{HarnessError, TestMode},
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
    /// 前置输入要求，随协议请求交给 worker；缺失时由用例报告 `blocked`。
    pub requires: Vec<String>,
    /// 通过前必须完成的最少逻辑步数；0 表示由产品用例自行约束。
    pub required_steps: u64,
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
            required_steps: 0,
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
    let mut spawned_pids: Vec<u32> = Vec::new();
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
                        RunStatus::Blocked,
                        &format!("explicitly requested {} queue is unavailable (slots = 0)", class.as_str()),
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
                        let pid = child.id();
                        spawned_pids.push(pid);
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
                    let child = running.swap_remove(i);
                    counts[child.class.index()] -= 1;
                    let finished_ms = schedule_start.elapsed().as_millis() as u64;
                    let index = child.index;
                    let mut artifacts = failure_artifacts;
                    let mut missing = missing_worker_reports;
                    let result = classify_exit(
                        &tasks[index],
                        &child.report_path,
                        exit,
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
    let leftover_child_processes = observe_and_terminate_descendants(&spawned_pids);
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
    let needle = "\"windows_created\":";
    result
        .report_json
        .find(needle)
        .and_then(|start| {
            let rest = &result.report_json[start + needle.len()..];
            let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            rest[..end].parse::<u32>().ok()
        })
        .unwrap_or(0)
}

fn classify_exit(
    task: &TaskSpec,
    report_path: &Path,
    exit: ExitStatus,
    failures_dir: &Path,
    failure_artifacts: &mut usize,
    missing_worker_reports: &mut usize,
    started_ms: u64,
    finished_ms: u64,
) -> TaskResult {
    let raw = fs::read_to_string(report_path).ok();
    let parsed = raw.as_deref().map(parse_worker_report);
    let exit_ok = exit.success();

    let (status, synthetic, report_json, archive_source, mut detail) = match (&raw, parsed) {
        (Some(text), Some(Ok(facts))) => {
            if facts.status == RunStatus::Passed {
                let mut violations = Vec::new();
                if facts.schema != REPORT_SCHEMA {
                    violations.push(format!("report schema `{}` is not `{REPORT_SCHEMA}`", facts.schema));
                }
                if !exit_ok {
                    violations.push(format!(
                        "worker reported passed but exited with code {}",
                        exit.code().map(|code| code.to_string()).unwrap_or_else(|| "none".to_string())
                    ));
                }
                if facts.assertions == 0 {
                    violations.push("worker reported passed with no assertions".to_string());
                }
                if !facts.assertions_all_passed {
                    violations.push("worker reported passed while an assertion is not passed".to_string());
                }
                if facts.steps_committed < task.required_steps {
                    violations.push(format!(
                        "worker committed {} logical step(s) before exiting; required at least {}",
                        facts.steps_committed, task.required_steps
                    ));
                }
                if facts.pending_inputs != 0 {
                    violations.push(format!(
                        "worker reported passed with {} undelivered planned input(s)",
                        facts.pending_inputs
                    ));
                }
                if is_headless(task.mode) && facts.windows_created != 0 {
                    violations.push(format!(
                        "headless worker created {} window(s)",
                        facts.windows_created
                    ));
                }
                if violations.is_empty() {
                    (RunStatus::Passed, false, text.clone(), None, None)
                }
                else {
                    *missing_worker_reports += 1;
                    let reason = violations.join("; ");
                    let body = synthetic_report_json(task, RunStatus::Crashed, &reason, facts.windows_created);
                    (RunStatus::Crashed, true, body, Some(text.clone()), Some(reason))
                }
            }
            else {
                let detail = Some(format!("worker reported {}", facts.status.as_str()));
                (facts.status, false, text.clone(), Some(text.clone()), detail)
            }
        }
        (Some(text), Some(Err(reason))) => {
            *missing_worker_reports += 1;
            let detail = format!("worker report rejected: {reason}");
            let body = synthetic_report_json(task, RunStatus::Crashed, &detail, 0);
            (RunStatus::Crashed, true, body, Some(text.clone()), Some(detail))
        }
        (Some(text), None) => {
            *missing_worker_reports += 1;
            let detail = "worker report missing or unreadable".to_string();
            let body = synthetic_report_json(task, RunStatus::Crashed, &detail, 0);
            (RunStatus::Crashed, true, body, Some(text.clone()), Some(detail))
        }
        (None, _) => {
            *missing_worker_reports += 1;
            let detail = format!(
                "worker exited without report (exit code {})",
                exit.code().map(|c| c.to_string()).unwrap_or_else(|| "signal/abort".to_string())
            );
            let body = synthetic_report_json(task, RunStatus::Crashed, &detail, 0);
            (RunStatus::Crashed, true, body, None, Some(detail))
        }
    };

    let saved_failure_path = if status == RunStatus::Passed {
        let _ = fs::remove_file(report_path);
        None
    }
    else {
        let body = archive_source.as_deref().unwrap_or(&report_json);
        match archive_failure(report_path, failures_dir, body) {
            Ok(dest) => {
                *failure_artifacts += 1;
                Some(dest.display().to_string())
            }
            Err(err) => {
                let note = format!("failure report could not be archived: {err}; original report kept at {}", report_path.display());
                detail = Some(match detail {
                    Some(existing) => format!("{existing}; {note}"),
                    None => note,
                });
                Some(report_path.display().to_string())
            }
        }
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

fn archive_failure(report_path: &Path, failures_dir: &Path, body: &str) -> Result<PathBuf, String> {
    let file_name = report_path.file_name().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("unknown.json"));
    let dest = failures_dir.join(&file_name);
    let temp = failures_dir.join(format!(".{}.{}.tmp", file_name.to_string_lossy(), std::process::id()));
    fs::write(&temp, body).map_err(|err| format!("write {}: {err}", temp.display()))?;
    if let Err(err) = fs::rename(&temp, &dest) {
        let _ = fs::remove_file(&temp);
        return Err(format!("rename to {}: {err}", dest.display()));
    }
    let _ = fs::remove_file(report_path);
    Ok(dest)
}

struct WorkerReportFacts {
    schema: String,
    status: RunStatus,
    assertions: usize,
    assertions_all_passed: bool,
    steps_committed: u64,
    windows_created: u32,
    pending_inputs: usize,
}

fn parse_worker_report(text: &str) -> Result<WorkerReportFacts, String> {
    let value = json::parse(text)?;
    let object = value.as_object().ok_or_else(|| "worker report must be an object".to_string())?;
    let schema = object
        .get("schema")
        .and_then(json::Value::as_str)
        .ok_or_else(|| "worker report `schema` must be a string".to_string())?
        .to_string();
    let status_name = object
        .get("status")
        .and_then(json::Value::as_str)
        .ok_or_else(|| "worker report `status` must be a string".to_string())?;
    let status = run_status_from_name(status_name)
        .ok_or_else(|| format!("worker report has unknown status `{status_name}`"))?;
    let assertions = object
        .get("assertions")
        .and_then(json::Value::as_array)
        .ok_or_else(|| "worker report `assertions` must be an array".to_string())?;
    let assertions_all_passed = assertions
        .iter()
        .all(|item| item.get("passed").and_then(json::Value::as_bool) == Some(true));
    let steps_committed = object
        .get("steps_committed")
        .and_then(json::Value::as_u64)
        .ok_or_else(|| "worker report `steps_committed` must be an unsigned integer".to_string())?;
    let windows_created = object
        .get("windows_created")
        .and_then(json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| "worker report `windows_created` must be a u32".to_string())?;
    let pending_inputs = object
        .get("pending_inputs")
        .and_then(json::Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| "worker report `pending_inputs` must be an unsigned integer".to_string())?;
    Ok(WorkerReportFacts {
        schema,
        status,
        assertions: assertions.len(),
        assertions_all_passed,
        steps_committed,
        windows_created,
        pending_inputs,
    })
}

fn run_status_from_name(name: &str) -> Option<RunStatus> {
    match name {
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

fn is_headless(mode: TestMode) -> bool {
    matches!(mode, TestMode::Sim | TestMode::Frame | TestMode::Audio | TestMode::Offscreen)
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
    let windows = 0;
    let report_json = synthetic_report_json(task, status, reason, windows);
    let dest = failures_dir.join(format!("{}-synthetic.json", sanitize(&task.id)));
    let temp = failures_dir.join(format!(".{}-synthetic.{}.tmp", sanitize(&task.id), std::process::id()));
    let saved_failure_path = match fs::write(&temp, &report_json).and_then(|_| fs::rename(&temp, &dest)) {
        Ok(()) => {
            *failure_artifacts += 1;
            Some(dest.display().to_string())
        }
        Err(_) => {
            let _ = fs::remove_file(&temp);
            None
        }
    };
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
        saved_failure_path,
        detail: Some(reason.to_string()),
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

#[cfg(windows)]
fn observe_and_terminate_descendants(roots: &[u32]) -> usize {
    use std::collections::HashSet;

    if roots.is_empty() {
        return 0;
    }
    let roots: HashSet<u32> = roots.iter().copied().collect();
    let table = windows_process_table();
    let mut descendants: HashSet<u32> = HashSet::new();
    loop {
        let mut changed = false;
        for (pid, parent) in &table {
            if !descendants.contains(pid) && (roots.contains(parent) || descendants.contains(parent)) {
                descendants.insert(*pid);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for pid in &descendants {
        windows_terminate_process(*pid);
    }
    descendants.len()
}

#[cfg(windows)]
fn windows_process_table() -> Vec<(u32, u32)> {
    use std::mem;

    type Handle = isize;

    #[repr(C)]
    struct ProcessEntry32W {
        size: u32,
        usage: u32,
        process_id: u32,
        default_heap_id: usize,
        module_id: u32,
        threads: u32,
        parent_process_id: u32,
        pri_class_base: i32,
        flags: u32,
        exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
        fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    let mut rows = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(0x0000_0002, 0);
        if snapshot == -1 {
            return rows;
        }
        let mut entry: ProcessEntry32W = mem::zeroed();
        entry.size = mem::size_of::<ProcessEntry32W>() as u32;
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                rows.push((entry.process_id, entry.parent_process_id));
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
    }
    rows
}

#[cfg(windows)]
fn windows_terminate_process(pid: u32) {
    type Handle = isize;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> Handle;
        fn TerminateProcess(process: Handle, exit_code: u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    unsafe {
        let handle = OpenProcess(0x0001, 0, pid);
        if handle != 0 {
            let _ = TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
}

#[cfg(target_os = "linux")]
fn observe_and_terminate_descendants(roots: &[u32]) -> usize {
    use std::collections::{HashMap, HashSet};

    if roots.is_empty() {
        return 0;
    }
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let _state = fields.next();
            let Some(ppid) = fields.next().and_then(|value| value.parse::<u32>().ok()) else {
                continue;
            };
            children.entry(ppid).or_default().push(pid);
        }
    }
    let roots: HashSet<u32> = roots.iter().copied().collect();
    let mut descendants = HashSet::new();
    let mut stack: Vec<u32> = roots.into_iter().collect();
    while let Some(parent) = stack.pop() {
        if let Some(pids) = children.get(&parent) {
            for pid in pids {
                if descendants.insert(*pid) {
                    stack.push(*pid);
                }
            }
        }
    }
    descendants.len()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn observe_and_terminate_descendants(roots: &[u32]) -> usize {
    let _ = roots;
    0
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
