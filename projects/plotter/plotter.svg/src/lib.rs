//! The single Plotter SVG writer kernel — the only place SVG markup is assembled.
//!
//! Every Plotter backend serializes through this crate: the document scene
//! writer in `plotter-scene` and the plotting backend in `plotter.renderer.svg`
//! share one number formatter, one XML escaper, one color CSS writer, one
//! attribute assembler, and one document shell, so the two scene families
//! cannot drift apart at the serialization layer. Domain policy — semantic
//! ids, theme palettes, projection, and depth sorting — stays with the callers.

#![warn(missing_docs)]

mod color;
mod document;
mod element;
mod format;
mod path;

pub use color::{css, css_rgba};
pub use document::{SvgDocument, SvgDocumentOptions};
pub use element::{SvgElement, close_tag};
pub use format::{escape, number, points_attr};
pub use path::{PathCommand, PathData};
