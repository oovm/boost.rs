//! Maya `.ma` / `.mb` reader for the `data.binary` domain.
//!
//! The ASCII (`.ma`) carrier is parsed into a node graph, translate/rotate/scale
//! transforms, mesh vertex/face arrays, attribute connections and file-texture
//! path mapping. The binary (`.mb`) reverse format is recognized and rejected
//! with a deterministic unsupported diagnostic; it is never fake-parsed.
//! The static `import_maya` snapshot keeps source `animCurve*` records, numeric
//! attributes, connections and NURBS curve definitions without evaluating them.
//! [`MayaAnimEvaluator`] evaluates source curves, utility nodes and common rig
//! constraints (orient, parent, aim, point, weights) at requested frame times so
//! callers can drive a bound skeleton. Expressions, IK solvers and `.mb` remain
//! unimplemented or rejected, never fake-parsed. No external converter, Maya or
//! Node process is invoked.

#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

mod anim;
mod ascii;
mod binary;
mod model;
mod pipeline;
mod skin;

pub use anim::{MayaAnimDiagnostics, MayaAnimEvaluator, MayaAnimFrameSample, eval_anim_curve, normalize_attr};
pub use model::{MayaAnimCurve, MayaAttrLink, MayaConnection, MayaDiffuseSurface, MayaDocument, MayaKind, MayaMeshRecord, MayaNode, MayaNurbsCurve, MayaTexture, MayaTransform};
pub use pipeline::{import_maya, probe};
pub use skin::{MayaLinearBinding, MayaSkinCluster};
