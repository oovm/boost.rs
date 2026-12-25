use std::borrow::Cow;

use crate::compiler::{
    emitter::backend_contract::interop::{annotations_declare_external_import, function_host_provider_target},
    hir::{ModuleTypeAliasScope, NominalTypeScope, VisibleTypeAlias, lower_type_expression, type_lowering::VisibleNominalType},
    syntax::surface::ast::{StatementNode, TypeAliasDeclaration},
    types::{
        Identifier, NamePath, SourceID,
        hir::{HirDependencySemanticExport, HirImport, HirModule},
    },
};

use compiler_types::compiler_input::{CompilerSourceFile, CompilerSourceGroup, CompilerSourceInput, GeneratedSourceGroup};

use crate::compiler::hir::lowering::{
    attribute_lowering::lower_name_path,
    diagnostics::{pipeline_rejected, plan_source, plan_span},
    errors::HirError,
};

/// 建立生成源码组；producer 与入口身份都由生成器显式提供，不接受缺省推断。
pub fn build_generated_group(producer: impl Into<String>, group: CompilerSourceGroup) -> Result<GeneratedSourceGroup, HirError> {
    let producer = producer.into();
    if producer.trim().is_empty() {
        return Err(HirError::SourceGroupProducerMissing {
            dependency_key: Some(group.dependency_key.clone()),
            source: plan_source(),
            span: plan_span(),
        });
    }
    if !group.is_entry {
        return Err(HirError::SourceGroupNotEntry { dependency_key: group.dependency_key.clone(), source: plan_source(), span: plan_span() });
    }
    Ok(GeneratedSourceGroup { producer, group })
}

/// 含生成源码的 Compiler 输入；构造时即验证 producer、入口身份、组身份与依赖顺序。
pub fn build_source_input_with_generated(
    groups: Vec<CompilerSourceGroup>,
    generated: Vec<GeneratedSourceGroup>,
) -> Result<CompilerSourceInput, HirError> {
    let input = CompilerSourceInput { groups, generated };
    validate_generated_source_groups(&input)?;
    Ok(input)
}

/// 把生成组追加到应用组之后，得到唯一有序源码闭包。
///
/// 生成组必须显式入口、身份唯一，且只能依赖此前已提供的组；其余拓扑与
/// 文件身份校验由 Compiler 的源码快照校验统一承担。
pub fn compose_source_input_groups(input: &CompilerSourceInput) -> Result<Cow<'_, [CompilerSourceGroup]>, HirError> {
    validate_generated_source_groups(input)?;
    if input.generated.is_empty() {
        return Ok(Cow::Borrowed(&input.groups));
    }
    Ok(Cow::Owned(input.compose_groups()))
}

fn validate_generated_source_groups(input: &CompilerSourceInput) -> Result<(), HirError> {
    if input.generated.is_empty() {
        return Ok(());
    }
    let mut provided = input.groups.iter().map(|group| group.dependency_key.clone()).collect::<std::collections::BTreeSet<_>>();
    for generated in &input.generated {
        if generated.producer.trim().is_empty() {
            return Err(HirError::SourceGroupProducerMissing {
                dependency_key: Some(generated.group.dependency_key.clone()),
                source: plan_source(),
                span: plan_span(),
            });
        }
        if !generated.group.is_entry {
            return Err(HirError::SourceGroupNotEntry {
                dependency_key: generated.group.dependency_key.clone(),
                source: plan_source(),
                span: plan_span(),
            });
        }
        if generated.group.dependency_key.is_empty() || !provided.insert(generated.group.dependency_key.clone()) {
            return Err(HirError::SourceGroupIdentityInvalid {
                dependency_key: generated.group.dependency_key.clone(),
                empty: generated.group.dependency_key.is_empty(),
                source: plan_source(),
                span: plan_span(),
            });
        }
        for dependency in &generated.group.direct_dependencies {
            if dependency == &generated.group.dependency_key || !provided.contains(dependency) {
                return Err(HirError::SourceGroupDependencyUnavailable {
                    group: generated.group.dependency_key.clone(),
                    dependency: dependency.clone(),
                    source: plan_source(),
                    span: plan_span(),
                });
            }
        }
    }
    Ok(())
}

