//! Semantic MIR 的实例身份链接边界。
//!
//! 链接器只接受前端已经冻结的 ItemInstanceId 闭包，不从名称或布局补造身份。

use std::{
    collections::{BTreeMap, BTreeSet},
};

use crate::compiler::{
    mir::{MirExternalCallContract, MirFunction, MirModule, MirOperand, MirOperation, MirStruct, MirSumDeclaration},
    syntax::surface::ParseError,
};
use compiler_types::{FieldId, ItemInstanceId, LayoutId, NominalInstanceId};
use crate::compiler::valkyrie_mir::layout::{AggregateLayout, AggregateLayoutPlan};
use crate::compiler::valkyrie_mir::types::{FunctionType, SemanticType, WitnessObject};

use super::{
    context::CompilerGatedOutHostProvider,
    host_bindings::{ResolvedHostProviderBinding, unbound_contract_message, unpaired_contract_message},
};

/// Link a dependency closure whose callables already have frozen identities.
#[doc(hidden)]
pub fn link_reachable_dependency_mir(consumer: &mut MirModule, dependencies: &[MirModule]) -> Result<(), ParseError> {
    link_bound_program(consumer, dependencies, &[], &[], &[])
}

/// Resolve each callable edge before traversing it. A selected provider's
/// default body and helpers are not roots; independently reached helpers still
/// enter the program and are validated against the selected representation.
pub(crate) fn link_bound_program(
    consumer: &mut MirModule,
    dependencies: &[MirModule],
    bindings: &[ResolvedHostProviderBinding],
    gated_out: &[CompilerGatedOutHostProvider],
    additional_roots: &[ItemInstanceId],
) -> Result<(), ParseError> {
    let (structs, sum_types, remaps) = freeze_aggregate_identities(consumer, dependencies)?;
    let aggregate_layouts = merge_aggregate_layouts(consumer, dependencies)?;
    let mut definitions = BTreeMap::<ItemInstanceId, (usize, &MirFunction)>::new();
    let mut imports = BTreeMap::new();
    for (module_index, module) in std::iter::once(&*consumer).chain(dependencies).enumerate() {
        if !std::sync::Arc::ptr_eq(&module.type_identities, &consumer.type_identities)
            && module.type_identities != consumer.type_identities
        {
            return Err(link_error("dependency linking requires one frozen compiler type table"));
        }
        for body in &module.functions {
            let instance = body.instance.ok_or_else(|| link_error(format!("function {} has no instance identity", body.display_symbol)))?;
            if body.declaration.is_none() {
                return Err(link_error(format!("function {} has no declaration identity", body.display_symbol)));
            }
            if let Some((_, previous)) = definitions.insert(instance, (module_index, body)) {
                return Err(link_error(format!("duplicate definition of {instance}: {} and {}", previous.display_symbol, body.display_symbol)));
            }
        }
        for contract in &module.external_calls {
            let instance = contract.instance.ok_or_else(|| link_error("import has no instance identity"))?;
            if contract.declaration.is_none() {
                return Err(link_error(format!("import {instance} has no declaration identity")));
            }
            if let Some(previous) = imports.insert(instance, contract)
                && previous != contract
            {
                return Err(link_error(format!("conflicting imports for {instance}")));
            }
        }
    }
    let mut by_contract = BTreeMap::new();
    for binding in bindings {
        for &contract in &binding.contract_instances {
            if by_contract.insert(contract, binding).is_some() {
                return Err(link_error(format!("multiple provider bindings for {contract}")));
            }
        }
    }

    let mut pending: Vec<_> = consumer.exports.iter().filter_map(|export| export.instance)
        .chain(consumer.entries.iter().filter_map(|entry| entry.instance)).map(|root| (root, None)).collect();
    if pending.is_empty() {
        // A module without an executable surface still uses its own bodies as roots.
        pending.extend(consumer.functions.iter().filter_map(|body| body.instance)
            .filter(|id| !by_contract.contains_key(id)).map(|id| (id, None)));
    }
    pending.extend(additional_roots.iter().map(|&root| (root, None)));
    // Synthetic callable identities (currently singleton accessors) are
    // preserved independently of materialized body and import symbols.
    let mut symbols = consumer.callable_symbols.iter().filter(|(id, _)| !definitions.contains_key(id) && !imports.contains_key(id))
        .map(|(&id, name)| (id, name.clone())).collect::<BTreeMap<_, _>>();
    let mut occupied_symbols = symbols.values().cloned().collect::<BTreeSet<_>>();
    let mut functions = Vec::new();
    let mut external_calls = Vec::new();
    let mut visited = BTreeSet::new();
    while let Some((instance, caller)) = pending.pop() {
        if !visited.insert(instance) {
            continue;
        }
        if by_contract.contains_key(&instance) {
            return Err(link_error(format!("selected contract {instance} has no guest body at this root")));
        }
        if let Some(&(module_index, function)) = definitions.get(&instance) {
            let mut body = function.clone();
            remap_function_aggregates(&mut body, &remaps[module_index])?;
            for block in &mut body.blocks {
                for instruction in &mut block.instructions {
                    let mut bind = |target: &mut ItemInstanceId| -> Result<(), ParseError> {
                        if let Some(binding) = by_contract.get(target) {
                            let original = *target;
                            *target = *binding.provider_pairs.get(&original).ok_or_else(|| {
                                let detail = binding.unpaired.get(&original).map(|fact| unpaired_contract_message(fact, original))
                                    .unwrap_or_else(|| format!("selected contract {original} has no closed provider instance"));
                                link_error(format!("{detail}; function {}", function.display_symbol))
                            })?;
                        }
                        pending.push((*target, Some(function.display_symbol.as_str())));
                        Ok(())
                    };
                    match &mut instruction.kind {
                        MirOperation::Call { callee, arguments } => {
                            for operand in std::iter::once(callee).chain(arguments) {
                                if let MirOperand::Callable(target) = operand {
                                    bind(target)?;
                                }
                            }
                        }
                        MirOperation::LoadFunctionRef { instance, .. } => bind(instance)?,
                        MirOperation::ArrayFromElements { constructor: Some(instance), .. } => {
                            pending.push((*instance, Some(function.display_symbol.as_str())));
                        }
                        _ => {}
                    }
                }
            }
            let symbol = if module_index == 0 {
                consumer.callable_symbols.get(&instance).cloned().unwrap_or_else(|| function.display_symbol.clone())
            } else {
                format!("{}#{}", function.display_symbol, instance.index())
            };
            register_linked_callable_symbol(&mut symbols, &mut occupied_symbols, instance, symbol).map_err(link_error)?;
            functions.push(body);
        } else if let Some(&contract) = imports.get(&instance) {
            if is_unbound_host_contract(contract) {
                return Err(link_error(format!("{}; function {}", unbound_contract_message(contract, instance, gated_out), caller.unwrap_or("<root>"))));
            }
            let symbol = consumer.callable_symbols.get(&instance).cloned().unwrap_or_else(|| {
                format!("{}#{}", crate::compiler::hir::symbols::stable_symbol_key(&contract.symbol), instance.index())
            });
            register_linked_callable_symbol(&mut symbols, &mut occupied_symbols, instance, symbol).map_err(link_error)?;
            external_calls.push(contract.clone());
        } else if !symbols.contains_key(&instance) {
            return Err(link_error(format!("callable {instance} has no body or explicit import; function {}", caller.unwrap_or("<root>"))));
        }
    }
    consumer.functions = functions;
    consumer.external_calls = external_calls;
    consumer.callable_symbols = symbols;
    consumer.structs = structs;
    consumer.sum_types = sum_types;
    consumer.aggregate_layouts = aggregate_layouts;
    Ok(())
}

