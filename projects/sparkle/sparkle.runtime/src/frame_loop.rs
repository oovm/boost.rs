//! 宿主帧循环配置与整数时钟编排。
//!
//! 与 [`crate::runtime::Runtime`] 的固定步内核共用 `FrameReport` 字段语义；
//! 另支持可变步、通用固定步与 `FixedHz`，供无窗口宿主与后续窗口泵共用。

use sparkle_renderer::FrameCtx;

use crate::{
    runtime::FrameReport,
    time::{DropPolicy, FixedClock, NANOS_PER_SECOND},
};

/// 步进模式。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StepMode {
    /// 每墙钟帧一次逻辑步，步长为缩放后的墙钟间隔。
    Variable,
    /// 固定仿真步长（秒）。
    Fixed {
        /// 单步时长（秒）。
        dt: f32,
        /// 单墙钟帧最多执行的逻辑步数。
        max_substeps: u32,
    },
    /// 固定整数 Hz 仿真步。
    FixedHz {
        /// 逻辑步频（Hz，0 按 1 处理）。
        hz: u32,
        /// 单墙钟帧最多执行的逻辑步数。
        max_substeps: u32,
    },
}

impl Default for StepMode {
    fn default() -> Self {
        Self::Variable
    }
}

/// 帧循环配置。
#[derive(Debug, Clone, PartialEq)]
pub struct FrameLoopConfig {
    /// 步进模式。
    pub step: StepMode,
    /// 时间缩放；小于等于零等价于暂停仿真时钟推进。
    pub time_scale: f32,
    /// 硬暂停；为 true 时本帧规划零逻辑步，但保留累计余量。
    pub paused: bool,
}

impl Default for FrameLoopConfig {
    fn default() -> Self {
        Self::variable()
    }
}

impl FrameLoopConfig {
    /// 可变步配置：时间缩放 1，未暂停。
    pub fn variable() -> Self {
        Self { step: StepMode::Variable, time_scale: 1.0, paused: false }
    }

    /// 固定步长配置。
    pub fn fixed(dt: f32, max_substeps: u32) -> Self {
        Self { step: StepMode::Fixed { dt, max_substeps }, time_scale: 1.0, paused: false }
    }

    /// 固定整数 Hz 配置。
    pub fn fixed_hz(hz: u32, max_substeps: u32) -> Self {
        Self { step: StepMode::FixedHz { hz, max_substeps }, time_scale: 1.0, paused: false }
    }
}

enum LoopClock {
    Variable,
    Fixed { step_ns: u64, max_substeps: u32, accumulator_ns: u128 },
    FixedHz(FixedClock),
}

/// 帧编排器：负责每墙钟帧的整数时钟规划与子步步长。
pub struct FrameLoop {
    clock: LoopClock,
    time_scale: f32,
    paused: bool,
    frame: u64,
    last_report: FrameReport,
    step_ns: u64,
    step_seconds: f32,
}

impl FrameLoop {
    /// 按配置构造帧编排器。
    pub fn new(config: &FrameLoopConfig) -> Self {
        let scale = normalized_scale(config.time_scale);
        let (clock, step_ns, step_seconds) = match config.step {
            StepMode::Variable => (LoopClock::Variable, 0, 0.0),
            StepMode::Fixed { dt, max_substeps } => {
                let dt = if dt.is_finite() { dt.max(1e-6) } else { 1.0 / 60.0 };
                let step_ns = ((dt as f64) * NANOS_PER_SECOND as f64).round().max(1.0) as u64;
                (LoopClock::Fixed { step_ns, max_substeps: max_substeps.max(1), accumulator_ns: 0 }, step_ns, dt)
            }
            StepMode::FixedHz { hz, max_substeps } => {
                let hz = hz.max(1);
                let clock = FixedClock::new(hz, max_substeps.max(1)).expect("hz 已保证大于 0");
                (LoopClock::FixedHz(clock), NANOS_PER_SECOND / u64::from(hz), 1.0 / hz as f32)
            }
        };
        Self { clock, time_scale: scale, paused: config.paused, frame: 0, last_report: FrameReport::default(), step_ns, step_seconds }
    }

    /// 替换帧循环配置（宿主在启动前配置；重置时钟、帧号与余量）。
    pub fn replace_config(&mut self, config: &FrameLoopConfig) {
        *self = Self::new(config);
    }

    /// 最近一帧的时钟规划报告（含追帧上限、截断、余量、丢弃步数与策略）。
    pub fn last_report(&self) -> FrameReport {
        self.last_report
    }

    /// 当前时间缩放。
    pub fn time_scale(&self) -> f32 {
        self.time_scale
    }

    /// 设置时间缩放（非有限值按 0 处理，负值钳到 0）。
    pub fn set_time_scale(&mut self, scale: f32) {
        self.time_scale = normalized_scale(scale);
    }

