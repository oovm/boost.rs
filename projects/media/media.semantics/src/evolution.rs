//! 运行状态与演化（54 · A5）。
//!
//! 动画、形态权重与时间化编辑属于 [`RunState`] 及其 [`Evolution`] 时间线
//! （游标、显式推进、撤销、重做、确定性重放），不属于纯观察。读取当前状态
//! 的观察不会推进 tick 或改写历史；推进只能通过显式步骤完成。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{SemanticsError, SemanticsErrorCode, TimeCheckpoint};

fn evolution_error(message: impl Into<String>) -> SemanticsError {
    SemanticsError::new(SemanticsErrorCode::InvalidEvolution, message)
}

/// 一次运行状态快照：游标、时间检查点与通道权重。
///
/// 它只描述“当前在何时、各参数为何值”，不持有任何网格或渲染缓存。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunState {
    /// 已显式推进的步数。
    pub tick: u64,
    /// 时间检查点（毫秒）。
    pub time: TimeCheckpoint,
    /// 通道权重，例如形态、蒙皮驱动或体素时间化参数。
    pub weights: BTreeMap<String, f32>,
}

impl RunState {
    /// 初始状态：tick 0、时间 0、无权重。
    #[must_use]
    pub fn initial() -> Self {
        Self { tick: 0, time: TimeCheckpoint::zero(), weights: BTreeMap::new() }
    }

    /// 某个通道的权重；未设置时为 0。
    #[must_use]
    pub fn weight(&self, channel: &str) -> f32 {
        self.weights.get(channel).copied().unwrap_or(0.0)
    }
}

impl Default for RunState {
    fn default() -> Self {
        Self::initial()
    }
}

/// 显式推进步骤。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EvolutionStep {
    /// 把时间检查点推进到给定毫秒；不得回退。
    AdvanceTime {
        /// 目标毫秒。
        to_millis: i64,
    },
    /// 设置一个权重通道；值必须有限。
    SetWeight {
        /// 通道名，不能为空。
        channel: String,
        /// 新权重。
        value: f32,
    },
    /// 移除一个权重通道。
    ClearWeight {
        /// 通道名，不能为空。
        channel: String,
    },
}

fn apply_step(state: &RunState, step: &EvolutionStep) -> Result<RunState, SemanticsError> {
    let mut next = state.clone();
    match step {
        EvolutionStep::AdvanceTime { to_millis } => {
            if *to_millis < next.time.millis() {
                return Err(evolution_error(format!(
                    "time cannot move backwards from {} to {to_millis}",
                    next.time.millis()
                )));
            }
            next.time = TimeCheckpoint::from_millis(*to_millis).map_err(|_| evolution_error("time checkpoint must be non-negative"))?;
        }
        EvolutionStep::SetWeight { channel, value } => {
            if channel.trim().is_empty() {
                return Err(evolution_error("weight channel must not be empty"));
            }
            if !value.is_finite() {
                return Err(evolution_error("weight value must be finite"));
            }
            next.weights.insert(channel.clone(), *value);
        }
        EvolutionStep::ClearWeight { channel } => {
            if channel.trim().is_empty() {
                return Err(evolution_error("weight channel must not be empty"));
            }
            next.weights.remove(channel);
        }
    }
    next.tick = state
        .tick
        .checked_add(1)
        .ok_or_else(|| evolution_error("run tick overflowed"))?;
    Ok(next)
}

/// 从初始状态确定性重放一串步骤，不需要任何历史对象。
///
/// # Errors
/// 任一步骤非法时返回 `InvalidEvolution`。
pub fn replay(initial: &RunState, steps: &[EvolutionStep]) -> Result<RunState, SemanticsError> {
    let mut state = initial.clone();
    for step in steps {
        state = apply_step(&state, step)?;
    }
    Ok(state)
}

/// 带撤销/重做的显式演化时间线。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evolution {
    current: RunState,
    past: Vec<RunState>,
    future: Vec<RunState>,
}

impl Evolution {
    /// 从给定初始状态开始。
    #[must_use]
    pub fn new(initial: RunState) -> Self {
        Self { current: initial, past: Vec::new(), future: Vec::new() }
    }

    /// 只读观察当前运行状态；重复调用不推进 tick，不产生历史项。
    #[must_use]
    pub fn observe(&self) -> &RunState {
        &self.current
    }

    /// 显式推进一步；新步骤会丢弃尚未重做的分支。
    ///
    /// # Errors
    /// 步骤非法（时间回退、空通道、非有限权重、tick 溢出）时返回 `InvalidEvolution`，当前状态不变。
    pub fn advance(&mut self, step: EvolutionStep) -> Result<&RunState, SemanticsError> {
        let next = apply_step(&self.current, &step)?;
        let previous = std::mem::replace(&mut self.current, next);
        self.past.push(previous);
        self.future.clear();
        Ok(&self.current)
    }

    /// 撤销最近一次显式推进；没有可撤销步骤时返回 `false`。
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.past.pop() else { return false };
        let current = std::mem::replace(&mut self.current, previous);
        self.future.push(current);
        true
    }

    /// 重做最近一次被撤销的推进；没有可重做步骤时返回 `false`。
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.future.pop() else { return false };
        let current = std::mem::replace(&mut self.current, next);
        self.past.push(current);
        true
    }

    /// 可撤销步数。
    #[must_use]
    pub fn undo_depth(&self) -> usize {
        self.past.len()
    }

    /// 可重做步数。
    #[must_use]
    pub fn redo_depth(&self) -> usize {
        self.future.len()
    }
}