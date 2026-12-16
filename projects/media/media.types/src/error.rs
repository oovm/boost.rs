//! Core error type with stable machine-readable codes.

use std::fmt;

/// Every failure surfaced by the core carries a code so hosts can branch on it.
#[derive(Debug)]
pub struct Error {
    /// Stable code, e.g. `invalid_scene`.
    pub code: &'static str,
    /// Human-readable detail.
    pub message: String,
    /// Structured facts about the failure, in insertion order.
    ///
    /// The message is for people; this is for hosts. A GPU failure that only
    /// says "device removed" cannot be attributed, so the fields that do the
    /// attributing travel here instead of being flattened into prose.
    pub context: Vec<(&'static str, String)>,
}

impl Error {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), context: Vec::new() }
    }

    /// Scene description failed validation or parsing.
    #[must_use]
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_scene", message)
    }

    /// An input contract (sample rate, channels, dimensions) was violated.
    #[must_use]
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new("invalid_input", message)
    }

    /// An I/O step (fonts, output file) failed.
    #[must_use]
    pub fn io(message: impl Into<String>) -> Self {
        Self::new("io", message)
    }

    /// The encoder backend failed.
    #[must_use]
    pub fn encode(message: impl Into<String>) -> Self {
        Self::new("encode", message)
    }

    /// Imported media could not be opened or decoded.
    #[must_use]
    pub fn media(message: impl Into<String>) -> Self {
        Self::new("media", message)
    }

    /// A frame compositor failed; the structured fields say where and why.
    #[must_use]
    pub fn compositor(message: impl Into<String>) -> Self {
        Self::new("compositor", message)
    }

    /// A capability is not implemented on this platform.
    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new("unsupported_platform", message)
    }

    /// The host asked for the running task to stop; no output is published.
    #[must_use]
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new("cancelled", message)
    }

    /// An edit was based on a revision the value has already left.
    ///
    /// The edit is refused as a whole so a stale caller cannot overwrite work
    /// it never saw; the message names both revisions.
    #[must_use]
    pub fn stale(message: impl Into<String>) -> Self {
        Self::new("stale_revision", message)
    }

    /// The stable code for hosts.
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// Attaches one structured fact about this failure.
    ///
    /// Repeated keys are kept rather than overwritten: a failure can carry two
    /// values for the same key and dropping one would hide it.
    #[must_use]
    pub fn with_context(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.context.push((key, value.into()));
        self
    }

    /// Structured facts about this failure, in insertion order.
    #[must_use]
    pub fn context(&self) -> &[( &'static str, String)] {
        &self.context
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Self::io(value.to_string())
    }
}
