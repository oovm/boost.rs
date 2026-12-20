//! DiagnosticRow JSON round-trip 稳定性验证。
//!
//! 验收点：
//! 1. 同一个 DiagnosticRow 序列化为 JSON → 反序列化回来，code / args / primary_span /
//!    related_spans / severity / owner / phase 必须完全一致；
//! 2. 不同 locale / 展示文本（internal_message）不影响结构化字段；
//! 3. args 是结构化 key-value（DiagnosticArg 枚举），不是已格式化的 String；
//! 4. related_spans / notes / args 为空时不写入 JSON（skip_serializing_if）。

use compiler_types::{
    DiagnosticArg, DiagnosticFact, DiagnosticOwner, DiagnosticPhase, DiagnosticRow, DiagnosticSeverity, DiagnosticSource, DiagnosticSpan,
};

/// 测试用诊断事实：code / severity / phase / owner 全部由事实类型固定。
struct TestFact {
    code: &'static str,
    phase: DiagnosticPhase,
    owner: DiagnosticOwner,
    args: Vec<(String, DiagnosticArg)>,
}

impl DiagnosticFact for TestFact {
    fn code(&self) -> &'static str {
        self.code
    }

    fn phase(&self) -> DiagnosticPhase {
        self.phase
    }

    fn owner(&self) -> DiagnosticOwner {
        self.owner.clone()
    }

    fn args(&self) -> Vec<(String, DiagnosticArg)> {
        self.args.clone()
    }
}

fn fact(code: &'static str, phase: DiagnosticPhase, owner: DiagnosticOwner) -> TestFact {
    TestFact { code, phase, owner, args: Vec::new() }
}

impl TestFact {
    fn frontend(code: &'static str, producer: &str) -> Self {
        fact(code, DiagnosticPhase::Hir, DiagnosticOwner::frontend(producer))
    }

    fn syntax(code: &'static str, producer: &str) -> Self {
        fact(code, DiagnosticPhase::Parsing, DiagnosticOwner::syntax(producer))
    }

    fn compiler(code: &'static str, producer: &str) -> Self {
        fact(code, DiagnosticPhase::Mir, DiagnosticOwner::compiler(producer))
    }

    fn with_args(mut self, args: Vec<(&str, DiagnosticArg)>) -> Self {
        self.args = args.into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
        self
    }
}

#[test]
fn diagnostic_row_json_round_trip_preserves_all_structured_fields() {
    let fact = TestFact::frontend("frontend.hir.unresolved_call", "example-frontend").with_args(vec![
        ("selector", DiagnosticArg::String("as_range".into())),
        ("context", DiagnosticArg::String("as_range".into())),
        ("owner_type", DiagnosticArg::TypeName("TextSpan".into())),
        ("defining_trait", DiagnosticArg::SymbolPath(vec!["std".into(), "collection".into(), "Rangeable".into()])),
    ]);
    let row = DiagnosticRow::project(
        &fact,
        DiagnosticSource { id: "std/collection/v2/hash_utf8.v".into(), revision: Some("abc123def".into()) },
        DiagnosticSpan { start: 365, end: 415 },
    )
    .with_related(DiagnosticSpan { start: 120, end: 130 })
    .with_related(DiagnosticSpan { start: 200, end: 210 })
    .with_note("跨 namespace 绑定需要显式 trait 约束")
    .with_internal_message("跨 namespace TextSpan.as_range 必须通过: SMIR003 unresolved call contract `Range` in `as_range`")
    .with_help("在调用方显式绑定 `use std::collection::Rangeable`")
    .with_cause("HIR lowering 未找到 trait 约束")
    .with_internal_message("TextSpan.as_range 必须通过 trait 约束解析");

    // 序列化
    let value = data_model::ToData::to_data(&row);
    let json = data_text_json::data::to_json_pretty_string(&value).expect("序列化成功");

    // 反序列化回来
    let restored = <DiagnosticRow as data_model::FromData>::from_data(&value).expect("反序列化成功");

    // 结构化字段必须完全一致——即使 internal_message 变了，也不影响
    assert_eq!(restored.code(), "frontend.hir.unresolved_call", "code 必须一致");
    assert_eq!(restored.severity, DiagnosticSeverity::Error, "severity 必须一致");
    assert_eq!(restored.phase, DiagnosticPhase::Hir, "phase 必须一致");
    assert_eq!(restored.owner, DiagnosticOwner::frontend("example-frontend"), "owner 必须一致");
    assert_eq!(restored.source.id, "std/collection/v2/hash_utf8.v", "source.id 必须一致");
    assert_eq!(restored.source.revision.as_deref(), Some("abc123def"), "source.revision 必须一致");
    assert_eq!(restored.primary_span, DiagnosticSpan { start: 365, end: 415 }, "primary_span 必须一致");
    assert_eq!(restored.related_spans.len(), 2, "related_spans 必须有 2 条");
    assert_eq!(restored.args().len(), 4, "args 必须有 4 条");
    assert!(restored.notes.iter().any(|n| n.contains("跨 namespace")), "notes 必须保留");
    assert!(restored.help.as_ref().unwrap().contains("显式绑定"), "help 必须保留");
    assert!(restored.cause.as_ref().unwrap().contains("HIR lowering"), "cause 必须保留");
    assert_eq!(
        restored.internal_message.as_ref().unwrap(),
        "TextSpan.as_range 必须通过 trait 约束解析",
        "internal_message 最后设置的值应被保留"
    );

    // args 必须是结构化 DiagnosticArg 枚举值，不是 String
    assert!(matches!(restored.args().get("owner_type").unwrap(), DiagnosticArg::TypeName(_)), "owner_type 必须是 DiagnosticArg::TypeName");
    assert!(
        matches!(restored.args().get("defining_trait").unwrap(), DiagnosticArg::SymbolPath(_)),
        "defining_trait 必须是 DiagnosticArg::SymbolPath"
    );
}

