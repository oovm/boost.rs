//! 聚焦 seed async / generator 的 **witness 协议决议** 回归 harness。
//!
//! `control_flow_payload::witness_bindings_for_effect_with_diagnostics` 已改为按
//! **声明身份（`ItemId`）结构决议**：payload 基类型的名义声明身份 = 协议 trait 声明身份，
//! impl 按 `trait_declaration` 身份匹配，候选 struct 按 `constructor_declaration` 身份解析，
//! 由判别子 `satisfy_trait_by_declaration` 确认满足（不读 payload / trait 名字符串）。
//!
//! 本 harness 手搓最小 `HirModule`，锁定「决议结果的结构事实」（槽位、声明身份、方法序）：
//!   - 正例（Future/Await、Iterator/DelegateYield）按声明身份解析出同样的 binding 形状；
//!   - 缺实现 fail-closed；
//!   - 同名多 trait 由声明身份精确区分（名字不再驱动决议）；
//!   - 只有表面短名、无名义声明身份的 payload 被拒绝（禁止回退名字匹配）。

use compiler_types::ItemId;
use compiler_types::compiler_input::MemberSelector;
use language_valkyrie::compiler::emitter::frontend_contract::control_flow_payload::{
    ProtocolDiagnostic, witness_bindings_for_effect_with_diagnostics,
};
use language_valkyrie::compiler::hir::{
    HirBlock, HirDocumentation, HirFunction, HirImpl, HirModule, HirStruct, HirTrait, HirVisibility, ValkyrieType,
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

/// 带声明身份的名义类型（绑定期产物）：决议只看 `declaration`。
fn nominal(declaration: ItemId) -> ValkyrieType {
    ValkyrieType::Nominal { declaration, arguments: Vec::new(), primitive_identity: None }
}

/// 最小 struct 声明：只带构造器声明身份与名字。
fn struct_def(name: &str, declaration: ItemId) -> HirStruct {
    HirStruct { constructor_declaration: Some(declaration), name: Identifier::new(name), ..HirStruct::default() }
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

fn module(traits: Vec<HirTrait>, structs: Vec<HirStruct>, impls: Vec<HirImpl>) -> HirModule {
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
        structs,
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

/// 正例 · async：模块含 `Future { poll, output }` trait 与其显式 impl，payload 基类型带着该
/// trait 的**声明身份**（`Nominal{declaration: future_trait}`），effect = Await。
/// 必须解析出 poll / output 两个 witness 绑定，携带正确的声明身份与槽位序，且无诊断。
#[test]
fn await_future_protocol_resolves_poll_and_output() {
    let future_trait = id(101);
    let poll_decl = id(201);
    let output_decl = id(202);
    let resp_decl = id(120);
    let m = module(
        vec![trait_def("Future", future_trait, vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())])],
        vec![struct_def("Resp", resp_decl)],
        vec![impl_of(future_trait, nominal(resp_decl), vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())])],
    );
    let payload = ValkyrieType::Apply(Box::new(nominal(future_trait)), vec![i32_type()]);
    let (bindings, diagnostics) = witness_bindings_for_effect_with_diagnostics(&m, MirEffectKind::Await, Some(&payload));
    assert!(diagnostics.is_empty(), "已实现的 Future 协议不应产生诊断: {diagnostics:?}");

    let by_name = |want: &str| bindings.iter().find(|b| b.method_name == want).cloned();
    let poll = by_name("poll").expect("应解析出 poll witness 绑定");
    let output = by_name("output").expect("应解析出 output witness 绑定");
    assert_eq!(poll.trait_name, "Future");
    assert_eq!(poll.trait_declaration, Some(future_trait), "witness 必须携带 trait 声明身份");
    assert_eq!(poll.method_declaration, Some(poll_decl), "poll 方法声明身份必须透传");
    assert_eq!(poll.method_index, 0, "poll 槽位序必须为 0");
    assert_eq!(poll.type_name.as_deref(), Some("Resp"), "实现类型来自 impl 目标名义声明投影");
    assert_eq!(output.method_index, 1, "output 槽位序必须为 1");
    assert_eq!(output.method_declaration, Some(output_decl));
}

