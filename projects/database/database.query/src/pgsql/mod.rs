//! PostgreSQL dialect front-end rewrites applied before the shared parser.
//!
//! The SQL surface lexes the PostgreSQL `::` cast operator but does not build
//! a cast node, so the suffix would be dropped at bind time. Instead of keeping
//! a second generic parser, this module rewrites the operator into the `CAST`
//! form `data.text` already models, and the shared binder/planner/executor path runs
//! unchanged.

pub mod casts;
#[cfg(feature = "pgsql")]
pub mod objects;
pub mod qualifiers;
pub mod strings;
pub mod utility;

pub use casts::rewrite_double_colon_casts;
#[cfg(feature = "pgsql")]
pub use objects::{PgObjectStatement, parse_pg_object_statement};
pub use qualifiers::rewrite_pg_temp_references;
pub use strings::rewrite_escape_strings;
pub use utility::{CopyFormat, FetchDirection, PgUtilityStatement, parse_pg_utility};
