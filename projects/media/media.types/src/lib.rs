//! Shared media values.
#![warn(missing_docs)]

pub mod digest;
pub mod error;
pub mod hash;
pub mod speech;
pub mod time;

pub use digest::{digest, digest_reader};
pub use error::Error;
pub use hash::hash;
pub use speech::{PlacedWord, WordTiming};
pub use time::TimeBase;

/// Project default audio sample rate. Track plans and codec calls carry the
/// rate explicitly; this constant is only the value the render layer picks
/// when a project does not choose one.
pub const SAMPLE_RATE: u32 = 44_100;
