//! 键鼠输入状态：引擎自有键码，**不**把窗口后端（如 winit）漏给游戏。
//!
//! 后端适配放在窗口/宿主层；本 crate 只认 `Key` / `MouseBtn` 以及手柄抽象。
//!
//! 帧模型：每帧先 [`Input::begin_frame`] 清边沿与瞬时量，再由宿主喂入事件，
//! 游戏在帧内只读查询。

#![forbid(missing_docs)]
mod actions;
mod gamepad;
mod twin_stick;

pub use actions::ActionMap;
pub use gamepad::{GamepadAxis, GamepadButton, GamepadFrame};
pub use twin_stick::{AimMode, MoveBindings, apply_deadzone, normalize_stick, read_aim, read_move};

use std::collections::HashSet;

/// 物理键（布局无关的常用集合；按需扩展）。
///
/// 字母键按 **US QWERTY 物理位置** 语义命名，不随输入法布局改码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum Key {
    /// Escape。
    Escape,
    /// 回车 / Return。
    Enter,
    /// 空格。
    Space,
    /// Tab。
    Tab,
    /// 退格。
    Backspace,
    /// Delete（向前删）。
    Delete,
    /// Home。
    Home,
    /// End。
    End,
    /// 左方向键。
    Left,
    /// 右方向键。
    Right,
    /// 上方向键。
    Up,
    /// 下方向键。
    Down,
    /// 字母 A。
    A,
    /// 字母 B。
    B,
    /// 字母 C。
    C,
    /// 字母 D。
    D,
    /// 字母 E。
    E,
    /// 字母 F。
    F,
    /// 字母 G。
    G,
    /// 字母 H。
    H,
    /// 字母 I。
    I,
    /// 字母 J。
    J,
    /// 字母 K。
    K,
    /// 字母 L。
    L,
    /// 字母 M。
    M,
    /// 字母 N。
    N,
    /// 字母 O。
    O,
    /// 字母 P。
    P,
    /// 字母 Q。
    Q,
    /// 字母 R。
    R,
    /// 字母 S。
    S,
    /// 字母 T。
    T,
    /// 字母 U。
    U,
    /// 字母 V。
    V,
    /// 字母 W。
    W,
    /// 字母 X。
    X,
    /// 字母 Y。
    Y,
    /// 字母 Z。
    Z,
    /// 主键盘数字 0。
    Digit0,
    /// 主键盘数字 1。
    Digit1,
    /// 主键盘数字 2。
    Digit2,
    /// 主键盘数字 3。
    Digit3,
    /// 主键盘数字 4。
    Digit4,
    /// 主键盘数字 5。
    Digit5,
    /// 主键盘数字 6。
    Digit6,
    /// 主键盘数字 7。
    Digit7,
    /// 主键盘数字 8。
    Digit8,
    /// 主键盘数字 9。
    Digit9,
    /// F1。
    F1,
    /// F2。
    F2,
    /// F3。
    F3,
    /// F4。
    F4,
    /// F5。
    F5,
    /// F6。
    F6,
    /// F7。
    F7,
    /// F8。
    F8,
    /// F9。
    F9,
    /// F10。
    F10,
    /// F11。
    F11,
    /// F12。
    F12,
    /// 左 Shift。
    LShift,
    /// 右 Shift。
    RShift,
    /// 左 Ctrl。
    LCtrl,
    /// 右 Ctrl。
    RCtrl,
}

impl Key {
    /// 稳定整数键码（用于运行时输入队列与跨层输入桥接）。
    pub fn code(self) -> u16 {
        self as u16
    }

    /// 由整数键码恢复物理键。
    pub fn from_code(code: u16) -> Option<Self> {
        Some(match code {
            0 => Self::Escape,
            1 => Self::Enter,
            2 => Self::Space,
            3 => Self::Tab,
            4 => Self::Backspace,
            5 => Self::Delete,
            6 => Self::Home,
            7 => Self::End,
            8 => Self::Left,
            9 => Self::Right,
            10 => Self::Up,
            11 => Self::Down,
            12 => Self::A,
            13 => Self::B,
            14 => Self::C,
            15 => Self::D,
            16 => Self::E,
            17 => Self::F,
            18 => Self::G,
            19 => Self::H,
            20 => Self::I,
            21 => Self::J,
            22 => Self::K,
            23 => Self::L,
            24 => Self::M,
            25 => Self::N,
            26 => Self::O,
            27 => Self::P,
            28 => Self::Q,
            29 => Self::R,
            30 => Self::S,
            31 => Self::T,
            32 => Self::U,
            33 => Self::V,
            34 => Self::W,
            35 => Self::X,
            36 => Self::Y,
            37 => Self::Z,
            38 => Self::Digit0,
            39 => Self::Digit1,
            40 => Self::Digit2,
            41 => Self::Digit3,
            42 => Self::Digit4,
            43 => Self::Digit5,
            44 => Self::Digit6,
            45 => Self::Digit7,
            46 => Self::Digit8,
            47 => Self::Digit9,
            48 => Self::F1,
            49 => Self::F2,
            50 => Self::F3,
            51 => Self::F4,
            52 => Self::F5,
            53 => Self::F6,
            54 => Self::F7,
            55 => Self::F8,
            56 => Self::F9,
            57 => Self::F10,
            58 => Self::F11,
            59 => Self::F12,
            60 => Self::LShift,
            61 => Self::RShift,
            62 => Self::LCtrl,
            63 => Self::RCtrl,
            _ => return None,
        })
    }
}