fn is_unbound_host_contract(contract: &MirExternalCallContract) -> bool {
    contract.links.iter().any(|link| link.matches_boundary("host") && link.platform_tag.is_none() && link.locator_segments.is_empty())
}

fn link_error(message: impl Into<String>) -> ParseError {
    ParseError::Invalid { message: message.into(), span: None }
}

/// Register a linked symbol without scanning all previously installed instances.
fn register_linked_callable_symbol(
    symbols: &mut BTreeMap<ItemInstanceId, String>,
    occupied_symbols: &mut BTreeSet<String>,
    instance: ItemInstanceId,
    symbol: String,
) -> Result<(), String> {
    if let Some(previous) = symbols.get(&instance) {
        return if previous == &symbol { Ok(()) } else { Err(format!("callable identity `{instance}` 对应多个 ABI 标签")) };
    }
    if !occupied_symbols.insert(symbol.clone()) {
        return Err(format!("callable ABI 标签 `{symbol}` 重复（已登记标签 `{symbol}`）"));
    }
    symbols.insert(instance, symbol);
    Ok(())
}

/// 把入口组的公开表面并入唯一程序模块。
///
/// 程序模块是全部入口组共同的链接根宿主。合并只按已冻结的合同身份进行：
/// 同一实例的导出/入口必须完全一致；同一片段身份只允许 union；片段
/// 入口 operation 或导出名冲突必须失败，不能择一覆盖。
#[doc(hidden)]
pub fn merge_entry_group_surface(consumer: &mut MirModule, entry: &MirModule) -> Result<(), crate::compiler::syntax::surface::ParseError> {
    for contract in &entry.exports {
        match consumer.exports.iter().find(|existing| existing.instance == contract.instance) {
            Some(existing) if existing != contract => {
                return Err(ParseError::Invalid { message: format!("入口组导出合同冲突: `{}`", contract.symbol), span: None });
            }
            Some(_) => {}
            None => consumer.exports.push(contract.clone()),
        }
    }
    for contract in &entry.entries {
        match consumer.entries.iter().find(|existing| existing.instance == contract.instance) {
            Some(existing) if existing != contract => {
                return Err(ParseError::Invalid { message: format!("入口组入口合同冲突: `{}`", contract.symbol), span: None });
            }
            Some(_) => {}
            None => consumer.entries.push(contract.clone()),
        }
    }
    for fragment in &entry.semantic_fragments {
        let Some(existing) = consumer.semantic_fragments.iter_mut().find(|existing| existing.id == fragment.id)
        else {
            consumer.semantic_fragments.push(fragment.clone());
            continue;
        };
        for operation in &fragment.exported_operations {
            if !existing.exported_operations.contains(operation) {
                existing.exported_operations.push(*operation);
            }
        }
        for (instance, name) in &fragment.export_names {
            if let Some(previous) = existing.export_names.insert(*instance, name.clone())
                && previous != *name
            {
                return Err(ParseError::Invalid { message: format!("片段 `{}` 的导出名冲突", fragment.id), span: None });
            }
        }
        for (instance, name) in &fragment.export_annotations {
            if let Some(previous) = existing.export_annotations.insert(*instance, name.clone())
                && previous != *name
            {
                return Err(ParseError::Invalid { message: format!("片段 `{}` 的导出注解名冲突", fragment.id), span: None });
            }
        }
        match (existing.entry_operation, fragment.entry_operation) {
            (Some(previous), Some(next)) if previous != next => {
                return Err(ParseError::Invalid { message: format!("片段 `{}` 包含多个入口 operation", fragment.id), span: None });
            }
            (None, Some(next)) => existing.entry_operation = Some(next),
            _ => {}
        }
        existing.requires_suspend |= fragment.requires_suspend;
    }
    Ok(())
}

