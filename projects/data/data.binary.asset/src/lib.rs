//! Shared neutral import contract for the 46-I4 third-party 3D format readers.
//!
//! This crate owns the diagnostic codes, source-index mapping, axis/unit
//! provenance, loss report and package-relative resource resolution that the
//! per-format readers ([`data.binary.blend`](../data.binary.blend),
//! [`data.binary.maya`](../data.binary.maya),
//! [`data.binary.unitypackage`](../data.binary.unitypackage),
//! [`data.binary.max`](../data.binary.max),
//! [`data.binary.c4d`](../data.binary.c4d)) project onto the Open3D document.
//! It does not interpret any format's bytes; format-specific layout lives in
//! the reader crates.
//!
//! #![warn(missing_docs)]

#![warn(missing_docs)]
// `AssetError` intentionally carries a stable code plus segment, offset, source
// index, resource URI and a context list so every failure can be attributed to a
// source location. Boxing the error would hide that diagnostic surface; the
// large `Result` error variant is an accepted trade-off for these readers.
#![allow(clippy::result_large_err)]

pub mod error;
pub mod model;
pub mod resolve;

pub use error::{AssetCode, AssetError, Disposition};
pub use model::{
    AxisFrame, BuildMode, LossEntry, LossReport, ResolvedResource, SourceMapping, UnevaluatedSection,
};
pub use resolve::{MemoryResolver, ResourceResolver, find_cycle, normalize_uri, resolve_disambiguated};
