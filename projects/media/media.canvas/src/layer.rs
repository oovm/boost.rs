//! Layer stacks and blend modes.

use geometry::Rgba;
use media_image::Frame;
use media_raster::Paint;

/// How a layer combines with what is already there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Add,
}

/// One raster layer.
pub struct Layer {
    pub name: String,
    pub frame: Frame,
    /// 0..1.
    pub opacity: f32,
    pub blend: BlendMode,
    pub visible: bool,
}

impl Layer {
    #[must_use]
    pub fn new(name: impl Into<String>, width: u32, height: u32) -> Self {
        Self { name: name.into(), frame: Frame::new(width, height), opacity: 1.0, blend: BlendMode::Normal, visible: true }
    }
}

/// An ordered stack of layers, bottom first.
pub struct LayerStack {
    pub width: u32,
    pub height: u32,
    layers: Vec<Layer>,
}

impl LayerStack {
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self { width: width.max(1), height: height.max(1), layers: Vec::new() }
    }

    /// Appends a transparent layer and returns its index.
    pub fn add_layer(&mut self, name: impl Into<String>) -> usize {
        self.layers.push(Layer::new(name, self.width, self.height));
        self.layers.len() - 1
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.layers.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    #[must_use]
    pub fn layer(&self, index: usize) -> Option<&Layer> {
        self.layers.get(index)
    }

    pub fn layer_mut(&mut self, index: usize) -> Option<&mut Frame> {
        self.layers.get_mut(index).map(|layer| &mut layer.frame)
    }

    pub fn layer_entry(&mut self, index: usize) -> Option<&mut Layer> {
        self.layers.get_mut(index)
    }

    /// Composites every visible layer bottom-up over `background`.
    #[must_use]
    pub fn composite(&self, background: Rgba) -> Frame {
        let mut out = Frame::new(self.width, self.height);
        out.fill(background);
        for layer in &self.layers {
            if !layer.visible || layer.opacity <= 0.001 {
                continue;
            }
            for i in (0..out.pixels.len()).step_by(4) {
                let alpha = (layer.frame.pixels[i + 3] as f32 / 255.0) * layer.opacity;
                if alpha <= 0.001 {
                    continue;
                }
                for k in 0..3 {
                    let src = layer.frame.pixels[i + k] as f32;
                    let dst = out.pixels[i + k] as f32;
                    let blended = match layer.blend {
                        BlendMode::Normal => src,
                        BlendMode::Multiply => src * dst / 255.0,
                        BlendMode::Screen => 255.0 - (255.0 - src) * (255.0 - dst) / 255.0,
                        BlendMode::Add => (src + dst).min(255.0),
                    };
                    out.pixels[i + k] = (dst + (blended - dst) * alpha).clamp(0.0, 255.0) as u8;
                }
                out.pixels[i + 3] = 255;
            }
        }
        out
    }
}