    /// 是否硬暂停。
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// 设置硬暂停。
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// 规划本帧（不执行子步），更新并返回显式时钟报告。
    pub fn plan_input(&mut self, dt_ns: u64) -> FrameReport {
        self.frame = self.frame.saturating_add(1);
        let frame_index = self.frame;
        let paused = self.paused || self.time_scale == 0.0;
        let scaled_ns = if paused { 0 } else { scaled_ns(dt_ns, self.time_scale) };

        let report = if paused {
            match &mut self.clock {
                LoopClock::Variable => {
                    self.step_ns = 0;
                    self.step_seconds = 0.0;
                    report_zero(frame_index, dt_ns, 1)
                }
                LoopClock::Fixed { step_ns, max_substeps, accumulator_ns } => {
                    self.step_ns = *step_ns;
                    self.step_seconds = *step_ns as f32 / NANOS_PER_SECOND as f32;
                    report_zero_fixed(frame_index, dt_ns, *max_substeps, *accumulator_ns, 1)
                }
                LoopClock::FixedHz(clock) => {
                    self.step_ns = clock.step_nanos();
                    self.step_seconds = 1.0 / clock.hz() as f32;
                    report_zero_fixed(frame_index, dt_ns, clock.max_steps_per_frame(), clock.remainder_scaled(), u64::from(clock.hz()))
                }
            }
        }
        else {
            match &mut self.clock {
                LoopClock::Variable => {
                    self.step_ns = scaled_ns;
                    self.step_seconds = scaled_ns as f32 / NANOS_PER_SECOND as f32;
                    FrameReport {
                        frame: frame_index,
                        input_ns: dt_ns,
                        requested_steps: 1,
                        planned_steps: 1,
                        committed_steps: 0,
                        paused: false,
                        max_substeps: 1,
                        clamped: false,
                        dropped_steps: 0,
                        remainder_ns: 0,
                        remainder_scaled: 0,
                        drop_policy: DropPolicy::DropExcessWholeSteps,
                    }
                }
                LoopClock::Fixed { step_ns, max_substeps, accumulator_ns } => {
                    let total = *accumulator_ns + u128::from(scaled_ns);
                    let whole = total / u128::from(*step_ns);
                    let remainder = total % u128::from(*step_ns);
                    let requested = u64::try_from(whole).unwrap_or(u64::MAX);
                    let max = u128::from(*max_substeps);
                    let (steps, clamped, dropped) = if whole > max {
                        (*max_substeps, true, u64::try_from(whole - max).unwrap_or(u64::MAX))
                    }
                    else {
                        (u32::try_from(whole).unwrap_or(*max_substeps), false, 0)
                    };
                    *accumulator_ns = remainder;
                    self.step_ns = *step_ns;
                    self.step_seconds = *step_ns as f32 / NANOS_PER_SECOND as f32;
                    FrameReport {
                        frame: frame_index,
                        input_ns: dt_ns,
                        requested_steps: requested,
                        planned_steps: steps,
                        committed_steps: 0,
                        paused: false,
                        max_substeps: *max_substeps,
                        clamped,
                        dropped_steps: dropped,
                        remainder_ns: remainder as u64,
                        remainder_scaled: remainder,
                        drop_policy: DropPolicy::DropExcessWholeSteps,
                    }
                }
                LoopClock::FixedHz(clock) => {
                    let plan = clock.plan(scaled_ns);
                    self.step_ns = clock.step_nanos();
                    self.step_seconds = 1.0 / clock.hz() as f32;
                    FrameReport {
                        frame: frame_index,
                        input_ns: dt_ns,
                        requested_steps: plan.requested_steps,
                        planned_steps: plan.steps,
                        committed_steps: 0,
                        paused: false,
                        max_substeps: plan.max_substeps,
                        clamped: plan.clamped,
                        dropped_steps: plan.dropped_steps,
                        remainder_ns: plan.remainder_ns,
                        remainder_scaled: plan.remainder_scaled,
                        drop_policy: plan.drop_policy,
                    }
                }
            }
        };

        self.last_report = report;
        report
    }

    /// 规划本帧（使用完整帧上下文中的整数纳秒时间戳）。
    pub fn plan_frame(&mut self, frame: &FrameCtx<'_>) -> FrameReport {
        self.plan_input(frame.dt_ns)
    }

    /// 宿主权威时钟已决定本帧逻辑步数时的显式规划。
    ///
    /// 供「逻辑步数由仿真自身的权威时钟决定」的宿主使用（例如可变游戏速度、逐帧追帧上限）：
    /// 运行时不推算步数，只按 `steps` 执行本帧相位；内部固定时钟的亚步余量保持不动。
    /// 暂停（`paused` 或 `time_scale == 0`）时本帧规划零步。
    pub fn plan_explicit_steps(&mut self, steps: u32, dt_ns: u64) -> FrameReport {
        self.frame = self.frame.saturating_add(1);
        let frame_index = self.frame;
        let paused = self.paused || self.time_scale == 0.0;
        let (step_ns, max_substeps, remainder_ns, remainder_scaled) = match &self.clock {
            LoopClock::Variable => (if paused { 0 } else { dt_ns }, steps.max(1), 0, 0),
            LoopClock::Fixed { step_ns, max_substeps, accumulator_ns } => {
                (*step_ns, *max_substeps, (*accumulator_ns % u128::from(*step_ns)) as u64, *accumulator_ns)
            }
            LoopClock::FixedHz(clock) => (clock.step_nanos(), clock.max_steps_per_frame(), clock.remainder_nanos(), clock.remainder_scaled()),
        };
        self.step_ns = step_ns;
        self.step_seconds = step_ns as f32 / NANOS_PER_SECOND as f32;
        let planned = if paused { 0 } else { steps };
        let report = FrameReport {
            frame: frame_index,
            input_ns: dt_ns,
            requested_steps: u64::from(planned),
            planned_steps: planned,
            committed_steps: 0,
            paused,
            max_substeps: max_substeps.max(planned),
            clamped: false,
            dropped_steps: 0,
            remainder_ns,
            remainder_scaled,
            drop_policy: DropPolicy::DropExcessWholeSteps,
        };
        self.last_report = report;
        report
    }