/// 逻辑修饰键（左右键合并后的查询类别）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModifierKey {
    /// Shift。
    Shift,
    /// Ctrl / Control。
    Ctrl,
    /// Alt / Option。
    Alt,
}

/// 当前修饰键组合状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// Shift 是否按住。
    pub shift: bool,
    /// Ctrl 是否按住。
    pub ctrl: bool,
    /// Alt 是否按住。
    pub alt: bool,
}

impl Modifiers {
    /// 全部抬起的空修饰状态。
    pub const NONE: Self = Self { shift: false, ctrl: false, alt: false };

    /// 指定逻辑修饰键是否按住。
    pub fn is_down(&self, key: ModifierKey) -> bool {
        match key {
            ModifierKey::Shift => self.shift,
            ModifierKey::Ctrl => self.ctrl,
            ModifierKey::Alt => self.alt,
        }
    }
}

/// 鼠标按键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseBtn {
    /// 主键（通常左键）。
    Left,
    /// 次键（通常右键）。
    Right,
    /// 中键 / 滚轮按下。
    Middle,
}

/// 按键边沿（按下或抬起瞬时）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonState {
    /// 按下沿：仅在从未按下→按下时记入 `pressed`。
    Pressed,
    /// 抬起沿：仅在曾按下→抬起时记入 `released`。
    Released,
}

/// 一帧可读的输入快照。
///
/// 持有态（`down`）跨帧保留；边沿集、鼠标增量、滚轮与文本在 [`begin_frame`](Self::begin_frame) 清空。
/// IME 预编辑串跨帧保留，直至空 Preedit 或 Commit。
#[derive(Debug, Clone)]
pub struct Input {
    down: HashSet<Key>,
    pressed: HashSet<Key>,
    released: HashSet<Key>,
    modifiers: Modifiers,
    modifier_pressed: Modifiers,
    modifier_released: Modifiers,
    focused: bool,
    focus_lost: bool,
    mouse_pos: (f32, f32),
    mouse_down: HashSet<MouseBtn>,
    mouse_pressed: HashSet<MouseBtn>,
    mouse_released: HashSet<MouseBtn>,
    /// 本帧鼠标增量（设备像素，后端在 `begin_frame` 前写入，帧末清零）。
    mouse_delta: (f32, f32),
    /// 本帧滚轮。正值朝上（远离用户）。
    wheel: f32,
    /// 本帧文本输入（IME 提交与按键产生的字符）。
    text: String,
    /// IME 预编辑串（跨帧保持，直至 Preedit 清空或 Commit）。
    composition: String,
    /// 预编辑内光标字节范围（与 winit 一致）；`None` 表示未知。
    composition_cursor: Option<(usize, usize)>,
    /// 第一只手柄（多手柄以后扩展）。
    gamepad: GamepadFrame,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            down: HashSet::new(),
            pressed: HashSet::new(),
            released: HashSet::new(),
            modifiers: Modifiers::NONE,
            modifier_pressed: Modifiers::NONE,
            modifier_released: Modifiers::NONE,
            focused: true,
            focus_lost: false,
            mouse_pos: (0.0, 0.0),
            mouse_down: HashSet::new(),
            mouse_pressed: HashSet::new(),
            mouse_released: HashSet::new(),
            mouse_delta: (0.0, 0.0),
            wheel: 0.0,
            text: String::new(),
            composition: String::new(),
            composition_cursor: None,
            gamepad: GamepadFrame::default(),
        }
    }
}

impl Input {
    /// 帧初：清边沿、鼠标增量、滚轮与文本；保留 `down` / 鼠标持有态、修饰键、焦点与 IME 预编辑。
    pub fn begin_frame(&mut self) {
        self.pressed.clear();
        self.released.clear();
        self.modifier_pressed = Modifiers::NONE;
        self.modifier_released = Modifiers::NONE;
        self.focus_lost = false;
        self.mouse_pressed.clear();
        self.mouse_released.clear();
        self.mouse_delta = (0.0, 0.0);
        self.wheel = 0.0;
        self.text.clear();
        self.gamepad.begin_frame();
        // composition 跨帧保留，由 on_ime_preedit / on_ime_commit 更新。
    }

