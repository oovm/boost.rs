//! Future/suspend 协议校验与 witness 绑定（语言语义层）。
//!
//! 协议决议一律以**声明身份（`ItemId`）**为唯一决定来源：
//! - 协议 trait 的身份来自 payload 类型实际实现的那条 `impl` 的 `trait_declaration`，
//!   不再按 payload 类型的**表面短名**（`"Generator"|"Iterator"|"Coroutine"` / `"Future"|"Promise"`）
//!   判定「这是不是 generator/future」——那是被 P0 判退的字符串语义特判。
//! - trait 实体按 `trait_def.declaration` 解析，满足性由声明身份判别子 [`satisfy_trait_by_declaration`]
//!   确认（含多实现具体度唯一化 / 缺实现 fail-closed）。
//! - `trait_name` / `type_name` / `impl_symbol` 仅为诊断与平台符号写出投影，绝不驱动决议。

use compiler_types::ItemId;

use crate::compiler::{
    hir::trait_system::{TraitSatisfactionError, satisfy_trait_by_declaration},
    mir::ssa::MirEffectKind,
    types::hir::{HirImpl, HirModule, HirStruct, HirTrait, ValkyrieType},
};

/// Witness dispatch slot referenced by a suspend state (e.g. `Iterator::next`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuspendWitnessBinding {
    /// Trait protocol name（诊断/导出投影，来自已按声明身份解析的 trait 实体）。
    pub trait_name: String,
    /// Method name on the witness table.
    pub method_name: String,
    /// Frozen trait declaration identity（决议结果，声明身份）。
    pub trait_declaration: Option<ItemId>,
    /// Frozen method declaration identity when statically resolved.
    pub method_declaration: Option<ItemId>,
    /// Stable slot index in the witness table.
    pub method_index: u32,
    /// Statically resolved implementing type name when known（诊断投影）。
    pub type_name: Option<String>,
    /// Diagnostic/export projection only; must not drive witness dispatch identity.
    pub impl_symbol: Option<String>,
}

/// 与 [`witness_bindings_for_effect`] 等价的入口，但同时返回决议失败产生的诊断。
///
/// `effect` 决定该控制流需要协议提供的方法槽集合；具体协议 trait 身份由 `payload_type`
/// 通过声明实现的那条 `impl` 结构决议得到，不读 payload 的名字。
pub fn witness_bindings_for_effect_with_diagnostics(
    hir_module: &HirModule,
    effect: MirEffectKind,
    payload_type: Option<&ValkyrieType>,
) -> (Vec<SuspendWitnessBinding>, Vec<ProtocolDiagnostic>) {
    let mut diagnostics: Vec<ProtocolDiagnostic> = Vec::new();
    let bindings = resolve_effect_witnesses(hir_module, effect, payload_type, &mut diagnostics);
    (bindings, diagnostics)
}

/// 某个 effect 需要协议 trait 提供的方法槽集合（语言控制流协议契约，按 effect 枚举结构映射）。
/// 返回的方法名是「在已结构解析出的协议实体内定位 witness 槽」的查找输入，不是按类型名判定语义角色。
fn effect_required_methods(effect: MirEffectKind) -> &'static [&'static str] {
    match effect {
        MirEffectKind::DelegateYield => &["next"],
        MirEffectKind::Await | MirEffectKind::AsyncBlock => &["poll", "output"],
        MirEffectKind::AsyncSpawn => &["awake"],
        MirEffectKind::Yield | MirEffectKind::Raise => &[],
    }
}

/// 决议入口：payload（协议 trait 应用 `Future<T>` / `Generator<T>`）→ 基类型的**名义声明身份**
/// = 协议 trait 声明身份 → 该 trait 的显式 impl（按 `trait_declaration` 身份）→ impl 目标名义声明
/// = 候选 struct → 判别子 [`satisfy_trait_by_declaration`] 按声明身份确认满足 → 生成 witness 绑定。
fn resolve_effect_witnesses(
    hir_module: &HirModule,
    effect: MirEffectKind,
    payload_type: Option<&ValkyrieType>,
    diagnostics: &mut Vec<ProtocolDiagnostic>,
) -> Vec<SuspendWitnessBinding> {
    let required = effect_required_methods(effect);
    if required.is_empty() {
        return Vec::new();
    }
    let Some(payload) = payload_type else {
        diagnostics.push(witness_unresolved(None, String::new(), required));
        return Vec::new();
    };
    // payload 基类型必须携带已绑定的名义声明身份（即协议 trait 的声明身份）；禁止回退按类型短名猜协议。
    let Some(protocol_declaration) = payload.nominal_declaration() else {
        diagnostics.push(witness_unresolved(None, String::new(), required));
        return Vec::new();
    };
    let Some(trait_def) = find_trait_def_by_declaration(hir_module, protocol_declaration) else {
        diagnostics.push(witness_unresolved(None, String::new(), required));
        return Vec::new();
    };
    let mut trait_impls: Vec<&HirImpl> = Vec::new();
    collect_impls_of_trait(hir_module, protocol_declaration, &mut trait_impls);

    for protocol_impl in &trait_impls {
        if !trait_def_provides_methods(trait_def, protocol_impl, required) {
            continue;
        }
        let Some(candidate_declaration) = protocol_impl.target.nominal_declaration() else {
            diagnostics.push(ProtocolDiagnostic::UnresolvedImpl {
                type_name: String::new(),
                trait_name: trait_def.name.to_string(),
            });
            return Vec::new();
        };
        let Some(candidate) = find_struct_by_declaration(hir_module, candidate_declaration) else {
            diagnostics.push(ProtocolDiagnostic::UnresolvedImpl {
                type_name: type_name_projection(hir_module, candidate_declaration).unwrap_or_default(),
                trait_name: trait_def.name.to_string(),
            });
            return Vec::new();
        };
        if let Err(error) = satisfy_trait_by_declaration(candidate, trait_def, &clone_impls(&trait_impls)) {
            diagnostics.push(protocol_satisfaction_diagnostic(hir_module, candidate_declaration, trait_def, &error));
            return Vec::new();
        }
        return build_protocol_bindings(hir_module, trait_def, protocol_impl, candidate_declaration, required, diagnostics);
    }

    // 该协议 trait 无可用显式实现：fail-closed，不得合成假 witness。
    diagnostics.push(witness_unresolved(None, trait_def.name.to_string(), required));
    Vec::new()
}

