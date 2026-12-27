//! Resolver 已选定的 `[host_provider]` 绑定进入 Compiler linker 的合同。
//!
//! 装配层提交的是 inventory 声明身份；Compiler 在 HIR 物化后把它映射成冻结的
//! `ItemInstanceId`。Semantic MIR 只携带实例身份，不再保存声明索引 key。

use std::collections::{BTreeMap, BTreeSet};

use compiler_types::{ItemId, ItemInstanceId, SourceSpan};

use crate::compiler::{
    emitter::backend_contract::interop::function_host_provider_target,
    hir::{control_flow_validation::compatibility::display_type, overload::has_unresolved_generic_arguments},
    mir::{MirExternalCallContract, MirFunction, MirModule, MirOperand, MirOperation},
    semantic::closure::{DeclarationKey, DeclarationKind},
    syntax::surface::ParseError,
    types::hir::{FunctionType, HirFunction, HirModule, HirTupleField, PrimitiveIdentity, ValkyrieType},
};

use super::context::{CompilerGatedOutHostProvider, CompilerHostProviderBinding};

/// 从依赖 MIR 中移除未选 `[host_provider]` 的外部导入合同（同文件多 provider 时仍只链入选中项）。
#[doc(hidden)]
pub fn prune_unselected_host_provider_external_calls(
    dependency_mirs: &mut [MirModule],
    consumer: &mut MirModule,
    hirs: &[&HirModule],
    host_bindings: &[CompilerHostProviderBinding],
) -> Result<(), ParseError> {
    let selected_providers = host_bindings.iter().map(|binding| binding.provider.clone()).collect::<BTreeSet<_>>();
    let prune_instances = unselected_host_provider_instances(hirs, &selected_providers)?;
    if prune_instances.is_empty() {
        return Ok(());
    }
    for module in dependency_mirs.iter_mut().chain(std::iter::once(consumer)) {
        module.external_calls.retain(|contract| match contract.instance {
            Some(instance) => !prune_instances.contains(&instance),
            None => true,
        });
    }
    Ok(())
}

fn unselected_host_provider_instances(
    hirs: &[&HirModule],
    selected_providers: &BTreeSet<DeclarationKey>,
) -> Result<BTreeSet<ItemInstanceId>, ParseError> {
    let mut prune = BTreeSet::new();
    let mut unselected_declarations = BTreeSet::new();
    for module in hirs {
        for function in &module.functions {
            if function_host_provider_target(function).is_none() {
                continue;
            }
            let key = declaration_key(
                module,
                DeclarationKind::Micro,
                &namespace_parts(&function.declaring_namespace),
                None,
                function.name.as_str(),
                &function.span,
                None,
            );
            // 精确匹配：键的 `source_path` 与 Resolver 绑定键同源于声明所在文件。
            let is_selected = selected_providers.contains(&key);
            if is_selected {
                continue;
            }
            if let Some(declaration) = function.declaration {
                unselected_declarations.insert(declaration);
            }
            if let Some(instance) = function.instance {
                prune.insert(instance);
            }
        }
        // 泛型 provider 的单态化铸造副本同属未选定 provider 族：按声明身份裁剪，
        // 否则播种出的实现副本会以孤儿形态进入产物。
        for callable in &module.instantiated_callables {
            if callable.function.declaration.is_some_and(|declaration| unselected_declarations.contains(&declaration))
                && let Some(instance) = callable.function.instance
            {
                prune.insert(instance);
            }
        }
    }
    Ok(prune)
}

/// Resolver 选定且已映射为 Compiler 实例身份的 host provider 绑定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHostProviderBinding {
    /// `[host_contract]` 在源码闭包中的 callable 实例族：声明实例加上单态化按
    /// 同一声明身份铸造的全部实例化副本。
    ///
    /// impl 成员的调用点身份是铸造实例而非声明实例；绑定若只覆盖声明实例，
    /// 合同体会以实例化孤儿的形态残留在产物里。
    pub contract_instances: BTreeSet<ItemInstanceId>,
    /// 闭合合同实例 → 同签名闭合 provider 实例的配对表。
    ///
    /// 泛型 provider 的声明级实例签名开放，只能承接同样开放的调用形态；绑定
    /// 把闭合合同副本配到单态化铸造出的同签名 provider 副本上，实例身份、
    /// 签名与实现全部来自声明与 provider 本身，不存在按名回落或开放实例兜底。
    /// 开放合同实例不配对，仅随族退役。
    pub provider_pairs: BTreeMap<ItemInstanceId, ItemInstanceId>,
    /// 闭合合同实例在 provider 族中找不到同签名实例时的诊断事实。
    ///
    /// 记录而不是立即失败：是否真的缺实现由链接后门禁按「真实 callee」判定，
    /// 未被可达代码调用的合同不得连坐整个构建；一旦可达，门禁用这里的双面签名
    /// 自证漂移。
    pub unpaired: BTreeMap<ItemInstanceId, UnpairedHostContract>,
}

/// 一个闭合合同实例未能配到同签名 provider 实例的冻结事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpairedHostContract {
    /// 合同声明身份，用于在门禁报错时给出全名（依赖组声明的合同没有外部导入记录）。
    pub contract_declaration: DeclarationKey,
    /// 合同侧冻结签名（形参表 + 返回类型）。
    pub contract_signature: (Vec<ValkyrieType>, ValkyrieType),
    /// Resolver 选中的 provider 声明身份。
    pub provider_declaration: DeclarationKey,
    /// provider 族内全部闭合实例签名，用于在门禁报错时自证签名漂移。
    pub provider_signatures: Vec<(Vec<ValkyrieType>, ValkyrieType)>,
}

struct PlannedBinding {
    contract_instances: BTreeSet<ItemInstanceId>,
    pairs: BTreeMap<ItemInstanceId, ItemInstanceId>,
    provider_functions: Vec<(ItemInstanceId, MirFunction)>,
}

