//! Phase5 · primitive 去类型分类第一刀的回归 harness（任务 #23 / #16）。
//!
//! 锁定 `text_carrier_encoding`（canonical 文本编码登记）的**唯一来源是声明级冻结的
//! `[primitive("std::text::…")]` 文本编码身份**（`MirStruct.text_carrier_identity`），
//! 而**不是**「namespace + 结构体短名」拼写。这正是 primitive 架构裁决（01§4.2:320 / 06:245）
//! 里「编译器不得持有任何内置类型/角色表，行为一律来自已绑定关系」的一条可独立验证切片：
//! 文本载体「占哪种编码」是 std 声明提供的关系事实，前端不得据名字反推。
//!
//! 用 `#[doc(hidden)] pub` 暴露的 `text_carrier_encoding` 集成夹具（与
//! `canonical_program_from_semantic_mir` 同一约定），手搓最小 `MirModule`，不依赖完整 emit，
//! 因而稳定可跑、不受 #20 种子 parser 阻塞链干扰。

use compiler_types::{Identifier, ItemId, NominalInstanceId};
use language_valkyrie::compiler::emitter::pipeline::text_carrier_encoding;
use language_valkyrie::compiler::mir::ssa::{MirModule, MirStruct};
use language_valkyrie::compiler::text_carrier::TextPrimitiveFamily;
use language_valkyrie::compiler::types::hir::ValkyrieType;
use language_valkyrie::compiler::valkyrie_mir::linked::CanonicalPrimitiveType;

fn item(index: u32) -> ItemId {
    ItemId::from_index(index).expect("测试 ItemId 必须可构造")
}

/// 构造仅含一个文本载体聚合的模块；`name`/`namespace` 刻意可任意，证明判定只看声明级身份。
fn module_with_carrier(declaration: ItemId, name: &str, namespace: &str, family: Option<TextPrimitiveFamily>) -> MirModule {
    let struct_def = MirStruct {
        nominal: NominalInstanceId::from_index(1).expect("nominal identity"),
        declaration: Some(declaration),
        name: name.to_string(),
        namespace: namespace.to_string(),
        generics: Vec::new(),
        fields: Vec::new(),
        is_value_type: true,
        parent_declarations: Vec::new(),
        primitive_identity: None,
        text_carrier_identity: family.map(Box::new),
        synthetic_slot: None,
    };
    MirModule {
        name: "harness".to_string(),
        functions: Vec::new(),
        structs: vec![struct_def],
        imports: Vec::new(),
        external_calls: Vec::new(),
        exports: Vec::new(),
        entries: Vec::new(),
        callable_symbols: Default::default(),
        type_identities: Default::default(),
        aggregate_layouts: Default::default(),
        sum_types: Vec::new(),
        flags_types: Vec::new(),
        singleton_instances: Vec::new(),
        semantic_fragments: Vec::new(),
        diagnostics: Vec::new(),
    }
}

fn nominal(declaration: ItemId) -> ValkyrieType {
    ValkyrieType::Nominal { declaration, arguments: Vec::new(), primitive_identity: None }
}

/// 正例：编码只来自声明冻结身份。即便结构体不叫 `Utf8Text`、不在 `std.text` 命名空间，
/// 只要携带 `[primitive]` 文本身份，仍结算为对应编码基元；共享载体默认落 `Utf8`。
#[test]
fn encoding_comes_from_declared_identity_not_name() {
    let utf8 = item(11);
    let m = module_with_carrier(utf8, "MyUtf8Carrier", "user.space", Some(TextPrimitiveFamily::Utf8));
    assert_eq!(text_carrier_encoding(&nominal(utf8), &m), Some(CanonicalPrimitiveType::Utf8));

    let utf16 = item(12);
    let m16 = module_with_carrier(utf16, "Whatever", "elsewhere", Some(TextPrimitiveFamily::Utf16));
    assert_eq!(text_carrier_encoding(&nominal(utf16), &m16), Some(CanonicalPrimitiveType::Utf16));

    let shared = item(13);
    let ms = module_with_carrier(shared, "Text", "any.ns", Some(TextPrimitiveFamily::Shared));
    assert_eq!(text_carrier_encoding(&nominal(shared), &ms), Some(CanonicalPrimitiveType::Utf8));
}

/// 红线：复刻旧 `text_carrier_encoding` 会命中的拼写（`namespace == "std.text"` 且短名
/// `Utf8Text` / `Utf16Text`），但**没有声明级文本编码身份**时，必须返回 `None`。
/// 旧实现按名字表会错误地给出 `Utf8`/`Utf16`——这条断言正是「名字角色表已死」的证明，
/// 且用户自定义同名声明不再获得文本语义（text_carrier.rs 合同）。
#[test]
fn std_text_spelling_without_declared_identity_is_not_a_carrier() {
    let decl = item(21);
    let m = module_with_carrier(decl, "Utf8Text", "std.text", None);
    assert_eq!(text_carrier_encoding(&nominal(decl), &m), None, "同名但无声明级文本身份不得获得编码");

    let decl16 = item(22);
    let m16 = module_with_carrier(decl16, "Utf16Text", "std.text", None);
    assert_eq!(text_carrier_encoding(&nominal(decl16), &m16), None);
}

/// 带泛型实参的名义声明、以及非 `Nominal` 形态一律不映射（沿用调用方先行排除的口径）。
#[test]
fn generic_or_non_nominal_never_map() {
    let decl = item(31);
    let m = module_with_carrier(decl, "Utf8Text", "std.text", Some(TextPrimitiveFamily::Utf8));
    let with_args = ValkyrieType::Nominal { declaration: decl, arguments: vec![ValkyrieType::Unit], primitive_identity: None };
    assert_eq!(text_carrier_encoding(&with_args, &m), None);
    assert_eq!(text_carrier_encoding(&ValkyrieType::Named(Identifier::new("utf8")), &m), None);
}
