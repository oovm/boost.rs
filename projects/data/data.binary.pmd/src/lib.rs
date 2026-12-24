//! Legacy PMD 1.0 static geometry reader and staged import pipeline for the
//! `data.binary` domain.
//!
//! This crate owns the PMD container layout: header, fixed-length Shift-JIS
//! strings, vertex, face, material, texture/sphere/toon and retained bone
//! records, and the stable source-index mapping. It does not evaluate the
//! skeleton, morphs or physics, and it never invokes an external process,
//! temporary GLB or host codec. Pixel decode goes through the shared
//! `media.image` decoders; the neutral scene vocabulary, resolver and loss
//! report are reused from the PMX companion.
//!
//! The import runs in two explicit stages:
//!
//! 1. [`probe`] recognizes the signature, version and header.
//! 2. [`import_pmd`] reads the static geometry, resolves textures and
//!    publishes the neutral document only after every bound, index and budget
//!    check has passed.

#![warn(missing_docs)]
// `PmdError` intentionally carries a stable code plus segment, offset, source
// index, resource URI and a context list so the caller can attribute every
// failure to a source location. Boxing the error would hide that diagnostic
// surface; the large `Result` error variant is an accepted trade-off.
#![allow(clippy::result_large_err)]

pub mod error;
pub mod model;
pub mod pipeline;
pub mod reader;

pub use error::{ErrorDisposition, PmdError, PmdErrorCode};
pub use model::{PmdBoneRecord, PmdDocument, PmdHeader, PmdMaterialRecord, PmdProbe, PmdSourceCoordinate};
pub use pipeline::{import_pmd, memory_resolver, probe};
pub use reader::{Cancellation, FnCancel, NeverCancel};
