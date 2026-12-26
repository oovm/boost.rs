//! Unity `.unitypackage` archive expansion for the `data.binary` domain.
//!
//! A `.unitypackage` is a tar (optionally gzip-compressed) archive. This crate
//! indexes the members, groups them by their GUID folder, maps GUID ↔
//! `pathname`, classifies the internal asset as model/texture/meta/other and
//! retains the payload bytes. It deliberately does **not** interpret internal
//! model bytes: those are routed to the existing native importer.
//!
//! The reader never invokes an external converter, Python, Blender or a Node
//! process, and produces no temporary GLB/OBJ.

#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

mod model;
mod pipeline;
/// Supported Unity importer, material and facial pose records.
pub mod serialized_text;

pub use model::{AssetKind, PackageAsset, UnityPackage};
pub use pipeline::import_package;