/// 在任何解析/裁剪前验证不可变输入身份，避免 map 覆盖制造第二份事实。
pub fn validate_source_groups(groups: &[CompilerSourceGroup]) -> Result<(), HirError> {
    let mut completed = std::collections::BTreeSet::new();
    if groups.is_empty() {
        return Err(HirError::SourceInputEntryGroupMissing { explicit: false, source: plan_source(), span: plan_span() });
    }
    if !groups.iter().any(|group| group.is_entry) {
        return Err(HirError::SourceInputEntryGroupMissing { explicit: true, source: plan_source(), span: plan_span() });
    }
    for group in groups {
        if group.dependency_key.is_empty() || completed.contains(&group.dependency_key) {
            return Err(HirError::SourceGroupIdentityInvalid {
                dependency_key: group.dependency_key.clone(),
                empty: group.dependency_key.is_empty(),
                source: plan_source(),
                span: plan_span(),
            });
        }
        for dependency in &group.direct_dependencies {
            if !completed.contains(dependency) {
                return Err(HirError::SourceGroupDependencyUnavailable {
                    group: group.dependency_key.clone(),
                    dependency: dependency.clone(),
                    source: plan_source(),
                    span: plan_span(),
                });
            }
        }
        let mut paths = std::collections::BTreeSet::new();
        for file in &group.sources {
            if file.path.is_empty() || !paths.insert(&file.path) {
                return Err(HirError::SourceFileIdentityInvalid {
                    group: group.dependency_key.clone(),
                    path: file.path.clone(),
                    empty: file.path.is_empty(),
                    source: plan_source(),
                    span: plan_span(),
                });
            }
        }
        if group.is_entry && group.sources.is_empty() {
            return Err(HirError::EntryGroupWithoutFiles { group: group.dependency_key.clone(), source: plan_source(), span: plan_span() });
        }
        completed.insert(group.dependency_key.clone());
    }
    Ok(())
}

/// 集成测试夹具：从 HIR 构造阶段载荷，不作为生产源码闭包入口。
#[doc(hidden)]
pub fn compiled_program_from_hir_module(hir_module: HirModule) -> Result<crate::compiler::valkyrie_mir::CompiledValkyrieProgram, HirError> {
    let semantic_mir = crate::compiler::mir::MirLowerer::lower_module_semantic(&hir_module);
    let compiled_program = crate::compiler::emitter::pipeline::compile_linked_semantic_mir(&semantic_mir).map_err(pipeline_rejected)?;
    Ok(compiled_program)
}

/// 同名时本组声明遮蔽依赖别名。不可见组的别名不在返回值里，因此既不会被展开，
/// 也不能遮蔽同名内建类型；本组声明此时只有名字可见（`target: None`）。
///
/// `current` 是正在装配作用域的文件根：同组兄弟文件的别名不再恒短名可见，只有
/// `current` 自身的声明、`current` 文件显式 `using`（含同命名空间主空间共享导入，
/// 见 [`group_file_effective_imports`]）授予的兄弟别名才带 `short_name_visible: true`。
/// 兄弟声明仍整体进入作用域，供限定路径按完整身份解析（合同 §4.2）。
pub fn visible_type_aliases(
    roots: &[&crate::compiler::syntax::surface::ValkyrieRoot],
    current: &crate::compiler::syntax::surface::ValkyrieRoot,
    imported_semantic_exports: &[HirDependencySemanticExport],
    imports: &[HirImport],
) -> Vec<VisibleTypeAlias> {
    fn push_root_aliases(
        root: &crate::compiler::syntax::surface::ValkyrieRoot,
        current: &crate::compiler::syntax::surface::ValkyrieRoot,
        imports: &[HirImport],
        visible: &mut Vec<VisibleTypeAlias>,
    ) {
        let own = std::ptr::eq(root, current);
        for (namespace, alias) in root_type_alias_declarations(root) {
            let short_name_visible = own || import_grants_nominal(imports, &namespace, &alias.name.name);
            visible.push(VisibleTypeAlias { name: alias.name.name.clone(), namespace, params: Vec::new(), target: None, short_name_visible });
        }
    }
    let mut visible = Vec::new();
    for export in imported_semantic_exports {
        for alias in &export.type_aliases {
            let namespace = alias.namespace.iter().map(ToString::to_string).collect::<Vec<_>>();
            let name = alias.name.to_string();
            let short_name_visible = import_grants_nominal(imports, &namespace, &name);
            visible.push(VisibleTypeAlias {
                name,
                namespace,
                params: alias.generics.iter().map(ToString::to_string).collect(),
                target: Some(alias.target.clone()),
                short_name_visible,
            });
        }
    }
    // 兄弟文件先入、本文件最后入：同名时本文件自己的声明遮蔽兄弟别名并保持短名可见，
    // 否则本文件对同名兄弟条目的未导入判定会反过来吞掉自身声明。
    for root in roots.iter().filter(|root| !std::ptr::eq(**root, current)) {
        push_root_aliases(root, current, imports, &mut visible);
    }
    push_root_aliases(current, current, imports, &mut visible);
    visible
}

