//! Direct3D 12 2D window presenter adapter.
//!
//! Translates engine-owned [`DrawList`] and [`UiRenderBatch`] commands into the
//! neutral vertex/batch contract of `hardware-backend-dx12`'s `present`
//! module.  This module never touches wgpu/naga: window ownership, swap-chain
//! presentation and texture residency live in the Boost hardware backend.
//!
//! Text commands are rasterised through the system GDI font engine into a
//! persistent RGBA8 atlas (`text2d`) and drawn as textured quads after all
//! other HUD commands.  [`WindowRenderer2d::skipped_texts`] remains available
//! for hosts that want to assert every text command produced a quad; it stays
//! zero for rendered runs (empty/whitespace text produces no quad).

use std::collections::HashSet;

use hardware_backend_dx12::present::{
    Batch2d, MouseButton2d, PresentConfig2d, PresentFrame2d, PresentVertex2d, TextureUpload2d, Window2d,
    WindowEvent2d,
};
use sparkle_input::{ButtonState, Input, Key, MouseBtn};
use sparkle_texture::TextureFormat;
use sparkle_types::{Color, Rect};

use crate::{
    draw::{DrawList, QuadCmd, TexQuadCmd},
    text2d::{TextAtlas, TEXT_ATLAS_TEXTURE_ID},
    texture::TextureId,
    ui_batch::UiRenderBatch,
    WindowConfig,
};

struct PendingBatch {
    texture: Option<u64>,
    vertices: Vec<PresentVertex2d>,
}

#[derive(Default)]
struct InputAdapterState {
    held_keys: HashSet<Key>,
    held_mouse: HashSet<MouseBtn>,
    last_mouse: Option<(f32, f32)>,
}

/// Owns a D3D12 window and accumulates one frame of 2D batches.
pub struct WindowRenderer2d {
    window: Window2d,
    clear: [f32; 4],
    textures: Vec<TextureUpload2d>,
    releases: Vec<u64>,
    batches: Vec<PendingBatch>,
    skipped_texts: usize,
    width: u32,
    height: u32,
    input_state: InputAdapterState,
    text_atlas: TextAtlas,
    cursor_visible: bool,
    cursor_grabbed: bool,
}

impl WindowRenderer2d {
    /// Opens a visible D3D12 window using `config`.
    pub fn open(config: &WindowConfig) -> Result<Self, String> {
        Self::open_with_visibility(config, true)
    }

    /// Opens a window; `visible = false` keeps it hidden for automated hosts.
    pub fn open_with_visibility(config: &WindowConfig, visible: bool) -> Result<Self, String> {
        let window = Window2d::new(&PresentConfig2d {
            title: config.title.clone(),
            width: config.width,
            height: config.height,
            visible,
        })
        .map_err(|error| error.to_string())?;
        let clear = [
            config.clear_color[0] as f32,
            config.clear_color[1] as f32,
            config.clear_color[2] as f32,
            config.clear_color[3] as f32,
        ];
        Ok(Self {
            window,
            clear,
            textures: Vec::new(),
            releases: Vec::new(),
            batches: Vec::new(),
            skipped_texts: 0,
            width: config.width,
            height: config.height,
            input_state: InputAdapterState::default(),
            text_atlas: TextAtlas::default(),
            cursor_visible: true,
            cursor_grabbed: false,
        })
    }

    /// Current physical client size.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Queries the live client rectangle and updates the cached size.
    pub fn refresh_client_size(&mut self) -> (u32, u32) {
        let size = self.window.client_size();
        if size.0 > 0 && size.1 > 0 {
            self.width = size.0;
            self.height = size.1;
        }
        (self.width, self.height)
    }

    /// Pumps Win32 messages; `false` means the window closed or quit.
    pub fn pump_messages(&mut self) -> bool {
        self.window.pump_messages()
    }

    /// Drains queued window events into the frame's [`Input`] snapshot.
    ///
    /// Call after [`Input::begin_frame`] and after [`Self::pump_messages`].
    /// Focus loss releases held keys and mouse buttons so a later refocus
    /// produces fresh press edges instead of a stuck key.
    pub fn pump_input(&mut self, input: &mut Input) {
        for event in self.window.take_events() {
            apply_input_event(&mut self.input_state, input, event);
        }
    }