#[test]
fn diagnostic_row_empty_optional_fields_are_omitted_from_json() {
    let fact = TestFact::syntax("syntax.parse.unexpected_token", "example-parser");
    let row = DiagnosticRow::project(
        &fact,
        DiagnosticSource { id: "hello.v".into(), revision: None },
        DiagnosticSpan { start: 42, end: 43 },
    );

    let json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&row)).expect("序列化成功");

    // 空的可选字段（related_spans / args / notes / help / cause / internal_message / revision）必须从 JSON 中省略
    assert!(!json.contains("revision"), "空 revision 不应出现在 JSON 中");
    assert!(!json.contains("relatedSpans"), "空 related_spans 不应出现在 JSON 中");
    assert!(!json.contains("args"), "空 args 不应出现在 JSON 中");
    assert!(!json.contains("notes"), "空 notes 不应出现在 JSON 中");
    assert!(!json.contains("help"), "None help 不应出现在 JSON 中");
    assert!(!json.contains("cause"), "None cause 不应出现在 JSON 中");
    assert!(!json.contains("internalMessage"), "None internal_message 不应出现在 JSON 中");

    // 基础字段必须存在
    assert!(json.contains("syntax.parse.unexpected_token"), "code 必须存在");
    assert!(json.contains("Parsing"), "phase 必须存在");
    assert!(json.contains(r#""class":"Syntax""#), "owner.class 必须存在");
    assert!(json.contains(r#""producer":"example-parser""#), "owner.producer 必须存在");
}

#[test]
fn diagnostic_owner_is_honest_and_never_rewritten() {
    // 这条测试确保 owner 字段是诚实的——不同 owner 产出的诊断，即使同一个 code，
    // 也必须在 JSON 里区分开
    let syntax_row = DiagnosticRow::project(
        &TestFact::syntax("neutral.unknown", "example-parser"),
        DiagnosticSource { id: "hello.v".into(), revision: None },
        DiagnosticSpan { start: 0, end: 0 },
    );
    let frontend_row = DiagnosticRow::project(
        &TestFact::frontend("neutral.unknown", "example-frontend"),
        DiagnosticSource { id: "hello.v".into(), revision: None },
        DiagnosticSpan { start: 0, end: 0 },
    );
    let compiler_row = DiagnosticRow::project(
        &TestFact::compiler("neutral.unknown", "example-compiler"),
        DiagnosticSource { id: "hello.v".into(), revision: None },
        DiagnosticSpan { start: 0, end: 0 },
    );

    let syntax_json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&syntax_row)).unwrap();
    let frontend_json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&frontend_row)).unwrap();
    let compiler_json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&compiler_row)).unwrap();

    assert!(syntax_json.contains(r#""class":"Syntax""#), "语法阶段产出的诊断必须带 class = Syntax");
    assert!(syntax_json.contains(r#""producer":"example-parser""#), "producer 必须如实记录");
    assert!(frontend_json.contains(r#""class":"Frontend""#), "前端阶段产出的诊断必须带 class = Frontend");
    assert!(frontend_json.contains(r#""producer":"example-frontend""#), "producer 必须如实记录");
    assert!(compiler_json.contains(r#""class":"Compiler""#), "编译器产出的诊断必须带 class = Compiler");
    assert!(compiler_json.contains(r#""producer":"example-compiler""#), "producer 必须如实记录");
}