/// 一条已在其声明文件作用域内降低完成的 `type` 别名目标。
pub struct ResolvedTypeAliasTarget {
    pub name: String,
    pub namespace: Vec<String>,
    pub target: crate::compiler::types::hir::ValkyrieType,
}

/// 把 `roots` 内 `type` 声明的目标降低并填入当前作用域帧。
///
/// 全部可见名字在填目标之前已经注册，因此别名之间可以互相引用（含前向引用）；
/// 展开在引用点进行，环由 `expand_module_type_alias` 的 visiting 集合拒绝。
/// 返回解析结果，供组级装配把兄弟文件的别名目标以已冻结形态填入消费者帧
/// （与依赖导出携带已冻结目标同口径）。
pub fn register_root_type_alias_targets(
    roots: &[&crate::compiler::syntax::surface::ValkyrieRoot],
) -> Result<Vec<ResolvedTypeAliasTarget>, HirError> {
    let mut resolved = Vec::new();
    for root in roots {
        for (namespace, alias) in root_type_alias_declarations(root) {
            let target = lower_type_expression(&alias.target)?;
            ModuleTypeAliasScope::register_alias(&alias.name.name, namespace.clone(), Vec::new(), target.clone());
            resolved.push(ResolvedTypeAliasTarget { name: alias.name.name.clone(), namespace, target });
        }
    }
    Ok(resolved)
}

/// 按声明文件自身的作用域装配预解析组内全部 `type` 别名目标。
///
/// 别名目标必须在声明文件的可见性下降低：消费者文件只导入别名名本身，不携带
/// 别名目标所引用名字的短名可见性；按消费者作用域降低会把「目标引用兄弟声明」
/// 误判成不可见（与依赖导出在 producer 侧冻结目标同口径）。
pub fn resolve_group_alias_targets(
    roots: &[&crate::compiler::syntax::surface::ValkyrieRoot],
    imported_semantic_exports: &[HirDependencySemanticExport],
    file_imports: &[Vec<HirImport>],
    suppress_imported_builtin_short_names: bool,
) -> Result<Vec<Vec<ResolvedTypeAliasTarget>>, HirError> {
    let mut resolved = Vec::with_capacity(roots.len());
    for (index, imports) in file_imports.iter().enumerate() {
        let root = roots[index];
        let _alias_scope = ModuleTypeAliasScope::enter(
            visible_type_aliases(roots, root, imported_semantic_exports, imports),
            suppress_imported_builtin_short_names,
        );
        let _nominal_scope = NominalTypeScope::enter(visible_nominal_type_names(roots, root, imported_semantic_exports, imports));
        resolved.push(register_root_type_alias_targets(&[root])?);
    }
    Ok(resolved)
}

