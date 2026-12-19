//! The `supported` ledger of `input-contracts.json` is executable: every
//! claimed construct is imported and rendered from its stated sample, so the
//! contract file cannot promise more than the profile delivers.

use data_text_json::ast::JsonValueNode;
use document_compose::Severity;
use document_input_markdown::{import_source, render_svg};
use document_layout::Diagrams;

const CONTRACTS: &str = include_str!("../../../input-contracts.json");

fn supported_samples() -> Vec<(String, String)> {
    let contracts = data_text_json::parse(CONTRACTS).expect("the contract file must parse");
    let family = contracts
        .get("families")
        .and_then(JsonValueNode::as_array)
        .expect("families must be an array")
        .elements
        .iter()
        .find(|family| family.get("language").and_then(JsonValueNode::as_str) == Some("markdown"))
        .expect("the markdown family must exist");
    family
        .get("supported")
        .and_then(JsonValueNode::as_array)
        .expect("supported must be an array")
        .elements
        .iter()
        .map(|entry| {
            let construct =
                entry.get("construct").and_then(JsonValueNode::as_str).expect("construct must be a string").to_string();
            let sample = entry
                .get("sample")
                .and_then(JsonValueNode::as_str)
                .unwrap_or_else(|| panic!("supported entry without a sample: {construct}"));
            (construct, sample.to_string())
        })
        .collect()
}

#[test]
fn every_supported_construct_is_importable_and_renderable() {
    let samples = supported_samples();
    assert!(!samples.is_empty(), "the ledger must claim at least one construct");
    for (construct, sample) in samples {
        let label = format!("virtual://contract-{}.md", construct.replace(' ', "-"));
        let imported = import_source(&label, &sample).unwrap_or_else(|error| panic!("{construct}: {error}"));
        assert!(
            imported.diagnostics.iter().all(|diagnostic| diagnostic.severity != Severity::Error),
            "{construct} is claimed supported but reports an error: {:#?}",
            imported.diagnostics
        );
        render_svg(&label, &sample, &Diagrams::new()).unwrap_or_else(|error| panic!("{construct}: {error}"));
    }
}
