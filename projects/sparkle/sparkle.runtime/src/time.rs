//! 固定步时钟：整数累加器，按 `dt_ns * hz` 取整得到子步数。

use std::fmt;

/// 每秒纳秒数。
pub const NANOS_PER_SECOND: u64 = 1_000_000_000;

/// 超限追帧丢弃策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropPolicy {
    /// 只丢弃超出的整步，保留亚步余量。
    DropExcessWholeSteps,
}

impl DropPolicy {
    /// 策略的稳定字符串标识，供报告序列化与跨语言边界使用。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DropExcessWholeSteps => "drop_excess_whole_steps",
        }
    }
}

/// 时钟构造错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixedClockError {
    /// 步频必须大于零。
    ZeroHz,
}

impl fmt::Display for FixedClockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroHz => f.write_str("fixed clock step hz must be greater than zero"),
        }
    }
}

impl std::error::Error for FixedClockError {}

/// 单帧规划结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePlan {
    /// 本帧输入的墙钟纳秒数（未钳制）。
    pub input_ns: u64,
    /// 未受追帧上限约束前的应执行逻辑步数。
    pub requested_steps: u64,
    /// 本帧实际执行的逻辑步数（已受追帧上限约束）。
    pub steps: u32,
    /// 运行时配置的每帧最大追帧步数。
    pub max_substeps: u32,
    /// 本帧是否触达追帧上限。
    pub clamped: bool,
    /// 因追帧上限被丢弃的整步数量。
    pub dropped_steps: u64,
    /// 扣除已执行步与被丢弃步后剩余的亚步纳秒余额（以 `* hz` 缩放）。
    pub remainder_scaled: u128,
    /// 亚步余量换算成的纳秒整数（向下取整）。
    pub remainder_ns: u64,
    /// 超限丢弃策略。
    pub drop_policy: DropPolicy,
}

/// 固定步时钟。
#[derive(Debug, Clone)]
pub struct FixedClock {
    hz: u32,
    max_steps_per_frame: u32,
    /// 亚步余额，单位是 `纳秒 * hz`；一个逻辑步消耗 [`NANOS_PER_SECOND`]。
    accumulator: u128,
}

impl FixedClock {
    /// 构造固定步时钟。
    ///
    /// `max_steps_per_frame` 为 `0` 时按 `1` 处理，避免调用方配置失误造成永不前进。
    pub fn new(hz: u32, max_steps_per_frame: u32) -> Result<Self, FixedClockError> {
        if hz == 0 {
            return Err(FixedClockError::ZeroHz);
        }
        Ok(Self { hz, max_steps_per_frame: max_steps_per_frame.max(1), accumulator: 0 })
    }

    /// 逻辑步频（Hz）。
    pub fn hz(&self) -> u32 {
        self.hz
    }

    /// 每帧最大逻辑步数。
    pub fn max_steps_per_frame(&self) -> u32 {
        self.max_steps_per_frame
    }

    /// 单个逻辑步的纳秒数（向下取整），仅用于展示或粗换算。
    pub fn step_nanos(&self) -> u64 {
        (NANOS_PER_SECOND as u128 / u128::from(self.hz)) as u64
    }

    /// 单个逻辑步的纳秒数（向上取整），用于「一帧精确推进一步」的调用方。
    pub fn step_nanos_ceil(&self) -> u64 {
        NANOS_PER_SECOND.div_ceil(u64::from(self.hz))
    }

    /// 当前亚步余额（纳秒乘以 `hz` 的整数单位）。
    pub fn remainder_scaled(&self) -> u128 {
        self.accumulator
    }

    /// 当前亚步余额换算成纳秒的近似值。
    pub fn remainder_nanos(&self) -> u64 {
        (self.accumulator / u128::from(self.hz)) as u64
    }

    /// 清空亚步余额（不改变步频配置）。
    pub fn reset(&mut self) {
        self.accumulator = 0;
    }

    /// 规划一帧：累加 `dt_nanos` 并计算本帧应执行的逻辑步数。
    pub fn plan(&mut self, dt_nanos: u64) -> FramePlan {
        let total = self.accumulator + u128::from(dt_nanos) * u128::from(self.hz);
        let whole = total / u128::from(NANOS_PER_SECOND);
        let max = u128::from(self.max_steps_per_frame);
        let remainder_scaled = total % u128::from(NANOS_PER_SECOND);
        let remainder_ns = (remainder_scaled / u128::from(self.hz)) as u64;
        let requested_steps = u64::try_from(whole).unwrap_or(u64::MAX);
        let (steps, clamped, dropped_steps) = if whole > max {
            let dropped = whole - max;
            (self.max_steps_per_frame, true, u64::try_from(dropped).unwrap_or(u64::MAX))
        }
        else {
            (u32::try_from(whole).unwrap_or(self.max_steps_per_frame), false, 0)
        };
        self.accumulator = remainder_scaled;
        FramePlan {
            input_ns: dt_nanos,
            requested_steps,
            steps,
            max_substeps: self.max_steps_per_frame,
            clamped,
            dropped_steps,
            remainder_scaled,
            remainder_ns,
            drop_policy: DropPolicy::DropExcessWholeSteps,
        }
    }
}