    /// Shows or hides the operating-system cursor.
    ///
    /// A pointer lock always hides the cursor regardless of this preference.
    pub fn set_cursor_visible(&mut self, visible: bool) {
        self.cursor_visible = visible;
        self.window.set_cursor_visible(visible && !self.cursor_grabbed);
    }

    /// Enables or releases pointer lock (`WindowPump2d::cursor_grab`).
    pub fn set_cursor_grab(&mut self, grab: bool) {
        if grab == self.cursor_grabbed {
            return;
        }
        self.cursor_grabbed = grab;
        self.window.set_cursor_grab(grab);
        self.window.set_cursor_visible(self.cursor_visible && !grab);
    }

    /// Text commands skipped in the last/current frame.
    pub fn skipped_texts(&self) -> usize {
        self.skipped_texts
    }

    /// Clears the per-frame accumulation state and sets the clear colour.
    pub fn begin_frame(&mut self, clear: Color) {
        self.clear = clear.to_array();
        self.textures.clear();
        self.releases.clear();
        self.batches.clear();
        self.skipped_texts = 0;
    }

    /// Translates a world [`DrawList`] into accumulated GPU batches.
    pub fn push_world(&mut self, draw: &DrawList) -> Result<(), String> {
        self.clear = draw.clear.to_array();
        self.textures.reserve(draw.texture_uploads.len());
        for (id, upload) in &draw.texture_uploads {
            self.textures.push(convert_texture(*id, upload)?);
        }
        self.releases.extend(draw.texture_releases.iter().map(|id| id.0 as u64));
        push_quads(&mut self.batches, &draw.quads);
        push_tex_quads(&mut self.batches, &draw.tex_quads);
        push_quads(&mut self.batches, &draw.hud_quads);
        push_tex_quads(&mut self.batches, &draw.hud_tex_quads);
        push_text_quads(&mut self.batches, &mut self.text_atlas, &draw.texts)?;
        Ok(())
    }

    /// Translates a UI [`UiRenderBatch`] into accumulated GPU batches.
    pub fn push_ui(&mut self, ui: &UiRenderBatch) -> Result<(), String> {
        push_quads(&mut self.batches, &ui.quads);
        push_tex_quads(&mut self.batches, &ui.tex_quads);
        push_text_quads(&mut self.batches, &mut self.text_atlas, &ui.texts)?;
        Ok(())
    }

    /// Submits and presents the accumulated frame to the swap chain.
    pub fn present(&mut self) -> Result<(), String> {
        let atlas_dirty = self.text_atlas.is_dirty();
        if let Some((id, width, height, rgba)) = self.text_atlas.pending_upload() {
            self.textures.push(TextureUpload2d { id, width, height, rgba });
        }
        let frame_batches: Vec<Batch2d<'_>> = self
            .batches
            .iter()
            .filter(|batch| !batch.vertices.is_empty())
            .map(|batch| Batch2d { texture: batch.texture, vertices: batch.vertices.as_slice() })
            .collect();
        let frame = PresentFrame2d {
            clear: self.clear,
            textures: std::mem::take(&mut self.textures),
            released_textures: std::mem::take(&mut self.releases),
            batches: frame_batches,
        };
        self.window.present(&frame).map_err(|error| error.to_string())?;
        self.textures = frame.textures;
        self.textures.clear();
        self.releases = frame.released_textures;
        self.releases.clear();
        if atlas_dirty {
            self.text_atlas.mark_clean();
        }
        Ok(())
    }
}

fn push_text_quads(
    batches: &mut Vec<PendingBatch>,
    atlas: &mut TextAtlas,
    texts: &[crate::draw::TextCmd],
) -> Result<(), String> {
    if texts.is_empty() {
        return Ok(());
    }
    // Ensure every run first: a later run may grow or repack the atlas, so
    // quads are emitted in a second pass using the final atlas geometry.
    for text in texts {
        atlas.ensure_run(&text.text, text.size)?;
    }
    let mut quads = Vec::with_capacity(texts.len());
    for text in texts {
        let Some(placed) = atlas.lookup(&text.text, text.size) else {
            continue;
        };
        quads.push(TexQuadCmd {
            texture: TextureId(TEXT_ATLAS_TEXTURE_ID),
            dest: Rect::new(text.pos.x, text.pos.y, placed.width, placed.height),
            uv: Rect::new(placed.uv.u0, placed.uv.v0, placed.uv.u1 - placed.uv.u0, placed.uv.v1 - placed.uv.v0),
            color: text.color,
            angle_rad: 0.0,
            pivot_x: 0.0,
            pivot_y: 0.0,
        });
    }
    push_tex_quads(batches, &quads);
    Ok(())
}

