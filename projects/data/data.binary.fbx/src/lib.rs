//! FBX 7.x static reader and staged import pipeline for the `data.binary` domain.
//!
//! This crate owns the FBX container layout: the binary `Kaydara` node record
//! stream, typed scalar and array properties (with zlib-compressed arrays), the
//! ASCII record form, and the stable source-id mapping for geometry, models,
//! bones, clusters, skins, animation tracks, materials and textures. Bone,
//! cluster, skin and animation records are retained verbatim; world transform,
//! bind pose, evaluated skinning, curve interpolation, morphs, constraints and
//! physics are deferred to later stages and listed as unevaluated in the loss
//! report. It never invokes an external process, a temporary GLB/OBJ or a host
//! codec.
//!
//! The import runs in five explicit stages:
//!
//! 1. [`probe`] recognizes the signature, version and header.
//! 2. [`build_manifest`] lists texture dependencies and declared counts.
//! 3. [`resolve_plan`] resolves resources against a [`ResourceResolver`].
//! 4. [`build_loss`] produces the loss and unevaluated report.
//! 5. [`build_document`] publishes the neutral document only on full success.
//!
//! The one-shot [`import_fbx`] ties the stages together; the individual
//! functions are the Open3D integration entry points.

#![warn(missing_docs)]
// `FbxError` intentionally carries a stable code plus segment, offset, source
// index, resource URI and a context list so the import stage can attribute every
// failure to a source location. Boxing the error would hide that diagnostic
// surface; the large `Result` error variant is an accepted trade-off for this reader.
#![allow(clippy::result_large_err)]

pub mod ascii;
pub mod binary;
pub mod coords;
pub mod error;
pub mod evaluate;
pub mod model;
pub mod motion;
pub mod pipeline;
pub mod resolve;
mod shape;
pub use shape::{ShapeChannel, ShapeOffset, ShapeTarget};

pub use binary::{FbxNode, FbxValue};
pub use error::{ErrorDisposition, FbxError, FbxErrorCode};
pub use model::{
    AnimationTrackRecord, AxisSettings, BuildMode, ClusterRecord, ConnectionRecord, DependencyManifest,
    FormatKind, ImportedDocument, ImportPlan, LayerMaterial, LayerNormal, LayerUv, LossEntry, LossReport,
    MaterialRecord, MeshRecord, ModelClass, ModelRecord, Probe, ResolvedResource, SkinRecord, SourceMapping,
    TextureRecord, TextureSource, UnevaluatedSection,
};
pub use pipeline::{build_document, build_manifest, build_loss, import_fbx, memory_resolver, probe, resolve_plan};
pub use resolve::{MemoryResolver, ResourceResolver, normalize_uri, resolve_disambiguated};
