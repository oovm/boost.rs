//! 位图文档：画布尺寸、背景与图层栈之上的图像放置。
//!
//! [`media_image::Frame`] 存像素，[`LayerStack`] 是图层像素、opacity、可见性与
//! 混合模式的唯一所有者；本文档只加画布尺寸、背景色与「把解码图像放到新层」
//! 的放置规则。图层模型在 Rust 侧完整可用，宿主作者面暴露多少由各产品决定，
//! 本 crate 不为任何宿主裁剪或扩张它。

use geometry::Rgba;
use media_image::Frame;

use crate::layer::LayerStack;

/// 一张位图文档：画布尺寸、背景与有序图层栈。
pub struct ImageDoc {
    pub width: u32,
    pub height: u32,
    pub background: Rgba,
    stack: LayerStack,
}

impl ImageDoc {
    /// 新建文档；尺寸至少 1×1（与 [`LayerStack`] 同一钳制）。
    #[must_use]
    pub fn new(width: u32, height: u32, background: Rgba) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        Self { width, height, background, stack: LayerStack::new(width, height) }
    }

    /// 加一个透明层，返回索引。
    pub fn add_layer(&mut self, name: impl Into<String>) -> usize {
        self.stack.add_layer(name)
    }

    /// 把一张已解码图像放到新层：左上对齐、裁剪到画布与图像的交集、
    /// 不缩放，RGBA 四通道原样拷贝（源 alpha 直通）。
    pub fn add_image(&mut self, name: impl Into<String>, image: &Frame) -> usize {
        let index = self.stack.add_layer(name);
        let target = self.stack.layer_mut(index).expect("the layer was just added");
        let width = target.width.min(image.width);
        let height = target.height.min(image.height);
        for y in 0..height {
            for x in 0..width {
                let from = ((y * image.width + x) * 4) as usize;
                let to = ((y * target.width + x) * 4) as usize;
                target.pixels[to..to + 4].copy_from_slice(&image.pixels[from..from + 4]);
            }
        }
        index
    }

    #[must_use]
    pub fn layer(&self, index: usize) -> Option<&crate::layer::Layer> {
        self.stack.layer(index)
    }

    pub fn layer_mut(&mut self, index: usize) -> Option<&mut Frame> {
        self.stack.layer_mut(index)
    }

    /// 图层本身，用于 opacity、可见性与混合模式。
    pub fn layer_entry(&mut self, index: usize) -> Option<&mut crate::layer::Layer> {
        self.stack.layer_entry(index)
    }

    /// 栈本身，供想自己合成的宿主使用。
    #[must_use]
    pub fn stack_mut(&mut self) -> &mut LayerStack {
        &mut self.stack
    }

    /// 把全部可见层合成到背景上。
    #[must_use]
    pub fn render(&self) -> Frame {
        self.stack.composite(self.background)
    }
}

