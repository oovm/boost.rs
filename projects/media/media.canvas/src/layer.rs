//! Layer stacks and blend modes.

use geometry::Rgba;
use media_image::Frame;
use media_raster::{AlphaMatte, Paint, composite_over};

pub use media_raster::BlendMode;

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
        self.composite_with_mattes(background, &[]).expect("canvas layers must have valid frame storage and opacity")
    }

    /// Composites bottom-up, with an optional frame-aligned matte per layer.
    /// A missing entry is equivalent to no matte.
    ///
    /// # Errors
    /// Rejects matte entries beyond the stack and invalid visible layer inputs.
    pub fn composite_with_mattes(&self, background: Rgba, mattes: &[Option<AlphaMatte<'_>>]) -> Result<Frame, media_raster::CompositeError> {
        if mattes.len() > self.layers.len() {
            return Err(media_raster::CompositeError::invalid_input("matte entries exceed canvas layer count"));
        }
        let mut out = Frame::new(self.width, self.height);
        out.fill(background);
        for (index, layer) in self.layers.iter().enumerate() {
            if !layer.visible {
                continue;
            }
            composite_over(&mut out, &layer.frame, layer.opacity, layer.blend, mattes.get(index).copied().flatten())?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matte_applies_only_to_the_selected_layer() {
        let mut stack = LayerStack::new(2, 1);
        let bottom = stack.add_layer("bottom");
        let top = stack.add_layer("top");
        stack.layer_mut(bottom).unwrap().pixels[..4].copy_from_slice(&[0, 0, 255, 128]);
        stack.layer_mut(top).unwrap().fill(Rgba([255, 0, 0, 255]));
        let mut matte = Frame::new(2, 1);
        matte.pixels[3] = 128;
        let background = Rgba([0, 0, 0, 0]);
        let masked = stack.composite_with_mattes(background, &[None, Some(AlphaMatte::Direct(&matte))]).unwrap();
        assert_eq!(masked.pixels, [170, 0, 85, 192, 0, 0, 0, 0]);
        assert_eq!(stack.composite(background).pixels, [255, 0, 0, 255, 255, 0, 0, 255]);
    }
}