    /// 只读手柄帧。
    pub fn gamepad(&self) -> &GamepadFrame {
        &self.gamepad
    }

    /// 可变手柄帧（宿主写入轴/键）。
    pub fn gamepad_mut(&mut self) -> &mut GamepadFrame {
        &mut self.gamepad
    }

    /// 累加本帧滚轮增量；`dy` 单位与后端一致，正值朝上。
    pub fn on_wheel(&mut self, dy: f32) {
        self.wheel += dy;
    }

    /// 追加本帧文本输入。
    pub fn on_text(&mut self, text: impl AsRef<str>) {
        self.text.push_str(text.as_ref());
    }

    /// IME 预编辑更新。空串表示取消预编辑。
    ///
    /// `cursor` 为预编辑串内 UTF-8 **字节**起止；空串时强制清为 `None`。
    pub fn on_ime_preedit(&mut self, text: impl AsRef<str>, cursor: Option<(usize, usize)>) {
        self.composition.clear();
        self.composition.push_str(text.as_ref());
        self.composition_cursor = if self.composition.is_empty() { None } else { cursor };
    }

    /// IME 提交：清空预编辑并写入本帧文本。
    pub fn on_ime_commit(&mut self, text: impl AsRef<str>) {
        self.composition.clear();
        self.composition_cursor = None;
        self.on_text(text);
    }

    /// 当前 IME 预编辑串（可能为空）。
    pub fn composition(&self) -> &str {
        &self.composition
    }

    /// 预编辑光标的 UTF-8 字节范围；无预编辑或未知时为 `None`。
    pub fn composition_cursor(&self) -> Option<(usize, usize)> {
        self.composition_cursor
    }

    /// 累加本帧鼠标位移（设备像素）；在下次 `begin_frame` 前可读。
    pub fn on_mouse_delta(&mut self, dx: f32, dy: f32) {
        self.mouse_delta.0 += dx;
        self.mouse_delta.1 += dy;
    }

    /// 键盘边沿：重复 Pressed 不重复记入 `pressed`；未按下时的 Released 忽略。
    pub fn on_key(&mut self, key: Key, state: ButtonState) {
        match state {
            ButtonState::Pressed => {
                if self.down.insert(key) {
                    self.pressed.insert(key);
                }
            }
            ButtonState::Released => {
                if self.down.remove(&key) {
                    self.released.insert(key);
                }
            }
        }
    }

    /// 更新组合修饰键状态（来自窗口后端 `ModifiersChanged`），产生按下 / 抬起边沿。
    pub fn on_modifiers(&mut self, next: Modifiers) {
        self.modifier_pressed.shift |= !self.modifiers.shift && next.shift;
        self.modifier_pressed.ctrl |= !self.modifiers.ctrl && next.ctrl;
        self.modifier_pressed.alt |= !self.modifiers.alt && next.alt;
        self.modifier_released.shift |= self.modifiers.shift && !next.shift;
        self.modifier_released.ctrl |= self.modifiers.ctrl && !next.ctrl;
        self.modifier_released.alt |= self.modifiers.alt && !next.alt;
        self.modifiers = next;
    }

    /// 当前修饰键状态。
    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// 指定逻辑修饰键是否按住。
    pub fn modifier_down(&self, key: ModifierKey) -> bool {
        self.modifiers.is_down(key)
    }

    /// 本帧指定修饰键是否刚按下。
    pub fn modifier_pressed(&self, key: ModifierKey) -> bool {
        self.modifier_pressed.is_down(key)
    }

    /// 本帧指定修饰键是否刚抬起。
    pub fn modifier_released(&self, key: ModifierKey) -> bool {
        self.modifier_released.is_down(key)
    }

    /// 更新窗口焦点。失焦时静默清空按住态（不产生抬起边沿）并记下本帧 `focus_lost`。
    pub fn on_focus(&mut self, focused: bool) {
        if self.focused && !focused {
            self.focus_lost = true;
            self.clear_held();
        }
        self.focused = focused;
    }

    /// 当前是否持有窗口焦点；初始默认持有，避免首个失焦事件无法清空残留按住。
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// 本帧是否刚失焦。
    pub fn focus_lost(&self) -> bool {
        self.focus_lost
    }

    /// 静默清空所有按住态（键、鼠标键、修饰键），不产生抬起边沿、不影响本帧已记边沿与焦点。
    pub fn clear_held(&mut self) {
        self.down.clear();
        self.mouse_down.clear();
        self.modifiers = Modifiers::NONE;
    }