/// 把预解析的别名目标填入当前文件作用域帧。
///
/// 填入顺序与 [`visible_type_aliases`] 的注册顺序一致（兄弟先、本文件后），
/// 保证同名时本文件声明的目标最终生效；只更新已注册条目的目标，
/// 短名可见性旗标由装配入口决定，不得在这里改写。
pub fn apply_group_alias_targets(
    roots: &[&crate::compiler::syntax::surface::ValkyrieRoot],
    current: &crate::compiler::syntax::surface::ValkyrieRoot,
    resolved: &[Vec<ResolvedTypeAliasTarget>],
) {
    for (index, _root) in roots.iter().enumerate().filter(|(_, root)| !std::ptr::eq(**root, current)) {
        for target in &resolved[index] {
            ModuleTypeAliasScope::set_alias_target(&target.name, target.target.clone());
        }
    }
    if let Some(index) = roots.iter().position(|root| std::ptr::eq(*root, current)) {
        for target in &resolved[index] {
            ModuleTypeAliasScope::set_alias_target(&target.name, target.target.clone());
        }
    }
}

/// 收集 lowering 作用域内可见的名义类型声明身份（本组声明 + 依赖导出）。
///
/// 只登记会进入 `HirStruct`/`HirEnum` 的声明；每条记录保留声明 namespace，
/// 供限定路径按完整身份匹配。
///
/// `current` 是正在装配作用域的文件根：本文件声明恒短名可见；同组兄弟文件的声明
/// 只有被 `imports`（本文件显式 `using` + 同命名空间主空间共享 `using`，见
/// [`group_file_effective_imports`]）授予时才短名可见，未导入的只能经限定路径解析
/// （合同 §4.2：类型/别名短名不享受组作用域，与自由函数通道刻意区分）。
pub fn visible_nominal_type_names(
    roots: &[&crate::compiler::syntax::surface::ValkyrieRoot],
    current: &crate::compiler::syntax::surface::ValkyrieRoot,
    imported_semantic_exports: &[HirDependencySemanticExport],
    imports: &[HirImport],
) -> Vec<VisibleNominalType> {
    fn walk(items: &[StatementNode], namespace: &[String], visible: &dyn Fn(&[String], &str) -> bool, out: &mut Vec<VisibleNominalType>) {
        for item in items {
            match item {
                StatementNode::Class(class_decl) => out.push(VisibleNominalType {
                    namespace: namespace.to_vec(),
                    name: class_decl.name.name.clone(),
                    short_name_visible: visible(namespace, &class_decl.name.name),
                }),
                StatementNode::Structure(structure) => out.push(VisibleNominalType {
                    namespace: namespace.to_vec(),
                    name: structure.name.name.clone(),
                    short_name_visible: visible(namespace, &structure.name.name),
                }),
                StatementNode::Enums(enums) => out.push(VisibleNominalType {
                    namespace: namespace.to_vec(),
                    name: enums.name.name.clone(),
                    short_name_visible: visible(namespace, &enums.name.name),
                }),
                StatementNode::Flags(flags) => out.push(VisibleNominalType {
                    namespace: namespace.to_vec(),
                    name: flags.name.name.clone(),
                    short_name_visible: visible(namespace, &flags.name.name),
                }),
                // trait 名同样会出现在类型位置（关联类型约束 `type Iter: Iterator<...>`、
                // 泛型上界等），降级为 `Named` 交由 trait 绑定阶段解析声明身份。
                StatementNode::Trait(trait_decl) => out.push(VisibleNominalType {
                    namespace: namespace.to_vec(),
                    name: trait_decl.name.name.clone(),
                    short_name_visible: visible(namespace, &trait_decl.name.name),
                }),
                StatementNode::Variant(variant) => out.push(VisibleNominalType {
                    namespace: namespace.to_vec(),
                    name: variant.name.name.clone(),
                    short_name_visible: visible(namespace, &variant.name.name),
                }),
                StatementNode::Namespace(inner) => {
                    if !crate::compiler::syntax::surface::namespace_is_declaration_only(inner) {
                        let mut nested = namespace.to_vec();
                        nested.extend(lower_name_path(&inner.name).parts().iter().map(ToString::to_string));
                        walk(crate::compiler::syntax::surface::namespace_items(inner), &nested, visible, out);
                    }
                }
                StatementNode::Statement(inner) => walk(std::slice::from_ref(inner.as_ref()), namespace, visible, out),
                _ => {}
            }
        }
    }
    let mut names = Vec::new();
    for export in imported_semantic_exports {
        for item in export.structs.iter() {
            let namespace = item.namespace.iter().map(ToString::to_string).collect::<Vec<_>>();
            let name = item.name.to_string();
            let short_name_visible = import_grants_nominal(imports, &namespace, &name);
            names.push(VisibleNominalType { namespace, name, short_name_visible });
        }
        // 枚举与结构体同口径：按声明 namespace 逐段匹配。`std::operator::Ordering`
        // 这类限定类型名必须能按完整路径命中，否则消费者在类型位置引用枚举会得到
        // `TypeNotFound`。导出模块 ≠ 声明 namespace（一个 source group 可含多个
        // namespace），因此只用 `HirEnum.namespace`。
        for item in export.enums.iter() {
            let namespace = item.namespace.iter().map(ToString::to_string).collect::<Vec<_>>();
            let name = item.name.to_string();
            let short_name_visible = import_grants_nominal(imports, &namespace, &name);
            names.push(VisibleNominalType { namespace, name, short_name_visible });
        }
        for item in export.flags.iter() {
            let namespace = item.namespace.iter().map(ToString::to_string).collect::<Vec<_>>();
            let name = item.name.to_string();
            let short_name_visible = import_grants_nominal(imports, &namespace, &name);
            names.push(VisibleNominalType { namespace, name, short_name_visible });
        }
    }
    for root in roots {
        let mut prefix = Vec::new();
        for item in &root.items {
            if let StatementNode::Namespace(namespace) = item {
                if crate::compiler::syntax::surface::namespace_is_declaration_only(namespace) {
                    prefix = lower_name_path(&namespace.name).parts().iter().map(ToString::to_string).collect();
                }
            }
        }
        let own = std::ptr::eq(*root, current);
        let grants = |namespace: &[String], name: &str| own || import_grants_nominal(imports, namespace, name);
        walk(&root.items, &prefix, &grants, &mut names);
    }
    names
}

