#![warn(missing_docs)]
//! Plotter 共享原语：几何、颜色、变换、诊断，以及 GoG 侧的 `plot` 子模块。
//!
//! 本 crate 不依赖 `notedown-ir`、`data.text`、VuTeX 或具体渲染后端。
//! `plotter-scene` 在此之上建矢量场景；`plotter-diagram` / `plotter-chart` 降到该场景。
//!
//! **没有**独立的 `plotter-core`：原 apollo-types 已并入 [`plot`]。
//! **没有** `plotter-ir`：`PlotSpec` / `DiagramSpec` / Chart Spec 平行，不合并成单一 IR
//! （理由见仓库内 `projects/plotter/readme.md` §2）。

pub mod plot;

mod color;
mod diagnostics;
mod geometry;
mod path;
mod rejections;
mod shape;
mod text_metrics;
mod theme;
mod transform;

pub use color::Color;
pub use diagnostics::{
    ByteRange, Diagnostic, DiagnosticLabel, DiagnosticLocation, DiagnosticOrigin, DiagnosticSeverity, LabelRole, Message, NAMESPACE, SourceRef,
    codes, diagnostic, origin,
};
pub use geometry::{Bounds, Point, Rect, Size};
pub use path::{PathCommand, PathData};
pub use rejections::{CATALOG_JSON, CodeDoc, MatrixRow, RejectionCase, cases, cases_for, code_docs, matrix};
pub use shape::{FontSpec, Paint2d, Shape2d, TextAnchor};
pub use text_metrics::{measure_line, wrap_label};
pub use theme::{DIAGRAM_THEME, DiagramTheme, EDGE_LABEL_BG_OPACITY, ThemeTokens, contrast_ratio, relative_luminance};
pub use transform::Transform;