/// 把 Resolver 提交的声明身份映射为 Compiler 冻结的 callable 实例。
///
/// 未被源码闭包引用的合同不产生绑定；provider 身份缺失即结构化失败。
#[doc(hidden)]
pub fn resolve_host_provider_bindings(
    hirs: &[&HirModule],
    bindings: &[CompilerHostProviderBinding],
) -> Result<Vec<ResolvedHostProviderBinding>, ParseError> {
    if bindings.is_empty() {
        return Ok(Vec::new());
    }
    let instances = host_callable_instances(hirs)?;
    let mut resolved = Vec::new();
    for binding in bindings {
        // 精确匹配：两侧声明键同源于声明所在文件，不存在丢弃源码身份的回退。
        let contract_family = family_by_binding_key(&instances, &binding.contract);
        if contract_family.instances.is_empty() {
            continue;
        }
        // 绑定键必须落在单一已解析声明身份上：编码名下聚合多个声明身份时，
        // Resolver 的名字键无法区分重载，属真歧义，结构化拒绝；同一声明身份族内
        // 的多个实例（声明级实例 + 单态化铸造副本）合法，全部各自绑定。
        if contract_family.declarations.len() > 1 {
            return Err(ParseError::Invalid {
                message: format!("callable 声明 `{}` 对应多个声明身份或实例", binding.contract.encoded()),
                span: None,
            });
        }
        let provider_family = family_by_binding_key(&instances, &binding.provider);
        if provider_family.instances.is_empty() {
            continue;
        }
        // provider 配对按具体签名逐项进行：泛型 provider 的声明级实例签名开放，
        // 只有与闭合合同副本逐项同签名的单态化闭合副本能承接调用，禁止把调用
        // 重映射回开放声明级实例（其体内宿主导入从未闭合）。找不到同签名 provider
        // 的闭合合同实例在此只记录、不 abort：是否真的缺实现由链接后门禁按
        // 「真实 callee」判定，未被可达代码调用的合同不得连坐整个构建。
        // 开放合同实例不配对，只随族退役。
        let mut provider_pairs = BTreeMap::new();
        let mut unpaired = BTreeMap::new();
        for contract_instance in &contract_family.instances {
            let Some(signature) = contract_family.signatures.get(contract_instance)
            else {
                continue;
            };
            if host_signature_is_open(signature) {
                continue;
            }
            // 先按原始冻结签名精确配对；精确同签名优先，避免文本载体等价关系把
            // `[utf8]` 与 `[Utf8Text]` 两条单态化实例都算成同一合同的候选。
            let mut exact_matches = provider_family
                .instances
                .iter()
                .filter(|provider_instance| provider_family.signatures.get(provider_instance) == Some(signature));
            let mut matched: Option<ItemInstanceId> = exact_matches.next().copied();
            if let Some(second) = exact_matches.next() {
                return Err(ParseError::Invalid {
                    message: format!(
                        "host provider 声明 `{}` 存在多个与合同实例 `{contract_instance}` 同签名的实例（`{matched:?}` 与 `{second}`）",
                        binding.provider.encoded()
                    ),
                    span: None,
                });
            }
            if matched.is_none() {
                let mut equivalent_matches = provider_family.instances.iter().filter(|provider_instance| {
                    provider_family
                        .signatures
                        .get(provider_instance)
                        .is_some_and(|provider_signature| host_signatures_equivalent(provider_signature, signature))
                });
                matched = equivalent_matches.next().copied();
                if let Some(second) = equivalent_matches.next() {
                    return Err(ParseError::Invalid {
                        message: format!(
                            "host provider 声明 `{}` 存在多个与合同实例 `{contract_instance}` 文本载体等价的实例（`{matched:?}` 与 `{second}`）",
                            binding.provider.encoded()
                        ),
                        span: None,
                    });
                }
            }
            let Some(provider_instance) = matched
            else {
                let provider_signatures = provider_family
                    .instances
                    .iter()
                    .filter_map(|instance| provider_family.signatures.get(instance))
                    .filter(|candidate| !host_signature_is_open(candidate))
                    .cloned()
                    .collect();
                unpaired.insert(
                    *contract_instance,
                    UnpairedHostContract {
                        contract_declaration: binding.contract.clone(),
                        contract_signature: signature.clone(),
                        provider_declaration: binding.provider.clone(),
                        provider_signatures,
                    },
                );
                continue;
            };
            provider_pairs.insert(*contract_instance, provider_instance);
        }
        resolved.push(ResolvedHostProviderBinding { contract_instances: contract_family.instances, provider_pairs, unpaired });
    }
    Ok(resolved)
}

/// 按绑定声明键取出实例族：只允许精确命中。
///
/// 键的 `source_path` 两侧同源于声明所在文件（装配层按 manifest 相对路径建档，
/// HIR 侧按 span 的 `SourceID` 回查同一文件表），不存在需要忽略路径聚合的合法场景；
/// 未命中即该声明未进入本次物化集合，返回空族由调用方按既有语义处理。
fn family_by_binding_key(instances: &BTreeMap<DeclarationKey, CallableFamily>, key: &DeclarationKey) -> CallableFamily {
    instances.get(key).cloned().unwrap_or_default()
}

/// 宿主签名比较：文本载体按声明身份与内建 carrier 归一为同一值空间。
///
/// `type utf8 = Utf8Text` 在导入别名的模块里冻结为 `Nominal{primitive_identity=Utf8}`，
/// 在未导入别名的合同模块里回落到内建 `Utf8`；两者由 `text_carriers_equivalent`
/// 判定等价，宿主 provider 配对也必须采用同一口径，而不是原始结构相等。
fn host_signatures_equivalent(
    left: &(Vec<ValkyrieType>, ValkyrieType),
    right: &(Vec<ValkyrieType>, ValkyrieType),
) -> bool {
    left.0.len() == right.0.len()
        && left.0.iter().zip(&right.0).all(|(left, right)| host_signature_type_key(left) == host_signature_type_key(right))
        && host_signature_type_key(&left.1) == host_signature_type_key(&right.1)
}