/// 正例 · generator：payload 基类型名义声明 = `Iterator` trait 的声明身份，effect = DelegateYield。
/// 必须解析出 `next`（槽位 0）绑定；payload 基类型的显示短名不参与决议。
#[test]
fn delegate_yield_iterator_protocol_resolves_next() {
    let iter_trait = id(301);
    let next_decl = id(401);
    let counter_decl = id(320);
    let m = module(
        vec![trait_def("Iterator", iter_trait, vec![method("next", next_decl, i32_type())])],
        vec![struct_def("Counter", counter_decl)],
        vec![impl_of(iter_trait, nominal(counter_decl), vec![method("next", next_decl, i32_type())])],
    );
    let payload = ValkyrieType::Apply(Box::new(nominal(iter_trait)), vec![i32_type()]);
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
        Vec::new(),
    );
    let payload = ValkyrieType::Apply(Box::new(nominal(future_trait)), vec![i32_type()]);
    let (bindings, diagnostics) = witness_bindings_for_effect_with_diagnostics(&m, MirEffectKind::Await, Some(&payload));
    assert!(bindings.is_empty(), "无实现时不得返回 witness 绑定");
    assert!(
        diagnostics.iter().any(|d| matches!(d, ProtocolDiagnostic::WitnessMethodUnresolved { .. })),
        "无实现必须记录 WitnessMethodUnresolved: {diagnostics:?}"
    );
}

/// 红线转正 · 名字不再驱动决议：模块内存在两个 **同名** `Future` trait（不同声明身份），
/// 按声明身份决议必须精确命中 `future_a` 的 impl；声明身份 `future_b`（无 impl）必须 fail-closed。
#[test]
fn duplicate_trait_name_resolves_by_declaration_identity() {
    let future_a = id(701);
    let future_b = id(702);
    let poll_decl = id(801);
    let output_decl = id(802);
    let resp_decl = id(710);
    let m = module(
        vec![
            trait_def("Future", future_a, vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())]),
            trait_def("Future", future_b, vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())]),
        ],
        vec![struct_def("Resp", resp_decl)],
        vec![impl_of(future_a, nominal(resp_decl), vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())])],
    );

    let payload_a = ValkyrieType::Apply(Box::new(nominal(future_a)), vec![i32_type()]);
    let (bindings, diagnostics) = witness_bindings_for_effect_with_diagnostics(&m, MirEffectKind::Await, Some(&payload_a));
    assert!(diagnostics.is_empty(), "按声明身份命中 future_a 的实现，不应有诊断: {diagnostics:?}");
    assert_eq!(bindings.len(), 2, "应解析出 poll / output 两个 witness");
    assert_eq!(bindings[0].trait_declaration, Some(future_a), "必须绑定到 future_a 的声明身份");

    // 反向：同一名字但声明身份为 future_b（无 impl）—— 必须失败，不能因同名借到 future_a 的实现。
    let payload_b = ValkyrieType::Apply(Box::new(nominal(future_b)), vec![i32_type()]);
    let (bindings_b, diagnostics_b) = witness_bindings_for_effect_with_diagnostics(&m, MirEffectKind::Await, Some(&payload_b));
    assert!(bindings_b.is_empty(), "future_b 无实现，不得命中同名 future_a 的 impl");
    assert!(
        diagnostics_b.iter().any(|d| matches!(d, ProtocolDiagnostic::WitnessMethodUnresolved { .. })),
        "future_b 缺实现必须记录 WitnessMethodUnresolved: {diagnostics_b:?}"
    );
}

/// 红线 · 表面短名不授予协议：payload 只有 `Named("Future")`（无名义声明身份），
/// 必须被拒绝（fail-closed），禁止回退到按名字猜协议。
#[test]
fn surface_name_payload_without_identity_is_rejected() {
    let future_trait = id(901);
    let poll_decl = id(951);
    let output_decl = id(952);
    let resp_decl = id(920);
    let m = module(
        vec![trait_def("Future", future_trait, vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())])],
        vec![struct_def("Resp", resp_decl)],
        vec![impl_of(future_trait, nominal(resp_decl), vec![method("poll", poll_decl, ValkyrieType::Boolean), method("output", output_decl, i32_type())])],
    );
    let payload = ValkyrieType::Apply(Box::new(named("Future")), vec![i32_type()]);
    let (bindings, diagnostics) = witness_bindings_for_effect_with_diagnostics(&m, MirEffectKind::Await, Some(&payload));
    assert!(bindings.is_empty(), "无声明身份的 payload 不得解析出 witness（名字不驱动决议）");
    assert!(
        diagnostics.iter().any(|d| matches!(d, ProtocolDiagnostic::WitnessMethodUnresolved { .. })),
        "无声明身份必须记录 WitnessMethodUnresolved: {diagnostics:?}"
    );
}
