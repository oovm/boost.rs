//! `spark` 子命令的参数解析与执行层。
//!
//! 本模块只处理 `test`、`debug`、`replay`、`diff` 的命令语义并把结果整理为结构化输出；
//! 用户入口仍是现有 `spark` 命令，不新增独立用户程序。调度与回放分别复用
//! [`crate::schedule::run_schedule`] 与 [`crate::replay::replay_recording`]。

use std::{
    fs,
    path::{Path, PathBuf},
};

use sparkle_runtime::Phase;

use crate::{
    debug::{Breakpoint, DebugOutcome, DebugSession, DebugState, HitReason, PendingView, debug_session_from_report},
    driver::run_scenario,
    json,
    replay::{FirstDiff, recording_from_report_json, replay_recording},
    report::TestReport,
    scenario::{FramePlan, HarnessError, Scenario, ScenarioSpec, TestMode},
    schedule::{ScheduleConfig, ScheduleOutcome, WorkerLauncher, run_schedule},
};

/// 产品场景解析器：把报告里的用例规格还原为可构建的场景适配器。
pub trait ScenarioResolver {
    /// 按产品与用例规格构造场景；找不到时返回错误。
    fn resolve(&self, spec: &ScenarioSpec) -> Result<Box<dyn Scenario>, HarnessError>;
}

/// CLI 执行所需的外部上下文。
pub struct CliContext<'a> {
    /// 用于 `debug`、`replay` 与直接场景 `test` 的产品场景解析器。
    pub resolver: Option<&'a dyn ScenarioResolver>,
    /// 用于 `test --catalog` 的产品 worker 启动器。
    pub launcher: Option<&'a dyn WorkerLauncher>,
    /// 调度器工作目录（请求、报告与失败现场）。
    pub work_dir: &'a Path,
}

/// 一次 CLI 执行的输出与退出码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOutcome {
    /// 进程退出码：0 成功，1 用例失败或存在差异，2 参数/配置错误。
    pub exit_code: i32,
    /// 面向标准输出的文本（`--json` 时为单行 JSON）。
    pub output: String,
}

/// 已解析的 `spark` 命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// `spark test`。
    Test(TestCommand),
    /// `spark debug`。
    Debug(DebugCommand),
    /// `spark replay`。
    Replay(ReplayCommand),
    /// `spark diff`。
    Diff(DiffCommand),
}

/// `spark test` 参数。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestCommand {
    /// 产品清单路径。
    pub catalog: Option<PathBuf>,
    /// 是否选择全部产品（仅作显式标记）。
    pub all: bool,
    /// CPU 并发槽位。
    pub jobs: Option<usize>,
    /// 产品过滤或直接场景产品名。
    pub game: Option<String>,
    /// 用例过滤或直接场景用例名。
    pub case: Option<String>,
    /// 覆盖种子。
    pub seed: Option<u64>,
    /// 显式测试模式。
    pub mode: Option<TestMode>,
    /// 是否纳入离屏、桌面、设备、安装等专项模式。
    pub include_special_modes: bool,
    /// 报告输出路径。
    pub report: Option<PathBuf>,
    /// `--mode offscreen` 时把逐帧读回 PNG 写入该目录。
    pub offscreen_png: Option<PathBuf>,
    /// 是否输出 JSON。
    pub json: bool,
}

/// `spark debug` 参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugCommand {
    /// 失败报告 JSON 路径。
    pub from: PathBuf,
    /// 步断点。
    pub break_tick: Option<u64>,
    /// 相位断点。
    pub break_phase: Option<Phase>,
    /// 脚本事件断点。
    pub break_event: Option<String>,
    /// 字段变化断点。
    pub break_field: Option<String>,
    /// 脚本错误断点。
    pub break_script_error: bool,
    /// 推进到断点的视觉帧预算。
    pub max_frames: u64,
    /// 命中后的单步次数。
    pub steps: u64,
    /// 需要检查的字段。
    pub inspect: Vec<String>,
    /// 是否输出 JSON。
    pub json: bool,
}

