//! VRM 1.0 and 0.x sidecar reader over the raw glTF JSON.
//!
//! This crate owns the VRM extension facts an avatar declares: author metadata,
//! the humanoid bone map, expressions, gaze configuration, spring-bone groups
//! and MToon material hints. It does not decode geometry, evaluate physics or
//! render; the glTF carrier still feeds the neutral glTF/GLB importer.
//!
//! Unknown extensions are retained by name in the returned sidecar so the host
//! loss report can surface them instead of dropping them silently.

#![warn(missing_docs)]

mod animation;
mod model;
mod pipeline;

pub use model::{
    Expression, ExpressionOverride, ExpressionOverrides, HumanoidBone, LegacyMaterialValue, LegacyMtoon, LookAt, LookAtRangeMap, LookAtRangeMaps, MtoonMaterial, SpringBoneGroup, VrmDocument, VrmKind,
};
pub use pipeline::{import_vrm, probe};
pub use animation::{VrmAnimation, import_vrm_animation};
