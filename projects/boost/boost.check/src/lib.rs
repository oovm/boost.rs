#![deny(missing_docs)]
//! Shared check vocabulary for the Open* toolchain.
//!
//! A check pass produces [`Issue`] records. [`CheckReport`] collects them and
//! [`CheckReport::sorted`] returns a deterministic order, so a report file does
//! not churn when an internal hash map changes iteration order.
//!
//! [`CapabilityMatrix`] is the other half of the contract: a build states which
//! export targets, analyses, or operations it implements. Callers consult the
//! matrix before offering a feature instead of failing halfway through.

use std::{collections::BTreeMap, collections::BTreeSet, fmt};

use data_text_json::ast::{JsonArray, JsonField, JsonObject, JsonString, JsonValueNode};

fn string_node(value: &str) -> JsonValueNode {
    JsonValueNode::String(JsonString { value: value.to_owned(), span: (0..0).into() })
}

fn array_node(elements: Vec<JsonValueNode>) -> JsonValueNode {
    JsonValueNode::Array(JsonArray { elements, span: (0..0).into() })
}

fn object_node(fields: Vec<(&str, JsonValueNode)>) -> JsonValueNode {
    JsonValueNode::Object(JsonObject {
        fields: fields
            .into_iter()
            .map(|(name, value)| JsonField {
                name: JsonString { value: name.to_owned(), span: (0..0).into() },
                value,
                span: (0..0).into(),
            })
            .collect(),
        span: (0..0).into(),
    })
}

fn object_error_message(context: &str) -> String {
    format!("{context} must be a JSON object")
}

/// How much a finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Informational observation.
    Info,
    /// Something suspicious that does not block the result.
    Warning,
    /// Something that makes the result invalid.
    Error,
}

impl Severity {
    /// Stable lowercase keyword used in reports and JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// Whether this severity blocks acceptance.
    pub fn is_error(self) -> bool {
        self == Self::Error
    }

    /// Parse the stable lowercase keyword used in reports and JSON.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "info" => Some(Self::Info),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One finding with a stable machine code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// Stable diagnostic code, such as `drc/annular-ring`.
    pub code: String,
    /// How much the finding matters.
    pub severity: Severity,
    /// Human-readable message.
    pub message: String,
    /// Structured context, sorted by key on serialization.
    pub details: BTreeMap<String, String>,
}

impl Issue {
    /// Create an issue without details.
    pub fn new(code: impl Into<String>, severity: Severity, message: impl Into<String>) -> Self {
        Self { code: code.into(), severity, message: message.into(), details: BTreeMap::new() }
    }

    /// Create an informational issue.
    pub fn info(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, Severity::Info, message)
    }

    /// Create a warning.
    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, Severity::Warning, message)
    }

    /// Create a blocking error.
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, Severity::Error, message)
    }

    /// Attach one structured detail.
    pub fn with_detail(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.details.insert(key.into(), value.into());
        self
    }

    /// Encode this finding as a JSON value.
    pub fn to_json_value(&self) -> JsonValueNode {
        let mut fields = vec![
            ("code", string_node(&self.code)),
            ("severity", string_node(self.severity.as_str())),
            ("message", string_node(&self.message)),
        ];
        if !self.details.is_empty() {
            fields.push(("details", object_node(self.details.iter().map(|(key, value)| (key.as_str(), string_node(value))).collect())));
        }
        object_node(fields)
    }

    /// Decode one finding from a JSON value.
    pub fn from_json_value(value: &JsonValueNode) -> Result<Self, String> {
        let object = value.as_object().ok_or_else(|| object_error_message("issue"))?;
        let field = |name: &str| object.get(name).ok_or_else(|| format!("issue is missing `{name}`"));
        let code = field("code")?.as_str().ok_or_else(|| "issue.code must be a string".to_owned())?.to_owned();
        let severity_text = field("severity")?.as_str().ok_or_else(|| "issue.severity must be a string".to_owned())?;
        let severity = Severity::parse(severity_text).ok_or_else(|| format!("unknown severity `{severity_text}`"))?;
        let message = field("message")?.as_str().ok_or_else(|| "issue.message must be a string".to_owned())?.to_owned();
        let mut details = BTreeMap::new();
        if let Some(details_value) = object.get("details") {
            if !matches!(details_value, JsonValueNode::Null(_)) {
                let details_object = details_value.as_object().ok_or_else(|| "issue.details must be an object".to_owned())?;
                for detail in &details_object.fields {
                    let text = detail.value.as_str().ok_or_else(|| "issue.details values must be strings".to_owned())?;
                    details.insert(detail.name.value.clone(), text.to_owned());
                }
            }
        }
        Ok(Self { code, severity, message, details })
    }
}

/// A deterministic report of issues plus counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckReport {
    /// Findings in insertion order. Use [`Self::sorted`] for report output.
    pub issues: Vec<Issue>,
}

impl CheckReport {
    /// Create an empty report.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of findings.
    pub fn len(&self) -> usize {
        self.issues.len()
    }