/// 按 declaration identity / 合成结构键合并依赖的聚合布局；外部测试入口。
#[doc(hidden)]
pub fn merge_aggregate_layouts(consumer: &MirModule, dependencies: &[MirModule]) -> Result<AggregateLayoutPlan, ParseError> {
    let mut merged = consumer.aggregate_layouts.clone();
    let mut merged_layout_positions = BTreeMap::new();
    for (position, layout) in merged.layouts.iter().enumerate() {
        merged_layout_positions.entry(layout.id).or_insert(position);
    }
    for module in dependencies {
        let mut layout_owners = BTreeMap::new();
        for (&declaration, &layout) in &module.aggregate_layouts.declaration_to_layout {
            layout_owners.entry(layout).or_insert(declaration);
        }
        let mut local_to_merged = BTreeMap::new();
        let mut next_id = merged.layouts.iter().map(|layout| layout.id).max().unwrap_or(0).saturating_add(1);
        for layout in &module.aggregate_layouts.layouts {
            let owner = layout_owners.get(&layout.id).copied();
            let existing_id = match owner {
                Some(item) => merged.declaration_to_layout.get(&item).copied(),
                None => layout.key.as_ref().and_then(|key| merged.synthetic_layouts.get(key).copied()),
            };
            if owner.is_none() && layout.key.is_none() {
                return Err(ParseError::Invalid {
                    message: format!("布局 `{}` 缺少 declaration identity，禁止按名合并", layout_diagnostic_label(layout)),
                    span: None,
                });
            }
            let merged_id = match existing_id {
                Some(id) => id,
                None => {
                    let id = next_id;
                    next_id = next_id.saturating_add(1);
                    id
                }
            };
            local_to_merged.insert(layout.id, merged_id);
        }
        for layout in &module.aggregate_layouts.layouts {
            let merged_id = local_to_merged.get(&layout.id).copied().ok_or_else(|| ParseError::Invalid {
                message: format!("布局 `{}` 本地身份未登记", layout_diagnostic_label(layout)),
                span: None,
            })?;
            let normalized = normalize_layout_references(layout, &local_to_merged)?;
            if let Some(&position) = merged_layout_positions.get(&merged_id) {
                let existing = &merged.layouts[position];
                if layout_contract_differs(existing, &normalized) {
                    let label = match layout.key.as_ref() {
                        Some(key) => format!("布局键 `{key:?}`"),
                        None => format!("布局 `{}`", layout_diagnostic_label(layout)),
                    };
                    return Err(ParseError::Invalid { message: format!("{label} 合同冲突"), span: None });
                }
                continue;
            }
            let owner = layout_owners.get(&layout.id).copied();
            let mut copied = normalized;
            copied.id = merged_id;
            if let Some(item) = owner {
                // 只按声明身份合并；名称或物理形状相同不能补出语义身份。
                if merged.declaration_to_layout.insert(item, merged_id).is_some() {
                    return Err(ParseError::Invalid {
                        message: format!("布局 `{}` declaration identity 重复", layout_diagnostic_label(layout)),
                        span: None,
                    });
                }
                if copied.storage == compiler_types::layout::StorageKind::Value {
                    merged.value_type_declarations.insert(item);
                }
            }
            else if let Some(key) = layout.key.clone() {
                if merged.synthetic_layouts.insert(key, merged_id).is_some() {
                    return Err(ParseError::Invalid { message: format!("布局键 `{:?}` 重复", layout.key), span: None });
                }
            }
            merged_layout_positions.insert(merged_id, merged.layouts.len());
            merged.layouts.push(copied);
        }
    }
    Ok(merged)
}