/// 为选定协议生成方法槽绑定；`required` 为该死 effect 需要的方法槽，另附可选的 `is_cancelled` 扩展槽
/// （仅当实现声明它）。
fn build_protocol_bindings(
    hir_module: &HirModule,
    trait_def: &HirTrait,
    protocol_impl: &HirImpl,
    candidate_declaration: ItemId,
    required: &[&str],
    diagnostics: &mut Vec<ProtocolDiagnostic>,
) -> Vec<SuspendWitnessBinding> {
    let type_name = type_name_projection(hir_module, candidate_declaration);
    let mut bindings = Vec::new();
    for &method_name in required {
        match resolved_witness_binding(trait_def, protocol_impl, method_name, type_name.as_deref()) {
            Some(binding) => bindings.push(binding),
            None => diagnostics.push(witness_unresolved(type_name.clone(), trait_def.name.to_string(), &[method_name])),
        }
    }
    if protocol_impl.methods.iter().any(|method| method.name.as_str() == "is_cancelled") {
        if let Some(cancel_binding) = resolved_witness_binding(trait_def, protocol_impl, "is_cancelled", type_name.as_deref()) {
            bindings.push(cancel_binding);
        }
    }
    bindings
}

/// 解析单个 witness 方法绑定：槽序取实现内方法位置，声明身份取方法声明。
fn resolved_witness_binding(
    trait_def: &HirTrait,
    protocol_impl: &HirImpl,
    method_name: &str,
    type_name: Option<&str>,
) -> Option<SuspendWitnessBinding> {
    let (index, method) = protocol_impl.methods.iter().enumerate().find(|(_, method)| method.name.as_str() == method_name)?;
    let resolved_index = u32::try_from(index).ok()?;
    let type_name = type_name.map(str::to_string);
    let impl_symbol = type_name.as_ref().map(|type_name| format!("{type_name}.{method_name}"));
    Some(SuspendWitnessBinding {
        trait_name: trait_def.name.to_string(),
        method_name: method_name.to_string(),
        trait_declaration: trait_def.declaration,
        method_declaration: method.declaration,
        method_index: resolved_index,
        type_name,
        impl_symbol,
    })
}

/// trait 实体或其实现在结构上是否提供 `required` 全部方法（方法集合判定，非 trait 名）。
fn trait_def_provides_methods(trait_def: &HirTrait, protocol_impl: &HirImpl, required: &[&str]) -> bool {
    required.iter().all(|method| method_present(trait_def, protocol_impl, method))
}

/// 方法是否出现在 trait 声明（required 或 default）或该实现中。
fn method_present(trait_def: &HirTrait, protocol_impl: &HirImpl, method_name: &str) -> bool {
    trait_def.methods.iter().any(|method| method.name.as_str() == method_name)
        || trait_def.default_methods.iter().any(|method| method.name.as_str() == method_name)
        || protocol_impl.methods.iter().any(|method| method.name.as_str() == method_name)
}

fn witness_unresolved(type_name: Option<String>, trait_name: String, methods: &[&str]) -> ProtocolDiagnostic {
    ProtocolDiagnostic::WitnessMethodUnresolved { type_name, trait_name, method_name: methods.join(",") }
}

fn protocol_satisfaction_diagnostic(
    hir_module: &HirModule,
    payload_declaration: ItemId,
    trait_def: &HirTrait,
    error: &TraitSatisfactionError,
) -> ProtocolDiagnostic {
    let type_name = type_name_projection(hir_module, payload_declaration).unwrap_or_default();
    match error {
        TraitSatisfactionError::MissingMethodBinding { name, .. } => ProtocolDiagnostic::MissingMethod {
            type_name,
            trait_name: trait_def.name.to_string(),
            missing_method: name.to_string(),
        },
        _ => ProtocolDiagnostic::UnresolvedImpl { type_name, trait_name: trait_def.name.to_string() },
    }
}

