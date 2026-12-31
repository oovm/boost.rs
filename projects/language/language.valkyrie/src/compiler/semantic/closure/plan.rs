use std::collections::{BTreeMap, BTreeSet, VecDeque};

use compiler_types::{
    combined_content_hash,
    compiler_input::{DeclarationIndexEntry, DeclarationKey, DeclarationKind, DeclarationLink, EntryPointKind},
};

use crate::compiler::{emitter::pipeline::CompilerHostProviderBinding, text_carrier::TextPrimitiveFamily};

use super::{
    ClosureGroupInput, GroupSemanticClosure, SemanticClosure, SemanticClosureError,
    index_file::{IndexedFile, index_source_file},
    indexes::DeclarationIndexes,
};

const CLOSURE_PLANNER_VERSION: &str = "semantic-closure-v1";

pub fn source_group_closure(
    groups: &[crate::compiler::input::CompilerSourceGroup],
    arch: &str,
) -> Result<SemanticClosure, SemanticClosureError> {
    source_group_closure_with_host_bindings(groups, &[], arch)
}

/// 与 [`source_group_closure`] 相同，但把 Resolver 选定的 host provider 绑定作为外部事实：
/// 被本次入口闭包引用的合同，其选定 provider 声明必须进入 body lowering。
///
/// 未被引用的合同不物化 provider：装配层的选择基于声明库存，不掌握入口可达性。
pub fn source_group_closure_with_host_bindings(
    groups: &[crate::compiler::input::CompilerSourceGroup],
    host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
    arch: &str,
) -> Result<SemanticClosure, SemanticClosureError> {
    source_group_closure_with_private_callables(groups, host_bindings, &[], arch)
}

pub(crate) fn source_group_closure_with_private_callables(
    groups: &[crate::compiler::input::CompilerSourceGroup],
    host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
    private_callables: &[DeclarationKey],
    arch: &str,
) -> Result<SemanticClosure, SemanticClosureError> {
    source_group_closure_for_delivery(groups, host_bindings, private_callables, arch, false)
}

pub(crate) fn source_group_closure_for_delivery(
    groups: &[crate::compiler::input::CompilerSourceGroup],
    host_bindings: &[CompilerHostProviderBinding],
    private_callables: &[DeclarationKey],
    arch: &str,
    managed_win64_node: bool,
) -> Result<SemanticClosure, SemanticClosureError> {
    plan_source_groups(groups, host_bindings, private_callables, arch, managed_win64_node, |_| Ok(Vec::new()))
}

/// Extend language demand with target-selected providers without rebuilding the source inventory.
/// The selector sees each newly demanded declaration once.
pub fn source_group_closure_selecting_host_providers<Error: From<SemanticClosureError>>(
    groups: &[crate::compiler::input::CompilerSourceGroup],
    arch: &str,
    managed_win64_node: bool,
    select_providers: impl FnMut(&BTreeSet<DeclarationKey>) -> Result<Vec<CompilerHostProviderBinding>, Error>,
) -> Result<SemanticClosure, Error> {
    plan_source_groups(groups, &[], &[], arch, managed_win64_node, select_providers)
}

fn plan_source_groups<Error: From<SemanticClosureError>>(
    groups: &[crate::compiler::input::CompilerSourceGroup],
    host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
    private_callables: &[DeclarationKey],
    arch: &str,
    managed_win64_node: bool,
    select_providers: impl FnMut(&BTreeSet<DeclarationKey>) -> Result<Vec<CompilerHostProviderBinding>, Error>,
) -> Result<SemanticClosure, Error> {
    let dependency_keys =
        groups.iter().map(|group| group.direct_dependencies.iter().map(String::as_str).collect::<Vec<_>>()).collect::<Vec<_>>();
    let inputs = groups
        .iter()
        .zip(&dependency_keys)
        .map(|(group, dependencies)| ClosureGroupInput {
            dependency_key: group.dependency_key.as_str(),
            module_name: group.name.as_str(),
            direct_dependencies: dependencies.as_slice(),
            is_entry: group.is_entry,
            files: &group.sources,
        })
        .collect::<Vec<_>>();
    plan_semantic_closure_selecting_host_providers(&inputs, host_bindings, private_callables, arch, managed_win64_node, select_providers)
}