fn layout_contract_differs(existing: &AggregateLayout, incoming: &AggregateLayout) -> bool {
    existing.storage != incoming.storage || existing.fields != incoming.fields
}

fn layout_diagnostic_label(layout: &AggregateLayout) -> String {
    if layout.namespace.is_empty() { layout.name.clone() } else { format!("{}.{}", layout.namespace, layout.name) }
}

/// 把依赖模块本地 `LayoutId` 重写为合并后的布局身份。
///
/// 布局 id 只在单个模块的 plan 内稠密有效，不是跨模块身份。链接后字段里的
/// `Nominal { layout }` 必须指向合并 plan 的身份：否则同一声明会因两边本地
/// 编号不同被误判成合同冲突，后端也会按错误身份解析嵌套字段。
fn normalize_layout_references(
    layout: &AggregateLayout,
    local_to_merged: &BTreeMap<LayoutId, LayoutId>,
) -> Result<AggregateLayout, ParseError> {
    let mut normalized = layout.clone();
    let label = layout_diagnostic_label(layout);
    for field in &mut normalized.fields {
        field.ty = remap_layout_references(&field.ty, local_to_merged, &label)?;
    }
    Ok(normalized)
}

fn remap_layout_references(ty: &SemanticType, local_to_merged: &BTreeMap<LayoutId, LayoutId>, label: &str) -> Result<SemanticType, ParseError> {
    let missing =
        |layout: LayoutId| ParseError::Invalid { message: format!("布局 `{label}` 字段类型引用未登记布局 #{layout}"), span: None };
    Ok(match ty {
        SemanticType::Nominal { layout, spelling } => {
            SemanticType::Nominal { layout: *local_to_merged.get(layout).ok_or_else(|| missing(*layout))?, spelling: spelling.clone() }
        }
        SemanticType::Apply(base, arguments) => SemanticType::Apply(
            Box::new(remap_layout_references(base, local_to_merged, label)?),
            arguments.iter().map(|argument| remap_layout_references(argument, local_to_merged, label)).collect::<Result<_, _>>()?,
        ),
        SemanticType::Function(function) => SemanticType::Function(Box::new(FunctionType {
            params: function.params.iter().map(|param| remap_layout_references(param, local_to_merged, label)).collect::<Result<_, _>>()?,
            return_type: remap_layout_references(&function.return_type, local_to_merged, label)?,
        })),
        SemanticType::Tuple(items) => {
            SemanticType::Tuple(items.iter().map(|item| remap_layout_references(item, local_to_merged, label)).collect::<Result<_, _>>()?)
        }
        SemanticType::Array(element) => SemanticType::Array(Box::new(remap_layout_references(element, local_to_merged, label)?)),
        SemanticType::FixedArray { element, length } => {
            SemanticType::FixedArray { element: Box::new(remap_layout_references(element, local_to_merged, label)?), length: *length }
        }
        SemanticType::TraitObject(witness) => SemanticType::TraitObject(WitnessObject {
            trait_path: witness.trait_path.clone(),
            type_arguments: witness
                .type_arguments
                .iter()
                .map(|argument| remap_layout_references(argument, local_to_merged, label))
                .collect::<Result<_, _>>()?,
        }),
        SemanticType::Nullable(inner) => SemanticType::Nullable(Box::new(remap_layout_references(inner, local_to_merged, label)?)),
        SemanticType::Union(items) => {
            SemanticType::Union(items.iter().map(|item| remap_layout_references(item, local_to_merged, label)).collect::<Result<_, _>>()?)
        }
        other => other.clone(),
    })
}