/// `spark replay` 参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayCommand {
    /// 失败报告 JSON 路径。
    pub from: PathBuf,
    /// 只重放到指定逻辑步。
    pub until_tick: Option<u64>,
    /// 是否输出 JSON。
    pub json: bool,
}

/// `spark diff` 参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffCommand {
    /// 基线报告 JSON 路径。
    pub left: PathBuf,
    /// 候选报告 JSON 路径。
    pub right: PathBuf,
    /// 只报告首个差异。
    pub first: bool,
    /// 是否输出 JSON。
    pub json: bool,
}

impl CliCommand {
    /// 解析 `spark` 之后的子命令与参数。
    pub fn parse(args: &[String]) -> Result<Self, HarnessError> {
        let (subcommand, rest) = args.split_first().ok_or_else(|| HarnessError::InvalidSpec("missing subcommand".to_string()))?;
        match subcommand.as_str() {
            "test" => parse_test(rest).map(Self::Test),
            "debug" => parse_debug(rest).map(Self::Debug),
            "replay" => parse_replay(rest).map(Self::Replay),
            "diff" => parse_diff(rest).map(Self::Diff),
            other => Err(HarnessError::InvalidSpec(format!("unknown subcommand `{other}`"))),
        }
    }
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((flag, value)) => (flag, Some(value)),
        None => (arg, None),
    }
}

fn flag_value(args: &[String], index: &mut usize, inline: Option<&str>, flag: &str) -> Result<String, HarnessError> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(HarnessError::InvalidSpec(format!("flag `{flag}` requires a value")));
        }
        return Ok(value.to_string());
    }
    *index += 1;
    args.get(*index).cloned().ok_or_else(|| HarnessError::InvalidSpec(format!("flag `{flag}` requires a value")))
}

fn parse_u64(value: &str, flag: &str) -> Result<u64, HarnessError> {
    value.parse::<u64>().map_err(|_| HarnessError::InvalidSpec(format!("flag `{flag}` expects an unsigned integer, got `{value}`")))
}

fn parse_usize(value: &str, flag: &str) -> Result<usize, HarnessError> {
    let parsed = parse_u64(value, flag)?;
    usize::try_from(parsed).map_err(|_| HarnessError::InvalidSpec(format!("flag `{flag}` value out of range")))
}

fn parse_phase(value: &str) -> Option<Phase> {
    match value {
        "input" => Some(Phase::Input),
        "systems" => Some(Phase::Systems),
        "script_events" => Some(Phase::ScriptEvents),
        "command_commit" => Some(Phase::CommandCommit),
        "frame_end" => Some(Phase::FrameEnd),
        "draw_prepare" => Some(Phase::DrawPrepare),
        _ => None,
    }
}