/// 从入口组与其依赖 inventory 规划完整语义闭包；`arch` 决定 TGrammar 模板分支。
pub fn plan_semantic_closure(groups: &[ClosureGroupInput<'_>], arch: &str) -> Result<SemanticClosure, SemanticClosureError> {
    plan_semantic_closure_with_host_bindings(groups, &[], arch)
}

/// 从入口组、依赖 inventory 与 Resolver 的 host provider 选择规划完整语义闭包。
pub fn plan_semantic_closure_with_host_bindings(
    groups: &[ClosureGroupInput<'_>],
    host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
    arch: &str,
) -> Result<SemanticClosure, SemanticClosureError> {
    plan_semantic_closure_selecting_host_providers(groups, host_bindings, &[], arch, false, |_| Ok(Vec::new()))
}

fn plan_semantic_closure_selecting_host_providers<Error: From<SemanticClosureError>>(
    groups: &[ClosureGroupInput<'_>],
    host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
    private_callables: &[DeclarationKey],
    arch: &str,
    managed_win64_node: bool,
    mut select_providers: impl FnMut(&BTreeSet<DeclarationKey>) -> Result<Vec<CompilerHostProviderBinding>, Error>,
) -> Result<SemanticClosure, Error> {
    let inventory = groups.iter().map(|group| group.dependency_key).collect::<BTreeSet<_>>();
    // 可见性：本组 + 直接依赖组。这是闭包允许跨组命中声明的唯一范围；
    // 装配层未声明的依赖组不构成可见性，跨组全局名字回退一律不存在。
    let visibility = groups
        .iter()
        .map(|group| {
            let mut visible = BTreeSet::from([group.dependency_key.to_string()]);
            visible.extend(
                group
                    .direct_dependencies
                    .iter()
                    .filter(|dependency| inventory.contains(*dependency))
                    .map(|dependency| (*dependency).to_string()),
            );
            (group.dependency_key.to_string(), visible)
        })
        .collect::<BTreeMap<String, BTreeSet<String>>>();

    let mut indexed_files = BTreeMap::<(String, String), IndexedFile>::new();
    let mut declaration_index = BTreeMap::<DeclarationKey, DeclarationIndexEntry>::new();
    let mut indexes = DeclarationIndexes::default();
    let mut unindexed_source_files = BTreeMap::<String, String>::new();

    for group in groups.iter() {
        for file in group.files {
            let path = &file.path;
            match index_source_file(group.dependency_key, path, &file.source, arch) {
                Ok(indexed) => {
                    for entry in indexed.declarations.iter().cloned() {
                        let key = entry.key.clone();
                        indexes.register(entry.clone());
                        match declaration_index.get_mut(&key) {
                            Some(existing) => merge_declaration_entry(existing, entry),
                            None => {
                                declaration_index.insert(key, entry);
                            }
                        }
                    }
                    for (variant, owner) in &indexed.variant_members {
                        indexes.register_variant(variant, owner);
                    }
                    indexed_files.insert((group.dependency_key.to_string(), path.clone()), indexed);
                }
                Err(reason) => {
                    unindexed_source_files.insert(format!("{}::{path}", group.dependency_key), reason);
                }
            }
        }
    }
    // 首参为 `self` 的自由 `micro` 只能由方法位置调用命中：`.collect()` 只登记
    // selector，不产生名字引用，因此必须按选择名单独提升，否则依赖组裁剪后
    // consumer 的候选池里根本没有该声明。
    let extension_functions = indexed_files.values().flat_map(|file| file.extension_functions.iter().cloned()).collect::<BTreeSet<_>>();
    // 聚合身份与成员身份、别名与目标的关联必须在整个 inventory 索引完成后统一按声明身份建立：
    // 聚合与它的成员可以在同组的不同文件里，也可以跨依赖组（std 的 `imply i64: Hash` 与 core 的
    // `structure i64`），按文件边界或「短名 + namespace」连接都是名字近似。
    indexes.link(&visibility);
    // Primitive 自举身份表必须在需求展开之前建立：`[primitive("…")]` 的意义就是让 std
    // 尚未进入需求闭包时，编译器仍能按声明携带的身份识别类型、分配 carrier 布局。
    // owner/aliases 不靠字符串相等认领：每个携带者的身份引用由声明索引（Resolver）在其
    // 可见面内按绝对限定位置解析出来源声明，来源恰为自身的是规范 owner，来源为 owner 的
    // 是别名载体（封闭生成单元为宿主调用重声明自己用到的标量拼写，须能看到规范声明）。
    // 同一依赖组内重复、来源落空、位置歧义与并列冒领都在此结构化失败（fail-closed）。
    let primitive_identities = super::primitive_identity::build_primitive_identity_table(
        indexed_files.values().flat_map(|file| file.primitive_identities.iter().cloned()),
        &indexes,
        &visibility,
    )?;

    // `imply` 块是目标聚合的声明面事实：where 证据（`T: Equal`）在 HIR 调用解析时
    // 必须能在 trait 视图里看到实现，与「是否有调用点以成员形式选中 witness 方法」
    // 无关。这里按 `MemberOwner` 链接把每个 witness 方法解析到聚合声明身份，建立
    // owner → impl 方法 的反查表；保留判定在下面的固定点内按「聚合 + trait 双双需求」执行。
    // 该规则只扩展名字解析上界，body 物化仍由可达性门独立收口。
    let empty_visibility = BTreeSet::new();
    let mut impl_evidence_by_owner = BTreeMap::<DeclarationKey, Vec<DeclarationKey>>::new();
    let mut methods_by_owner = BTreeMap::<(&str, &[String], &str), Vec<&DeclarationKey>>::new();
    for (key, entry) in &declaration_index {
        if key.kind == DeclarationKind::Method && let Some(owner) = key.owner.as_deref() {
            methods_by_owner.entry((&key.dependency_key, &key.namespace, owner)).or_default().push(key);
        }
        if !matches!(key.kind, DeclarationKind::ImplyMethod | DeclarationKind::Imply) {
            continue;
        }
        let Some(DeclarationLink::MemberOwner(owner_reference)) = &entry.link
        else {
            continue;
        };
        let visible = visibility.get(&key.dependency_key).unwrap_or(&empty_visibility);
        for resolved in indexes.resolve(owner_reference, &key.namespace, visible) {
            // 别名目标按其 `AliasTarget` 链接跟进一层：`imply utf8: Hash` 的 `utf8`
            // 常是 `Utf8Text` 的别名，impl 声明的所有者必须是真实聚合身份。
            let aggregate = if resolved.kind == DeclarationKind::TypeAlias {
                declaration_index.get(&resolved).and_then(|alias| match &alias.link {
                    Some(DeclarationLink::AliasTarget(target)) => indexes.resolve(target, &resolved.namespace, visible).iter().next().cloned(),
                    _ => None,
                })
            }
            else {
                Some(resolved)
            };
            let Some(aggregate) = aggregate
            else {
                continue;
            };
            if matches!(
                aggregate.kind,
                DeclarationKind::Class | DeclarationKind::Structure | DeclarationKind::Union | DeclarationKind::Enum | DeclarationKind::Flags
            ) {
                impl_evidence_by_owner.entry(aggregate).or_default().push(key.clone());
            }
        }
    }

    let mut demanded = BTreeSet::new();
    let mut selectors = BTreeSet::<compiler_types::compiler_input::MemberSelector>::new();
    let mut queue = VecDeque::new();
    let mut touched_files = BTreeSet::<(String, String)>::new();
    // 测试入口身份就是测试名本身（run contract 的 `logical_entry`）：重名无法归属结果，
    // 必须在闭包边界结构化失败，而不是让下游择一执行。
    let mut test_entries = BTreeMap::<String, Vec<String>>::new();
    let mut test_entry_names = Vec::new();
    for group in groups.iter() {
        for file in group.files {
            let path = &file.path;
            let Some(indexed) = indexed_files.get(&(group.dependency_key.to_string(), path.clone()))
            else {
                continue;
            };
            for entry in &indexed.declarations {
                if entry.entry_point == Some(EntryPointKind::Test) {
                    test_entries.entry(entry.key.name.clone()).or_default().push(entry.key.encoded());
                }
            }
        }
    }
    if let Some((test_name, declarations)) = test_entries.iter().find(|(_, declarations)| declarations.len() > 1) {
        return Err(SemanticClosureError::DuplicateTestEntry { test_name: test_name.clone(), declarations: declarations.clone() }.into());
    }
    for group in groups.iter() {
        if !group.is_entry {
            continue;
        }
        // 入口组只为显式 `[export]` / `[main]` / `[test]` 声明提供 seed。
        // 「文件属于入口组」或「组顺序末项」都不是需求事实，不能提升组内全部声明。
        let mut seeded = false;
        for file in group.files {
            let path = &file.path;
            let file_id = (group.dependency_key.to_string(), path.clone());
            let Some(indexed) = indexed_files.get(&file_id)
            else {
                continue;
            };
            if !indexed.declarations.iter().any(|entry| entry.entry_point.is_some()) {
                continue;
            }
            for entry in &indexed.declarations {
                if entry.entry_point.is_some() {
                    if entry.entry_point == Some(EntryPointKind::Test) {
                        test_entry_names.push(entry.key.name.clone());
                    }
                    queue.push_back(entry.key.clone());
                    seeded = true;
                }
            }
            // 入口声明所在文件的 `using`/顶层语句是程序的一部分，
            // 必须与声明引用一起展开，否则只含模块级语句的文件会缺依赖。
            if touched_files.insert(file_id) {
                push_scoped_references(indexed, group.dependency_key, &visibility, &indexes, &mut selectors, &mut queue);
            }
        }
        if !seeded {
            let prefix = format!("{}::", group.dependency_key);
            let unindexed_source_files = unindexed_source_files
                .range(prefix.clone()..)
                .take_while(|(file, _)| file.starts_with(&prefix))
                .map(|(file, reason)| (file[prefix.len()..].to_string(), reason.clone()))
                .collect();
            return Err(SemanticClosureError::MissingEntryDeclaration {
                dependency_key: group.dependency_key.to_string(),
                unindexed_source_files,
                unseeded_member_families: unseeded_member_families(group, &indexed_files),
            }.into());
        }
    }
    // Resolver 选定的 host provider 是需求 seed，与入口声明同等对待：必须先进入固定点，
    // 才能把 provider 引用的类型、成员与辅助函数纳入闭包。若在固定点之后才插入 demanded，
    // provider 的引用永远不被遍历，被引用的聚合不会进入依赖组 HIR，随后类型绑定必然失败。
    enqueue_selected_host_providers(host_bindings, &declaration_index, &mut queue)?;
    for key in private_callables {
        if !declaration_index.contains_key(key) {
            return Err(SemanticClosureError::PrivateCallableNotFound(key.clone()).into());
        }
        queue.push_back(key.clone());
    }

    let utf8 = managed_win64_node.then(|| primitive_identities.iter()
        .find(|record| record.identity.text_family == Some(TextPrimitiveFamily::Utf8))).flatten();
    let mut utf8_demand = false;
    let mut utf8_representation = utf8.map(|record| record.declaration.clone());
    if let Some(record) = utf8 {
        for binding in host_bindings {
            if binding.contract == record.declaration {
                utf8_representation = Some(binding.provider.clone());
                break;
            }
        }
    }
    let array_identity = ["std".to_owned(), "collection".to_owned(), "Array".to_owned()];
    let mut array_candidates = BTreeSet::new();
    let mut array_literal_scopes = BTreeSet::new();
    let mut array_construction = None;
    let mut array_role_resolved = false;
    let mut selected_representations: BTreeMap<DeclarationKey, DeclarationKey> = host_bindings.iter()
        .filter(|binding| binding.contract.kind == DeclarationKind::Class)
        .map(|binding| (binding.contract.clone(), binding.provider.clone())).collect();
    let mut utf8_constructor = None;
    let mut utf8_role_resolved = false;
    let mut traits_by_impl = BTreeMap::<&DeclarationKey, BTreeSet<DeclarationKey>>::new();
    loop {
        let mut newly_demanded = BTreeSet::new();
        while let Some(key) = queue.pop_front() {
            if !demanded.insert(key.clone()) {
                continue;
            }
            newly_demanded.insert(key.clone());
            if let Some(file) = indexed_files.get(&(key.dependency_key.clone(), key.source_path.clone()))
                && (file.potential_array_literals.contains(&key) || file.module_has_potential_array_literal)
                && array_literal_scopes.insert(key.dependency_key.clone())
            {
                if let Some(visible) = visibility.get(&key.dependency_key) {
                    let candidates = indexes.resolve_identity_source(&array_identity, visible);
                    for owner in candidates.into_iter().filter(|owner| owner.kind == DeclarationKind::Class) {
                        if array_candidates.insert(owner.clone()) {
                            queue.push_back(owner);
                        }
                    }
                }
            }
            if let Some(record) = utf8.filter(|_| !utf8_demand) {
                let file = indexed_files.get(&(key.dependency_key.clone(), key.source_path.clone()));
                utf8_demand = key == record.declaration || record.aliases.contains(&key)
                    || file.is_some_and(|file| file.potential_text_literals.contains(&key) || file.module_has_potential_text_literal);
                if utf8_demand && !demanded.contains(&record.declaration) {
                    queue.push_back(record.declaration.clone());
                }
            }
            let entry = match declaration_index.get(&key) {
                Some(entry) => entry,
                None => continue,
            };
            let visible = visibility.get(&key.dependency_key).unwrap_or(&empty_visibility);
            if touched_files.insert((key.dependency_key.clone(), key.source_path.clone())) {
                if let Some(file) = indexed_files.get(&(key.dependency_key.clone(), key.source_path.clone())) {
                    push_scoped_references(file, &key.dependency_key, &visibility, &indexes, &mut selectors, &mut queue);
                }
            }
            // 成员方法被需求时，其拥有者聚合的声明外壳同样必须进入闭包。
            if let Some(owner) = &key.owner {
                for resolved in indexes.resolve(&[owner.clone()], &key.namespace, visible) {
                    queue.push_back(resolved);
                }
            }
            selectors.extend(entry.selectors.iter().cloned());
            if let Some(DeclarationLink::AliasTarget(target)) = &entry.link {
                for resolved in indexes.resolve(target, &key.namespace, visible) {
                    queue.push_back(resolved);
                }
            }
            for reference in &entry.references {
                for resolved in indexes.resolve(reference, &key.namespace, visible) {
                    queue.push_back(resolved);
                }
            }
        }
        if !newly_demanded.is_empty() {
            for binding in select_providers(&newly_demanded)? {
                if !declaration_index.contains_key(&binding.provider) {
                    return Err(SemanticClosureError::HostProviderNotResolved { symbol: binding.provider.encoded() }.into());
                }
                if utf8.is_some_and(|record| binding.contract == record.declaration) {
                    utf8_representation = Some(binding.provider.clone());
                }
                if binding.contract.kind == DeclarationKind::Class {
                    selected_representations.insert(binding.contract, binding.provider.clone());
                }
                queue.push_back(binding.provider);
            }
        }
        // 选择名驱动的成员提升：成员调用的接收者类型在索引阶段不可知，
        // 因此只有「该名字确实出现在闭包需求中」且「其拥有聚合已被需求」两条
        // 结构化事实同时成立时，成员才作为该聚合的成员进入闭包。
        let mut promoted = BTreeSet::new();
        for aggregate in &demanded {
            if !indexes.is_owner(aggregate) {
                continue;
            }
            for member in indexes.selected_members(aggregate, &selectors) {
                if !demanded.contains(&member) {
                    promoted.insert(member);
                }
            }
        }
        // 方法位置的扩展函数保留：`.collect()` 这类成员调用只在索引阶段贡献
        // selector，接收者类型不可知，既不能产生名字引用，也不属于任何聚合的成员。
        // 保留条件仍是两条声明面事实：选择名确实出现在闭包需求中，且该声明所在
        // 依赖组对某个已需求声明可见。是否真正匹配由 HIR 调用解析按接收者类型决定。
        for extension in &extension_functions {
            let selected = declaration_index
                .get(extension)
                .and_then(|entry| entry.member_selector.as_ref())
                .is_some_and(|declared| selectors.iter().any(|request| request.selects(declared)));
            if !selected || demanded.contains(extension) {
                continue;
            }
            let visible_from_demanded = demanded.iter().any(|demanded_key| {
                visibility.get(&demanded_key.dependency_key).is_some_and(|visible| visible.contains(&extension.dependency_key))
            });
            if visible_from_demanded {
                promoted.insert(extension.clone());
            }
        }
        // trait 方法槽随 trait 身份保留：`C: Trait` 这类 bound 在 HIR 解析静态 trait
        // 调用与 witness 分派时必须看到方法声明槽。只保留空 trait 会让候选表没有槽位，
        // 调用退化成按末段名字撞实现成员的伪歧义。方法槽是声明事实，方法体的可达性
        // 仍由物化门控制，不因本条扩大 body 集合。
        for key in newly_demanded.iter().filter(|key| key.kind == DeclarationKind::Trait) {
            let owner = (key.dependency_key.as_str(), key.namespace.as_slice(), key.name.as_str());
            if let Some(methods) = methods_by_owner.get(&owner) {
                promoted.extend(methods.iter().copied().filter(|method| !demanded.contains(*method)).cloned());
            }
        }
        // 默认方法的选择名提升：成员调用的 selector 已在闭包需求里，但 trait 自身可能
        // 只以 impl 证据存在。若被需求聚合的 impl 方法引用了某个 trait，且该 trait
        // 声明了同名方法，则该 trait 必须随方法槽进入闭包；后续「trait 方法槽随 trait
        // 身份保留」会带入声明槽，「证据驱动 impl 保留」会带入实现外壳与默认方法体。
        for impl_methods in demanded.iter().filter_map(|aggregate| impl_evidence_by_owner.get(aggregate)) {
            for method in impl_methods {
                // Resolution depends on the frozen inventory and visibility, not the growing demand sets.
                let traits = traits_by_impl.entry(method).or_insert_with(|| {
                    let visible = visibility.get(&method.dependency_key).unwrap_or(&empty_visibility);
                    declaration_index.get(method).into_iter().flat_map(|entry| &entry.references)
                        .flat_map(|reference| indexes.resolve(reference, &method.namespace, visible))
                        .filter_map(|resolved| match resolved.kind {
                            DeclarationKind::Trait => Some(resolved),
                            DeclarationKind::TypeAlias => declaration_index.get(&resolved).and_then(|alias| match &alias.link {
                                Some(DeclarationLink::AliasTarget(target)) => indexes.resolve(target, &resolved.namespace, visible)
                                    .into_iter().find(|key| key.kind == DeclarationKind::Trait),
                                _ => None,
                            }),
                            _ => None,
                        })
                        .collect()
                });
                for trait_key in traits.iter().filter(|key| !demanded.contains(*key)) {
                    let owner = (trait_key.dependency_key.as_str(), trait_key.namespace.as_slice(), trait_key.name.as_str());
                    if methods_by_owner.get(&owner).is_some_and(|methods| methods.iter().any(|candidate| {
                        declaration_index.get(*candidate).and_then(|entry| entry.member_selector.as_ref())
                            .is_some_and(|declared| selectors.iter().any(|request| request.selects(declared)))
                    })) {
                        promoted.insert(trait_key.clone());
                    }
                }
            }
        }
        // 证据驱动的 impl 保留：`T: Equal` 这类 where 证据在 HIR 调用解析时必须能看到
        // 目标聚合的实现，即使没有任何调用点以成员形式选中 witness 方法。保留条件要求
        // 两条声明面事实同时成立——目标聚合已被需求，且 impl 实现的 trait 本身已被需求
        // （trait 别名按 `AliasTarget` 跟进到真实 trait 声明）。「外壳始终物化」会破坏
        // §3.1 的需求闭包上界含义，故不以聚合单独决定保留。
        for aggregate in &demanded {
            let Some(impl_methods) = impl_evidence_by_owner.get(aggregate)
            else {
                continue;
            };
            for method in impl_methods {
                if demanded.contains(method) {
                    continue;
                }
                let implements_demanded_trait = traits_by_impl.get(method).is_some_and(|traits| traits.iter().any(|key| demanded.contains(key)));
                if implements_demanded_trait {
                    promoted.insert(method.clone());
                }
            }
        }
        if promoted.is_empty() && queue.is_empty() {
            // At this stage a literal may still type as a nominal collection.
            // Retain a candidate only for a representation known to have been
            // selected. This is an inventory bound, never a callable root.
            if !array_role_resolved && array_candidates.len() == 1
                && let Some(representation) = array_candidates.first().and_then(|owner| selected_representations.get(owner))
            {
                array_role_resolved = true;
                array_construction = resolve_representation_role(
                    representation, indexed_files.values().flat_map(|file| &file.array_construction_roles),
                    &indexes, &visibility, SemanticClosureError::ArrayConstruction,
                )?;
                if let Some(constructor) = &array_construction {
                    queue.push_back(constructor.clone());
                    continue;
                }
            }
            if utf8_demand && !utf8_role_resolved {
                utf8_role_resolved = true;
                let representation = utf8_representation.as_ref().expect("UTF-8 demand has a canonical declaration");
                utf8_constructor = resolve_win64_node_utf8_input(representation, indexed_files.values(), &indexes, &visibility)?;
                if let Some(constructor) = &utf8_constructor {
                    queue.push_back(constructor.clone());
                    continue;
                }
            }
            break;
        }
        queue.extend(promoted);
    }

    let mut closure_groups = Vec::with_capacity(groups.len());
    for group in groups.iter() {
        let dependency_key = group.dependency_key;
        // body lowering 边界只由被需求声明身份产生；入口组不再按文件整体下沉。
        let mut body_lowering_source_paths = BTreeSet::new();
        let mut body_lowering_declarations = BTreeSet::new();
        for key in &demanded {
            if key.dependency_key == dependency_key {
                body_lowering_declarations.insert(key.clone());
                body_lowering_source_paths.insert(key.source_path.clone());
            }
        }
        let primary_space_imports_without_bodies = group
            .files
            .iter()
            .filter(|file| !body_lowering_source_paths.contains(&file.path))
            .filter_map(|file| indexed_files.get(&(dependency_key.to_string(), file.path.clone())))
            .filter_map(|indexed| indexed.primary_space_imports.clone())
            .collect();
        closure_groups.push(GroupSemanticClosure {
            dependency_key: dependency_key.to_string(),
            body_lowering_source_paths,
            body_lowering_declarations,
            primary_space_imports_without_bodies,
        });
    }

    let digest = compute_closure_digest(&closure_groups, &indexed_files, private_callables.iter().chain(&utf8_constructor).chain(&array_construction), arch);
    Ok(SemanticClosure {
        groups: closure_groups,
        declaration_index,
        demanded_declarations: demanded,
        test_entries: test_entry_names,
        primitive_identities,
        unindexed_source_files,
        win64_node_utf8_input: utf8_constructor,
        array_construction,
        digest,
    })
}

fn resolve_win64_node_utf8_input<'a>(
    representation: &DeclarationKey,
    files: impl Iterator<Item = &'a IndexedFile>,
    indexes: &DeclarationIndexes,
    visibility: &BTreeMap<String, BTreeSet<String>>,
) -> Result<Option<DeclarationKey>, SemanticClosureError> {
    resolve_representation_role(representation, files.flat_map(|file| &file.utf8_roles), indexes, visibility, SemanticClosureError::Win64NodeUtf8Input)
}

fn resolve_representation_role<'a>(
    representation: &DeclarationKey,
    candidates: impl Iterator<Item = &'a (DeclarationKey, Option<super::ReferencePath>)>,
    indexes: &DeclarationIndexes,
    visibility: &BTreeMap<String, BTreeSet<String>>,
    error: impl Fn(String) -> SemanticClosureError,
) -> Result<Option<DeclarationKey>, SemanticClosureError> {
    let source_package = crate::compiler::foundation::workspace_foundation_owner(&representation.dependency_key)
        .unwrap_or(&representation.dependency_key);
    let mut binding: Option<&DeclarationKey> = None;
    for (candidate, owner) in candidates {
        // An application or sibling package cannot assign a role to somebody
        // else's representation, even if the declaration is visible to it.
        if candidate.dependency_key != source_package && candidate.dependency_key != representation.dependency_key {
            continue;
        }
        let invalid = |reason| error(format!("{}: {reason}", candidate.encoded()));
        let owner = owner.as_ref().ok_or_else(|| invalid("expected one qualified representation reference"))?;
        let resolved = indexes.resolve_identity_source(owner, &visibility[&candidate.dependency_key]);
        if resolved.len() != 1 {
            return Err(invalid("representation reference must resolve uniquely"));
        }
        if !resolved.contains(representation) {
            continue;
        }
        if let Some(other) = binding.replace(candidate) {
            return Err(error(format!(
                "competing constructors {} and {} for {}", other.encoded(), candidate.encoded(), representation.encoded()
            )));
        }
    }
    Ok(binding.cloned())
}

fn enqueue_selected_host_providers(
    host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
    declaration_index: &BTreeMap<DeclarationKey, DeclarationIndexEntry>,
    queue: &mut VecDeque<DeclarationKey>,
) -> Result<(), SemanticClosureError> {
    for binding in host_bindings {
        if !declaration_index.contains_key(&binding.provider) {
            return Err(SemanticClosureError::HostProviderNotResolved { symbol: binding.provider.encoded() });
        }
        queue.push_back(binding.provider.clone());
    }
    Ok(())
}

/// 入口组内没有入口注解、但声明了 witness 成员族的 `imply`（按文件 + 拥有者归组）。
///
/// 诊断要指名这些族，让「整组没有入口注解」与「实例成员族缺少表面注解」不再混为一谈：
/// 前者是程序合同缺失，后者是实例入口形态尚未进入表面合同（ABI 决策点）。
fn unseeded_member_families(group: &ClosureGroupInput<'_>, indexed_files: &BTreeMap<(String, String), IndexedFile>) -> Vec<String> {
    let mut families = BTreeMap::<(String, String), BTreeSet<String>>::new();
    for file in group.files {
        let path = &file.path;
        let Some(indexed) = indexed_files.get(&(group.dependency_key.to_string(), path.clone()))
        else {
            continue;
        };
        for entry in &indexed.declarations {
            if entry.key.kind != DeclarationKind::ImplyMethod {
                continue;
            }
            let Some(owner) = entry.key.owner.as_deref()
            else {
                continue;
            };
            families.entry((path.clone(), owner.to_string())).or_default().insert(entry.key.name.clone());
        }
    }
    families
        .into_iter()
        .map(|((path, owner), names)| format!("`imply {owner} {{ {} }}` ({path})", names.into_iter().collect::<Vec<_>>().join(", ")))
        .collect()
}

/// 合并共享同一 `DeclarationKey` 的多条声明索引事实。
///
/// `DeclarationKey` 只编码「依赖组 + 文件 + namespace + 种类 + owner + 名字」，不含签名：
/// 同一文件内的同名同 arity 顶层 `micro` 重载组（以及同 owner 的同名不同 arity 成员）
/// 因此共享一个身份。需求展开按身份进行，同一身份下每条声明的引用/选择名事实都是
/// 「目标模块能看见哪些声明」的上界来源，必须并集保留。只保留任一条会让其余重载
/// 签名与体内的引用从闭包事实中消失（`std.math.abs(f64)` 的 `f64` 类型引用被同文件
/// `abs(i64)` 覆盖），仅被它引用的聚合连同其运算符实现一起被裁掉，最终在下游降成
/// 同文件同名候选无匹配的伪重载失败。
fn merge_declaration_entry(existing: &mut DeclarationIndexEntry, incoming: DeclarationIndexEntry) {
    existing.references.extend(incoming.references);
    existing.selectors.extend(incoming.selectors);
    existing.import_paths.extend(incoming.import_paths);
    if existing.entry_point.is_none() {
        existing.entry_point = incoming.entry_point;
    }
    if existing.link.is_none() {
        existing.link = incoming.link;
    }
}

/// 构造顶层 `micro` 的冻结声明身份。
pub fn micro_declaration_key(dependency_key: &str, source_path: &str, namespace: &[String], name: &str) -> DeclarationKey {
    DeclarationKey {
        dependency_key: dependency_key.to_string(),
        source_path: source_path.to_string(),
        namespace: namespace.to_vec(),
        kind: DeclarationKind::Micro,
        owner: None,
        name: name.to_string(),
        member_selector: None,
    }
}

/// 解析一组「namespace 段 + 名字路径」引用并把命中的声明身份入队；
/// 文件级成员选择名只登记为选择事实，不参与自由名解析。
fn push_scoped_references(
    file: &IndexedFile,
    group: &str,
    visibility: &BTreeMap<String, BTreeSet<String>>,
    indexes: &DeclarationIndexes,
    selectors: &mut BTreeSet<compiler_types::compiler_input::MemberSelector>,
    queue: &mut VecDeque<DeclarationKey>,
) {
    let empty = BTreeSet::new();
    let visible = visibility.get(group).unwrap_or(&empty);
    selectors.extend(file.module_selectors.iter().cloned());
    for (namespace, reference) in &file.module_references {
        for resolved in indexes.resolve(reference, namespace, visible) {
            queue.push_back(resolved);
        }
    }
}
fn compute_closure_digest<'a>(
    groups: &[GroupSemanticClosure], files: &BTreeMap<(String, String), IndexedFile>,
    private_callables: impl Iterator<Item = &'a DeclarationKey>, arch: &str,
) -> String {
    let mut parts = vec![format!("planner:{CLOSURE_PLANNER_VERSION}"), format!("arch:{arch}")];
    for key in private_callables.collect::<BTreeSet<_>>() {
        parts.push(format!("private-root:{}", key.encoded()));
    }
    for group in groups {
        parts.push(format!("group:{}", group.dependency_key));
        for key in &group.body_lowering_declarations {
            parts.push(format!("decl:{}", key.encoded()));
        }
        for path in &group.body_lowering_source_paths {
            parts.push(format!("path:{path}"));
            if let Some(file) = files.get(&(group.dependency_key.clone(), path.clone())) {
                parts.push(format!("content:{}", file.source_digest));
            }
        }
    }
    let borrowed = parts.iter().map(String::as_str).collect::<Vec<_>>();
    combined_content_hash(&borrowed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use compiler_types::compiler_input::{CompilerSourceFile, CompilerSourceGroup};
    use std::collections::BTreeSet;

    fn source_file(path: &str, source: &str) -> CompilerSourceFile {
        CompilerSourceFile { path: path.into(), source: source.into() }
    }

    #[test]
    fn win64_node_role_uses_the_selected_representation_and_demands_its_dependencies() {
        let core = CompilerSourceGroup::single_source("core", "core", "namespace std.text;\n\
            [primitive(std::text::utf8)] [host_contract] class Text {}\n\
            type utf8 = Text;\n\
            [win64_node_utf8_input(std::text::Text)] private micro fallback(x: i64) -> i64 { return x }");
        let adapter = CompilerSourceGroup::single_source("adapter", "adapter", "namespace adapter;\n\
            [host_provider(std::text::Text)] class Representation {}\n\
            [host_contract] micro helper(x: i64) -> i64\n\
            [win64_node_utf8_input(adapter::Representation)] private micro construct(x: i64) -> i64 { return helper(x) }\n\
            private micro other(x: i64) -> i64 { return helper(x) }")
            .with_direct_dependencies(vec!["core".into()]);
        let service = CompilerSourceGroup::single_source("service", "service", "namespace service;\n\
            [host_provider(adapter::helper)] micro implementation(x: i64) -> i64 { return x }")
            .with_direct_dependencies(vec!["adapter".into()]);
        let app = CompilerSourceGroup::single_source("app", "app", "namespace app;\n\
            [export] micro run(input: std::text::utf8) -> i64 { return 0 }\n\
            [win64_node_utf8_input(adapter::Representation)] private micro decoy(x: i64) -> i64 { return x }")
            .with_direct_dependencies(vec!["core".into(), "adapter".into(), "service".into()]).as_entry();
        let mut groups = [core, adapter, service, app];
        let key = |dependency: &str, kind, namespace: &[&str], name: &str| DeclarationKey {
            dependency_key: dependency.into(), source_path: format!("{dependency}.v"), kind, owner: None,
            namespace: namespace.iter().map(|part| (*part).into()).collect(), name: name.into(), member_selector: None,
        };
        let representation = CompilerHostProviderBinding {
            contract: key("core", DeclarationKind::Class, &["std", "text"], "Text"),
            provider: key("adapter", DeclarationKind::Class, &["adapter"], "Representation"),
            required_capabilities: Vec::new(), foreign_bindings: Vec::new(),
        };
        let implementation = CompilerHostProviderBinding {
            contract: key("adapter", DeclarationKind::Micro, &["adapter"], "helper"),
            provider: key("service", DeclarationKind::Micro, &["service"], "implementation"),
            required_capabilities: Vec::new(), foreign_bindings: Vec::new(),
        };
        let plan = source_group_closure_selecting_host_providers(&groups, "x86_64", true, |demand| {
            Ok::<_, SemanticClosureError>([&representation, &implementation].into_iter()
                .filter(|binding| demand.contains(&binding.contract)).cloned().collect())
        }).unwrap();
        assert_eq!(plan.win64_node_utf8_input, Some(key("adapter", DeclarationKind::Micro, &["adapter"], "construct")));
        assert!(plan.demanded_declarations.contains(&implementation.provider));
        assert!(!plan.demanded_declarations.iter().any(|key| key.name == "decoy" || key.name == "fallback"));

        let evidence = |groups: &[CompilerSourceGroup]| crate::compiler::emitter::pipeline::win64_node_source_evidence(
            groups, &[representation.clone(), implementation.clone()], "x86_64",
        ).unwrap();
        let first = evidence(&groups);
        let marker = "[win64_node_utf8_input(adapter::Representation)] ";
        let source = &mut groups[1].sources[0].source;
        *source = source.replace(marker, "").replace("private micro other", &format!("{marker}private micro other"));
        let second = evidence(&groups);
        assert_ne!(first.1, second.1);
        let actual = source_group_closure_for_delivery(&groups, &[], &[], "x86_64", false).unwrap();
        assert!(actual.win64_node_utf8_input.is_none());
    }

    #[test]
    fn array_construction_inventory_retains_only_the_selected_owner_candidate() {
        let std = CompilerSourceGroup::single_source("std", "std", "namespace std.collection;
            [host_contract] class Array<T> {}
            [array_from_elements(std::collection::Array)] private micro fallback<T>() -> [T] { return [] }");
        let adapter = CompilerSourceGroup::single_source("adapter", "adapter", "namespace adapter;
            [host_provider(std::collection::Array)] class Representation<T> {}
            private micro helper() -> i64 { return 7 }
            [array_from_elements(adapter::Representation)] private micro construct<T>() -> Representation<T> {
                let n = helper()
                return Representation::<T> {}
            }")
            .with_direct_dependencies(vec!["std".into()]);
        let app = CompilerSourceGroup::single_source("app", "app", "namespace app;
            [export] micro run() -> [i64] { return [] }
            [array_from_elements(adapter::Representation)] private micro decoy() -> i64 { return 0 }")
            .with_direct_dependencies(vec!["std".into(), "adapter".into()]).as_entry();
        let binding = CompilerHostProviderBinding {
            contract: DeclarationKey {
                dependency_key: "std".into(), source_path: "std.v".into(), kind: DeclarationKind::Class,
                namespace: vec!["std".into(), "collection".into()], owner: None, name: "Array".into(), member_selector: None,
            },
            provider: DeclarationKey {
                dependency_key: "adapter".into(), source_path: "adapter.v".into(), kind: DeclarationKind::Class,
                namespace: vec!["adapter".into()], owner: None, name: "Representation".into(), member_selector: None,
            },
            required_capabilities: Vec::new(), foreign_bindings: Vec::new(),
        };
        let mut groups = [std, adapter, app];
        let select = |groups: &[CompilerSourceGroup]| source_group_closure_selecting_host_providers(groups, "x86_64", false, |demand| {
            Ok::<_, SemanticClosureError>(demand.contains(&binding.contract).then(|| binding.clone()).into_iter().collect())
        }).unwrap();
        let plan = select(&groups);
        let constructor = micro_declaration_key("adapter", "adapter.v", &["adapter".into()], "construct");
        let helper = micro_declaration_key("adapter", "adapter.v", &["adapter".into()], "helper");
        assert_eq!(plan.array_construction, Some(constructor.clone()));
        assert!(plan.demanded_declarations.contains(&constructor));
        assert!(plan.demanded_declarations.contains(&helper));
        assert!(!plan.demanded_declarations.iter().any(|key| matches!(key.name.as_str(), "decoy" | "fallback")));
        let ordinary = source_group_closure(&groups, "x86_64").unwrap();
        assert!(ordinary.array_construction.is_none());
        assert!(!ordinary.demanded_declarations.contains(&helper));

        // Visibility + the decoy are insufficient without a demanded use.
        groups[2].sources[0].source = groups[2].sources[0].source.replace("-> [i64] { return [] }", "-> i64 { return 0 }");
        let unused = select(&groups);
        assert!(unused.array_construction.is_none());
        assert!(!unused.demanded_declarations.contains(&helper));
    }

    #[test]
    fn type_alias_target_enters_closure_with_split_entry_file() {
        let groups = [
            ClosureGroupInput {
                dependency_key: "stdlib",
                module_name: "stdlib",
                direct_dependencies: &[],
                is_entry: false,
                files: &[
                    source_file("text/Utf8Text.v", "namespace std.text;\nclass Utf8Text { _repr: [u8] }"),
                    source_file("text/_.v", "namespace! std.text;\ntype utf8 = Utf8Text;"),
                ],
            },
            ClosureGroupInput {
                dependency_key: "app",
                module_name: "app",
                direct_dependencies: &["stdlib"],
                is_entry: true,
                files: &[source_file("solution.v", "namespace std.text;\n[export] micro run(value: utf8) -> i32 { return 0 }")],
            },
        ];
        let closure = plan_semantic_closure(&groups, "wasm32").expect("closure");
        let std_paths = &closure.groups[0].body_lowering_source_paths;
        assert!(std_paths.contains("text/_.v"), "paths: {std_paths:?}");
        assert!(std_paths.contains("text/Utf8Text.v"), "paths: {std_paths:?}");
    }

    #[test]
    fn imply_body_free_function_reference_pulls_same_file_top_level_micro() {
        // 复现 `std.collection.hash_utf8 unresolved`：imply body 里调用的同文件顶层 micro
        // 必须通过 demand graph 被拉进闭包，而不是靠源码顺序或 workaround。
        let groups = [
            ClosureGroupInput {
                dependency_key: "std",
                module_name: "std",
                direct_dependencies: &[],
                is_entry: false,
                files: &[source_file(
                    "source/collection/HashPrimitives.v",
                    r#"namespace std.collection;

micro hash_utf8(s: utf8) -> usize {
    return 0
}

structure utf8 {
    _repr: [u8]
}

imply utf8: Hash {
    micro hash(self) -> usize {
        return hash_utf8(self)
    }
}
"#,
                )],
            },
            ClosureGroupInput {
                dependency_key: "app",
                module_name: "app",
                direct_dependencies: &["std"],
                is_entry: true,
                files: &[source_file(
                    "solution.v",
                    r#"namespace std.text;
[export] micro run(s: std::collection::utf8) -> usize { return s.hash() }
"#,
                )],
            },
        ];
        let closure = plan_semantic_closure(&groups, "wasm32").expect("closure");
        let std_group = &closure.groups[0];
        let demanded = &std_group.body_lowering_declarations;
        // 顶层 `hash_utf8` 必须进入 demanded；否则 retain 会把它从 AST 里裁掉，
        // lowering 自然找不到它，HIR 就会报 unresolved。
        assert!(
            demanded.iter().any(|key| key.kind == DeclarationKind::Micro && key.name == "hash_utf8"),
            "hash_utf8 must be demanded; actual demanded: {demanded:#?}"
        );
    }

    #[test]
    fn same_file_imply_free_func_refs_resolve_even_when_free_func_after_imply() {
        // 额外验证：即使 free function 声明在 imply 之后，demand graph 仍能正确拉它进来。
        // 这就是 workaround（把 hash_utf8 移到 imply 之前）要证明不必要。
        let groups = [
            ClosureGroupInput {
                dependency_key: "std",
                module_name: "std",
                direct_dependencies: &[],
                is_entry: false,
                files: &[source_file(
                    "source/collection/HashPrimitives.v",
                    r#"namespace std.collection;

structure utf8 {
    _repr: [u8]
}

# imply 在顶层 micro 之前声明
imply utf8: Hash {
    micro hash(self) -> usize {
        return hash_utf8(self)
    }
}

# 顶层 micro 在 imply 之后声明
micro hash_utf8(s: utf8) -> usize {
    return 0
}
"#,
                )],
            },
            ClosureGroupInput {
                dependency_key: "app",
                module_name: "app",
                direct_dependencies: &["std"],
                is_entry: true,
                files: &[source_file(
                    "solution.v",
                    r#"namespace std.text;
[export] micro run(s: std::collection::utf8) -> usize { return s.hash() }
"#,
                )],
            },
        ];
        let closure = plan_semantic_closure(&groups, "wasm32").expect("closure");
        let std_group = &closure.groups[0];
        let demanded = &std_group.body_lowering_declarations;
        assert!(
            demanded.iter().any(|key| key.kind == DeclarationKind::Micro && key.name == "hash_utf8"),
            "hash_utf8 must be demanded even when declared after imply; actual demanded: {demanded:#?}"
        );
    }
}
