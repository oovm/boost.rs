//! Non-Windows DX12 feature stub: window presentation is unavailable.

use crate::{DrawList, UiRenderBatch, WindowConfig};
use sparkle_input::Input;

/// Non-Windows 2D presenter stub; every constructor fails explicitly.
pub struct WindowRenderer2d;

impl WindowRenderer2d {
    /// Window presentation requires Windows.
    pub fn open_with_visibility(_window: &WindowConfig, _visible: bool) -> Result<Self, String> {
        Err("sparkle 2D window rendering requires Windows".to_string())
    }

    /// Not reached because construction fails.
    pub fn pump_messages(&mut self) -> bool {
        false
    }

    /// Not reached because construction fails.
    pub fn refresh_client_size(&self) -> (u32, u32) {
        (0, 0)
    }

    /// Not reached because construction fails.
    pub fn pump_input(&mut self, _input: &mut Input) {}

    /// Not reached because construction fails.
    pub fn set_cursor_grab(&mut self, _grab: bool) {}

    /// Not reached because construction fails.
    pub fn set_cursor_visible(&mut self, _visible: bool) {}

    /// Not reached because construction fails.
    pub fn begin_frame(&mut self, _clear: sparkle_types::Color) {}

    /// Not reached because construction fails.
    pub fn push_world(&mut self, _draw: &DrawList) -> Result<(), String> {
        Err("sparkle 2D window rendering requires Windows".to_string())
    }

    /// Not reached because construction fails.
    pub fn push_ui(&mut self, _ui: &UiRenderBatch) -> Result<(), String> {
        Err("sparkle 2D window rendering requires Windows".to_string())
    }

    /// Not reached because construction fails.
    pub fn present(&mut self) -> Result<(), String> {
        Err("sparkle 2D window rendering requires Windows".to_string())
    }
}
