//! 统一 SVG 写出内核 —— SVG 标记装配的唯一场所（`svg` feature）。
//!
//! 数值格式化、XML 转义、颜色 CSS、属性装配、图元与文档结构只在这里维护
//! 一份：`plotter-scene`（文档场景）与 `plotter.renderer.svg`（绘图后端）都
//! 经由本模块序列化 SVG，两条场景路线不可能再在序列化层分叉。
//! 领域策略（语义 ID、主题调色板、坐标投影、深度排序）保留在调用方。
//!
//! 本模块只做「格式」：抽象矢量原语（如 [`PathData`]）属于 `plotter-types`，
//! 与 SVG 无关，PDF 等其他后端消费同一模型；这里仅提供把原语编码成
//! SVG 标记的序列化器（如 [`path_d`]）。

mod color;
mod document;
mod element;
mod format;
mod path;
mod shape;

pub use color::{css, css_rgba};
pub use document::{SvgDocument, SvgDocumentOptions};
pub use element::{SvgElement, close_tag};
pub use format::{escape, number, points_attr};
pub use path::path_d;
pub use shape::{PaintMode, write_shape};