fn host_signature_type_key(ty: &ValkyrieType) -> ValkyrieType {
    match ty {
        ValkyrieType::Nominal { declaration, arguments, primitive_identity } => {
            if arguments.is_empty() {
                match primitive_identity.as_deref() {
                    Some(PrimitiveIdentity::Utf8) => return ValkyrieType::Utf8,
                    Some(PrimitiveIdentity::Utf16) => return ValkyrieType::Utf16,
                    _ => {}
                }
            }
            ValkyrieType::Nominal {
                declaration: *declaration,
                arguments: arguments.iter().map(host_signature_type_key).collect(),
                primitive_identity: primitive_identity.clone(),
            }
        }
        ValkyrieType::Apply(base, arguments) => ValkyrieType::Apply(
            Box::new(host_signature_type_key(base)),
            arguments.iter().map(host_signature_type_key).collect(),
        ),
        ValkyrieType::Function(function) => ValkyrieType::Function(Box::new(FunctionType {
            params: function.params.iter().map(host_signature_type_key).collect(),
            return_type: host_signature_type_key(&function.return_type),
        })),
        ValkyrieType::Tuple(elements) => ValkyrieType::Tuple(elements.iter().map(host_signature_type_key).collect()),
        ValkyrieType::Array(element) => ValkyrieType::Array(Box::new(host_signature_type_key(element))),
        ValkyrieType::FixedArray { element, length } => {
            ValkyrieType::FixedArray { element: Box::new(host_signature_type_key(element)), length: *length }
        }
        ValkyrieType::Nullable(inner) => ValkyrieType::Nullable(Box::new(host_signature_type_key(inner))),
        ValkyrieType::RawPointer { mutable, pointee } => {
            ValkyrieType::RawPointer { mutable: *mutable, pointee: Box::new(host_signature_type_key(pointee)) }
        }
        ValkyrieType::Union(members) => ValkyrieType::Union(members.iter().map(host_signature_type_key).collect()),
        ValkyrieType::Intersection(members) => ValkyrieType::Intersection(members.iter().map(host_signature_type_key).collect()),
        ValkyrieType::LabeledTuple(fields) => ValkyrieType::LabeledTuple(
            fields
                .iter()
                .map(|field| HirTupleField { name: field.name.clone(), ty: host_signature_type_key(&field.ty) })
                .collect(),
        ),
        _ => ty.clone(),
    }
}

/// 实例签名是否仍含未代入的泛型 binder（开放签名不得承接闭合调用，也不参与配对）。
fn host_signature_is_open(signature: &(Vec<ValkyrieType>, ValkyrieType)) -> bool {
    signature.0.iter().chain(std::iter::once(&signature.1)).any(has_unresolved_generic_arguments)
}

/// HIR 已注册 callable 身份 → inventory 声明身份的映射（声明身份 → 实例族）。
///
/// 映射只消费 HIR 已注册的 `declaration` / `instance`；声明种类与拥有者必须与语义闭包
/// `collect_item` / `collect_members` / `collect_imply` 的登记一致，否则成员合同
/// 会被当成“未进入闭包”而静默跳过。名字键（`DeclarationKey`）只在作用域内解析，
/// 不能代替已解析身份：同一编码名下出现多个声明身份是合法重载集合（如
/// `Utf8Builder::append` 的 `char` / `&Utf8Text` 重载），扫描本身不得拒绝；
/// 歧义判定推迟到绑定查找——只有被 Resolver 绑定实际引用的键出现多声明身份、
/// 或同一声明身份冻结出多个实例（身份腐坏）才按结构化失败处理。
/// 单态化铸造副本（`instantiated_callables`）不参与名字扫描，
/// 按同一声明 `ItemId` 挂到实例族下——调用点只指向铸造实例，合同必须覆盖整个族。
fn host_callable_instances(hirs: &[&HirModule]) -> Result<BTreeMap<DeclarationKey, CallableFamily>, ParseError> {
    let mut collected = BTreeMap::<DeclarationKey, CallableFamily>::new();
    for module in hirs {
        for function in &module.functions {
            collect_callable_instance(
                &mut collected,
                declaration_key(
                    module,
                    DeclarationKind::Micro,
                    &namespace_parts(&function.declaring_namespace),
                    None,
                    function.name.as_str(),
                    &function.span,
                    None,
                ),
                function,
                None,
            );
        }
        for structure in &module.structs {
            let namespace: Vec<String> = structure.namespace.iter().map(|part| part.as_str().to_string()).collect();
            let owner = structure.constructor_declaration.map(|declaration| ValkyrieType::Nominal {
                declaration,
                arguments: Vec::new(),
                primitive_identity: structure.primitive_identity.clone(),
            });
            for method in &structure.methods {
                collect_callable_instance(
                    &mut collected,
                    declaration_key(module, DeclarationKind::Method, &namespace, Some(structure.name.as_str()), method.name.as_str(), &method.span, Some(&method.member_selector)),
                    method,
                    owner.as_ref(),
                );
            }
        }
        for trait_decl in &module.traits {
            let namespace = namespace_parts(&trait_decl.declaring_namespace);
            for method in trait_decl.methods.iter().chain(trait_decl.default_methods.iter()) {
                collect_callable_instance(
                    &mut collected,
                    declaration_key(module, DeclarationKind::Method, &namespace, Some(trait_decl.name.as_str()), method.name.as_str(), &method.span, Some(&method.member_selector)),
                    method,
                    None,
                );
            }
        }
        for implementation in &module.impls {
            let Some(owner) = target_owner_name(module, &implementation.target)
            else {
                continue;
            };
            let namespace = namespace_parts(&implementation.declaring_namespace);
            for method in &implementation.methods {
                collect_callable_instance(
                    &mut collected,
                    declaration_key(module, DeclarationKind::ImplyMethod, &namespace, Some(owner), method.name.as_str(), &method.span, Some(&method.member_selector)),
                    method,
                    Some(&implementation.target),
                );
            }
        }
        for export in &module.imported_semantic_exports {
            let module_name = export.module.to_string();
            for function in &export.functions {
                collect_callable_instance(
                    &mut collected,
                    DeclarationKey {
                        dependency_key: module_name.clone(),
                        source_path: module_name.clone(),
                        namespace: namespace_parts(&function.declaring_namespace),
                        kind: DeclarationKind::Micro,
                        owner: None,
                        name: function.name.as_str().to_string(),
                        member_selector: None,
                    },
                    function,
                    None,
                );
            }
        }
    }
    let mut instances = BTreeMap::new();
    // 同一声明 `ItemId` 可能同时出现在声明文件键与导出键下（`imported_semantic_exports`
    // 以模块名建档）；铸造副本属于该声明身份本身，必须挂进**每一个**含它的族，
    // 否则按声明文件键精确匹配的合同族会丢闭合实例，绑定配对落空。
    let mut mint_owners = BTreeMap::<ItemId, Vec<DeclarationKey>>::new();
    for (key, family) in collected {
        // 同一声明身份冻结出多个实例是身份腐坏（一个 `ItemId` 只应有一个声明级实例），
        // 结构化拒绝；多个不同声明身份共享一个编码名是合法重载集合，原样保留。
        for (declaration, declaration_instances) in &family.by_declaration {
            if declaration.is_some() && declaration_instances.len() > 1 {
                return Err(ParseError::Invalid {
                    message: format!("callable 声明 `{}` 对应多个声明身份或实例", key.encoded()), span: None
                });
            }
        }
        for declaration in family.by_declaration.keys().flatten() {
            mint_owners.entry(*declaration).or_default().push(key.clone());
        }
        instances.insert(key, family);
    }
    for module in hirs {
        for callable in &module.instantiated_callables {
            let (Some(declaration), Some(instance)) = (callable.function.declaration, callable.function.instance)
            else {
                continue;
            };
            let Some(keys) = mint_owners.get(&declaration)
            else {
                continue;
            };
            for key in keys {
                if let Some(family) = instances.get_mut(key) {
                    family.instances.insert(instance);
                    family.signatures.insert(instance, host_callable_signature(&callable.function, callable.owner_type.as_ref()));
                }
            }
        }
    }
    Ok(instances)
}