#[derive(Default)]
struct AggregateRemap {
    nominals: BTreeMap<NominalInstanceId, NominalInstanceId>,
    variants: BTreeMap<compiler_types::VariantId, compiler_types::VariantId>,
    fields: BTreeMap<FieldId, FieldId>,
}

fn same_struct_contract(left: &MirStruct, right: &MirStruct) -> bool {
    left.declaration.is_some()
        && left.declaration == right.declaration
        && left.generics == right.generics
        && left.is_value_type == right.is_value_type
        && left.host_provider_contract == right.host_provider_contract
        && left.fields.iter().map(|field| (&field.name, &field.ty)).eq(right.fields.iter().map(|field| (&field.name, &field.ty)))
}

fn same_sum_contract(left: &MirSumDeclaration, right: &MirSumDeclaration) -> bool {
    left.declaration.is_some()
        && left.declaration == right.declaration
        && left.is_unite == right.is_unite
        && left.generics == right.generics
        && left
            .variants
            .iter()
            .map(|variant| {
                (
                    &variant.name,
                    variant.tag,
                    &variant.result_type,
                    variant.fields.iter().map(|field| (&field.name, &field.ty)).collect::<Vec<_>>(),
                )
            })
            .eq(right.variants.iter().map(|variant| {
                (
                    &variant.name,
                    variant.tag,
                    &variant.result_type,
                    variant.fields.iter().map(|field| (&field.name, &field.ty)).collect::<Vec<_>>(),
                )
            }))
}