/// 本文件的 `using` 是否把依赖导出 `(namespace, name)` 授予**短名**可见性。
///
/// 与自由函数导入解析（`type_relation::symbol_matches_import`）同口径，只承认显式
/// 导入事实，不做末段回退：
/// - glob（`using NS.*`）：声明 namespace 落在 `NS` 之下即授予；
/// - 选择性（`using NS.{name}`）：`NS == namespace` 且绑定含 `name`；
/// - 单符号（`using NS::name`）：path 末段为 `name`、前缀为 `namespace`。
fn import_grants_nominal(imports: &[HirImport], namespace: &[String], name: &str) -> bool {
    imports.iter().any(|import| {
        let path = import.path.parts().iter().map(ToString::to_string).collect::<Vec<_>>();
        if import.glob {
            !path.is_empty() && namespace.len() >= path.len() && namespace[..path.len()] == path[..]
        }
        else if import.bindings.is_empty() {
            let Some((last, prefix)) = path.split_last()
            else {
                return false;
            };
            prefix == namespace && last == name
        }
        else {
            path == namespace && import.bindings.iter().any(|binding| binding.name.to_string() == name)
        }
    })
}

/// Build ordinary selective imports from the declarations supplied by the foundation group.
pub(super) fn foundation_imports(export: &HirDependencySemanticExport) -> Vec<HirImport> {
    export.structs.iter().map(|item| (&item.namespace, &item.name))
        .chain(export.type_aliases.iter().map(|alias| (&alias.namespace, &alias.name)))
        .map(|(namespace, name)| {
            let mut path = namespace.clone();
            path.push(name.clone());
            HirImport { primary: false, path: NamePath::new(path), alias: None, bindings: Vec::new(), glob: false }
        }).collect()
}