/// 声明身份 → 实例族条目：按声明 `ItemId` 分桶记录声明侧实例（同一声明出现多个
/// 声明级实例即身份腐坏），并汇总整个键的声明身份集合与实例族（声明级实例加上
/// 单态化铸造副本，后续按 `ItemId` 汇入）。
#[derive(Default, Clone)]
struct CallableFamily {
    by_declaration: BTreeMap<Option<ItemId>, BTreeSet<ItemInstanceId>>,
    declarations: BTreeSet<ItemId>,
    instances: BTreeSet<ItemInstanceId>,
    /// 实例冻结签名（形参表 + 返回类型），provider 按具体签名配对合同实例。
    signatures: BTreeMap<ItemInstanceId, (Vec<ValkyrieType>, ValkyrieType)>,
}

fn collect_callable_instance(
    collected: &mut BTreeMap<DeclarationKey, CallableFamily>,
    key: DeclarationKey,
    function: &HirFunction,
    owner: Option<&ValkyrieType>,
) {
    let family = collected.entry(key).or_default();
    if let Some(declaration) = function.declaration {
        family.declarations.insert(declaration);
    }
    if let Some(instance) = function.instance {
        family.instances.insert(instance);
        family.by_declaration.entry(function.declaration).or_default().insert(instance);
        family.signatures.insert(instance, host_callable_signature(function, owner));
    }
}

