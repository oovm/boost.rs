//! PMX 2.0/2.1 static reader and staged import pipeline for the `data.binary` domain.
//!
//! This crate owns the PMX container layout: header, text encoding,
//! variable-width indices, vertex, face, texture and material records, and the
//! stable source-index mapping. It does not evaluate skeletons, morphs or
//! physics, and it never invokes an external process, temporary GLB or a
//! host codec. Image byte reuse goes through the shared `media.image` decoders.
//!
//! The import runs in five explicit stages:
//!
//! 1. [`probe`] recognizes the signature, version and header.
//! 2. [`build_manifest`] lists texture dependencies and declared counts.
//! 3. [`resolve_plan`] resolves resources against a [`ResourceResolver`].
//! 4. [`build_loss`] produces the loss and unevaluated report.
//! 5. [`build_document`] publishes the neutral document only on full success.
//!
//! The one-shot [`import_pmx`] ties the stages together; the individual
//! functions are the I1 integration entry points.

#![warn(missing_docs)]
// `PmxError` intentionally carries a stable code plus segment, offset, source
// index, resource URI and a context list so I1 can attribute every failure to
// a source location. Boxing the error would hide that diagnostic surface; the
// large `Result` error variant is an accepted trade-off for this reader.
#![allow(clippy::result_large_err)]

pub mod deform;
pub mod error;
pub mod image_format;
pub mod model;
pub mod morph;
pub mod motion;
pub mod physics;
pub mod physics_eval;
pub mod pipeline;
pub mod reader;
pub mod resolve;
pub mod skeleton;
pub mod spec;

pub use error::{
    ErrorDisposition, PmxError, PmxErrorCode,
};
pub use image_format::{ImageFormat, detect, with_extension_hint};
pub use model::{
    BuildMode, DecodedTexture, DeformRecord, DependencyManifest, DisplayFrameRecord, FaceCorner, FaceRecord,
    FrameEntry, ImportedDocument, ImportPlan, LossEntry, LossReport, MaterialRecord, MATERIAL_FLAG_DOUBLE_SIDE, ModelInfo,
    PmxHeader, Probe, ResolvedResource, SourceMapping, TextureDecodeState, TextureRecord, UnevaluatedSection, VertexRecord,
};
pub use pipeline::{build_document, build_manifest, build_loss, import_pmx, memory_resolver, probe, resolve_plan};
pub use reader::{Cancellation, FnCancel, NeverCancel};
pub use resolve::{MemoryResolver, ResourceResolver, find_cycle, normalize_uri, resolve_disambiguated};
pub use spec::{DeformType, FrameKind, JointType, MorphType, RigidFollowMode, RigidShape, SphereMode, TextEncoding, ToonMode};
pub use deform::{blend_point, blend_point_four, declared_weight_count, skin_evaluable, skin_unevaluated_reason};
pub use morph::{
    MaterialMorphEntry, MorphEntry, MorphRecord, blend_material_channel, blend_material_diffuse,
    validate_group_graph,
};
pub use motion::{BindingConflict, BindingReport, CompanionBinding, MotionHeader, MotionRole, bind_by_name};
pub use physics::{JointLimits, JointRecord, RigidBodyRecord, SoftBodyState, Spring, validate_physics};
pub use physics_eval::{BodySnapshot, JointSnapshot, PhysicsSnapshot, PhysicsWorld, collision_compatible};
pub use skeleton::{BoneRecord, BoneTail, IkLink, IkRecord, InheritRef, validate_skeleton};