fn parse_test(args: &[String]) -> Result<TestCommand, HarnessError> {
    let mut command = TestCommand::default();
    let mut index = 0;
    while index < args.len() {
        let (flag, inline) = split_flag(&args[index]);
        match flag {
            "--catalog" => command.catalog = Some(PathBuf::from(flag_value(args, &mut index, inline, flag)?)),
            "--all" => command.all = true,
            "--jobs" => {
                let value = parse_usize(&flag_value(args, &mut index, inline, flag)?, flag)?;
                if value == 0 {
                    return Err(HarnessError::InvalidSpec("`--jobs` must be at least 1".to_string()));
                }
                command.jobs = Some(value);
            }
            "--game" => command.game = Some(flag_value(args, &mut index, inline, flag)?),
            "--case" => command.case = Some(flag_value(args, &mut index, inline, flag)?),
            "--seed" => command.seed = Some(parse_u64(&flag_value(args, &mut index, inline, flag)?, flag)?),
            "--mode" => {
                let name = flag_value(args, &mut index, inline, flag)?;
                command.mode =
                    Some(TestMode::parse_name(&name).ok_or_else(|| HarnessError::InvalidSpec(format!("unknown test mode `{name}`")))?);
            }
            "--include-special-modes" => command.include_special_modes = true,
            "--report" => command.report = Some(PathBuf::from(flag_value(args, &mut index, inline, flag)?)),
            "--offscreen-png" => command.offscreen_png = Some(PathBuf::from(flag_value(args, &mut index, inline, flag)?)),
            "--json" => command.json = true,
            other => return Err(HarnessError::InvalidSpec(format!("unknown flag `{other}` for `spark test`"))),
        }
        index += 1;
    }
    if command.all && command.game.is_some() {
        return Err(HarnessError::InvalidSpec("`--all` and `--game` cannot be combined".to_string()));
    }
    if command.catalog.is_none() && command.game.is_none() {
        return Err(HarnessError::InvalidSpec("`spark test` requires `--catalog <path>` or `--game <id>`".to_string()));
    }
    if command.catalog.is_none() && command.case.is_none() {
        return Err(HarnessError::InvalidSpec("direct `spark test --game` requires `--case <id>`".to_string()));
    }
    Ok(command)
}

fn parse_debug(args: &[String]) -> Result<DebugCommand, HarnessError> {
    let mut from = None;
    let mut break_tick = None;
    let mut break_phase = None;
    let mut break_event = None;
    let mut break_field = None;
    let mut break_script_error = false;
    let mut max_frames = 10_000u64;
    let mut steps = 0u64;
    let mut inspect = Vec::new();
    let mut json_output = false;
    let mut index = 0;
    while index < args.len() {
        let (flag, inline) = split_flag(&args[index]);
        match flag {
            "--from" => from = Some(PathBuf::from(flag_value(args, &mut index, inline, flag)?)),
            "--break-tick" => break_tick = Some(parse_u64(&flag_value(args, &mut index, inline, flag)?, flag)?),
            "--break-phase" => {
                let name = flag_value(args, &mut index, inline, flag)?;
                break_phase = Some(parse_phase(&name).ok_or_else(|| HarnessError::InvalidSpec(format!("unknown phase `{name}`")))?);
            }
            "--break-event" => break_event = Some(flag_value(args, &mut index, inline, flag)?),
            "--break-field" => break_field = Some(flag_value(args, &mut index, inline, flag)?),
            "--break-script-error" => break_script_error = true,
            "--max-frames" => max_frames = parse_u64(&flag_value(args, &mut index, inline, flag)?, flag)?,
            "--steps" | "--step" => steps = parse_u64(&flag_value(args, &mut index, inline, flag)?, flag)?,
            "--inspect" => inspect.push(flag_value(args, &mut index, inline, flag)?),
            "--json" => json_output = true,
            other => return Err(HarnessError::InvalidSpec(format!("unknown flag `{other}` for `spark debug`"))),
        }
        index += 1;
    }
    let from = from.ok_or_else(|| HarnessError::InvalidSpec("`spark debug` requires `--from <failure.json>`".to_string()))?;
    Ok(DebugCommand {
        from,
        break_tick,
        break_phase,
        break_event,
        break_field,
        break_script_error,
        max_frames,
        steps,
        inspect,
        json: json_output,
    })
}

fn parse_replay(args: &[String]) -> Result<ReplayCommand, HarnessError> {
    let mut from = None;
    let mut until_tick = None;
    let mut json_output = false;
    let mut index = 0;
    while index < args.len() {
        let (flag, inline) = split_flag(&args[index]);
        match flag {
            "--from" => from = Some(PathBuf::from(flag_value(args, &mut index, inline, flag)?)),
            "--until-tick" => until_tick = Some(parse_u64(&flag_value(args, &mut index, inline, flag)?, flag)?),
            "--json" => json_output = true,
            other => return Err(HarnessError::InvalidSpec(format!("unknown flag `{other}` for `spark replay`"))),
        }
        index += 1;
    }
    let from = from.ok_or_else(|| HarnessError::InvalidSpec("`spark replay` requires `--from <failure.json>`".to_string()))?;
    Ok(ReplayCommand { from, until_tick, json: json_output })
}