fn freeze_aggregate_identities(
    consumer: &MirModule,
    dependencies: &[MirModule],
) -> Result<(Vec<MirStruct>, Vec<MirSumDeclaration>, Vec<AggregateRemap>), ParseError> {
    let modules = std::iter::once(consumer).chain(dependencies).collect::<Vec<_>>();
    let mut global_structs: Vec<MirStruct> = Vec::new();
    let mut global_sums: Vec<MirSumDeclaration> = Vec::new();
    // 字段身份只由 HIR 注册阶段生产；链接器只校验跨模块副本一致，不得重新编号。
    let mut field_owners: BTreeMap<FieldId, String> = BTreeMap::new();
    let mut remaps = (0..modules.len()).map(|_| AggregateRemap::default()).collect::<Vec<_>>();
    // 第一遍先冻结全部结构体：sum 的全局 nominal 编号以完整结构体数为基址，
    // 不能依赖各模块处理到哪一步。否则首轮链接与二次链接（consumer 已含合并后
    // 的结构体）会为同一 sum 派生出不同编号，导致已迁移函数副本与依赖原件
    // 逐字段核对时误报重复定义。
    for (module_index, module) in modules.iter().enumerate() {
        let remap = &mut remaps[module_index];
        for declaration in &module.structs {
            let owner = struct_field_owner(declaration);
            if let Some(existing) =
                global_structs.iter().find(|existing| existing.declaration.is_some() && existing.declaration == declaration.declaration)
            {
                if !same_struct_contract(existing, declaration) {
                    return Err(ParseError::Invalid {
                        message: format!("聚合声明 `{}` 合同冲突", declaration.qualified_name()), span: None
                    });
                }
                remap.nominals.insert(declaration.nominal, existing.nominal);
                for (local, global) in declaration.fields.iter().zip(&existing.fields) {
                    if local.id != global.id {
                        return Err(ParseError::Invalid {
                            message: format!(
                                "聚合声明 `{}` 的字段身份不一致；local={}; global={}",
                                declaration.qualified_name(),
                                local.id,
                                global.id
                            ),
                            span: None,
                        });
                    }
                    claim_field_identity(&mut field_owners, local.id, &owner)?;
                    if remap.fields.insert(local.id, global.id).is_some() {
                        return Err(ParseError::Invalid {
                            message: format!("字段身份 `{}` 在模块 `{}` 中重复", local.id, module.name),
                            span: None,
                        });
                    }
                }
            }
            else {
                let nominal = NominalInstanceId::from_index(global_structs.len() as u32)
                    .ok_or_else(|| ParseError::Invalid { message: "NominalInstanceId 溢出".into(), span: None })?;
                let mut frozen = declaration.clone();
                frozen.nominal = nominal;
                remap.nominals.insert(declaration.nominal, nominal);
                for field in &frozen.fields {
                    claim_field_identity(&mut field_owners, field.id, &owner)?;
                    remap.fields.insert(field.id, field.id);
                }
                global_structs.push(frozen);
            }
        }
    }
    // 第二遍冻结 sum：全局 nominal 基址固定为完整结构体总数，各模块只按声明顺序
    // 去重和编号，保证重复链接时的冻结身份稳定。
    let sum_nominal_base = global_structs.len();
    for (module_index, module) in modules.iter().enumerate() {
        let remap = &mut remaps[module_index];
        for declaration in &module.sum_types {
            if let Some(existing) =
                global_sums.iter().find(|existing| existing.declaration.is_some() && existing.declaration == declaration.declaration)
            {
                if !same_sum_contract(existing, declaration) {
                    return Err(ParseError::Invalid { message: format!("sum 声明 `{}` 合同冲突", declaration.name), span: None });
                }
                remap.nominals.insert(declaration.nominal, existing.nominal);
                for (local_variant, global_variant) in declaration.variants.iter().zip(&existing.variants) {
                    let owner = sum_field_owner(declaration, local_variant);
                    remap.variants.insert(local_variant.id, global_variant.id);
                    for (local, global) in local_variant.fields.iter().zip(&global_variant.fields) {
                        if local.id != global.id {
                            return Err(ParseError::Invalid {
                                message: format!(
                                    "sum 声明 `{}` 变体 `{}` 的字段身份不一致；local={}; global={}",
                                    declaration.name, local_variant.name, local.id, global.id
                                ),
                                span: None,
                            });
                        }
                        claim_field_identity(&mut field_owners, local.id, &owner)?;
                        if remap.fields.insert(local.id, global.id).is_some() {
                            return Err(ParseError::Invalid {
                                message: format!("字段身份 `{}` 在模块 `{}` 中重复", local.id, module.name),
                                span: None,
                            });
                        }
                    }
                }
            }
            else {
                let mut frozen = declaration.clone();
                let global_nominal = NominalInstanceId::from_index((sum_nominal_base + global_sums.len()) as u32)
                    .ok_or_else(|| ParseError::Invalid { message: "NominalInstanceId 溢出".into(), span: None })?;
                remap.nominals.insert(declaration.nominal, global_nominal);
                frozen.nominal = global_nominal;
                for (variant_index, variant) in frozen.variants.iter_mut().enumerate() {
                    let global_variant = compiler_types::VariantId::from_index(
                        global_sums.iter().flat_map(|sum| sum.variants.iter()).count() as u32 + variant_index as u32,
                    )
                    .ok_or_else(|| ParseError::Invalid { message: "VariantId 溢出".into(), span: None })?;
                    let owner = sum_field_owner(declaration, variant);
                    remap.variants.insert(variant.id, global_variant);
                    variant.id = global_variant;
                    for field in &variant.fields {
                        claim_field_identity(&mut field_owners, field.id, &owner)?;
                        remap.fields.insert(field.id, field.id);
                    }
                }
                global_sums.push(frozen);
            }
        }
    }
    Ok((global_structs, global_sums, remaps))
}

