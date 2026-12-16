//! Audio track planning, synthesis and mixing.
#![warn(missing_docs)]

pub mod analysis;
pub mod audio;
pub mod bus;
pub mod clock;
pub mod mixdown;
pub mod narration;

pub use analysis::*;
pub use audio::*;
pub use mixdown::*;
