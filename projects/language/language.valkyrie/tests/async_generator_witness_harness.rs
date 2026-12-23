//! 聚焦 seed async / generator 的 **witness 协议决议** 回归 harness（item-06 落地前置）。
//!
//! 06 要改的是 `control_flow_payload::witness_bindings_for_effect_with_diagnostics`
//! 及其下游对 `Iterator` / `Future` 协议的解析：当前按 **trait 名字符串** + 方法名字符串
//! 查表（`resolve_trait_declaration(name)` / `find_trait_impl(name)` / `method.name == "poll"`）。
//! 06 的整改目标是改成按 **声明身份（ItemId）结构决议**（`satisfy_named_trait` 判别子）。
//!
//! 本 harness 不跑完整 emit（那会受 #20 种子 parser 阻塞链干扰），而是直接手搓最小
//! `HirModule`，命中 06 真正改动的那条函数，锁定「决议结果的结构事实」（槽位、声明身份、
//! 方法序）。这是可稳定运行的门禁：
//!   - 06 改动后，正例（Future/Await、Iterator/DelegateYield）必须仍解析出同样的 binding 形状；
//!   - 记录当前「同名多 trait → 名字歧义解析失败」的行为，作为 06 必须改变的红线对照。

use compiler_types::ItemId;
use compiler_types::compiler_input::MemberSelector;
use language_valkyrie::compiler::emitter::frontend_contract::control_flow_payload::{
    ProtocolDiagnostic, witness_bindings_for_effect_with_diagnostics,
};
use language_valkyrie::compiler::hir::{
    HirBlock, HirDocumentation, HirFunction, HirImpl, HirModule, HirTrait, HirVisibility, ValkyrieType,
};
use language_valkyrie::compiler::mir::ssa::MirEffectKind;
use language_valkyrie::compiler::types::{Identifier, NamePath, SourceID, SourceSpan};
use language_valkyrie::compiler::types::hir::HIR_WIRE_VERSION;

fn id(index: u32) -> ItemId {
    ItemId::from_index(index).expect("测试 ItemId 必须可构造")
}

fn span() -> SourceSpan {
    SourceSpan::new(SourceID::default(), 0, 0)
}

fn i32_type() -> ValkyrieType {
    ValkyrieType::Integer32 { signed: true }
}

fn named(name: &str) -> ValkyrieType {
    ValkyrieType::Named(Identifier::new(name))
}

/// 一个协议方法：带声明身份，方法体空（witness 决议只看名字 / 声明身份 / 槽位序，不看体）。
fn method(name: &str, declaration: ItemId, return_type: ValkyrieType) -> HirFunction {
    HirFunction {
        synthetic_slot: None,
        declaration: Some(declaration),
        instance: None,
        name: Identifier::new(name),
        member_selector: MemberSelector::named(name),
        where_constraints: Vec::new(),
        declaring_namespace: NamePath::default(),
        doc: HirDocumentation::default(),
        annotations: Vec::new(),
        generics: Vec::new(),
        params: Vec::new(),
        return_type,
        body: HirBlock { statements: Vec::new(), expr: None, span: span() },
        span: span(),
        visibility: HirVisibility::default(),
        is_abstract: false,
        is_final: false,
        is_virtual: false,
        is_override: false,
    }
}

fn trait_def(name: &str, declaration: ItemId, methods: Vec<HirFunction>) -> HirTrait {
    HirTrait {
        declaration: Some(declaration),
        declaring_namespace: NamePath::default(),
        name: Identifier::new(name),
        doc: HirDocumentation::default(),
        generics: Vec::new(),
        methods,
        associated_types: Vec::new(),
        associated_constants: Vec::new(),
        super_traits: Vec::new(),
        default_methods: Vec::new(),
        visibility: HirVisibility::default(),
    }
}

fn impl_of(trait_declaration: ItemId, target: ValkyrieType, methods: Vec<HirFunction>) -> HirImpl {
    HirImpl {
        trait_declaration: Some(trait_declaration),
        declaring_namespace: NamePath::default(),
        trait_arguments: Vec::new(),
        generics: Vec::new(),
        where_constraints: Vec::new(),
        target,
        trait_path: None,
        methods,
        associated_type_impls: Vec::new(),
        associated_const_impls: Vec::new(),
    }
}

fn module(traits: Vec<HirTrait>, impls: Vec<HirImpl>) -> HirModule {
    HirModule {
        name: NamePath::new(vec![Identifier::new("harness")]),
        wire_version: HIR_WIRE_VERSION,
        dependency_key: "harness".into(),
        source_path: "harness.v".into(),
        primary_namespace: false,
        doc: HirDocumentation::default(),
        files: Vec::new(),
        primary_imports: Vec::new(),
        warnings: Vec::new(),
        submodules: Vec::new(),
        functions: Vec::new(),
        structs: Vec::new(),
        enums: Vec::new(),
        imported_semantic_exports: Vec::new(),
        flags: Vec::new(),
        traits,
        impls,
        type_functions: Vec::new(),
        type_families: Vec::new(),
        widgets: Vec::new(),
        singletons: Vec::new(),
        statements: Vec::new(),
        type_aliases: Vec::new(),
        instantiated_callables: Vec::new(),
        diagnostic_sources: std::collections::BTreeMap::new(),
        call_resolution_failures: Vec::new(),
    }
}

