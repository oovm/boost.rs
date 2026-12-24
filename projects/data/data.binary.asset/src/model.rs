//! Neutral scene records, source-index mapping, axis/unit provenance and the
//! loss report shared with the Open3D import stage.
//!
//! These owned types are the Boost-side import contract. No format-specific raw
//! byte survives into a record except the source path, retained embedded bytes
//! and the retained source indices.

/// Global axis, unit, handedness and winding provenance read from the source.
///
/// Coefficients and source axis codes are recorded verbatim; the import stage
/// never reorders axes, flips handedness or applies a second conversion here.
/// When the source carries no such settings (for example a plain container),
/// the record is kept with an empty provenance note rather than guessed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AxisFrame {
    /// Source unit scale factor (scene units per source unit), if declared.
    pub unit_scale_factor: Option<f64>,
    /// Source up-axis code, if declared (format-specific meaning).
    pub up_axis: Option<i64>,
    /// Source front-axis code, if declared.
    pub front_axis: Option<i64>,
    /// Source handedness code, if declared (format-specific meaning).
    pub handedness: Option<i64>,
    /// Source face winding code, if declared.
    pub winding: Option<i64>,
    /// Provenance note: which record/property supplied each coefficient.
    pub source_note: String,
}

/// A section this static stage does not evaluate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnevaluatedSection {
    /// Section name (`skeleton`, `skin`, `animation`, `deformer`, `constraint`, `physics`, `camera`, `light`, `material`, `texture`, `mesh`, `object`).
    pub name: String,
    /// Declared record count observed in the source, `-1` when not countable.
    pub declared_count: i64,
    /// Why the section is deferred and which later stage owns it.
    pub reason: String,
}

/// One loss or unevaluated report entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LossEntry {
    /// Stable failure code wire id.
    pub code: String,
    /// Human-readable detail.
    pub message: String,
    /// Source segment, if any.
    pub segment: Option<String>,
    /// Resource URI, if any.
    pub resource_uri: Option<String>,
    /// Whether the entry is a soft warning.
    pub soft: bool,
}

/// Stable original-index → published record mapping.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceMapping {
    /// Source indices in published object/transform order.
    pub objects: Vec<i64>,
    /// Source indices in published mesh order.
    pub meshes: Vec<i64>,
    /// Source indices in published material order.
    pub materials: Vec<i64>,
    /// Source indices in published texture order.
    pub textures: Vec<i64>,
    /// Source indices in published bone/action order, empty when none are read.
    pub bones: Vec<i64>,
}

/// One resolved external resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedResource {
    /// Normalized package-relative URI.
    pub uri: String,
    /// Detected image/container hint.
    pub format: String,
    /// Whether the resource bytes were resolved.
    pub resolved: bool,
    /// Whether the shared image stage can decode the container.
    pub decodable: bool,
}

/// The assembled loss and unevaluated report.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LossReport {
    /// Soft recoverable entries.
    pub soft_entries: Vec<LossEntry>,
    /// Fatal entries.
    pub fatal_entries: Vec<LossEntry>,
    /// Sections deferred to later stages.
    pub unevaluated: Vec<UnevaluatedSection>,
    /// Resolved containers the shared image stage cannot decode yet.
    pub undecodable_formats: Vec<String>,
}

/// Import mode: strict rejects any diagnostic; soft allows soft warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BuildMode {
    /// Accept a document only when no diagnostic is present.
    Strict,
    /// Allow soft recoverable shortfalls into a read-only preview.
    #[default]
    Soft,
}
