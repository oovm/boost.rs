//! Maya `.ma` / `.mb` reader for the `data.binary` domain.
//!
//! The ASCII (`.ma`) carrier is parsed into a node graph, translate/rotate/scale
//! transforms, mesh vertex/face arrays, attribute connections and file-texture
//! path mapping. The binary (`.mb`) reverse format is recognized and rejected
//! with a deterministic unsupported diagnostic; it is never fake-parsed.
//! Skin, joints and animation are listed as unevaluated. No external converter,
//! Python, Maya or Node process is invoked.

#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

mod ascii;
mod binary;
mod model;
mod pipeline;
mod skin;

pub use model::{MayaConnection, MayaDiffuseSurface, MayaDocument, MayaKind, MayaMeshRecord, MayaNode, MayaTexture, MayaTransform};
pub use pipeline::{import_maya, probe};
pub use skin::{MayaLinearBinding, MayaSkinCluster};
