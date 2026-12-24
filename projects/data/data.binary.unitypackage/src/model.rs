//! Neutral records for an expanded Unity `.unitypackage`.
//!
//! A `.unitypackage` is a tar (optionally gzip-compressed) archive. Each asset
//! occupies a folder named by its GUID, holding the asset payload (`asset`),
//! its optional `.meta` file and a `pathname` text member that gives the
//! destination project-relative path. This crate maps GUID ↔ pathname and
//! classifies the internal asset; it never interprets the internal model bytes.

use data_binary_asset::{AxisFrame, LossReport, SourceMapping};

/// The internal kind an asset pathname points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetKind {
    /// A model/mesh container routed to the existing native importer.
    Model,
    /// An image/texture container.
    Texture,
    /// A Unity `.meta` sidecar carried for reference.
    Meta,
    /// Anything else the package holds.
    Other,
}

impl AssetKind {
    /// Lower-case kind tag for reports.
    #[must_use]
    pub fn tag(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Texture => "texture",
            Self::Meta => "meta",
            Self::Other => "other",
        }
    }
}

/// One expanded package asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageAsset {
    /// Source GUID (first archive path segment).
    pub guid: String,
    /// Destination project-relative pathname, normalized to a package URI.
    pub pathname: String,
    /// Archive member holding the asset payload.
    pub asset_member: String,
    /// Archive member holding the optional `.meta` sidecar, if any.
    pub meta_member: Option<String>,
    /// Internal asset kind.
    pub kind: AssetKind,
    /// Image/container hint from the pathname extension.
    pub format_hint: String,
    /// Retained asset payload bytes.
    pub asset_bytes: Vec<u8>,
    /// Retained `.meta` sidecar bytes, if any.
    pub meta_bytes: Option<Vec<u8>>,
}

/// The assembled package, published only on successful indexing.
#[derive(Debug, Clone, PartialEq)]
pub struct UnityPackage {
    /// Whether the package payload was a gzip-compressed tar.
    pub compressed: bool,
    /// Archive member count indexed.
    pub member_count: usize,
    /// Expanded assets in archive order.
    pub assets: Vec<PackageAsset>,
    /// Stable source-index → asset mapping.
    pub mapping: SourceMapping,
    /// Axis/unit provenance (a container carries none).
    pub axis: AxisFrame,
    /// Loss and unevaluated report.
    pub losses: LossReport,
}