/// 收集一个源码根内的全部 `using` 导入事实（含 namespace body），供名义类型/别名
/// 作用域按文件可见性装配。畸形 `using` 在此忽略（由 lowering 主体 fail-closed）。
pub fn collect_file_imports(root: &crate::compiler::syntax::surface::ValkyrieRoot) -> Vec<HirImport> {
    fn walk(items: &[StatementNode], out: &mut Vec<HirImport>) {
        for item in items {
            match item {
                StatementNode::Using(using) => {
                    if let Ok(import) = super::attribute_lowering::lower_using(using) {
                        out.push(import);
                    }
                }
                StatementNode::Namespace(inner) => {
                    if !crate::compiler::syntax::surface::namespace_is_declaration_only(inner) {
                        walk(crate::compiler::syntax::surface::namespace_items(inner), out);
                    }
                }
                StatementNode::Statement(inner) => walk(std::slice::from_ref(inner.as_ref()), out),
                _ => {}
            }
        }
    }
    let mut imports = Vec::new();
    walk(&root.items, &mut imports);
    imports
}

/// 收集一个文件根声明的主空间（`namespace!`）命名空间身份（段列表）。
///
/// declaration-only 与带花括号 body 的 `namespace!` 都计入；嵌套时拼接外层前缀，
/// 与 `validate_primary_namespace_uniqueness` 的身份口径一致。
pub fn file_primary_namespaces(root: &crate::compiler::syntax::surface::ValkyrieRoot) -> Vec<Vec<String>> {
    fn walk(items: &[StatementNode], prefix: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        for item in items {
            let StatementNode::Namespace(namespace) = item
            else {
                continue;
            };
            let mut segments = prefix.clone();
            segments.extend(lower_name_path(&namespace.name).parts().iter().map(ToString::to_string));
            if super::attribute_lowering::namespace_is_primary(namespace) {
                out.push(segments.clone());
            }
            if namespace.body.is_some() {
                let saved = prefix.len();
                prefix.extend(lower_name_path(&namespace.name).parts().iter().map(ToString::to_string));
                walk(crate::compiler::syntax::surface::namespace_items(namespace), prefix, out);
                prefix.truncate(saved);
            }
        }
    }
    let mut out = Vec::new();
    walk(&root.items, &mut Vec::new(), &mut out);
    out
}

/// 收集一个文件根声明的命名空间前缀（declaration-only `namespace X;`，含主空间声明）。
///
/// 一个文件可以切换活动 namespace；每个声明都是该文件的命名空间身份，主空间共享
/// 按其中任一身份命中。
pub fn file_declared_namespaces(root: &crate::compiler::syntax::surface::ValkyrieRoot) -> Vec<Vec<String>> {
    root.items
        .iter()
        .filter_map(|item| match item {
            StatementNode::Namespace(namespace) if crate::compiler::syntax::surface::namespace_is_declaration_only(namespace) => {
                Some(lower_name_path(&namespace.name).parts().iter().map(ToString::to_string).collect::<Vec<_>>())
            }
            _ => None,
        })
        .collect()
}

/// 主空间（`namespace!`）文件的共享导入事实：命名空间身份 + 该文件全部 `using`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimarySpaceImports {
    pub namespaces: Vec<Vec<String>>,
    pub imports: Vec<HirImport>,
}

/// 从一组已解析根收集主空间共享导入事实（仅收录声明了 `namespace!` 的根）。
pub fn primary_space_imports_of(roots: &[&crate::compiler::syntax::surface::ValkyrieRoot]) -> Vec<PrimarySpaceImports> {
    roots.iter().filter_map(|root| primary_space_imports(root)).collect()
}

pub(crate) fn primary_space_imports(root: &crate::compiler::syntax::surface::ValkyrieRoot) -> Option<PrimarySpaceImports> {
    let namespaces = file_primary_namespaces(root);
    if namespaces.is_empty() {
        return None;
    }
    Some(PrimarySpaceImports { namespaces, imports: collect_file_imports(root) })
}

