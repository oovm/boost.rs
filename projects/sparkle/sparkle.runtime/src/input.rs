//! 输入事件、按逻辑步交付的输入队列与按键沿快照。

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

/// 物理按键码（由平台层映射，运行时只比较相等）。
pub type KeyCode = u32;

/// 空格键示例码（自有夹具与测试使用）。
pub const KEY_SPACE: KeyCode = 32;
/// 回车键示例码。
pub const KEY_ENTER: KeyCode = 13;
/// Escape 键示例码。
pub const KEY_ESCAPE: KeyCode = 27;

/// 输入事件种类。
#[derive(Debug, Clone, PartialEq)]
pub enum InputEventKind {
    /// 按键按下或释放。
    Key {
        /// 物理按键码。
        code: KeyCode,
        /// `true` 为按下，`false` 为释放。
        pressed: bool,
    },
    /// 鼠标按键按下或释放。
    PointerButton {
        /// 按键编号。
        button: u8,
        /// `true` 为按下，`false` 为释放。
        pressed: bool,
    },
    /// 指针移动。
    PointerMove {
        /// 视口逻辑横坐标。
        x: f32,
        /// 视口逻辑纵坐标。
        y: f32,
    },
    /// 摇杆或轴输入。
    Axis {
        /// 轴编号。
        axis: u16,
        /// 轴数值。
        value: f32,
    },
    /// 产品命令（与原始输入区分来源，不伪装成物理按键）。
    Command {
        /// 命令名。
        name: String,
        /// 命令负载。
        payload: String,
    },
}

/// 输入来源：原始输入与产品命令严格区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputSource {
    /// 原始键盘、鼠标、手柄、触控输入。
    RawInput,
    /// 产品命令。
    ProductCommand,
}

impl InputEventKind {
    /// 事件对应的来源分类。
    pub fn source(&self) -> InputSource {
        match self {
            Self::Command { .. } => InputSource::ProductCommand,
            _ => InputSource::RawInput,
        }
    }
}

/// 输入错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    /// 逻辑步必须从 1 开始。
    ZeroStep,
    /// 同一份输入里混合了原始输入与产品命令。
    MixedSource,
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroStep => f.write_str("input step is 1-based and must be greater than zero"),
            Self::MixedSource => f.write_str("raw input and product command cannot be mixed in one input batch"),
        }
    }
}

impl std::error::Error for InputError {}

/// 已排程的输入事件：在 `step`（1 起始逻辑步）的 `Input` 相位、系统运行前交付。
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledInput {
    /// 全局递增序号，同一步内按序号排序。
    pub seq: u64,
    /// 交付逻辑步（1 起始）。
    pub step: u64,
    /// 事件种类。
    pub kind: InputEventKind,
}

/// 输入队列：按逻辑步分组，同一步内保持入队顺序。
#[derive(Debug, Clone, Default)]
pub struct InputQueue {
    by_step: BTreeMap<u64, Vec<ScheduledInput>>,
    next_seq: u64,
    source: Option<InputSource>,
}

impl InputQueue {
    /// 新建空队列。
    pub fn new() -> Self {
        Self::default()
    }

    /// 队列当前声明的输入来源；空队列为 `None`。
    pub fn source(&self) -> Option<InputSource> {
        self.source
    }

    /// 排程一个输入事件，返
    /// 回分配序号；混用来源或 `step == 0` 时拒绝。
    pub fn push(&mut self, step: u64, kind: InputEventKind) -> Result<u64, InputError> {
        if step == 0 {
            return Err(InputError::ZeroStep);
        }
        let source = kind.source();
        if let Some(existing) = self.source {
            if existing != source {
                return Err(InputError::MixedSource);
            }
        }
        else {
            self.source = Some(source);
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.by_step.entry(step).or_default().push(ScheduledInput { seq, step, kind });
        Ok(seq)
    }

    /// 取出所有 `step <= current_step` 的事件，并返回其中过期（早于 `current_step`）的条数。
    pub fn take_until(&mut self, current_step: u64) -> (Vec<ScheduledInput>, u64) {
        let mut out = Vec::new();
        let steps: Vec<u64> = self.by_step.keys().copied().filter(|s| *s <= current_step).collect();
        for step in steps {
            if let Some(mut events) = self.by_step.remove(&step) {
                out.append(&mut events);
            }
        }
        let late = out.iter().filter(|e| e.step < current_step).count() as u64;
        (out, late)
    }

    /// 尚未交付的事件总数。
    pub fn pending_len(&self) -> usize {
        self.by_step.values().map(Vec::len).sum()
    }

    /// 尚未交付的事件快照（按步与序号排序）。
    pub fn pending(&self) -> Vec<ScheduledInput> {
        self.by_step.values().flatten().cloned().collect()
    }

    /// 队列中最早的计划逻辑步。
    pub fn next_step(&self) -> Option<u64> {
        self.by_step.keys().next().copied()
    }
}

/// 单个逻辑步在 `Input` 相位结束后的按键/指针状态快照。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InputSnapshot {
    /// 本步按下沿（按首次出现顺序）。
    pub pressed: Vec<KeyCode>,
    /// 本步释放沿。
    pub released: Vec<KeyCode>,
    /// 本步结束时仍按住的键。
    pub held: Vec<KeyCode>,
    /// 本步按下的指针按键。
    pub pointer_down: Vec<u8>,
    /// 本步按下的指针按键沿。
    pub pointer_pressed: Vec<u8>,
    /// 本步释放的指针按键沿。
    pub pointer_released: Vec<u8>,
    /// 本步是否交付过指针移动事件。
    pub pointer_moved: bool,
    /// 指针逻辑横坐标。
    pub pointer_x: f32,
    /// 指针逻辑纵坐标。
    pub pointer_y: f32,
    /// 轴当前值。
    pub axes: BTreeMap<u16, f32>,
    /// 本步交付的产品命令（源为 `ProductCommand` 时）。
    pub commands: Vec<(String, String)>,
}