/// 实例冻结签名（形参表 + 返回类型）。
///
/// 声明槽位的 `AutoType`/`SelfType` `self` 按 owner 类型归一化，与单态化侧
/// `declared_param_type` 同一事实源；否则 imply 成员合同（`length(self)`）与
/// provider 显式形参（`host_length(value: Utf8Text)`）永远配不上。
fn host_callable_signature(function: &HirFunction, owner: Option<&ValkyrieType>) -> (Vec<ValkyrieType>, ValkyrieType) {
    let params = function
        .params
        .iter()
        .enumerate()
        .map(|(index, parameter)| match (&parameter.ty, index, owner) {
            (ValkyrieType::AutoType | ValkyrieType::r#SelfType, 0, Some(owner)) => owner.clone(),
            (ty, _, _) => ty.clone(),
        })
        .collect();
    (params, function.return_type.clone())
}

fn declaration_key(
    module: &HirModule,
    kind: DeclarationKind,
    namespace: &[String],
    owner: Option<&str>,
    name: &str,
    span: &SourceSpan,
    member_selector: Option<&compiler_types::compiler_input::MemberSelector>,
) -> DeclarationKey {
    DeclarationKey {
        dependency_key: module.dependency_key.clone(),
        source_path: declaration_source_path(module, span),
        namespace: namespace.to_vec(),
        kind,
        owner: owner.map(str::to_string),
        name: name.to_string(),
        member_selector: member_selector.cloned(),
    }
}

/// 声明所在源码文件路径：按 span 的 `SourceID` 回查 `diagnostic_sources` 表。
///
/// 这是与装配层库存和语义闭包**同一份** `source_path` 事实（两者都按 manifest 相对
/// 文件路径建档）；`module.source_path` 只是组内首文件，多文件组里按它派生键会把
/// 声明身份绑到文件顺序上，移动文件即漂移。合成 callable（lambda 等）不在文件表中，
/// 回落组首路径——它们不是绑定目标，精确匹配自然不命中，不得再按忽略路径的并集兜底。
fn declaration_source_path(module: &HirModule, span: &SourceSpan) -> String {
    module.diagnostic_sources.get(&span.source.version_id).cloned().unwrap_or_else(|| module.source_path.clone())
}

fn namespace_parts(namespace: &crate::compiler::types::NamePath) -> Vec<String> {
    namespace.parts().iter().map(|part| part.as_str().to_string()).collect()
}

/// `imply` 目标类型的聚合短名：与闭包 `imply_owner_name` 保持同一事实来源。
///
/// 声明绑定阶段会把可解析的目标冻结为 `Nominal { declaration }`（`bind_declared_nominal_types`），
/// 短名不再留在类型表达式里；此时按冻结的 `ItemId` 从模块本地声明表与导入语义导出中恢复
/// 声明短名（与 HIR `impl_self_owner` / `lookup_owner_generics_by_declaration` 同一查找事实源）。
/// 未登记的 `ItemId` 返回 None，不做按名猜测。
fn target_owner_name<'a>(module: &'a HirModule, ty: &'a ValkyrieType) -> Option<&'a str> {
    match ty {
        ValkyrieType::Named(name) => Some(name.as_str()),
        ValkyrieType::Apply(base, _) => target_owner_name(module, base),
        ValkyrieType::Nominal { declaration, .. } => declared_owner_name(module, *declaration),
        // 停线清理：QualifiedPath 不得在 host_bindings 阶段参与 owner 猜测
        // （短名 fallback 违反架构合同）。无显式绑定则返回 None。
        _ => None,
    }
}

/// 冻结声明身份 → 聚合声明短名：本地 structs/enums 优先，其次导入语义导出。
fn declared_owner_name(module: &HirModule, declaration: compiler_types::ItemId) -> Option<&str> {
    if let Some(structure) = module.structs.iter().find(|item| item.constructor_declaration == Some(declaration)) {
        return Some(structure.name.as_str());
    }
    if let Some(enum_def) = module.enums.iter().find(|item| item.declaration == Some(declaration)) {
        return Some(enum_def.name.as_str());
    }
    for export in &module.imported_semantic_exports {
        if let Some(structure) = export.structs.iter().find(|item| item.constructor_declaration == Some(declaration)) {
            return Some(structure.name.as_str());
        }
        if let Some(enum_def) = export.enums.iter().find(|item| item.declaration == Some(declaration)) {
            return Some(enum_def.name.as_str());
        }
    }
    None
}

/// 将 Resolver 选定的 host provider 绑定应用到已链接的 Semantic MIR，
/// 并在编译边界执行「已解析 callee」的 fail-closed 门禁。
///
/// `gated_out` 是 Resolver 记录的「provider 存在但被 feature gate 排除」诊断事实；
/// 门禁失败时据此指出缺的是哪个 feature，而不是凭空缺实现。
///
/// 返回实际生效的合同→provider 调用改写表；二次链接用它把依赖原件规范化到
/// 与消费模块副本相同的绑定后状态，才能逐字段核对同一冻结身份。
#[doc(hidden)]
pub fn apply_host_provider_bindings(
    module: &mut MirModule,
    dependency_mirs: &[MirModule],
    bindings: &[ResolvedHostProviderBinding],
    gated_out: &[CompilerGatedOutHostProvider],
) -> Result<BTreeMap<ItemInstanceId, ItemInstanceId>, ParseError> {
    let (remaps, retired_contracts) =
        if bindings.is_empty() { (BTreeMap::new(), BTreeSet::new()) } else { remap_bound_host_contracts(module, dependency_mirs, bindings)? };
    // 门禁必须在合同族退役之前执行：先退役会删掉未配对合同的 `external_calls`，
    // 门禁就失去合同身份，可达调用会变成后端悬空调用而不是结构化失败。
    enforce_resolved_host_contract_bindings(module, gated_out, bindings)?;
    retire_bound_host_contracts(module, &retired_contracts);
    Ok(remaps)
}

/// 编译边界门禁：已解析调用指向未绑定 provider 的 `[host_contract]` 即结构化失败。
///
/// 判据是 linked consumer 中的真实 callee，而不是源码闭包的保守超集：
/// 空 host 链接（`boundary == host` 且无平台标签、无定位片段）是无体合同
/// 降低后的唯一链接形态；provider 重映射完成后仍有 Call 指向该合同实例，
/// 说明实现来源缺失，禁止静默编码成空体或默认值。
/// 闭包提升但从未被可达代码调用的合同不在此失败——链接 BFS 不会把
/// 不可达成员与合同并入 consumer。
pub fn enforce_resolved_host_contract_bindings(
    module: &MirModule,
    gated_out: &[CompilerGatedOutHostProvider],
    bindings: &[ResolvedHostProviderBinding],
) -> Result<(), ParseError> {
    // 依赖组声明的 `[host_contract]` 不在 `external_calls` 里（依赖 MIR 不带宿主合同
    // 导入），只有 Resolver 记录的未配对事实知道它的身份；两条路径都必须参与门禁，
    // 否则可达调用会静默落到空合同体。
    let unpaired: BTreeMap<ItemInstanceId, &UnpairedHostContract> =
        bindings.iter().flat_map(|binding| binding.unpaired.iter()).map(|(instance, fact)| (*instance, fact)).collect();
    let unbound: BTreeMap<ItemInstanceId, &MirExternalCallContract> = module
        .external_calls
        .iter()
        .filter(|contract| {
            contract
                .links
                .iter()
                .any(|link| link.matches_boundary("host") && link.platform_tag.is_none() && link.locator_segments.is_empty())
        })
        .filter_map(|contract| contract.instance.map(|instance| (instance, contract)))
        .collect();
    if unpaired.is_empty() && unbound.is_empty() {
        return Ok(());
    }
    for function in &module.functions {
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let MirOperation::Call { callee, arguments } = &instruction.kind {
                    for operand in std::iter::once(callee).chain(arguments.iter()) {
                        if let MirOperand::Callable(instance) = operand {
                            if let Some(fact) = unpaired.get(instance) {
                                return Err(ParseError::Invalid {
                                    message: format!("{}; function `{}`", unpaired_contract_message(fact, *instance), function.symbol),
                                    span: None,
                                });
                            }
                            let Some(contract) = unbound.get(instance)
                            else {
                                continue;
                            };
                            return Err(ParseError::Invalid {
                                message: format!("{}; function `{}`", unbound_contract_message(contract, *instance, gated_out), function.symbol),
                                span: None,
                            });
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// 渲染 unbound-contract 门禁失败：合同与实例身份之外，若 Resolver 记录了
/// 「provider 存在但被 feature gate 排除」的事实，逐条指出被排除的 provider
/// 与其要求的 feature，给出可操作的修复面（启用 feature），而非凭空缺实现。
fn unbound_contract_message(
    contract: &MirExternalCallContract,
    instance: ItemInstanceId,
    gated_out: &[CompilerGatedOutHostProvider],
) -> String {
    let contract_name = contract.symbol.parts().iter().map(|part| part.as_str()).collect::<Vec<_>>().join("::");
    let base = format!("host contract `{contract_name}` (instance `{instance}`) has a resolved call but no host provider is bound");
    let mut details = Vec::new();
    let exclusions = gated_out.iter().filter(|exclusion| exclusion.contract == contract_name).collect::<Vec<_>>();
    if !exclusions.is_empty() {
        details.push(
            exclusions
                .iter()
                .map(|exclusion| format!("provider `{}` is gated out: feature `{}` is not enabled", exclusion.provider, exclusion.feature))
                .collect::<Vec<_>>()
                .join("; "),
        );
    }
    if details.is_empty() {
        return base;
    }
    format!("{base}; {}", details.join("; "))
}

/// 渲染「可达调用指向未配对合同」的失败：合同全名与实例身份之外，同时打出
/// 合同侧签名与 provider 族的闭合签名，让日志本身自证是签名漂移，
/// 而不是“host 通道从未实例化”。
fn unpaired_contract_message(fact: &UnpairedHostContract, instance: ItemInstanceId) -> String {
    let provider_signatures = if fact.provider_signatures.is_empty() {
        "none".to_string()
    }
    else {
        fact.provider_signatures.iter().map(render_host_signature).collect::<Vec<_>>().join(", ")
    };
    format!(
        "host contract `{}` (instance `{instance}`) has a resolved call but no host provider is bound; \
         contract signature `{}` has no same-signature closed instance of provider `{}` (provider closed signatures: {provider_signatures})",
        declaration_full_name(&fact.contract_declaration),
        render_host_signature(&fact.contract_signature),
        declaration_full_name(&fact.provider_declaration),
    )
}

/// 声明全名：namespace + owner + name，供诊断使用（编码身份不适合人读）。
fn declaration_full_name(key: &DeclarationKey) -> String {
    let mut parts: Vec<&str> = key.namespace.iter().map(String::as_str).collect();
    if let Some(owner) = key.owner.as_deref() {
        parts.push(owner);
    }
    parts.push(key.name.as_str());
    parts.join("::")
}

fn render_host_signature(signature: &(Vec<ValkyrieType>, ValkyrieType)) -> String {
    format!("micro({}) -> {}", signature.0.iter().map(display_type).collect::<Vec<_>>().join(", "), display_type(&signature.1))
}

/// 按 Resolver 绑定把合同调用逐对重映射到 provider，并安装 provider 定义/导入。
///
/// 合同身份覆盖整个实例族：闭合实例按签名配对重定向到 provider 闭合副本，
/// 族内全部合同体与导入（声明体与实例化副本）一并退役，不得留下进入后端的孤儿。
/// 返回实际生效的合同→provider 改写表与待退役合同实例集；退役必须等
/// `enforce_resolved_host_contract_bindings` 裁决完 still-called 合同之后执行。
fn remap_bound_host_contracts(
    module: &mut MirModule,
    dependency_mirs: &[MirModule],
    bindings: &[ResolvedHostProviderBinding],
) -> Result<(BTreeMap<ItemInstanceId, ItemInstanceId>, BTreeSet<ItemInstanceId>), ParseError> {
    let modules: Vec<&MirModule> = std::iter::once(&*module).chain(dependency_mirs.iter()).collect();
    let mut plans = Vec::new();

    // provider 只在合同**真的被调用**时安装：源码闭包里的声明/未调用导入本身不算
    // 需求。否则一个声明了但从未调用的宿主合同（如 Windows 控制台）会连坐它
    // 自己的 provider 体，把 provider 体内的未绑定合同变成无关构建失败。
    // 从已链接模块的真实调用点出发求闭包；安装的 provider 体内部的调用会把
    // 下一层绑定一并拉入，直到不再增长。
    let mut called = collect_called_instances(module.functions.iter());
    // 调用闭包必须沿被调函数体继续展开：provider 可能经依赖侧 helper 间接调用
    // 下一层宿主合同，只扫描直接 callee 会把这类合同留到二次链接才暴露。
    let mut scanned = BTreeSet::new();
    let mut pending = called.iter().copied().collect::<Vec<_>>();
    while let Some(instance) = pending.pop() {
        extend_called_closure(instance, &modules, &mut called, &mut scanned, &mut pending);
    }
    let mut selected = vec![false; bindings.len()];
    loop {
        let mut changed = false;
        for (index, binding) in bindings.iter().enumerate() {
            if selected[index] || !binding.contract_instances.iter().any(|instance| called.contains(instance)) {
                continue;
            }
            selected[index] = true;
            changed = true;
            for provider_instance in binding.provider_pairs.values() {
                if let Some(function) = find_function(&modules, *provider_instance) {
                    let callees = collect_called_instances(std::iter::once(function));
                    for callee in callees {
                        if called.insert(callee) {
                            pending.push(callee);
                        }
                    }
                    while let Some(instance) = pending.pop() {
                        extend_called_closure(instance, &modules, &mut called, &mut scanned, &mut pending);
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    for (index, binding) in bindings.iter().enumerate() {
        if !selected[index] {
            continue;
        }
        let mut provider_functions = Vec::new();
        for provider_instance in binding.provider_pairs.values() {
            if !callable_present(&modules, *provider_instance) {
                return Err(ParseError::Invalid {
                    message: format!("host provider `{}` 未在源码闭包中定义", provider_instance), span: None
                });
            }
            let found = modules.iter().enumerate().find_map(|(module_index, dependency)| {
                dependency
                    .functions
                    .iter()
                    .find(|function| function.instance == Some(*provider_instance))
                    .cloned()
                    .map(|function| (module_index, function))
            });
            if let Some((module_index, mut function)) = found {
                // provider 体副本携带来源模块的本地聚合身份；安装进消费模块前必须
                // 按来源模块 remap 归一到消费模块已冻结的全局 sum/variant/名义身份，
                // 否则后续链接会把它指到另一个声明（SMIR006 undeclared variant）。
                if module_index != 0 {
                    super::link::remap_installed_provider_aggregates(module, dependency_mirs, module_index, &mut function)?;
                }
                provider_functions.push((*provider_instance, function));
            }
        }
        plans.push(PlannedBinding {
            contract_instances: binding.contract_instances.clone(),
            pairs: binding.provider_pairs.clone(),
            provider_functions,
        });
    }

    // 先完成全部合同的身份映射校验，再安装 provider 定义；冲突绑定不得留下部分副作用。
    let mut remaps = BTreeMap::<ItemInstanceId, ItemInstanceId>::new();
    for plan in &plans {
        for (contract_instance, provider_instance) in &plan.pairs {
            if contract_instance == provider_instance {
                continue;
            }
            if let Some(previous) = remaps.insert(*contract_instance, *provider_instance)
                && previous != *provider_instance
            {
                return Err(ParseError::Invalid { message: "host contract 不能同时绑定到多个 provider".into(), span: None });
            }
        }
    }

    // provider 的外部导入合同：无体 provider 由目标指令实现，其链接事实在依赖模块的
    // external_calls 里。重映射会移除原合同导入，必须把 provider 自己的导入合同
    // 一并迁入消费模块，否则调用既无定义也无导入。
    let selected_provider_instances = plans.iter().flat_map(|plan| plan.pairs.values().copied()).collect::<BTreeSet<_>>();
    let provider_imports = modules
        .iter()
        .flat_map(|dependency| dependency.external_calls.iter())
        .filter(|contract| contract.instance.is_some())
        .filter(|contract| selected_provider_instances.contains(&contract.instance.expect("provider import instance")))
        .map(|contract| (contract.instance.expect("provider import instance"), contract.clone()))
        .collect::<BTreeMap<ItemInstanceId, MirExternalCallContract>>();

    for plan in &plans {
        let defined = plan.provider_functions.iter().map(|(instance, _)| *instance).collect::<BTreeSet<_>>();
        for (provider_instance, provider_function) in &plan.provider_functions {
            install_provider_definition(module, *provider_instance, provider_function.clone())?;
        }
        for provider_instance in plan.pairs.values() {
            if defined.contains(provider_instance) {
                continue;
            }
            if let Some(contract) = provider_imports.get(provider_instance) {
                install_provider_import(module, contract)?;
            }
        }
    }

    if remaps.is_empty() {
        return Ok((remaps, BTreeSet::new()));
    }

    for function in &mut module.functions {
        remap_call_targets(function, &remaps);
    }

    // 退役整个绑定合同族（不只配对成功的实例）：开放声明级合同若被 BFS 拉入，
    // 残留导入或定义同样会成为后端孤儿。退役本身延后到门禁之后执行。
    let retired_contracts = plans.iter().flat_map(|plan| plan.contract_instances.iter().copied()).collect();
    Ok((remaps, retired_contracts))
}

/// 退役绑定合同族：门禁已确认没有 still-called 的未配对合同后才可执行。
fn retire_bound_host_contracts(module: &mut MirModule, retired_contracts: &BTreeSet<ItemInstanceId>) {
    for contract_instance in retired_contracts {
        module.callable_symbols.remove(contract_instance);
        module.external_calls.retain(|contract| contract.instance != Some(*contract_instance));
        // 合同体退役（含实例化副本）：调用已全部重映射到 provider 后，合同实现不再
        // 有任何调用身份；链接 BFS 在重映射之前已把合同体与铸造副本拉入 linked 模块，
        // 若不在此移除，它们将作为孤儿定义留在模块中并进入后端校验（其聚合字段指令
        // 与 provider 表示不一致即被拒绝）。
        module.functions.retain(|function| function.instance != Some(*contract_instance));
        // 出口/入口根同样不能继续引用已退役合同：否则后续依赖链接以这些根做可达 BFS，
        // 会把依赖原件里的合同声明体重新拉回最终模块，后端随后把无体合同当可执行函数降级。
        module.exports.retain(|export| export.instance != Some(*contract_instance));
        module.entries.retain(|entry| entry.instance != Some(*contract_instance));
    }
}

fn find_function<'a>(modules: &[&'a MirModule], instance: ItemInstanceId) -> Option<&'a MirFunction> {
    modules.iter().flat_map(|module| module.functions.iter()).find(|function| function.instance == Some(instance))
}

/// 收集函数体内全部作为 callee 或实参出现的可调用实例身份。
fn collect_called_instances<'a>(functions: impl IntoIterator<Item = &'a MirFunction>) -> BTreeSet<ItemInstanceId> {
    let mut called = BTreeSet::new();
    for function in functions {
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let MirOperation::Call { callee, arguments } = &instruction.kind {
                    for operand in std::iter::once(callee).chain(arguments.iter()) {
                        if let MirOperand::Callable(instance) = operand {
                            called.insert(*instance);
                        }
                    }
                }
            }
        }
    }
    called
}

/// 沿被调函数体继续展开调用闭包：把 `instance` 体内的直接 callee 并入 `called`，
/// 新出现的实例压入 `pending` 继续扫描；每个实例只扫一次。
fn extend_called_closure(
    instance: ItemInstanceId,
    modules: &[&MirModule],
    called: &mut BTreeSet<ItemInstanceId>,
    scanned: &mut BTreeSet<ItemInstanceId>,
    pending: &mut Vec<ItemInstanceId>,
) {
    if !scanned.insert(instance) {
        return;
    }
    let Some(function) = find_function(modules, instance)
    else {
        return;
    };
    for callee in collect_called_instances(std::iter::once(function)) {
        if called.insert(callee) {
            pending.push(callee);
        }
    }
}

fn callable_present(modules: &[&MirModule], instance: ItemInstanceId) -> bool {
    modules.iter().any(|module| {
        module.functions.iter().any(|function| function.instance == Some(instance))
            || module.external_calls.iter().any(|contract| contract.instance == Some(instance))
    })
}

fn install_provider_definition(
    module: &mut MirModule,
    provider_instance: ItemInstanceId,
    provider_function: MirFunction,
) -> Result<(), ParseError> {
    if module.functions.iter().any(|function| function.instance == Some(provider_instance)) {
        let symbol = format!("{}#{}", provider_function.display_symbol, provider_instance.index());
        module.register_callable_symbol(provider_instance, symbol).map_err(|e| ParseError::Invalid { message: e, span: None })?;
        return Ok(());
    }
    module.functions.push(provider_function.clone());
    let symbol = format!("{}#{}", provider_function.display_symbol, provider_instance.index());
    module.register_callable_symbol(provider_instance, symbol).map_err(|e| ParseError::Invalid { message: e, span: None })?;
    Ok(())
}

/// 把无体 provider 的外部导入合同迁入消费模块。
///
/// provider 没有函数体时，其目标绑定（`[wasm_operator]` / `[ovm_operator]` 等）只以外部导入
/// 合同存在；重映射移除原合同后，消费模块必须持有 provider 自己的合同身份，
/// 后端才能按已绑定的目标编码调用。
fn install_provider_import(module: &mut MirModule, contract: &MirExternalCallContract) -> Result<(), ParseError> {
    let instance = contract.instance.expect("provider import instance");
    if !module.external_calls.contains(contract) {
        module.external_calls.push(contract.clone());
    }
    let symbol = crate::compiler::hir::symbols::stable_symbol_key(&contract.symbol);
    let symbol = format!("{symbol}#{}", instance.index());
    module.register_callable_symbol(instance, symbol).map_err(|detail| ParseError::Invalid { message: detail, span: None })
}

/// 按合同→provider 改写表重写函数体内的 Call 目标。
///
/// 链接器在二次链接核对 installed 副本合同时复用同一改写事实，不得旁路复制逻辑。
pub(super) fn remap_call_targets(function: &mut MirFunction, remaps: &BTreeMap<ItemInstanceId, ItemInstanceId>) {
    for block in &mut function.blocks {
        for instruction in &mut block.instructions {
            if let MirOperation::Call { callee, arguments } = &mut instruction.kind {
                if let MirOperand::Callable(instance) = callee {
                    if let Some(target) = remaps.get(instance) {
                        *callee = MirOperand::Callable(*target);
                    }
                }
                for argument in arguments {
                    if let MirOperand::Callable(instance) = argument {
                        if let Some(target) = remaps.get(instance) {
                            *argument = MirOperand::Callable(*target);
                        }
                    }
                }
            }
        }
    }
}

/// 为单态化固定点播种泛型 `[host_provider]` 的具体代入请求。
///
/// 返回「合同声明下标 → provider 声明下标」映射：合同调用点的具体代入同时
/// 决定 provider 实例签名，`instantiate_generic_callables` 据此在铸造合同
/// 闭合副本的同一固定点铸造 provider 的闭合副本；provider 体内的宿主导入
/// 调用随之闭合，合同与实现共用同一条实例化路径。只覆盖两侧均为单一声明
/// 身份的绑定，歧义留给 [`resolve_host_provider_bindings`] 结构化拒绝；
/// 非泛型 provider 无需播种（声明级实例本身闭合，配对直接命中）。
pub fn host_provider_instantiation_seeds(
    hirs: &[HirModule],
    bindings: &[CompilerHostProviderBinding],
) -> Result<BTreeMap<u32, u32>, ParseError> {
    if bindings.is_empty() {
        return Ok(BTreeMap::new());
    }
    let hirs = hirs.iter().collect::<Vec<_>>();
    let instances = host_callable_instances(&hirs)?;
    let mut seeds = BTreeMap::new();
    for binding in bindings {
        let contract_family = family_by_binding_key(&instances, &binding.contract);
        let provider_family = family_by_binding_key(&instances, &binding.provider);
        if contract_family.declarations.len() != 1 || provider_family.declarations.len() != 1 {
            continue;
        }
        let contract_declaration = *contract_family.declarations.iter().next().expect("single contract declaration");
        let provider_declaration = *provider_family.declarations.iter().next().expect("single provider declaration");
        seeds.insert(contract_declaration.index(), provider_declaration.index());
    }
    Ok(seeds)
}

/// 物化可达性门的 host provider 根：Resolver 选定 `[host_provider]` 绑定的
/// callable 声明身份集合。
///
/// 与 [`resolve_host_provider_bindings`] 共用同一族查找事实源（只允许声明键精确
/// 命中）。provider 体必须物化：合同重映射在链接边界要求 provider 实例存在于 MIR，
/// 否则报「host provider 未在源码闭包中定义」。
pub fn host_provider_root_declarations(hirs: &[&HirModule], bindings: &[CompilerHostProviderBinding]) -> Result<BTreeSet<ItemId>, ParseError> {
    if bindings.is_empty() {
        return Ok(BTreeSet::new());
    }
    let instances = host_callable_instances(hirs)?;
    let mut roots = BTreeSet::new();
    for binding in bindings {
        if let Some(family) = instances.get(&binding.provider) {
            roots.extend(family.declarations.iter().copied());
        }
    }
    Ok(roots)
}
