#![doc = include_str!("readme.md")]

pub mod collect;
pub mod model;
pub mod provenance;
pub mod render;
pub mod source;

#[cfg(any(feature = "serde", feature = "data-model"))]
pub mod wire;

#[cfg(feature = "terminal")]
pub mod terminal;

#[cfg(feature = "std")]
pub mod log_projection;

pub use boost_harness_macro::diagnose;
pub use collect::{DiagnosticSet, DiagnosticSink, SinkStatus};
pub use model::*;
pub use provenance::{AddressSpaceRef, DocumentRef, MappingPrecision, MemberPath, MemberSegment, ObjectRef, SemanticPath};
pub use render::{diagnostic_message, message_fallback};
pub use source::SourceLookup;

#[cfg(feature = "std")]
pub use log_projection::{
    diagnostic_to_event, diagnostic_to_log_event, diagnostic_to_payload, emit_diagnostic, emit_diagnostic_log, emit_diagnostic_set,
};

#[cfg(any(feature = "serde", feature = "data-model"))]
pub use wire::{DiagnosticEnvelope, SCHEMA_VERSION};

#[cfg(feature = "terminal")]
pub use boost_console::fmt::{Color, Console, Paint, Palette, Style};
#[cfg(feature = "terminal")]
pub use terminal::{
    BuiltinDrawer, Config, Diagnostic as TerminalDiagnostic, DiagnosticBuilder as TerminalDiagnosticBuilder, DrawElements, Label, LabelAttach,
    ReportKind, ReportLevel, SourceRegistry, StructuredRenderError, enable_ansi_color, eprint_structured_set, structured_to_terminal,
};
#[cfg(feature = "terminal")]
pub use terminal::{SourceCache, SourceID, SourceSpan};
