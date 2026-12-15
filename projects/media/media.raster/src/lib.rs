//! Software rasterizer: paint primitives on the `Frame` storage from `media.image`.
#![warn(missing_docs)]

mod composite;
pub mod paint;

pub use composite::*;
pub use paint::*;
