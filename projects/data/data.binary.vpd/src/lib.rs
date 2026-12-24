//! VPD (Vocaloid Pose Data) companion reader and staged import pipeline for
//! the `data.binary` domain.
//!
//! This crate owns the VPD text layout: the `Vocaloid Pose Data file` signature
//! line, model name line and bone / expression pose records. It produces
//! standalone companion pose data and never applies a pose to a target model by
//! itself. It does not reconcile skeleton or coordinate frames, and it never
//! invokes an external process or host codec.
//!
//! The import runs in two explicit stages:
//!
//! 1. [`probe`] recognizes the signature line and header.
//! 2. [`import_vpd`] reads the retained poses and publishes the neutral
//!    companion document only after every layout and bound check has passed.

#![warn(missing_docs)]
// `VpdError` intentionally carries a stable code plus segment, line, source
// index and a context list so the caller can attribute every failure to a
// source location. Boxing the error would hide that diagnostic surface; the
// large `Result` error variant is an accepted trade-off.
#![allow(clippy::result_large_err)]

pub mod error;
pub mod model;
pub mod pipeline;

pub use error::{ErrorDisposition, VpdError, VpdErrorCode};
pub use model::{BonePose, ExpressionPose, VpdDocument, VpdHeader, VpdMapping};
pub use pipeline::{import_vpd, probe};