fn parse_diff(args: &[String]) -> Result<DiffCommand, HarnessError> {
    let mut left = None;
    let mut right = None;
    let mut first = false;
    let mut json_output = false;
    let mut index = 0;
    while index < args.len() {
        let (flag, inline) = split_flag(&args[index]);
        match flag {
            "--left" => left = Some(PathBuf::from(flag_value(args, &mut index, inline, flag)?)),
            "--right" => right = Some(PathBuf::from(flag_value(args, &mut index, inline, flag)?)),
            "--first" => first = true,
            "--json" => json_output = true,
            other => return Err(HarnessError::InvalidSpec(format!("unknown flag `{other}` for `spark diff`"))),
        }
        index += 1;
    }
    let left = left.ok_or_else(|| HarnessError::InvalidSpec("`spark diff` requires `--left <json>`".to_string()))?;
    let right = right.ok_or_else(|| HarnessError::InvalidSpec("`spark diff` requires `--right <json>`".to_string()))?;
    Ok(DiffCommand { left, right, first, json: json_output })
}

/// 执行已解析的命令。
pub fn execute_cli(command: CliCommand, context: &CliContext<'_>) -> Result<CliOutcome, HarnessError> {
    match command {
        CliCommand::Test(command) => execute_test(command, context),
        CliCommand::Debug(command) => execute_debug(command, context),
        CliCommand::Replay(command) => execute_replay(command, context),
        CliCommand::Diff(command) => execute_diff(command),
    }
}

fn read_text(path: &Path) -> Result<String, HarnessError> {
    fs::read_to_string(path).map_err(|error| HarnessError::InvalidSpec(format!("failed to read `{}`: {error}", path.display())))
}

fn write_report(path: Option<&Path>, text: &str) -> Result<(), HarnessError> {
    if let Some(path) = path {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|error| HarnessError::Runtime(format!("failed to create `{}`: {error}", parent.display())))?;
        }
        fs::write(path, text).map_err(|error| HarnessError::Runtime(format!("failed to write `{}`: {error}", path.display())))?;
    }
    Ok(())
}

fn require_resolver<'a>(context: &'a CliContext<'_>) -> Result<&'a dyn ScenarioResolver, HarnessError> {
    context.resolver.ok_or_else(|| HarnessError::Unsupported("this command requires a product scenario resolver".to_string()))
}