    /// Whether no finding was recorded.
    pub fn is_empty(&self) -> bool {
        self.issues.is_empty()
    }

    /// Append one finding.
    pub fn push(&mut self, issue: Issue) {
        self.issues.push(issue);
    }

    /// Append every finding of another report.
    pub fn extend(&mut self, other: CheckReport) {
        self.issues.extend(other.issues);
    }

    /// Findings with exactly this severity.
    pub fn count(&self, severity: Severity) -> usize {
        self.issues.iter().filter(|issue| issue.severity == severity).count()
    }

    /// Whether any finding is an error.
    pub fn has_errors(&self) -> bool {
        self.issues.iter().any(|issue| issue.severity.is_error())
    }

    /// Whether the report carries no error, which is the acceptance test.
    pub fn is_ok(&self) -> bool {
        !self.has_errors()
    }

    /// Findings ordered errors first, then by code and message.
    ///
    /// The order does not depend on insertion order, so two passes that find
    /// the same issues produce the same report text.
    pub fn sorted(&self) -> Vec<&Issue> {
        let mut issues: Vec<&Issue> = self.issues.iter().collect();
        issues.sort_by(|left, right| {
            right.severity.cmp(&left.severity).then_with(|| left.code.cmp(&right.code)).then_with(|| left.message.cmp(&right.message))
        });
        issues
    }

    /// Sort the stored findings in place, using the order of [`Self::sorted`].
    pub fn normalize(&mut self) {
        self.issues.sort_by(|left, right| {
            right.severity.cmp(&left.severity).then_with(|| left.code.cmp(&right.code)).then_with(|| left.message.cmp(&right.message))
        });
    }

    /// Encode the report as a JSON value.
    pub fn to_json_value(&self) -> JsonValueNode {
        object_node(vec![("issues", array_node(self.issues.iter().map(Issue::to_json_value).collect()))])
    }

    /// Decode a report from a JSON value.
    pub fn from_json_value(value: &JsonValueNode) -> Result<Self, String> {
        let object = value.as_object().ok_or_else(|| object_error_message("check report"))?;
        let issues = object
            .get("issues")
            .ok_or_else(|| "check report is missing `issues`".to_owned())?
            .as_array()
            .ok_or_else(|| "check report.issues must be an array".to_owned())?;
        let issues = issues.elements.iter().map(Issue::from_json_value).collect::<Result<Vec<_>, _>>()?;
        Ok(Self { issues })
    }

    /// Encode the report as compact JSON text.
    pub fn to_json_string(&self) -> String {
        self.to_json_value().to_string()
    }

    /// Decode a report from JSON text.
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let value = data_text_json::parse(text)?;
        Self::from_json_value(&value)
    }
}

/// How completely a capability is implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// Fully implemented and covered by tests.
    Supported,
    /// Implemented with a documented limitation.
    Partial,
    /// Declared but not implemented yet.
    Planned,
    /// Deliberately not offered.
    Unsupported,
}

impl Support {
    /// Stable lowercase keyword used in capability tables.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Partial => "partial",
            Self::Planned => "planned",
            Self::Unsupported => "unsupported",
        }
    }

    /// Whether a caller may invoke the capability.
    pub fn is_available(self) -> bool {
        matches!(self, Self::Supported | Self::Partial)
    }

    /// Parse the stable lowercase keyword used in capability tables.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "supported" => Some(Self::Supported),
            "partial" => Some(Self::Partial),
            "planned" => Some(Self::Planned),
            "unsupported" => Some(Self::Unsupported),
            _ => None,
        }
    }
}

impl fmt::Display for Support {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One row of a capability matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    /// Stable capability identity, such as `export.png`.
    pub id: String,
    /// Family the capability belongs to, such as `export`.
    pub family: String,
    /// Implementation level.
    pub support: Support,
    /// Optional limitation note.
    pub note: Option<String>,
}

impl Capability {
    /// Create a capability row without a note.
    pub fn new(id: impl Into<String>, family: impl Into<String>, support: Support) -> Self {
        Self { id: id.into(), family: family.into(), support, note: None }
    }

    /// Attach a limitation note.
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// Encode this capability row as a JSON value.
    pub fn to_json_value(&self) -> JsonValueNode {
        let mut fields = vec![
            ("id", string_node(&self.id)),
            ("family", string_node(&self.family)),
            ("support", string_node(self.support.as_str())),
        ];
        if let Some(note) = &self.note {
            fields.push(("note", string_node(note)));
        }
        object_node(fields)
    }

