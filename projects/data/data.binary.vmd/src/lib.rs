//! VMD (Vocaloid Motion Data) companion reader and staged import pipeline for
//! the `data.binary` domain.
//!
//! This crate owns the VMD container layout: signature, version tag, fixed-name
//! bone / expression / camera keyframe records and the retained interpolation
//! curves. It produces standalone companion motion data and never applies a
//! track to a target model by itself. It does not evaluate physics, camera host
//! reconciliation or later VMD blocks, and it never invokes an external process
//! or host codec.
//!
//! The import runs in two explicit stages:
//!
//! 1. [`probe`] recognizes the signature, version tag and header.
//! 2. [`import_vmd`] reads the retained tracks and publishes the neutral
//!    companion document only after every bound and budget check has passed.

#![warn(missing_docs)]
// `VmdError` intentionally carries a stable code plus segment, offset, source
// index and a context list so the caller can attribute every failure to a
// source location. Boxing the error would hide that diagnostic surface; the
// large `Result` error variant is an accepted trade-off.
#![allow(clippy::result_large_err)]

pub mod error;
pub mod model;
pub mod pipeline;
pub mod reader;

pub use error::{ErrorDisposition, VmdError, VmdErrorCode};
pub use model::{BoneKeyframe, CameraKeyframe, ExpressionKeyframe, VmdDocument, VmdHeader, VmdMapping};
pub use pipeline::{import_vmd, probe};
pub use reader::{Cancellation, FnCancel, NeverCancel};