fn clone_impls<'a>(impls: &[&'a HirImpl]) -> Vec<HirImpl> {
    impls.iter().map(|item| (*item).clone()).collect()
}

/// 按构造声明身份定位候选 struct（含子模块与导入语义导出）。
fn find_struct_by_declaration<'a>(module: &'a HirModule, declaration: ItemId) -> Option<&'a HirStruct> {
    for item in &module.structs {
        if item.constructor_declaration == Some(declaration) {
            return Some(item);
        }
    }
    for export in &module.imported_semantic_exports {
        for item in &export.structs {
            if item.constructor_declaration == Some(declaration) {
                return Some(item);
            }
        }
    }
    for child in &module.submodules {
        if let Some(found) = find_struct_by_declaration(child, declaration) {
            return Some(found);
        }
    }
    None
}

fn collect_impls_of_trait<'a>(module: &'a HirModule, trait_declaration: ItemId, out: &mut Vec<&'a HirImpl>) {
    out.extend(module.impls.iter().filter(|item| item.trait_declaration == Some(trait_declaration)));
    for child in &module.submodules {
        collect_impls_of_trait(child, trait_declaration, out);
    }
}

fn find_trait_def_by_declaration<'a>(module: &'a HirModule, declaration: ItemId) -> Option<&'a HirTrait> {
    for trait_def in &module.traits {
        if trait_def.declaration == Some(declaration) {
            return Some(trait_def);
        }
    }
    for export in &module.imported_semantic_exports {
        for trait_def in &export.traits {
            if trait_def.declaration == Some(declaration) {
                return Some(trait_def);
            }
        }
    }
    for child in &module.submodules {
        if let Some(found) = find_trait_def_by_declaration(child, declaration) {
            return Some(found);
        }
    }
    None
}

/// 声明身份 → 类型短名（仅诊断投影）。
fn type_name_projection(hir_module: &HirModule, declaration: ItemId) -> Option<String> {
    for item in &hir_module.structs {
        if item.constructor_declaration == Some(declaration) {
            return Some(item.name.to_string());
        }
    }
    for item in &hir_module.enums {
        if item.declaration == Some(declaration) {
            return Some(item.name.to_string());
        }
    }
    for export in &hir_module.imported_semantic_exports {
        for item in &export.structs {
            if item.constructor_declaration == Some(declaration) {
                return Some(item.name.to_string());
            }
        }
    }
    for child in &hir_module.submodules {
        if let Some(name) = type_name_projection(child, declaration) {
            return Some(name);
        }
    }
    None
}

/// Future 协议校验产生的诊断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolDiagnostic {
    /// 类型未实现所需 trait。
    UnresolvedImpl {
        /// 类型名（诊断投影）。
        type_name: String,
        /// trait 名（诊断投影）。
        trait_name: String,
    },
    /// trait 实现缺少协议要求的方法。
    MissingMethod {
        /// 类型名（诊断投影）。
        type_name: String,
        /// trait 名（诊断投影）。
        trait_name: String,
        /// 缺失的方法名。
        missing_method: String,
    },
    /// witness 表中无法解析协议方法。
    WitnessMethodUnresolved {
        /// 类型名（若已知，诊断投影）。
        type_name: Option<String>,
        /// trait 名（诊断投影）。
        trait_name: String,
        /// 无法解析的方法名。
        method_name: String,
    },
}

/// 校验 payload 的协议类型是否按声明身份满足正式 `Future` 协议（其 trait 实现提供 `poll` 与 `output`）。
pub fn validate_future_protocol(hir_module: &HirModule, payload_type: &ValkyrieType) -> Result<(), ProtocolDiagnostic> {
    let Some(protocol_declaration) = payload_type.nominal_declaration() else {
        return Err(ProtocolDiagnostic::UnresolvedImpl { type_name: String::new(), trait_name: "Future".to_string() });
    };
    let Some(trait_def) = find_trait_def_by_declaration(hir_module, protocol_declaration) else {
        return Err(ProtocolDiagnostic::UnresolvedImpl { type_name: String::new(), trait_name: "Future".to_string() });
    };
    let mut trait_impls: Vec<&HirImpl> = Vec::new();
    collect_impls_of_trait(hir_module, protocol_declaration, &mut trait_impls);
    for protocol_impl in &trait_impls {
        if !trait_def_provides_methods(trait_def, protocol_impl, &["poll", "output"]) {
            continue;
        }
        let Some(candidate_declaration) = protocol_impl.target.nominal_declaration() else {
            continue;
        };
        let Some(candidate) = find_struct_by_declaration(hir_module, candidate_declaration) else {
            continue;
        };
        return satisfy_trait_by_declaration(candidate, trait_def, &clone_impls(&trait_impls))
            .map(|_| ())
            .map_err(|error| protocol_satisfaction_diagnostic(hir_module, candidate_declaration, trait_def, &error));
    }
    Err(ProtocolDiagnostic::UnresolvedImpl { type_name: String::new(), trait_name: trait_def.name.to_string() })
}
