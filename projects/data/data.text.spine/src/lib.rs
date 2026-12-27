//! Native Spine format support: shared model, curve evaluation, `.atlas` text
//! parsing, and Spine JSON (`3.6`-`4.2+`) parsing.

pub mod atlas;
pub mod curve;
pub mod model;
pub mod json;

pub use atlas::{parse_atlas, AtlasError, AtlasPage, AtlasRegion, SpineAtlas};
pub use model::*;