impl InputSnapshot {
    /// 某键当前是否按住。
    pub fn is_held(&self, code: KeyCode) -> bool {
        self.held.binary_search(&code).is_ok()
    }

    /// 本步输入快照是否携带活动（供宿主/Core 直驱输入桥判断）。
    pub fn has_activity(&self) -> bool {
        !self.pressed.is_empty()
            || !self.released.is_empty()
            || !self.held.is_empty()
            || !self.pointer_down.is_empty()
            || !self.pointer_pressed.is_empty()
            || !self.pointer_released.is_empty()
            || self.pointer_moved
            || self.pointer_x != 0.0
            || self.pointer_y != 0.0
            || !self.axes.is_empty()
            || !self.commands.is_empty()
    }
}

/// 有状态输入解释器：把交付事件转成沿与保持状态。
#[derive(Debug, Clone, Default)]
pub struct InputState {
    keys: BTreeSet<KeyCode>,
    pointers: BTreeSet<u8>,
    pointer_x: f32,
    pointer_y: f32,
    axes: BTreeMap<u16, f32>,
    snapshot: InputSnapshot,
}

impl InputState {
    /// 新建空输入状态。
    pub fn new() -> Self {
        Self::default()
    }

    /// 应用本步交付的事件并生成新的 [`InputSnapshot`]。
    pub fn apply(&mut self, events: &[ScheduledInput]) -> &InputSnapshot {
        let mut pressed = Vec::new();
        let mut released = Vec::new();
        let mut commands = Vec::new();
        let mut pointer_pressed = Vec::new();
        let mut pointer_released = Vec::new();
        let mut pointer_moved = false;
        for event in events {
            match &event.kind {
                InputEventKind::Key { code, pressed: down } => {
                    if *down {
                        if self.keys.insert(*code) && !pressed.contains(code) {
                            pressed.push(*code);
                        }
                    }
                    else if self.keys.remove(code) && !released.contains(code) {
                        released.push(*code);
                    }
                }
                InputEventKind::PointerButton { button, pressed: down } => {
                    if *down {
                        if self.pointers.insert(*button) && !pointer_pressed.contains(button) {
                            pointer_pressed.push(*button);
                        }
                    }
                    else if self.pointers.remove(button) && !pointer_released.contains(button) {
                        pointer_released.push(*button);
                    }
                }
                InputEventKind::PointerMove { x, y } => {
                    self.pointer_x = *x;
                    self.pointer_y = *y;
                    pointer_moved = true;
                }
                InputEventKind::Axis { axis, value } => {
                    self.axes.insert(*axis, *value);
                }
                InputEventKind::Command { name, payload } => {
                    commands.push((name.clone(), payload.clone()));
                }
            }
        }
        pressed.sort_unstable();
        released.sort_unstable();
        pointer_pressed.sort_unstable();
        pointer_released.sort_unstable();
        self.snapshot = InputSnapshot {
            pressed,
            released,
            held: self.keys.iter().copied().collect(),
            pointer_down: self.pointers.iter().copied().collect(),
            pointer_pressed,
            pointer_released,
            pointer_moved,
            pointer_x: self.pointer_x,
            pointer_y: self.pointer_y,
            axes: self.axes.clone(),
            commands,
        };
        &self.snapshot
    }

    /// 最近一步的快照。
    pub fn snapshot(&self) -> &InputSnapshot {
        &self.snapshot
    }

    /// 某键当前是否按住。
    pub fn key_down(&self, code: KeyCode) -> bool {
        self.keys.contains(&code)
    }
}
