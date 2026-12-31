use std::collections::BTreeMap;

use compiler_types::{Identifier, ImportCapability, ImportIndex, QualifiedName};
use crate::compiler::valkyrie_mir::linked::{
    CanonicalPrimitiveType,
    EntryRecord,
    ExportRecord,
    ImportRecord,
    ItemInstanceRecord,
    LinkedSemanticProgram,
    NominalInstanceRecord,
    TypeRecord,
};

use crate::compiler::valkyrie_mir::pipeline::StructuredDiagnosticSet;

use crate::compiler::valkyrie_mir::{ValkyrieMir, ValkyrieMirProgram};

use crate::compiler::{mir::MirModule, types::hir::ValkyrieType};

use super::{
    errors::{canonical_error, ensure_instantiated_signature, error, error_without_module, type_id},
    fragments::canonical_fragments,
    identities::{
        AggregateDeclarations, canonical_type_kind, closed_host_representations, collect_aggregate_identities, collect_types, ensure_declaration_aggregate_types,
        intern_instance_field_types, intern_variant_record_types, is_array_index_valkyrie_type, register_aggregate_nominal_instances,
        register_sum_nominal_instances, validate_callable_identities,
    },
    lower::lower_function,
};

/// 从已完成 HIR/Semantic MIR 合同的模块生成 canonical 成功值；集成测试夹具。
#[doc(hidden)]
pub fn canonical_program_from_semantic_mir(module: &MirModule) -> Result<ValkyrieMirProgram, StructuredDiagnosticSet> {
    if !module.diagnostics.is_empty() {
        return Err(error(module, "CAN033", format!("Semantic MIR lowering 失败: {:?}", module.diagnostics)));
    }
    // witness 分派由 canonical `ValkyrieMirCallee::Witness` 承载稳定身份；
    // 具体 self 的消去与开放泛型的字典 ABI 由表示/目标层按合同决定。
    let mut type_values = collect_types(module)?;
    validate_callable_identities(module)?;
    // 实例级字段类型是 binder 代入的派生事实，前端类型表可能从未见过；先补齐身份，
    // 实例布局与字段记录才能引用它们。
    intern_instance_field_types(module, &mut type_values)?;
    // 多字段变体记录的类型身份（变体 ItemId + 枚举实参）与字段类型在 canonical 汇总前补齐；
    // 记录与聚合字段共用同一张 FieldRecord / 布局表。
    intern_variant_record_types(module, &mut type_values)?;
    // 泛型声明（generics 非空）的零实参 Nominal 是 backend 找到 declaration ItemId 的关键。
    // 虽然 type_identity_table 已登记，但跨模块合并或 std 依赖可能漏项；这里显式确保。
    ensure_declaration_aggregate_types(module, &mut type_values)?;
    // 变体记录与声明补全可能新引入 `Array<T>`；再跑一次实例字段/构造类型 intern，
    // 保证数组 owner 的 `Nominal{Array, [T]}` 类型事实也在 canonical 表中。
    intern_instance_field_types(module, &mut type_values)?;
    let host_provider_type_aliases = module
        .structs
        .iter()
        .filter_map(|structure| {
            let provider = structure.declaration?;
            let contract = structure.host_provider_contract?;
            let declaration_type_id = |item| {
                type_values.iter().find_map(|(ty, id)| match ty {
                    ValkyrieType::Nominal { declaration, arguments, .. }
                        if *declaration == item && arguments.is_empty() => Some(*id),
                    _ => None,
                })
            };
            Some((declaration_type_id(provider)?, declaration_type_id(contract)?))
        })
        .collect();
    let AggregateDeclarations { mut nominals, mut field_records, declaration_nominals } = collect_aggregate_identities(module, &type_values)?;
    let mut linked = LinkedSemanticProgram { module_name: module.name.clone(), ..LinkedSemanticProgram::default() };
    linked.link_sources = module
        .link_sources
        .iter()
        .map(|source| crate::compiler::valkyrie_mir::linked::LinkedLinkSource { path: source.path.clone(), source: source.source.clone() })
        .collect();
    let instance_arguments = module.functions.iter().map(|function| (function.instance, &function.instantiation_arguments))
        .chain(module.external_calls.iter().map(|import| (import.instance, &import.instantiation_arguments)));
    for (instance, arguments) in instance_arguments {
        let Some(instance) = instance.filter(|_| !arguments.is_empty()) else {
            continue;
        };
        let arguments = arguments.iter()
            .map(|ty| type_id(&type_values, ty))
            .collect::<Result<Vec<_>, _>>()?;
        linked.instance_type_arguments.insert(instance, arguments);
    }
    linked.host_provider_type_aliases = host_provider_type_aliases;
    linked.closed_host_representations = closed_host_representations(module, &type_values)?;
    linked.array_owner_declaration = module.array_owner_declaration.and_then(|owner| {
        type_values.iter().find_map(|(ty, id)| match ty {
            ValkyrieType::Nominal { declaration, arguments, .. } if *declaration == owner && arguments.is_empty() => Some(*id),
            _ => None,
        })
    });
    // `[primitive("…")]` 自举身份是 Valkyrie 的语言事实，不进入公共链接模型；
    // 结算结果随 `ValkyrieMirProgram` 一起交给目标计划阶段。
    let mut primitive_identities = BTreeMap::new();
    linked.aggregate_layouts = module.aggregate_layouts.clone();
    for (ty, id) in &type_values {
        if let Some(layout_id) = crate::compiler::mir::layout_id_for_type(ty, &module.aggregate_layouts) {
            linked.aggregate_layout_by_type.insert(*id, layout_id);
        }
    }
    for aggregate in &module.structs {
        let Some(declaration) = aggregate.declaration
        else {
            return Err(error_without_module("CAN023", format!("聚合 `{}` 缺少 declaration identity", aggregate.qualified_name())));
        };
        // 开放泛型声明没有单一物理布局：布局计划按同口径跳过。这里只为单态声明绑定
        // 布局与字段槽位；泛型实例的布局由实例化后的具体名义身份决定。
        if !aggregate.generics.is_empty() {
            continue;
        }
        let Some(layout_id) = linked.aggregate_layouts.declaration_to_layout.get(&declaration).copied()
        else {
            return Err(error_without_module("CAN023", format!("聚合 `{}` 缺少布局绑定", aggregate.qualified_name())));
        };
        linked.aggregate_layout_by_nominal.insert(aggregate.nominal, layout_id);
        let Some(layout) = linked.aggregate_layouts.layouts.iter().find(|layout| layout.id == layout_id)
        else {
            return Err(error_without_module("CAN023", format!("聚合 `{}` 的布局记录缺失", aggregate.qualified_name())));
        };
        if layout.fields.len() != aggregate.fields.len() {
            return Err(error_without_module("CAN023", format!("聚合 `{}` 的字段布局数量不一致", aggregate.qualified_name())));
        }
        for (index, field) in aggregate.fields.iter().enumerate() {
            linked.aggregate_layout_by_field.insert(field.id, (layout_id, index as u32));
        }
    }
    // sum 布局统一由 `register_sum_nominal_instances` 派生：声明级与具体实例共用同一条
    // payload 结算链路，避免声明级按严格 concretize 拒绝 Nominal 载体、实例级却能结算。
    linked.flags_types = module.flags_types.clone();
    linked.singleton_instances = module.singleton_instances.clone();
    for (instance, symbol, display) in module
        .functions
        .iter()
        .filter_map(|function| function.instance.map(|instance| (instance, &function.symbol, function.display_symbol.clone())))
        .chain(
            module
                .external_calls
                .iter()
                .filter_map(|contract| contract.instance.map(|instance| (instance, &contract.symbol, contract.symbol.to_string()))),
        )
    {
        if symbol.parts().is_empty() {
            return Err(error(module, "CAN040", format!("callable `{display}` 缺少冻结源码身份，无法登记限定名称")));
        }
        let name = QualifiedName::new(symbol.parts().to_vec());
        if let Some(previous) = linked.callable_names.insert(instance, name.clone())
            && previous != name
        {
            return Err(error(module, "CAN041", format!("callable identity `{instance}` 对应多个限定名称")));
        }
    }
    let mut declaration_spellings = BTreeMap::new();
    let mut item_spellings = BTreeMap::new();
    register_declaration_spellings(module, &type_values, &mut declaration_spellings, &mut item_spellings)?;
    for (ty, id) in &type_values {
        linked.types.insert(*id, TypeRecord { declaration: *id, kind: canonical_type_kind(ty, &type_values)? });
        if let Some(spelling) = declaration_spellings.get(id) {
            linked.type_surface_spellings.insert(*id, spelling.clone());
        }
        // `[primitive("…")]` 自举身份是载体事实：canonical 保持名义 TypeId，但把
        // 身份结算成标量基元登记在这里，避免目标层按短名猜载体。
        if let ValkyrieType::Nominal { primitive_identity: Some(identity), arguments, .. } = ty
            && arguments.is_empty()
            && let Some(primitive) = primitive_identity_canonical_primitive(identity)
        {
            primitive_identities.insert(*id, primitive);
        }
        // `Nominal{usize}` / `Named("usize")` 保持名义 TypeId，不得改写成 Primitive；登记后供
        // ArrayGet/ArrayLength/ArrayNew 合同认整数形状（见 LinkedSemanticProgram::array_index_types）。
        if is_array_index_valkyrie_type(ty, module) {
            linked.array_index_types.insert(*id);
        }
        // 文本载体声明（`Utf8Text` / `Utf16Text`）登记编码身份；字符串常量只携带
        // `Utf8` / `Utf16` 编码基元，canonical 靠这份显式映射判定等价。
        if let Some(encoding) = text_carrier_encoding(ty, module) {
            linked.text_encoding_types.insert(*id, encoding);
        }
    }
    for (nominal, (declaration, semantics)) in &nominals {
        let nominal_fields = field_records.iter().filter_map(|(field, record)| (record.owner == *nominal).then_some(*field)).collect();
        linked.nominal_instances.insert(
            *nominal,
            NominalInstanceRecord { declaration: *declaration, ty: *declaration, semantics: *semantics, fields: nominal_fields },
        );
    }
    let aggregate_bindings = register_aggregate_nominal_instances(
        module,
        &type_values,
        &declaration_nominals,
        &item_spellings,
        &mut linked,
        &mut nominals,
        &mut field_records,
    )?;
    for (&contract, &provider) in &linked.closed_host_representations {
        if !linked.aggregate_layout_by_type.contains_key(&provider) {
            return Err(error(module, "CAN060", format!("selected representation {provider:?} for {contract:?} has no closed layout")));
        }
    }
    let mut field_by_owner = aggregate_bindings.field_by_owner.clone();
    let mut variant_records = BTreeMap::new();
    let sum_instance_by_type = register_sum_nominal_instances(
        module,
        &type_values,
        &declaration_spellings,
        &mut linked,
        &item_spellings,
        &mut nominals,
        &mut field_records,
        &mut field_by_owner,
        &mut variant_records,
    )?;
    // 实例级字段身份同样只认已冻结的记录；声明级与实例级字段在同一张表内稠密互异。
    linked.fields = field_records.clone();
    let mut nominal_by_type = aggregate_bindings.by_type.clone();
    nominal_by_type.extend(sum_instance_by_type.iter().map(|(ty, nominal)| (*ty, *nominal)));
    for function in &module.functions {
        let instance = function
            .instance
            .ok_or_else(|| error(module, "CAN034", format!("函数 `{}` 缺少 Compiler callable identity", function.display_symbol)))?;
        ensure_instantiated_signature(function)?;
        linked.item_instances.insert(
            instance,
            ItemInstanceRecord {
                declaration: function
                    .declaration
                    .ok_or_else(|| error(module, "CAN053", format!("函数 `{}` 缺少声明 identity", function.display_symbol)))?,
                parameter_types: function.param_types.iter().map(|ty| type_id(&type_values, ty)).collect::<Result<_, _>>()?,
                mutable_parameters: function.mutable_parameters.clone(),
                return_type: type_id(&type_values, &function.return_type)?,
            },
        );
    }
    for export in &module.exports {
        let symbol = export.symbol.to_string();
        // `ExportRecord` 只携带语言侧冻结的源码名；注解改名随片段的
        // `export_annotations` 透传，由各目标所有者投影。
        let instance = export.instance.ok_or_else(|| error(module, "CAN036", format!("导出 `{symbol}` 缺少 Compiler callable identity")))?;
        if linked.exports.insert(instance, ExportRecord { source_name: export.source_name.clone() }).is_some() {
            return Err(error(module, "CAN037", format!("callable `{symbol}` 存在重复导出合同")));
        }
    }
    for entry in &module.entries {
        let symbol = entry.symbol.to_string();
        let instance = entry.instance.ok_or_else(|| error(module, "CAN038", format!("入口 `{symbol}` 缺少 Compiler callable identity")))?;
        if linked.entries.insert(instance, EntryRecord).is_some() {
            return Err(error(module, "CAN039", format!("callable `{symbol}` 存在重复入口合同")));
        }
    }
    for (offset, contract) in module.external_calls.iter().enumerate() {
        let instance =
            contract.instance.ok_or_else(|| error(module, "CAN034", format!("导入 `{}` 缺少 Compiler callable identity", contract.symbol)))?;
        linked.item_instances.insert(
            instance,
            ItemInstanceRecord {
                declaration: contract
                    .declaration
                    .ok_or_else(|| error(module, "CAN053", format!("导入 `{}` 缺少声明 identity", contract.symbol)))?,
                parameter_types: contract.parameter_types.iter().map(|ty| type_id(&type_values, ty)).collect::<Result<_, _>>()?,
                mutable_parameters: contract.mutable_parameters.clone(),
                return_type: type_id(&type_values, &contract.return_type)?,
            },
        );
        let import = ImportIndex::from_index(offset as u32).ok_or_else(|| error_without_module("CAN031", "import identity 溢出"))?;
        let capability = ImportCapability::new(module.name.clone(), contract.symbol.to_string());
        linked.imports.insert(
            import,
            ImportRecord {
                links: contract.links.clone(),
                capability,
                callee: instance,
                parameter_types: contract.parameter_types.iter().map(|ty| type_id(&type_values, ty)).collect::<Result<_, _>>()?,
                return_type: type_id(&type_values, &contract.return_type)?,
            },
        );
    }
    let mut field_names = BTreeMap::new();
    for structure in &module.structs {
        for field in &structure.fields {
            field_names.insert(field.id, field.name.clone());
        }
    }
    for sum in &module.sum_types {
        for variant in &sum.variants {
            for field in &variant.fields {
                field_names.insert(field.id, field.name.clone());
            }
        }
    }
    let mut next_instruction = 0u32;
    let functions = module
        .functions
        .iter()
        .map(|function| {
            let instance = function
                .instance
                .ok_or_else(|| error(module, "CAN034", format!("函数 `{}` 缺少 Compiler callable identity", function.display_symbol)))?;
            Ok((
                instance,
                lower_function(
                    function,
                    instance,
                    &type_values,
                    &nominal_by_type,
                    &field_records,
                    &field_by_owner,
                    &field_names,
                    &variant_records,
                    &mut next_instruction,
                )?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, StructuredDiagnosticSet>>()?;
    linked.fragments = canonical_fragments(module, &linked, &functions, &module.semantic_fragments)?;
    let mut program = ValkyrieMirProgram { linked, mir: ValkyrieMir { module_name: module.name.clone(), functions }, primitive_identities };
    freeze_closed_tuple_layouts(&mut program);
    // 具体 witness 分派必须在实例化固定点消去为冻结实例身份；目标层不再扫描实例库。
    program.resolve_witness_dispatch().map_err(|error| canonical_error(module, &program, error))?;
    program.validate().map_err(|error| canonical_error(module, &program, error))?;
    Ok(program)
}

/// Semantic MIR can register tuples with known element layouts early.
fn freeze_closed_tuple_layouts(program: &mut ValkyrieMirProgram) {
    use crate::compiler::{
        emitter::pipeline::type_projection::{lower_type, type_contains_generic_deep},
        mir::{has_unresolved_layout_name, register_synthetic_layout},
        valkyrie_mir::{layout::LayoutKey, linked::CanonicalTypeKind, types::SemanticType},
    };

    // A closed generic element acquires its layout only after nominal
    // instances have been linked. Complete the structural tuple binding
    // here so every target sees the same TypeId -> LayoutId fact.
    for (&ty, record) in &program.linked.types {
        if !matches!(record.kind, CanonicalTypeKind::Tuple(_) | CanonicalTypeKind::LabeledTuple { .. })
            || program.linked.aggregate_layout_by_type.contains_key(&ty)
            || type_contains_generic_deep(program, ty)
        {
            continue;
        }
        let Ok(SemanticType::Tuple(items)) = lower_type(program, ty) else { continue };
        if items.iter().any(has_unresolved_layout_name) { continue; }
        let key = LayoutKey::Tuple(items.into_iter().map(|item| item.contract_key()).collect());
        let layout = register_synthetic_layout(&mut program.linked.aggregate_layouts, key);
        program.linked.aggregate_layout_by_type.insert(ty, layout);
    }
}

/// 为每个聚合**声明** TypeId 登记 qualified surface spelling。
///
/// `type_surface_spellings` 的键是声明身份，而不是具体实例：泛型实例
/// `Nominal{declaration, arguments}` 在目标降低时先回落取声明 TypeId 的拼写，
/// 再与实参组成 `Apply`；因此这里不能、也不应为实例 TypeId 伪造拼写。
///
/// struct 用 `MirStruct::qualified_name`（`namespace.name`）规范成 `::`；sum
/// 声明当前没有 namespace 事实，如实保留简单名，空 `module_path` 由下游解释。
fn register_declaration_spellings(
    module: &MirModule,
    type_values: &BTreeMap<ValkyrieType, compiler_types::TypeId>,
    spellings: &mut BTreeMap<compiler_types::TypeId, Identifier>,
    item_spellings: &mut BTreeMap<compiler_types::ItemId, String>,
) -> Result<(), StructuredDiagnosticSet> {
    for aggregate in &module.structs {
        let Some(declaration) = aggregate.declaration
        else {
            continue;
        };
        let id = type_id(
            type_values,
            &ValkyrieType::Nominal { declaration, arguments: Vec::new(), primitive_identity: aggregate.primitive_identity.clone() },
        )?;
        let spelling = canonical_surface_spelling(&aggregate.qualified_name());
        item_spellings.insert(declaration, spelling.clone());
        spellings.insert(id, Identifier::new(&spelling));
    }
    for sum in &module.sum_types {
        let Some(declaration) = sum.declaration
        else {
            continue;
        };
        let id = type_id(type_values, &ValkyrieType::Nominal { declaration, arguments: Vec::new(), primitive_identity: None })?;
        item_spellings.insert(declaration, sum.name.clone());
        spellings.insert(id, Identifier::new(&sum.name));
    }
    Ok(())
}

/// 把 `MirStruct::qualified_name` 的点分 namespace 规范成 `QualifiedName` 的 `::` 分隔形式。
///
/// `type_surface_spellings` 是宿主 ABI identity 的上游事实；`module_path_of`
/// 依赖该分隔符拆出完整 module path，避免不同模块的同名 aggregate 在 JS glue 中混淆。
fn canonical_surface_spelling(qualified_name: &str) -> String {
    qualified_name.replace('.', "::")
}

/// std 文本载体声明到语言文本编码基元的映射。
///
/// **只认声明级冻结的 `[primitive("std::text::…")]` 文本编码身份**（`MirStruct.text_carrier_identity`，
/// 由 std 声明携带并随 HIR 透传），映射到编码家族；**绝不按声明短名或 namespace 拼写判定**。
/// 因此用户自定义的同名 `structure Utf8Text`（无该声明级身份）不会获得文本语义，
/// 编译器也不持有任何「名字 → 文本编码」的内置角色表（primitive 架构裁决 01§4.2/06:245）。
/// 带泛型实参的名义声明由调用方先行排除。
///
/// `#[doc(hidden)] pub`：文本编码身份回归 harness 的集成测试夹具（与
/// [`canonical_program_from_semantic_mir`] 同一暴露方式），验证编码只来自声明冻结身份、不按拼写。
#[doc(hidden)]
pub fn text_carrier_encoding(ty: &ValkyrieType, module: &MirModule) -> Option<CanonicalPrimitiveType> {
    let ValkyrieType::Nominal { declaration, arguments, .. } = ty
    else {
        return None;
    };
    if !arguments.is_empty() {
        return None;
    }
    let aggregate = module.structs.iter().find(|aggregate| aggregate.declaration == Some(*declaration))?;
    let Some(family) = aggregate.text_carrier_identity.as_deref() else {
        return None;
    };
    use crate::compiler::types::hir::HirTextEncoding;
    Some(match family.encoding() {
        HirTextEncoding::Utf8 => CanonicalPrimitiveType::Utf8,
        HirTextEncoding::Utf16 => CanonicalPrimitiveType::Utf16,
    })
}

/// 把 `[primitive("…")]` 自举身份结算成 canonical 标量基元。
///
/// 只认 frontend 冻结的身份表，不按声明拼写或短名猜载体；没有稳定宽度的身份
/// （`f128` 等）不在表内，返回 `None`，使用点继续按布局或结构化错误处理。
fn primitive_identity_canonical_primitive(identity: &crate::compiler::types::hir::PrimitiveIdentity) -> Option<CanonicalPrimitiveType> {
    use crate::compiler::types::hir::primitive_identity_builtin_type;
    Some(match primitive_identity_builtin_type(identity)? {
        ValkyrieType::Void => CanonicalPrimitiveType::Void,
        ValkyrieType::Unit => CanonicalPrimitiveType::Unit,
        ValkyrieType::Boolean => CanonicalPrimitiveType::Bool,
        ValkyrieType::Integer8 { signed } => CanonicalPrimitiveType::Integer { bits: 8, signed },
        ValkyrieType::Integer16 { signed } => CanonicalPrimitiveType::Integer { bits: 16, signed },
        ValkyrieType::Integer32 { signed } => CanonicalPrimitiveType::Integer { bits: 32, signed },
        ValkyrieType::Integer64 { signed } => CanonicalPrimitiveType::Integer { bits: 64, signed },
        ValkyrieType::Integer128 { signed } => CanonicalPrimitiveType::Integer { bits: 128, signed },
        ValkyrieType::Float32 => CanonicalPrimitiveType::Float { bits: 32 },
        ValkyrieType::Float64 => CanonicalPrimitiveType::Float { bits: 64 },
        ValkyrieType::Character => CanonicalPrimitiveType::Character,
        ValkyrieType::Utf8 => CanonicalPrimitiveType::Utf8,
        ValkyrieType::Utf16 => CanonicalPrimitiveType::Utf16,
        _ => return None,
    })
}