    /// 当前逻辑步长（秒，由整数步长换算）。
    pub fn step_seconds(&self) -> f32 {
        self.step_seconds
    }

    /// 当前逻辑步长（纳秒整数）。
    pub fn step_nanos(&self) -> u64 {
        self.step_ns
    }

    /// 当前逻辑步长（纳秒，向上取整；供一次一帧调用方）。
    pub fn step_nanos_ceil(&self) -> u64 {
        let hz = self.hz();
        if hz > 0 { NANOS_PER_SECOND.div_ceil(u64::from(hz)) } else { self.step_ns }
    }

    /// 当前时钟逻辑步频。
    pub fn hz(&self) -> u32 {
        match &self.clock {
            LoopClock::FixedHz(clock) => clock.hz(),
            LoopClock::Fixed { step_ns, .. } if *step_ns > 0 => (NANOS_PER_SECOND / *step_ns) as u32,
            _ => 0,
        }
    }

    /// 每帧最大逻辑子步数。
    pub fn max_steps_per_frame(&self) -> u32 {
        match &self.clock {
            LoopClock::Fixed { max_substeps, .. } => *max_substeps,
            LoopClock::FixedHz(clock) => clock.max_steps_per_frame(),
            LoopClock::Variable => 1,
        }
    }

    /// 写回本帧实际提交步数，供 Host 与 Runtime 共享同一报告。
    pub fn record_committed_steps(&mut self, committed_steps: u32) {
        self.last_report.committed_steps = committed_steps;
    }

    /// 执行报告中的逻辑子步；每个子步以整数时钟步长构造 `FrameCtx`。
    pub fn run_planned_steps<F>(&mut self, frame: &FrameCtx<'_>, report: FrameReport, on_step: &mut F)
    where
        F: FnMut(&FrameCtx<'_>),
    {
        for _ in 0..report.planned_steps {
            let stepped = FrameCtx {
                input: frame.input,
                dt: self.step_seconds,
                dt_ns: self.step_ns,
                screen_w: frame.screen_w,
                screen_h: frame.screen_h,
                dpi_scale: frame.dpi_scale,
                timing: frame.timing,
            };
            on_step(&stepped);
        }
        self.last_report.committed_steps = report.planned_steps;
    }

    /// 规划并执行本帧全部逻辑子步，返回实际计划步数。
    pub fn run_sim_steps<F>(&mut self, frame: &FrameCtx<'_>, mut on_step: F) -> u32
    where
        F: FnMut(&FrameCtx<'_>),
    {
        let report = self.plan_frame(frame);
        self.run_planned_steps(frame, report, &mut on_step);
        report.planned_steps
    }
}

fn normalized_scale(scale: f32) -> f32 {
    if scale.is_finite() { scale.max(0.0) } else { 0.0 }
}

fn scaled_ns(dt_ns: u64, scale: f32) -> u64 {
    let scaled = (dt_ns as f64) * (scale as f64);
    if scaled >= u64::MAX as f64 { u64::MAX } else { scaled.round().max(0.0) as u64 }
}

fn report_zero(frame: u64, input_ns: u64, max_substeps: u32) -> FrameReport {
    FrameReport {
        frame,
        input_ns,
        requested_steps: 0,
        planned_steps: 0,
        committed_steps: 0,
        paused: true,
        max_substeps,
        clamped: false,
        dropped_steps: 0,
        remainder_ns: 0,
        remainder_scaled: 0,
        drop_policy: DropPolicy::DropExcessWholeSteps,
    }
}

fn report_zero_fixed(frame: u64, input_ns: u64, max_substeps: u32, remainder_scaled: u128, divisor: u64) -> FrameReport {
    let remainder_ns = if divisor == 0 { 0 } else { (remainder_scaled / u128::from(divisor)) as u64 };
    FrameReport {
        frame,
        input_ns,
        requested_steps: 0,
        planned_steps: 0,
        committed_steps: 0,
        paused: true,
        max_substeps,
        clamped: false,
        dropped_steps: 0,
        remainder_ns,
        remainder_scaled,
        drop_policy: DropPolicy::DropExcessWholeSteps,
    }
}