fn apply_input_event(state: &mut InputAdapterState, input: &mut Input, event: WindowEvent2d) {
    match event {
        WindowEvent2d::Key { virtual_key, pressed, .. } => {
            let Some(key) = map_virtual_key(virtual_key) else {
                return;
            };
            if pressed {
                state.held_keys.insert(key);
                input.on_key(key, ButtonState::Pressed);
            } else {
                state.held_keys.remove(&key);
                input.on_key(key, ButtonState::Released);
            }
        }
        WindowEvent2d::Text(ch) => input.on_text(ch.to_string()),
        WindowEvent2d::MouseMove { x, y } => update_cursor(state, input, x, y),
        WindowEvent2d::MouseButton { button, pressed, x, y } => {
            update_cursor(state, input, x, y);
            let button = match button {
                MouseButton2d::Left => MouseBtn::Left,
                MouseButton2d::Right => MouseBtn::Right,
                MouseButton2d::Middle => MouseBtn::Middle,
            };
            if pressed {
                state.held_mouse.insert(button);
                input.on_mouse_button(button, ButtonState::Pressed);
            } else {
                state.held_mouse.remove(&button);
                input.on_mouse_button(button, ButtonState::Released);
            }
        }
        WindowEvent2d::Wheel { delta } => input.on_wheel(delta),
        WindowEvent2d::PointerGrab { grabbed, x, y } => {
            if grabbed {
                state.last_mouse = Some((x, y));
                input.on_cursor(x, y);
            } else {
                state.last_mouse = None;
            }
        }
        WindowEvent2d::Focus { focused } => {
            if !focused {
                for key in state.held_keys.drain() {
                    input.on_key(key, ButtonState::Released);
                }
                for button in state.held_mouse.drain() {
                    input.on_mouse_button(button, ButtonState::Released);
                }
            }
        }
    }
}

fn update_cursor(state: &mut InputAdapterState, input: &mut Input, x: f32, y: f32) {
    if let Some((last_x, last_y)) = state.last_mouse {
        input.on_mouse_delta(x - last_x, y - last_y);
    }
    state.last_mouse = Some((x, y));
    input.on_cursor(x, y);
}

