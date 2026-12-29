//! Direct3D 12 2D window presenter adapter.
//!
//! Translates engine-owned [`DrawList`] and [`UiRenderBatch`] commands into the
//! neutral vertex/batch contract of `hardware-backend-dx12`'s `present`
//! module.  This module never touches wgpu/naga: window ownership, swap-chain
//! presentation and texture residency live in the Boost hardware backend.
//!
//! Text commands are currently counted but not rasterised (no font atlas
//! pipeline yet); callers can observe [`WindowRenderer2d::skipped_texts`].

use hardware_backend_dx12::present::{
    Batch2d, PresentConfig2d, PresentFrame2d, PresentVertex2d, TextureUpload2d, Window2d,
};
use sparkle_texture::TextureFormat;
use sparkle_types::{Color, Rect};

use crate::{
    draw::{DrawList, QuadCmd, TexQuadCmd},
    texture::TextureId,
    ui_batch::UiRenderBatch,
    WindowConfig,
};

struct PendingBatch {
    texture: Option<u64>,
    vertices: Vec<PresentVertex2d>,
}

/// Owns a D3D12 window and accumulates one frame of 2D batches.
pub struct WindowRenderer2d {
    window: Window2d,
    clear: [f32; 4],
    textures: Vec<TextureUpload2d>,
    batches: Vec<PendingBatch>,
    skipped_texts: usize,
    width: u32,
    height: u32,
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
            batches: Vec::new(),
            skipped_texts: 0,
            width: config.width,
            height: config.height,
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

    /// Text commands skipped in the last/current frame.
    pub fn skipped_texts(&self) -> usize {
        self.skipped_texts
    }

    /// Clears the per-frame accumulation state and sets the clear colour.
    pub fn begin_frame(&mut self, clear: Color) {
        self.clear = clear.to_array();
        self.textures.clear();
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
        push_quads(&mut self.batches, &draw.quads);
        push_tex_quads(&mut self.batches, &draw.tex_quads);
        push_quads(&mut self.batches, &draw.hud_quads);
        push_tex_quads(&mut self.batches, &draw.hud_tex_quads);
        self.skipped_texts += draw.texts.len();
        Ok(())
    }

    /// Translates a UI [`UiRenderBatch`] into accumulated GPU batches.
    pub fn push_ui(&mut self, ui: &UiRenderBatch) -> Result<(), String> {
        push_quads(&mut self.batches, &ui.quads);
        push_tex_quads(&mut self.batches, &ui.tex_quads);
        self.skipped_texts += ui.texts.len();
        Ok(())
    }

    /// Submits and presents the accumulated frame to the swap chain.
    pub fn present(&mut self) -> Result<(), String> {
        let frame_batches: Vec<Batch2d<'_>> = self
            .batches
            .iter()
            .filter(|batch| !batch.vertices.is_empty())
            .map(|batch| Batch2d { texture: batch.texture, vertices: batch.vertices.as_slice() })
            .collect();
        let frame = PresentFrame2d {
            clear: self.clear,
            textures: std::mem::take(&mut self.textures),
            batches: frame_batches,
        };
        self.window.present(&frame).map_err(|error| error.to_string())?;
        self.textures = frame.textures;
        self.textures.clear();
        Ok(())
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