    /// Decode one capability row from a JSON value.
    pub fn from_json_value(value: &JsonValueNode) -> Result<Self, String> {
        let object = value.as_object().ok_or_else(|| object_error_message("capability"))?;
        let field = |name: &str| object.get(name).ok_or_else(|| format!("capability is missing `{name}`"));
        let id = field("id")?.as_str().ok_or_else(|| "capability.id must be a string".to_owned())?.to_owned();
        let family = field("family")?.as_str().ok_or_else(|| "capability.family must be a string".to_owned())?.to_owned();
        let support_text = field("support")?.as_str().ok_or_else(|| "capability.support must be a string".to_owned())?;
        let support = Support::parse(support_text).ok_or_else(|| format!("unknown support `{support_text}`"))?;
        let note = match object.get("note") {
            None | Some(JsonValueNode::Null(_)) => None,
            Some(value) => Some(value.as_str().ok_or_else(|| "capability.note must be a string".to_owned())?.to_owned()),
        };
        Ok(Self { id, family, support, note })
    }
}

/// The set of capabilities one build advertises.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilityMatrix {
    /// Rows in declaration order. Use [`Self::sorted`] for output.
    pub entries: Vec<Capability>,
}

impl CapabilityMatrix {
    /// Create an empty matrix.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one capability row.
    pub fn insert(&mut self, capability: Capability) {
        self.entries.push(capability);
    }

    /// Find a row by identity.
    pub fn get(&self, id: &str) -> Option<&Capability> {
        self.entries.iter().find(|capability| capability.id == id)
    }

    /// Whether the capability is available.
    ///
    /// An unknown capability is unavailable, so a caller cannot silently use
    /// something this build never declared.
    pub fn supports(&self, id: &str) -> bool {
        self.get(id).is_some_and(|capability| capability.support.is_available())
    }

    /// Distinct families present, in ascending order.
    pub fn families(&self) -> BTreeSet<&str> {
        self.entries.iter().map(|capability| capability.family.as_str()).collect()
    }

    /// Rows ordered by family and then identity.
    pub fn sorted(&self) -> Vec<&Capability> {
        let mut entries: Vec<&Capability> = self.entries.iter().collect();
        entries.sort_by(|left, right| left.family.cmp(&right.family).then_with(|| left.id.cmp(&right.id)));
        entries
    }

    /// Encode the matrix as a JSON value.
    pub fn to_json_value(&self) -> JsonValueNode {
        object_node(vec![("entries", array_node(self.entries.iter().map(Capability::to_json_value).collect()))])
    }

    /// Decode a matrix from a JSON value.
    pub fn from_json_value(value: &JsonValueNode) -> Result<Self, String> {
        let object = value.as_object().ok_or_else(|| object_error_message("capability matrix"))?;
        let entries = object
            .get("entries")
            .ok_or_else(|| "capability matrix is missing `entries`".to_owned())?
            .as_array()
            .ok_or_else(|| "capability matrix.entries must be an array".to_owned())?;
        let entries = entries.elements.iter().map(Capability::from_json_value).collect::<Result<Vec<_>, _>>()?;
        Ok(Self { entries })
    }

    /// Encode the matrix as compact JSON text.
    pub fn to_json_string(&self) -> String {
        self.to_json_value().to_string()
    }

    /// Decode a matrix from JSON text.
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let value = data_text_json::parse(text)?;
        Self::from_json_value(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_orders_info_before_error() {
        assert!(Severity::Info < Severity::Warning);
        assert!(Severity::Warning < Severity::Error);
        assert_eq!(Severity::Error.to_string(), "error");
    }

    #[test]
    fn report_sorts_errors_first_then_code() {
        let mut report = CheckReport::new();
        report.push(Issue::warning("drc/width", "narrow"));
        report.push(Issue::error("route/unrouted", "no path"));
        report.push(Issue::error("drc/ring", "thin ring"));
        let codes: Vec<&str> = report.sorted().iter().map(|issue| issue.code.as_str()).collect();
        assert_eq!(codes, ["drc/ring", "route/unrouted", "drc/width"]);
        assert!(report.has_errors());
        assert!(!report.is_ok());
    }

    #[test]
    fn report_details_serialize_in_key_order() {
        let issue = Issue::error("drc/ring", "thin").with_detail("net", "GND").with_detail("layer", "F.Cu");
        let json = issue.to_json_value().to_string();
        let layer = json.find("layer").expect("layer key");
        let net = json.find("net").expect("net key");
        assert!(layer < net);
    }

    #[test]
    fn matrix_reports_availability() {
        let mut matrix = CapabilityMatrix::new();
        matrix.insert(Capability::new("export.svg", "export", Support::Supported));
        matrix.insert(Capability::new("export.png", "export", Support::Planned));
        assert!(matrix.supports("export.svg"));
        assert!(!matrix.supports("export.png"));
        assert!(!matrix.supports("export.unknown"));
        let ids: Vec<&str> = matrix.sorted().iter().map(|capability| capability.id.as_str()).collect();
        assert_eq!(ids, ["export.png", "export.svg"]);
    }

    #[test]
    fn report_round_trips_through_json() {
        let mut report = CheckReport::new();
        report.push(Issue::warning("check/generic", "look").with_detail("count", "2"));
        let json = report.to_json_string();
        let restored = CheckReport::from_json_str(&json).expect("deserialize");
        assert_eq!(restored, report);
    }
}
