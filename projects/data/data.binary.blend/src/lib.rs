//! Blender `.blend` SDNA-aware reader for the `data.binary` domain.
//!
//! The reader recognizes the signature/version header, walks the BHead block
//! stream, parses the `DNA1` SDNA directory, and extracts mesh / material /
//! texture / object fields whose names match the declared layout. UV layers,
//! normals, skin weights, bones and animation takes remain listed as
//! unevaluated in the loss report. No external converter, Python, Blender or
//! Node process is invoked, and no temporary GLB/OBJ is produced.

#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

mod model;
mod pipeline;
mod sdna;
mod snapshot;

pub use model::{
    BlendDocument, BlendMaterialRecord, BlendMeshRecord, BlendObjectRecord, BlendTextureRecord, BlockClass, BlockRecord, Endian, Probe,
    classify,
};
pub use pipeline::{import_blend, probe};