fn execute_test(command: TestCommand, context: &CliContext<'_>) -> Result<CliOutcome, HarnessError> {
    if let Some(catalog_path) = &command.catalog {
        let catalog = crate::catalog::Catalog::load(catalog_path)?;
        let request = crate::catalog::PlanRequest {
            product: command.game.clone(),
            case: command.case.clone(),
            mode: command.mode,
            seed: command.seed,
            include_special_modes: command.include_special_modes,
        };
        let tasks = catalog.plan(&request)?;
        let launcher = context.launcher.ok_or_else(|| HarnessError::Unsupported("catalog test requires a worker launcher".to_string()))?;
        let mut config = ScheduleConfig::default();
        if let Some(jobs) = command.jobs {
            config.cpu_slots = jobs;
        }
        let outcome = run_schedule(tasks, &config, launcher, context.work_dir)?;
        return finish_test_outcome(&command, &outcome);
    }
    let resolver = require_resolver(context)?;
    let product = command.game.clone().ok_or_else(|| HarnessError::InvalidSpec("`--game` is required".to_string()))?;
    let case = command.case.clone().ok_or_else(|| HarnessError::InvalidSpec("`--case` is required".to_string()))?;
    let mut spec = ScenarioSpec::new(product, case, command.mode.unwrap_or(TestMode::Sim));
    if let Some(seed) = command.seed {
        spec.seed = seed;
    }
    let scenario = resolver.resolve(&spec)?;
    if spec.mode == TestMode::Offscreen {
        #[cfg(feature = "dx12")]
        let mut renderer = match crate::offscreen::default_offscreen_renderer() {
            Ok(renderer) => renderer,
            Err(error) => {
                let text = format!("unsupported: {error}");
                write_report(command.report.as_deref(), &format!("{{\"schema\":\"sparkle.harness.offscreen/v1\",\"status\":\"unsupported\",\"detail\":{}}}", json::escape(&text)))?;
                return Ok(CliOutcome { exit_code: 1, output: text });
            }
        };
        #[cfg(not(feature = "dx12"))]
        {
            let text = "unsupported: offscreen gpu backend feature is disabled".to_string();
            write_report(command.report.as_deref(), &format!("{{\"schema\":\"sparkle.harness.offscreen/v1\",\"status\":\"unsupported\",\"detail\":{}}}", json::escape(&text)))?;
            return Ok(CliOutcome { exit_code: 1, output: text });
        }
        #[cfg(feature = "dx12")]
        {
            let run = crate::offscreen::run_offscreen_scenario(scenario.as_ref(), renderer.as_mut(), command.offscreen_png.as_deref())?;
            let json_text = offscreen_run_json(&run);
            write_report(command.report.as_deref(), &json_text)?;
            let exit_code = if run.is_success() { 0 } else { 1 };
            let output = if command.json { json_text } else { offscreen_run_summary(&run) };
            return Ok(CliOutcome { exit_code, output });
        }
    }
    let report = run_scenario(scenario.as_ref());
    let json_text = report.to_json();
    write_report(command.report.as_deref(), &json_text)?;
    let output = if command.json { json_text } else { report.summary() };
    Ok(CliOutcome { exit_code: if report.status.is_success() { 0 } else { 1 }, output })
}