fn struct_field_owner(declaration: &MirStruct) -> String {
    match declaration.declaration {
        Some(identity) => format!("struct#{identity}"),
        None => format!("anonymous:{}", declaration.qualified_name()),
    }
}

fn sum_field_owner(declaration: &MirSumDeclaration, variant: &crate::compiler::mir::MirSumVariant) -> String {
    match variant.declaration {
        Some(identity) => format!("variant#{identity}"),
        None => format!("sum:{}::{}", declaration.name, variant.name),
    }
}

fn claim_field_identity(owners: &mut BTreeMap<FieldId, String>, id: FieldId, owner: &str) -> Result<(), ParseError> {
    match owners.get(&id) {
        Some(existing) if existing == owner => Ok(()),
        Some(existing) => {
            Err(ParseError::Invalid { message: format!("字段身份 `{id}` 被 `{owner}` 与 `{existing}` 同时占用"), span: None })
        }
        None => {
            owners.insert(id, owner.to_string());
            Ok(())
        }
    }
}

fn remap_function_aggregates(function: &mut MirFunction, remap: &AggregateRemap) -> Result<(), ParseError> {
    for block in &mut function.blocks {
        for instruction in &mut block.instructions {
            match &mut instruction.kind {
                MirOperation::StructNew { nominal, fields } => {
                    *nominal = *remap
                        .nominals
                        .get(nominal)
                        .ok_or_else(|| ParseError::Invalid { message: "StructNew 引用了未冻结的名义身份".into(), span: None })?;
                    for (field, _) in fields {
                        *field = *remap
                            .fields
                            .get(field)
                            .ok_or_else(|| ParseError::Invalid { message: "StructNew 引用了未冻结的字段身份".into(), span: None })?;
                    }
                }
                MirOperation::FieldGet { field, .. } | MirOperation::FieldSet { field, .. } => {
                    *field = *remap
                        .fields
                        .get(field)
                        .ok_or_else(|| ParseError::Invalid { message: "字段操作引用了未冻结的字段身份".into(), span: None })?;
                }
                MirOperation::SumNew { nominal, variant, .. }
                | MirOperation::SumPayloadGet { nominal, variant, .. }
                | MirOperation::SumVariantIs { nominal, variant, .. } => {
                    *nominal = *remap
                        .nominals
                        .get(nominal)
                        .ok_or_else(|| ParseError::Invalid { message: "sum 操作引用了未冻结的名义身份".into(), span: None })?;
                    *variant = *remap
                        .variants
                        .get(variant)
                        .ok_or_else(|| ParseError::Invalid { message: "sum 操作引用了未冻结的 variant 身份".into(), span: None })?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}
