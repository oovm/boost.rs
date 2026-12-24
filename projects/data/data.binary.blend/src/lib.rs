//! Blender `.blend` block-directory reader for the `data.binary` domain.
//!
//! The reader recognizes the signature/version header, walks the BHead block
//! stream, classifies block codes (mesh/material/texture/object/image) and keeps
//! a stable source-index mapping. Field-level mesh, material, texture and object
//! decoding that requires SDNA type-layout interpretation is listed as
//! unevaluated in the loss report. No external converter, Python, Blender or
//! Node process is invoked, and no temporary GLB/OBJ is produced.

#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

mod model;
mod pipeline;

pub use model::{BlockClass, BlockRecord, BlendDocument, Endian, Probe, classify};
pub use pipeline::{import_blend, probe};