/// 正例 · async：模块含 `Future { poll, output }` trait 与其 impl，payload 为 `Future<i32>`，
/// effect = Await。必须解析出 poll / output 两个 witness 绑定，携带正确的声明身份与槽位序，
/// 且无 `WitnessMethodUnresolved` 诊断。06 改为结构决议后，此形状必须原样保持。
#[test]
fn await_future_protocol_resolves_poll_and_output() {
    let future_trait = id(101);
    let poll_decl = id(201);
    let output_decl = id(202);
    let m = module(
        vec![trait_def("Future", future_trait, vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())])],
        vec![impl_of(future_trait, named("Resp"), vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())])],
    );
    let payload = ValkyrieType::Apply(Box::new(named("Future")), vec![i32_type()]);
    let (bindings, diagnostics) = witness_bindings_for_effect_with_diagnostics(&m, MirEffectKind::Await, Some(&payload));
    assert!(diagnostics.is_empty(), "已实现的 Future 协议不应产生诊断: {diagnostics:?}");

    let by_name = |want: &str| bindings.iter().find(|b| b.method_name == want).cloned();
    let poll = by_name("poll").expect("应解析出 poll witness 绑定");
    let output = by_name("output").expect("应解析出 output witness 绑定");
    assert_eq!(poll.trait_name, "Future");
    assert_eq!(poll.trait_declaration, Some(future_trait), "witness 必须携带 trait 声明身份");
    assert_eq!(poll.method_declaration, Some(poll_decl), "poll 方法声明身份必须透传");
    assert_eq!(poll.method_index, 0, "poll 槽位序必须为 0");
    assert_eq!(output.method_index, 1, "output 槽位序必须为 1");
    assert_eq!(output.method_declaration, Some(output_decl));
}

/// 正例 · generator：payload 基名 `Generator`（generator_trait_name 判定）→ 目标协议 trait 名为
/// `Iterator`，effect = DelegateYield。必须解析出 `next`（槽位 0）绑定，trait_name 归一为 Iterator。
#[test]
fn delegate_yield_iterator_protocol_resolves_next() {
    let iter_trait = id(301);
    let next_decl = id(401);
    let m = module(
        vec![trait_def("Iterator", iter_trait, vec![method("next", next_decl, i32_type())])],
        vec![impl_of(iter_trait, named("Counter"), vec![method("next", next_decl, i32_type())])],
    );
    let payload = ValkyrieType::Apply(Box::new(named("Generator")), vec![i32_type()]);
    let (bindings, diagnostics) = witness_bindings_for_effect_with_diagnostics(&m, MirEffectKind::DelegateYield, Some(&payload));
    assert!(diagnostics.is_empty(), "已实现的 Iterator 协议不应产生诊断: {diagnostics:?}");
    assert_eq!(bindings.len(), 1, "DelegateYield 只解析一个 next witness");
    let next = &bindings[0];
    assert_eq!(next.trait_name, "Iterator");
    assert_eq!(next.method_name, "next");
    assert_eq!(next.trait_declaration, Some(iter_trait));
    assert_eq!(next.method_declaration, Some(next_decl));
    assert_eq!(next.method_index, 0);
}

/// 负例 · 缺实现：`Future` trait 声明存在但无 impl，Await 必须失败（不得合成假 witness），
/// 产生 `WitnessMethodUnresolved` 诊断且绑定为空。守住的不变式：未实现协议不可静默通过。
#[test]
fn await_without_impl_fails_closed() {
    let future_trait = id(501);
    let poll_decl = id(601);
    let output_decl = id(602);
    let m = module(
        vec![trait_def("Future", future_trait, vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())])],
        Vec::new(),
    );
    let payload = ValkyrieType::Apply(Box::new(named("Future")), vec![i32_type()]);
    let (bindings, diagnostics) = witness_bindings_for_effect_with_diagnostics(&m, MirEffectKind::Await, Some(&payload));
    assert!(bindings.is_empty(), "无实现时不得返回 witness 绑定");
    assert!(
        diagnostics.iter().any(|d| matches!(d, ProtocolDiagnostic::WitnessMethodUnresolved { .. })),
        "无实现必须记录 WitnessMethodUnresolved: {diagnostics:?}"
    );
}

/// 对照 · 名字歧义红线：模块内存在两个 **同名** `Future` trait（不同声明身份），当前 name-string 决议
/// 在 `resolve_trait_declaration` 处因 `matches.len() != 1` 直接返回 None → 解析失败。
/// 这正是 06「按名字符串决议」的结构性缺陷证据：06 改为按声明身份结构决议后，
/// 应当能就给定的具体 trait 声明成功绑定，此断言届时需相应更新为期望解析成功。
#[test]
fn duplicate_trait_name_currently_defeats_name_string_resolution() {
    let future_a = id(701);
    let future_b = id(702);
    let poll_decl = id(801);
    let output_decl = id(802);
    let m = module(
        vec![
            trait_def("Future", future_a, vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())]),
            trait_def("Future", future_b, vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())]),
        ],
        // impl 精确绑定 future_a —— 结构决议下本可命中，名字决议下因歧义整体失败。
        vec![impl_of(future_a, named("Resp"), vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())])],
    );
    let payload = ValkyrieType::Apply(Box::new(named("Future")), vec![i32_type()]);
    let (bindings, diagnostics) = witness_bindings_for_effect_with_diagnostics(&m, MirEffectKind::Await, Some(&payload));
    assert!(bindings.is_empty(), "当前 name-string 决议遇同名歧义应失败（06 待改结构决议）");
    assert!(
        diagnostics.iter().any(|d| matches!(d, ProtocolDiagnostic::WitnessMethodUnresolved { .. })),
        "同名歧义应记录 WitnessMethodUnresolved: {diagnostics:?}"
    );
}