fn map_virtual_key(vk: u16) -> Option<Key> {
    Some(match vk {
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0D => Key::Enter,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::Left,
        0x26 => Key::Up,
        0x27 => Key::Right,
        0x28 => Key::Down,
        0x2E => Key::Delete,
        0x30 => Key::Digit0,
        0x31 => Key::Digit1,
        0x32 => Key::Digit2,
        0x33 => Key::Digit3,
        0x34 => Key::Digit4,
        0x35 => Key::Digit5,
        0x36 => Key::Digit6,
        0x37 => Key::Digit7,
        0x38 => Key::Digit8,
        0x39 => Key::Digit9,
        0x41 => Key::A,
        0x42 => Key::B,
        0x43 => Key::C,
        0x44 => Key::D,
        0x45 => Key::E,
        0x46 => Key::F,
        0x47 => Key::G,
        0x48 => Key::H,
        0x49 => Key::I,
        0x4A => Key::J,
        0x4B => Key::K,
        0x4C => Key::L,
        0x4D => Key::M,
        0x4E => Key::N,
        0x4F => Key::O,
        0x50 => Key::P,
        0x51 => Key::Q,
        0x52 => Key::R,
        0x53 => Key::S,
        0x54 => Key::T,
        0x55 => Key::U,
        0x56 => Key::V,
        0x57 => Key::W,
        0x58 => Key::X,
        0x59 => Key::Y,
        0x5A => Key::Z,
        0x70 => Key::F1,
        0x71 => Key::F2,
        0x72 => Key::F3,
        0x73 => Key::F4,
        0x74 => Key::F5,
        0x75 => Key::F6,
        0x76 => Key::F7,
        0x77 => Key::F8,
        0x78 => Key::F9,
        0x79 => Key::F10,
        0x7A => Key::F11,
        0x7B => Key::F12,
        0xA0 => Key::LShift,
        0xA1 => Key::RShift,
        0xA2 => Key::LCtrl,
        0xA3 => Key::RCtrl,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_win32_virtual_keys_to_engine_keys() {
        assert_eq!(map_virtual_key(0x41), Some(Key::A));
        assert_eq!(map_virtual_key(0x5A), Some(Key::Z));
        assert_eq!(map_virtual_key(0x30), Some(Key::Digit0));
        assert_eq!(map_virtual_key(0x76), Some(Key::F7));
        assert_eq!(map_virtual_key(0xA0), Some(Key::LShift));
        assert_eq!(map_virtual_key(0xFF), None);
    }

    #[test]
    fn applies_keyboard_text_mouse_wheel_and_focus_events() {
        let mut state = InputAdapterState::default();
        let mut input = Input::default();
        input.begin_frame();
        apply_input_event(&mut state, &mut input, WindowEvent2d::Key { virtual_key: 0x41, pressed: true, repeat: false });
        apply_input_event(&mut state, &mut input, WindowEvent2d::Key { virtual_key: 0x41, pressed: true, repeat: true });
        apply_input_event(&mut state, &mut input, WindowEvent2d::Text('a'));
        apply_input_event(&mut state, &mut input, WindowEvent2d::MouseMove { x: 10.0, y: 20.0 });
        apply_input_event(&mut state, &mut input, WindowEvent2d::MouseMove { x: 13.0, y: 24.0 });
        apply_input_event(&mut state, &mut input, WindowEvent2d::MouseButton {
            button: MouseButton2d::Left, pressed: true, x: 13.0, y: 24.0,
        });
        apply_input_event(&mut state, &mut input, WindowEvent2d::Wheel { delta: 1.0 });
        assert!(input.key_pressed(Key::A));
        assert!(input.key_down(Key::A));
        assert_eq!(input.text(), "a");
        assert_eq!(input.mouse_pos(), (13.0, 24.0));
        assert_eq!(input.mouse_delta(), (3.0, 4.0));
        assert!(input.mouse_pressed(MouseBtn::Left));
        assert_eq!(input.wheel(), 1.0);

        input.begin_frame();
        apply_input_event(&mut state, &mut input, WindowEvent2d::Focus { focused: false });
        assert!(!input.key_down(Key::A));
        assert!(input.key_released(Key::A));
        assert!(!input.mouse_down(MouseBtn::Left));
        assert!(input.mouse_released(MouseBtn::Left));
    }

    #[test]
    fn pointer_grab_resets_mouse_baseline_and_reports_relative_delta() {
        let mut state = InputAdapterState::default();
        let mut input = Input::default();
        input.begin_frame();
        apply_input_event(&mut state, &mut input, WindowEvent2d::MouseMove { x: 200.0, y: 150.0 });
        apply_input_event(
            &mut state,
            &mut input,
            WindowEvent2d::PointerGrab { grabbed: true, x: 50.0, y: 40.0 },
        );
        assert_eq!(input.mouse_delta(), (0.0, 0.0));
        apply_input_event(&mut state, &mut input, WindowEvent2d::MouseMove { x: 58.0, y: 44.0 });
        assert_eq!(input.mouse_delta(), (8.0, 4.0));
        apply_input_event(
            &mut state,
            &mut input,
            WindowEvent2d::PointerGrab { grabbed: false, x: 0.0, y: 0.0 },
        );
        assert!(state.last_mouse.is_none());
        input.begin_frame();
        apply_input_event(&mut state, &mut input, WindowEvent2d::MouseMove { x: 10.0, y: 12.0 });
        assert_eq!(input.mouse_delta(), (0.0, 0.0));
    }
}

fn convert_texture(id: TextureId, upload: &sparkle_texture::TextureUpload) -> Result<TextureUpload2d, String> {
    let width = upload.desc.width;
    let height = upload.desc.height;
    if width == 0 || height == 0 {
        return Err(format!("texture {} has zero size", id.0));
    }
    match upload.desc.format {
        TextureFormat::Rgba8Unorm | TextureFormat::Rgba8UnormSrgb => {}
        other => {
            return Err(format!(
                "texture {} uses unsupported 2D presenter format {other:?} (expected RGBA8)",
                id.0
            ));
        }
    }
    let row_bytes = width as usize * 4;
    let expected = row_bytes * height as usize;
    let bytes = &upload.data.bytes;
    let pitch = upload.data.layout.row_pitch as usize;
    let mut rgba = Vec::with_capacity(expected);
    if pitch == 0 || pitch == row_bytes {
        if bytes.len() < expected {
            return Err(format!("texture {} has {} bytes, expected {expected}", id.0, bytes.len()));
        }
        rgba.extend_from_slice(&bytes[..expected]);
    } else {
        if pitch < row_bytes || bytes.len() < pitch * (height as usize - 1) + row_bytes {
            return Err(format!("texture {} row pitch {pitch} does not fit {}x{} data", id.0, width, height));
        }
        for y in 0..height as usize {
            let start = y * pitch;
            rgba.extend_from_slice(&bytes[start..start + row_bytes]);
        }
    }
    Ok(TextureUpload2d { id: id.0 as u64, width, height, rgba })
}

fn push_quads(batches: &mut Vec<PendingBatch>, quads: &[QuadCmd]) {
    if quads.is_empty() {
        return;
    }
    let mut vertices = Vec::with_capacity(quads.len() * 6);
    for quad in quads {
        let Rect { x, y, w, h } = quad.rect;
        let color = quad.color.to_array();
        let v = |px: f32, py: f32| PresentVertex2d {
            position: [px, py],
            uv: [0.5, 0.5],
            color,
        };
        let (v0, v1, v2, v3) = (v(x, y), v(x + w, y), v(x + w, y + h), v(x, y + h));
        vertices.extend_from_slice(&[v0, v1, v2, v0, v2, v3]);
    }
    batches.push(PendingBatch { texture: None, vertices });
}

fn push_tex_quads(batches: &mut Vec<PendingBatch>, quads: &[TexQuadCmd]) {
    let mut current: Option<(u64, Vec<PresentVertex2d>)> = None;
    for quad in quads {
        let key = quad.texture.0 as u64;
        let need_new = current.as_ref().map_or(true, |(texture, _)| *texture != key);
        if need_new {
            if let Some((texture, vertices)) = current.take() {
                if !vertices.is_empty() {
                    batches.push(PendingBatch { texture: Some(texture), vertices });
                }
            }
            current = Some((key, Vec::with_capacity(quads.len().min(64) * 6)));
        }
        let (_, vertices) = current.as_mut().expect("current batch initialized above");
        append_tex_quad(vertices, quad);
    }
    if let Some((texture, vertices)) = current {
        if !vertices.is_empty() {
            batches.push(PendingBatch { texture: Some(texture), vertices });
        }
    }
}

fn append_tex_quad(vertices: &mut Vec<PresentVertex2d>, quad: &TexQuadCmd) {
    let Rect { x, y, w, h } = quad.dest;
    let Rect { x: u0, y: v0, w: uw, h: vh } = quad.uv;
    let (u1, v1) = (u0 + uw, v0 + vh);
    let color = quad.color.to_array();
    let (sin, cos) = quad.angle_rad.sin_cos();
    let pivot = (quad.pivot_x, quad.pivot_y);
    let corner = |dx: f32, dy: f32, u: f32, v: f32| {
        let (rx, ry) = if quad.angle_rad == 0.0 {
            (dx, dy)
        } else {
            let px = dx - pivot.0;
            let py = dy - pivot.1;
            (pivot.0 + px * cos - py * sin, pivot.1 + px * sin + py * cos)
        };
        PresentVertex2d { position: [x + rx, y + ry], uv: [u, v], color }
    };
    let (a, b, c, d) = (
        corner(0.0, 0.0, u0, v0),
        corner(w, 0.0, u1, v0),
        corner(w, h, u1, v1),
        corner(0.0, h, u0, v1),
    );
    vertices.extend_from_slice(&[a, b, c, a, c, d]);
}