fn offscreen_run_json(run: &crate::offscreen::OffscreenRun) -> String {
    let status = match &run.status {
        crate::offscreen::OffscreenStatus::Passed => "passed".to_string(),
        crate::offscreen::OffscreenStatus::Failed(message) => format!("failed: {message}"),
        crate::offscreen::OffscreenStatus::Unsupported(message) => format!("unsupported: {message}"),
    };
    let frames = run
        .frames
        .iter()
        .map(|frame| {
            format!(
                "{{\"frame\":{},\"committed_step\":{},\"device\":{},\"submit_seq\":{},\"readback_seq\":{},\"width\":{},\"height\":{},\"digest\":{},\"visible_pixels\":{},\"opaque_black_pixels\":{}}}",
                frame.frame,
                frame.committed_step,
                json::escape(&frame.device),
                frame.submit_seq,
                frame.readback_seq,
                frame.width,
                frame.height,
                frame.digest,
                frame.visible_pixels,
                frame.opaque_black_pixels
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"schema\":\"sparkle.harness.offscreen/v1\",\"status\":{},\"backend\":{},\"device\":{},\"frames_run\":{},\"committed_steps\":{},\"frames\":[{}]}}",
        json::escape(&status),
        json::escape(run.backend),
        json::escape(&run.device),
        run.frames_run,
        run.committed_steps,
        frames
    )
}

fn offscreen_run_summary(run: &crate::offscreen::OffscreenRun) -> String {
    let status = match &run.status {
        crate::offscreen::OffscreenStatus::Passed => "passed".to_string(),
        crate::offscreen::OffscreenStatus::Failed(message) => format!("failed: {message}"),
        crate::offscreen::OffscreenStatus::Unsupported(message) => format!("unsupported: {message}"),
    };
    format!(
        "offscreen {status} backend={} device={} frames={} committed_steps={}",
        run.backend, run.device, run.frames_run, run.committed_steps
    )
}

fn finish_test_outcome(command: &TestCommand, outcome: &ScheduleOutcome) -> Result<CliOutcome, HarnessError> {
    let json_text = outcome.report_json();
    write_report(command.report.as_deref(), &json_text)?;
    let all_passed = outcome.results.iter().all(|result| result.status.is_success());
    let exit_code = if all_passed && outcome.lost_reports == 0 && outcome.leftover_child_processes == 0 { 0 } else { 1 };
    let output = if command.json {
        json_text
    }
    else {
        let details = outcome
            .results
            .iter()
            .map(|result| format!("{} {} {}..{}ms", result.status, result.task_id, result.started_ms, result.finished_ms))
            .collect::<Vec<_>>()
            .join("\n");
        format!("{}\n{details}", outcome.summary())
    };
    Ok(CliOutcome { exit_code, output })
}

fn execute_debug(command: DebugCommand, context: &CliContext<'_>) -> Result<CliOutcome, HarnessError> {
    let resolver = require_resolver(context)?;
    let report_json = read_text(&command.from)?;
    let recording = recording_from_report_json(&report_json)?;
    let scenario = resolver.resolve(&recording.spec)?;
    let mut breakpoints = Vec::new();
    if let Some(tick) = command.break_tick {
        breakpoints.push(Breakpoint::Tick(tick));
    }
    if let Some(phase) = command.break_phase {
        breakpoints.push(Breakpoint::Phase { phase, step: None });
    }
    if let Some(event) = &command.break_event {
        breakpoints.push(Breakpoint::Event(event.clone()));
    }
    if let Some(field) = &command.break_field {
        breakpoints.push(Breakpoint::FieldChanged { field: field.clone(), from: None });
    }
    if command.break_script_error {
        breakpoints.push(Breakpoint::ScriptError);
    }
    let mut session = debug_session_from_report(scenario.as_ref(), &report_json, breakpoints)?;
    let first = session.run_until_break(command.max_frames)?;
    let mut outcomes = vec![first];
    for _ in 0..command.steps {
        let can_step = matches!(outcomes.last(), Some(DebugOutcome::Paused(_) | DebugOutcome::BudgetExhausted { .. }));
        if !can_step {
            break;
        }
        let next = session.step_once()?;
        let keep_stepping = matches!(next, DebugOutcome::StepDone { .. });
        outcomes.push(next);
        if !keep_stepping {
            break;
        }
    }
    let fields = inspect_fields(&session, &command.inspect)?;
    let state = session.state();
    let output = if command.json {
        format!(
            "{{\"schema\":\"sparkle.harness.debug/v1\",\"outcomes\":[{}],\"state\":{}}}",
            outcomes.iter().map(debug_outcome_json).collect::<Vec<_>>().join(","),
            debug_state_json(&state, &fields)
        )
    }
    else {
        let outcome = outcomes.iter().map(debug_outcome_text).collect::<Vec<_>>().join(" | ");
        let field_text = command
            .inspect
            .iter()
            .map(|name| format!("{name}={}", fields.get(name).map_or_else(|| "?".to_string(), |value| value.clone())))
            .collect::<Vec<_>>()
            .join(" ");
        format!("step={} frames={} running={} outcome={} {}", state.committed_step, state.frames_completed, state.running, outcome, field_text)
    };
    let exit_code = if state.failed.is_some() { 1 } else { 0 };
    Ok(CliOutcome { exit_code, output })
}

fn inspect_fields(session: &DebugSession, names: &[String]) -> Result<std::collections::BTreeMap<String, String>, HarnessError> {
    let mut fields = std::collections::BTreeMap::new();
    for name in names {
        let value = session.inspect(name).ok_or_else(|| HarnessError::MissingProbe(name.clone()))?;
        fields.insert(name.clone(), value.to_json());
    }
    Ok(fields)
}

fn debug_state_json(state: &DebugState, fields: &std::collections::BTreeMap<String, String>) -> String {
    let pending = state.pending.as_ref().map_or_else(|| "null".to_string(), pending_json);
    let hit = state.last_hit.as_ref().map_or_else(
        || "null".to_string(),
        |hit| {
            format!(
                "{{\"breakpoint_index\":{},\"reason\":{},\"detail\":{},\"frame\":{},\"step\":{},\"phase\":{},\"committed_step\":{}}}",
                hit.breakpoint_index,
                json::escape(&hit_reason_name(&hit.reason)),
                json::escape(&hit.detail),
                json::opt_u64(hit.frame),
                json::opt_u64(hit.step),
                json::opt_string(hit.phase.map(Phase::as_str)),
                hit.committed_step
            )
        },
    );
    let fields_json = fields.iter().map(|(name, value)| format!("{}:{value}", json::escape(name))).collect::<Vec<_>>().join(",");
    format!(
        "{{\"committed_step\":{},\"frames_completed\":{},\"running\":{},\"failed\":{},\"pending\":{},\"last_hit\":{},\"fields\":{{{fields_json}}}}}",
        state.committed_step,
        state.frames_completed,
        json::bool_str(state.running),
        json::opt_string(state.failed.as_deref()),
        pending,
        hit
    )
}

fn hit_reason_name(reason: &HitReason) -> String {
    match reason {
        HitReason::Tick(tick) => format!("tick:{tick}"),
        HitReason::Phase { phase, step } => match step {
            Some(step) => format!("phase:{}:step:{step}", phase.as_str()),
            None => format!("phase:{}", phase.as_str()),
        },
        HitReason::Event(name) => format!("event:{name}"),
        HitReason::FieldChanged { field, before, after } => format!("field:{field}:{before}->{after}"),
        HitReason::ScriptError(message) => format!("script_error:{message}"),
        HitReason::StepCompleted { step } => format!("step_completed:{step}"),
    }
}

fn pending_json(pending: &PendingView) -> String {
    format!("{{\"frame\":{},\"step\":{},\"phase\":{}}}", pending.frame, json::opt_u64(pending.step), json::escape(pending.phase.as_str()))
}

fn debug_outcome_json(outcome: &DebugOutcome) -> String {
    match outcome {
        DebugOutcome::Paused(hit) => format!(
            "{{\"kind\":\"paused\",\"detail\":{},\"frame\":{},\"step\":{},\"phase\":{},\"committed_step\":{}}}",
            json::escape(&hit.detail),
            json::opt_u64(hit.frame),
            json::opt_u64(hit.step),
            json::opt_string(hit.phase.map(Phase::as_str)),
            hit.committed_step
        ),
        DebugOutcome::StepDone { step, pending } => format!(
            "{{\"kind\":\"step_done\",\"step\":{step},\"pending\":{}}}",
            pending.as_ref().map_or_else(|| "null".to_string(), pending_json)
        ),
        DebugOutcome::Completed { frames_completed, steps_committed } => {
            format!("{{\"kind\":\"completed\",\"frames_completed\":{frames_completed},\"steps_committed\":{steps_committed}}}")
        }
        DebugOutcome::Failed { message, hit } => format!(
            "{{\"kind\":\"failed\",\"message\":{},\"hit\":{}}}",
            json::escape(message),
            json::opt_string(hit.as_ref().map(|hit| hit.detail.as_str()))
        ),
        DebugOutcome::BudgetExhausted { frames, steps } => {
            format!("{{\"kind\":\"budget_exhausted\",\"frames\":{frames},\"steps\":{steps}}}")
        }
    }
}

fn debug_outcome_text(outcome: &DebugOutcome) -> String {
    match outcome {
        DebugOutcome::Paused(hit) => format!("paused: {}", hit.detail),
        DebugOutcome::StepDone { step, .. } => format!("step {step}"),
        DebugOutcome::Completed { steps_committed, .. } => format!("completed at step {steps_committed}"),
        DebugOutcome::Failed { message, .. } => format!("failed: {message}"),
        DebugOutcome::BudgetExhausted { frames, steps } => format!("budget exhausted frames={frames} steps={steps}"),
    }
}

fn execute_replay(command: ReplayCommand, context: &CliContext<'_>) -> Result<CliOutcome, HarnessError> {
    let resolver = require_resolver(context)?;
    let report_json = read_text(&command.from)?;
    let mut recording = recording_from_report_json(&report_json)?;
    if let Some(until) = command.until_tick {
        recording.spec.plan = FramePlan::Steps(until);
        recording.events.retain(|event| event.step <= until);
        recording.observations.retain(|observation| observation.step.map_or(observation.committed_step <= until, |step| step <= until));
    }
    let scenario = resolver.resolve(&recording.spec)?;
    let outcome = replay_recording(scenario.as_ref(), &recording);
    let diff_text = outcome.diff.as_ref().map_or_else(|| "null".to_string(), first_diff_json);
    let ok = outcome.diff.is_none() && outcome.report.status.is_success() && outcome.execution_error.is_none();
    let output = if command.json {
        format!(
            "{{\"schema\":\"sparkle.harness.replay/v1\",\"status\":{},\"steps_committed\":{},\"frames_completed\":{},\"diff\":{},\"execution_error\":{},\"observations\":{}}}",
            json::escape(outcome.report.status.as_str()),
            outcome.report.steps_committed,
            outcome.report.frames_completed,
            diff_text,
            json::opt_string(outcome.execution_error.as_deref()),
            outcome.observations.len()
        )
    }
    else {
        format!(
            "{} diff={} observations={}",
            outcome.report.summary(),
            outcome.diff.as_ref().map_or_else(|| "none".to_string(), FirstDiff::describe),
            outcome.observations.len()
        )
    };
    Ok(CliOutcome { exit_code: if ok { 0 } else { 1 }, output })
}

fn execute_diff(command: DiffCommand) -> Result<CliOutcome, HarnessError> {
    let _ = command.first;
    let left_recording = recording_from_report_json(&read_text(&command.left)?)?;
    let right_recording = recording_from_report_json(&read_text(&command.right)?)?;
    let diff = crate::replay::first_divergence(&left_recording.observations, &right_recording.observations);
    let output = if command.json {
        format!(
            "{{\"schema\":\"sparkle.harness.diff/v1\",\"equal\":{},\"first\":{}}}",
            json::bool_str(diff.is_none()),
            diff.as_ref().map_or_else(|| "null".to_string(), first_diff_json)
        )
    }
    else {
        diff.as_ref().map_or_else(|| "identical".to_string(), FirstDiff::describe)
    };
    Ok(CliOutcome { exit_code: if diff.is_none() { 0 } else { 1 }, output })
}

fn first_diff_json(diff: &FirstDiff) -> String {
    format!(
        "{{\"index\":{},\"frame\":{},\"step\":{},\"phase\":{},\"field\":{},\"expected\":{},\"actual\":{},\"message\":{}}}",
        diff.index,
        diff.frame,
        json::opt_u64(diff.step),
        json::escape(diff.phase.as_str()),
        json::escape(&diff.field),
        diff.expected.to_json(),
        diff.actual.to_json(),
        json::escape(&diff.describe())
    )
}

/// 取报告的测试状态（便于调用方决定后续退出逻辑）。
pub fn report_status(report: &TestReport) -> &'static str {
    report.status.as_str()
}

#[cfg(test)]
mod write_report_tests {
    use super::write_report;

    #[test]
    fn report_write_failure_is_reported_not_treated_as_success() {
        let dir = std::env::temp_dir().join(format!("sparkle-harness-report-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let error = write_report(Some(&dir), "{}").expect_err("目录不能作为报告文件写入");
        assert!(error.to_string().contains("failed to write"), "{error}");
        assert!(dir.is_dir());
        let file = dir.join("report.json");
        write_report(Some(&file), "{\"status\":\"passed\"}").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"status\":\"passed\"}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