    /// 鼠标键边沿，语义同 [`on_key`](Self::on_key)。
    pub fn on_mouse_button(&mut self, button: MouseBtn, state: ButtonState) {
        match state {
            ButtonState::Pressed => {
                if self.mouse_down.insert(button) {
                    self.mouse_pressed.insert(button);
                }
            }
            ButtonState::Released => {
                if self.mouse_down.remove(&button) {
                    self.mouse_released.insert(button);
                }
            }
        }
    }

    /// 更新光标位置（逻辑像素或后端约定单位，由宿主保证一致）。
    pub fn on_cursor(&mut self, x: f32, y: f32) {
        self.mouse_pos = (x, y);
    }

    /// 键当前是否按住。
    pub fn key_down(&self, key: Key) -> bool {
        self.down.contains(&key)
    }

    /// 本帧是否刚按下（边沿）。
    pub fn key_pressed(&self, key: Key) -> bool {
        self.pressed.contains(&key)
    }

    /// 本帧是否刚抬起（边沿）。
    pub fn key_released(&self, key: Key) -> bool {
        self.released.contains(&key)
    }

    /// 本帧新按下的键（无序）。
    pub fn keys_pressed(&self) -> impl Iterator<Item = Key> + '_ {
        self.pressed.iter().copied()
    }

    /// 本帧新抬起的键（无序）。
    pub fn keys_released(&self) -> impl Iterator<Item = Key> + '_ {
        self.released.iter().copied()
    }

    /// 本帧新按下的鼠标键（无序）。
    pub fn mouse_buttons_pressed(&self) -> impl Iterator<Item = MouseBtn> + '_ {
        self.mouse_pressed.iter().copied()
    }

    /// 本帧新抬起的鼠标键（无序）。
    pub fn mouse_buttons_released(&self) -> impl Iterator<Item = MouseBtn> + '_ {
        self.mouse_released.iter().copied()
    }

    /// 最近一次光标坐标 `(x, y)`。
    pub fn mouse_pos(&self) -> (f32, f32) {
        self.mouse_pos
    }

    /// 鼠标键是否按住。
    pub fn mouse_down(&self, button: MouseBtn) -> bool {
        self.mouse_down.contains(&button)
    }

    /// 本帧鼠标键是否刚按下。
    pub fn mouse_pressed(&self, button: MouseBtn) -> bool {
        self.mouse_pressed.contains(&button)
    }

    /// 本帧鼠标键是否刚抬起。
    pub fn mouse_released(&self, button: MouseBtn) -> bool {
        self.mouse_released.contains(&button)
    }

    /// 本帧累计鼠标增量（设备像素）。
    pub fn mouse_delta(&self) -> (f32, f32) {
        self.mouse_delta
    }

    /// 本帧累计滚轮；正值朝上。
    pub fn wheel(&self) -> f32 {
        self.wheel
    }

    /// 本帧累计的文本输入（不含控制键）。
    pub fn text(&self) -> &str {
        &self.text
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_loss_clears_held_without_release_edges() {
        let mut input = Input::default();
        input.on_mouse_button(MouseBtn::Left, ButtonState::Pressed);
        input.on_modifiers(Modifiers { shift: true, ..Modifiers::NONE });
        input.on_focus(false);
        assert!(input.focus_lost());
        assert!(!input.focused());
        assert!(!input.mouse_down(MouseBtn::Left));
        assert!(!input.mouse_released(MouseBtn::Left));
        assert!(!input.modifier_down(ModifierKey::Shift));
        assert!(!input.modifier_released(ModifierKey::Shift));
        input.begin_frame();
        assert!(!input.focus_lost());
        input.on_focus(true);
        input.on_mouse_button(MouseBtn::Left, ButtonState::Released);
        assert!(!input.mouse_released(MouseBtn::Left));
    }

    #[test]
    fn clear_held_preserves_current_edges_until_begin_frame() {
        let mut input = Input::default();
        input.on_mouse_button(MouseBtn::Left, ButtonState::Pressed);
        input.on_modifiers(Modifiers { ctrl: true, ..Modifiers::NONE });
        input.on_wheel(2.0);
        input.clear_held();
        assert!(!input.mouse_down(MouseBtn::Left));
        assert!(!input.modifiers().ctrl);
        assert!(input.mouse_pressed(MouseBtn::Left));
        assert!(input.modifier_pressed(ModifierKey::Ctrl));
        assert_eq!(input.wheel(), 2.0);
        input.begin_frame();
        assert!(!input.mouse_pressed(MouseBtn::Left));
        assert!(!input.modifier_pressed(ModifierKey::Ctrl));
        assert_eq!(input.wheel(), 0.0);
    }
}