/// 装配组内每个文件的有效 `using` 导入集（与 `roots` 同序）。
///
/// 合同 §4.2：主空间（`namespace!`）文件下的普通 `using` 对同一命名空间的所有文件
/// 共享生效；普通文件的 `using` 只在本文件生效，不得泄漏给兄弟文件。`primaries`
/// 必须覆盖组内全部主空间文件（含未进入 body lowering 的主空间文件），由调用方装配。
/// 返回集合供 [`visible_nominal_type_names`] 与 [`visible_type_aliases`] 统一门控短名可见性。
pub fn group_file_effective_imports(
    roots: &[&crate::compiler::syntax::surface::ValkyrieRoot],
    primaries: &[PrimarySpaceImports],
) -> Vec<Vec<HirImport>> {
    roots
        .iter()
        .map(|root| {
            let mut imports = collect_file_imports(root);
            let namespaces = file_declared_namespaces(root);
            if namespaces.is_empty() {
                return imports;
            }
            for primary in primaries {
                if primary.namespaces.iter().any(|declared| namespaces.iter().any(|namespace| namespace == declared)) {
                    imports.extend(primary.imports.iter().cloned());
                }
            }
            imports
        })
        .collect()
}

/// 收集一个源码根内全部 `type` 别名声明（含 namespace body 与包装语句）。
pub fn root_type_alias_declarations(root: &crate::compiler::syntax::surface::ValkyrieRoot) -> Vec<(Vec<String>, &TypeAliasDeclaration)> {
    fn walk<'a>(items: &'a [StatementNode], namespace: &[String], out: &mut Vec<(Vec<String>, &'a TypeAliasDeclaration)>) {
        for item in items {
            match item {
                StatementNode::TypeAlias(alias) => out.push((namespace.to_vec(), alias)),
                StatementNode::Namespace(inner) => {
                    if !crate::compiler::syntax::surface::namespace_is_declaration_only(inner) {
                        let mut nested = namespace.to_vec();
                        nested.extend(lower_name_path(&inner.name).parts().iter().map(ToString::to_string));
                        walk(crate::compiler::syntax::surface::namespace_items(inner), &nested, out);
                    }
                }
                StatementNode::Statement(inner) => walk(std::slice::from_ref(inner.as_ref()), namespace, out),
                _ => {}
            }
        }
    }
    let mut prefix = Vec::new();
    for item in &root.items {
        if let StatementNode::Namespace(namespace) = item {
            if crate::compiler::syntax::surface::namespace_is_declaration_only(namespace) {
                prefix = lower_name_path(&namespace.name).parts().iter().map(ToString::to_string).collect();
            }
        }
    }
    let mut declarations = Vec::new();
    walk(&root.items, &prefix, &mut declarations);
    declarations
}

/// `Self` 在其声明作用域内解析出的名义 owner。
///
/// `construct_path` 与 `overload::struct_constructor_path` 使用同一组成（namespace + name），
/// 因此 `Self { … }` 会精确命中 owner 自己的构造器候选；`name` 是候选 owner 使用的短名，
/// 供 `Self::member` 限定路径改写。两者都只是名称解析结果，声明身份仍由候选冻结。
pub struct SelfOwnerPath {
    pub construct_path: NamePath,
    pub name: Identifier,
}

impl SelfOwnerPath {
    pub fn from_struct(item: &crate::compiler::types::hir::HirStruct) -> Self {
        let mut parts = item.namespace.clone();
        parts.push(item.name.clone());
        Self { construct_path: NamePath::new(parts), name: item.name.clone() }
    }

    pub fn named(namespace: &[Identifier], name: &Identifier) -> Self {
        let mut parts = namespace.to_vec();
        parts.push(name.clone());
        Self { construct_path: NamePath::new(parts), name: name.clone() }
    }
}

/// `[host_provider(...)]` 实现只通过 Resolver 绑定进入 consumer，不作为依赖导出 API。
pub fn exportable_dependency_functions(
    functions: &[crate::compiler::types::hir::HirFunction],
) -> Vec<crate::compiler::types::hir::HirFunction> {
    functions.iter().filter(|function| function_host_provider_target(function).is_none()).cloned().collect()
}

pub fn _integer_literal_u32_placeholder() -> Option<u32> {
    None
}
