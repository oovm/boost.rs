//! `panduck.report/v0` 的结构断言。

use std::fs;

use data_text_json::ast::JsonValueNode;
use document_convert::{ConvertOutput, ConvertProjectOutput, PublishedMarkdownProject, SCHEMA_REPORT};

/// 解析报告 JSON。
pub fn parse_report_json(report_json: &str) -> JsonValueNode {
    data_text_json::parse(report_json).expect("parse panduck.report.json")
}

fn field<'a>(value: &'a JsonValueNode, key: &str) -> Option<&'a JsonValueNode> {
    value.get(key)
}

fn field_str<'a>(value: &'a JsonValueNode, key: &str) -> Option<&'a str> {
    value.get(key).and_then(JsonValueNode::as_str)
}

fn field_array<'a>(value: &'a JsonValueNode, key: &str, context: &str) -> &'a [JsonValueNode] {
    value.get(key).and_then(JsonValueNode::as_array).map(|array| array.elements.as_slice()).unwrap_or_else(|| panic!("{context}"))
}

fn coverage_losses(report: &JsonValueNode) -> &[JsonValueNode] {
    let coverage = report.get("coverage").expect("coverage object");
    coverage.get("loss").and_then(JsonValueNode::as_array).expect("coverage.loss array").elements.as_slice()
}

/// 断言单文件 `convert` 报告与 IR 损失、写出器元数据一致。
pub fn assert_convert_report(output: &ConvertOutput, writer: &str) {
    let report = parse_report_json(&output.report_json);
    assert_eq!(field_str(&report, "schema_version"), Some(SCHEMA_REPORT));
    assert_eq!(field_str(&report, "operation"), Some("convert"));

    let losses = field_array(&report, "losses", "losses array");
    let coverage = coverage_losses(&report);
    assert_eq!(output.loss_count, losses.len());
    assert_losses_mirror_coverage(losses, coverage);

    // status 是能力就绪与 IR 覆盖完整性的与；当前所有路由在导入/导出侧都报 Partial，
    // 因此实际会出现 partial_capability 后缀，关键不变量是它不是失败状态。
    let status = field_str(&report, "status").expect("status string");
    assert!(matches!(status, "success" | "success_with_loss"), "unexpected report status {status}");

    assert!(report.get("coverage").and_then(JsonValueNode::as_object).is_some());
    assert!(report.get("diagnostics").and_then(JsonValueNode::as_object).is_some());

    assert_eq!(report.get("pipeline").and_then(|pipeline| field_str(pipeline, "writer")), Some(writer));

    let outputs = field_array(&report, "outputs", "outputs array");
    assert!(
        outputs
            .iter()
            .any(|entry| field_str(entry, "format") == Some(writer) && entry.get("published").and_then(JsonValueNode::as_bool) == Some(true)),
        "expected published output for format {writer}, got {outputs:?}"
    );
}

/// 断言 `panduck.report/v0` 与 IR 损失、落盘报告和工程输出字段一致。
pub fn assert_convert_project_report(output: &ConvertProjectOutput, published: &PublishedMarkdownProject) {
    let report = parse_report_json(&output.report_json);
    let disk = fs::read_to_string(&published.report_path).expect("read panduck.report.json");
    let disk_report = parse_report_json(&disk);
    assert_eq!(report, disk_report, "in-memory and on-disk report must match");
    assert_eq!(field_str(&report, "schema_version"), Some(SCHEMA_REPORT));
    assert_eq!(field_str(&report, "operation"), Some("convert_project"));

    let losses = field_array(&report, "losses", "losses array");
    let coverage = coverage_losses(&report);
    assert_eq!(output.loss_count, losses.len());
    assert_losses_mirror_coverage(losses, coverage);

    let unresolved = field_array(&report, "unresolved_assets", "unresolved_assets array");
    assert_eq!(output.unresolved_assets.len(), unresolved.len(), "report unresolved_assets must mirror project export");
    for source in &output.unresolved_assets {
        assert!(unresolved.iter().any(|value| value.as_str() == Some(source.as_str())), "missing unresolved asset {source} in report");
    }

    let status = field_str(&report, "status").expect("status string");
    assert!(matches!(status, "success" | "success_with_loss"), "unexpected report status {status}");

    let outputs = field_array(&report, "outputs", "outputs array");
    assert!(outputs.iter().any(|entry| field_str(entry, "path") == Some("index.md")));
    assert!(outputs.iter().any(|entry| field_str(entry, "path") == Some("panduck.report.json")));

    let published_asset_count = outputs
        .iter()
        .find(|entry| field_str(entry, "path") == Some("assets/"))
        .and_then(|entry| field(entry, "published_asset_count"))
        .and_then(JsonValueNode::as_u64)
        .expect("assets output summary");
    assert_eq!(published_asset_count as usize, output.published_assets.len());
    assert_eq!(published.asset_paths.len(), output.published_assets.len());
    assert_eq!(published.chapter_paths.len(), output.published_chapters.len());
}

/// 断言报告至少列出每个预期损失码。
pub fn assert_report_contains_loss_codes(report_json: &str, codes: &[&str]) {
    let report = parse_report_json(report_json);
    let loss_codes = field_array(&report, "losses", "losses array").iter().filter_map(|loss| field_str(loss, "code")).collect::<Vec<_>>();
    for code in codes {
        assert!(loss_codes.iter().any(|entry| *entry == *code), "expected loss code {code}, got {loss_codes:?}");
    }
}

/// 报告损失逐条镜像 coverage 标记并附带授权 span。
pub fn assert_losses_mirror_coverage(losses: &[JsonValueNode], coverage_losses: &[JsonValueNode]) {
    assert_eq!(losses.len(), coverage_losses.len(), "report losses must mirror graph.coverage.loss");
    for (loss, coverage) in losses.iter().zip(coverage_losses) {
        for key in ["code", "message", "status"] {
            assert_eq!(loss.get(key), coverage.get(key), "report loss `{key}` must mirror graph.coverage.loss");
        }
        let span = loss.get("span").expect("report losses carry the span key");
        if !matches!(span, JsonValueNode::Null(_)) {
            let start = span.get("start").and_then(JsonValueNode::as_u64);
            let end = span.get("end").and_then(JsonValueNode::as_u64);
            assert!(start.is_some(), "span.start must be a number: {loss}");
            assert!(end.is_some(), "span.end must be a number: {loss}");
            assert!(start < end, "span must be a non-empty range: {loss}");
        }
    }
}
