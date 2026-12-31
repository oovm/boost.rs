use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

use compiler_target::{ArtifactContract, CanonicalTarget};
use language_valkyrie::compiler::{
    semantic::closure::{
        DeclarationIndexEntry, DeclarationIndexes, DeclarationKey, ReferencePath, SemanticClosureError, index_parsed_root,
        source_group_closure_selecting_host_providers,
    },
    syntax::{conditions::{GateInputs, NativeHeapSelection}, surface::parse_source_with_identity},
};

use crate::legion::workspace::source_snapshot::compile_source_snapshot;

use super::{
    capability::{provider_matches_target, target_host_capability_space},
    condition_eval::{provider_passes_gate_axis, provider_passes_target_axis},
    host_inventory_ast::collect_host_inventory_from_root,
    types::{PlannedHostContract, PlannedHostProvider, PlannedHostProviderExclusion, PlannedSemanticSourceGroup, PlannerError, PlannerResult},
};

#[derive(Debug, Default)]
pub(crate) struct HostInventory {
    pub(crate) contracts: Vec<PlannedHostContract>,
    pub(crate) providers: Vec<PlannedHostProvider>,
    pub(crate) selected_providers: Vec<PlannedHostProvider>,
    /// 因 feature gate 未启用而被排除的 provider（编译期诊断事实）。
    pub(crate) gated_out_providers: Vec<PlannedHostProviderExclusion>,
    /// 声明自身 foreign binding 给出的能力（仅非空项），按冻结声明身份索引。
    pub(crate) declaration_capabilities: BTreeMap<DeclarationKey, BTreeSet<String>>,
    /// 声明体内真实调用点的 callee 路径；与语义闭包共用同一份 AST 引用收集。
    pub(crate) declaration_calls: BTreeMap<DeclarationKey, BTreeSet<ReferencePath>>,
    /// 本次 inventory 的声明索引原稿：调用边按与语义闭包相同的可见性合同解析。
    pub(crate) declaration_entries: Vec<DeclarationIndexEntry>,
    /// Type providers carry a parsed declaration path, never a textual contract lookup key.
    pub(crate) type_provider_references: BTreeMap<DeclarationKey, Option<ReferencePath>>,
}

pub(crate) fn collect_host_inventory(
    groups: &[PlannedSemanticSourceGroup],
    target: CanonicalTarget,
    arch: &str,
    gate_inputs: GateInputs<'_>,
) -> PlannerResult<HostInventory> {
    let mut inventory = HostInventory::default();
    for group in groups {
        let manifest_dir = fs::canonicalize(&group.manifest_dir)?;
        for source_file in &group.source_files {
            let resolved = fs::canonicalize(source_file)?;
            let source_path = resolved
                .strip_prefix(&manifest_dir)
                .map_err(|_| {
                    PlannerError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("源码文件 {} 不属于源码组 `{}` 的 manifest 目录", source_file.display(), group.dependency_key),
                    ))
                })?
                .to_string_lossy()
                .replace('\\', "/");
            let source = fs::read_to_string(source_file)?;
            let root = parse_source_with_identity(&source, &source_path)
                .map_err(|error| PlannerError::CompileFailed { message: error.to_string() })?;
            // 与 host inventory 共用同一棵解析树建声明索引：能力闭包的调用边解析
            // 与语义闭包的名字事实一致，不另造第二份名字表。
            let indexed = index_parsed_root(&group.dependency_key, &source_path, &source, &root);
            inventory.declaration_entries.extend(indexed.declarations);
            collect_host_inventory_from_root(&group.dependency_key, &source_path, source_file, &source, &root, &mut inventory);
        }
    }

    inventory
        .contracts
        .sort_by(|left, right| left.id.cmp(&right.id).then(left.source_file.cmp(&right.source_file)).then(left.line.cmp(&right.line)));
    inventory.contracts.dedup_by(|left, right| left.key == right.key);
    inventory.providers.sort_by(|left, right| {
        left.contract
            .cmp(&right.contract)
            .then(left.symbol.cmp(&right.symbol))
            .then(left.source_file.cmp(&right.source_file))
            .then(left.line.cmp(&right.line))
    });
    inventory.providers.dedup_by(|left, right| left.key == right.key && left.contract == right.contract);
    resolve_inventory(&mut inventory, groups, target, gate_inputs)?;
    let compiler_groups = compile_source_snapshot(groups).map_err(|error| PlannerError::CompileFailed { message: error.to_string() })?;
    let mut selected_providers = Vec::new();
    let mut gated_out_providers = Vec::new();
    let managed_win64_node = matches!(gate_inputs.host_abi, Some(ArtifactContract::NodeApi)) && gate_inputs.native_heap == Some(NativeHeapSelection::Tracing);
    let closure = source_group_closure_selecting_host_providers(&compiler_groups, arch, managed_win64_node, |newly_demanded| {
        let (selected, gated_out) =
            select_host_providers(&inventory.contracts, &inventory.providers, Some(newly_demanded), target, gate_inputs)?;
        let bindings = super::bindings::compiler_host_provider_bindings(&selected)?;
        selected_providers.extend(selected);
        gated_out_providers.extend(gated_out);
        Ok::<_, HostDemandError>(bindings)
    });
    match closure {
        Ok(_) => {}
        Err(HostDemandError::Closure(SemanticClosureError::MissingEntryDeclaration { .. })) => {
            (selected_providers, gated_out_providers) =
                select_host_providers(&inventory.contracts, &inventory.providers, None, target, gate_inputs)?;
        }
        Err(HostDemandError::Closure(error)) => return Err(PlannerError::CompileFailed { message: error.to_string() }),
        Err(HostDemandError::Selection(error)) => return Err(error),
    }
    selected_providers.sort_by(compare_host_providers);
    inventory.selected_providers = selected_providers;
    inventory.gated_out_providers = gated_out_providers;
    Ok(inventory)
}

enum HostDemandError {
    Closure(SemanticClosureError),
    Selection(PlannerError),
}

impl From<SemanticClosureError> for HostDemandError {
    fn from(error: SemanticClosureError) -> Self {
        Self::Closure(error)
    }
}

impl From<PlannerError> for HostDemandError {
    fn from(error: PlannerError) -> Self {
        Self::Selection(error)
    }
}

/// 把 provider 的 required capabilities 扩展为「声明属性 ∪ 体内可达调用边闭包」。
///
/// provider 常把宿主能力藏在同文件的私有 glue 里（`host_provider` 本体只做转接，
/// `[js_builtin]` 在它调用的 glue 声明上）。能力归属必须沿真实 callee 传播：
///
/// - 边来自 [`References::calls`]，即 AST 遍历中 `ApplyCall` 的 callee，不是「文件里
///   提到了某个名字」；未被调用的同文件 glue 不会贡献能力。
/// - 解析复用 [`DeclarationIndexes`] 与 `direct_dependencies` 可见性，和语义闭包的
///   `source_group_closure_with_host_bindings` 是同一套名字事实。
/// - 这是编译期 host binding 的前置上界：`host_callable_instances` 与
///   `resolve_host_provider_bindings` 在 HIR 物化后按实例身份重新判定「谁被真调用」，
///   本层只负责让 provider 的候选能力与它体内的调用边一致。
fn resolve_inventory(
    inventory: &mut HostInventory, groups: &[PlannedSemanticSourceGroup], target: CanonicalTarget, gate_inputs: GateInputs<'_>,
) -> PlannerResult<()> {
    let inventory_keys = groups.iter().map(|group| group.dependency_key.as_str()).collect::<BTreeSet<_>>();
    let visibility = groups
        .iter()
        .map(|group| {
            let mut visible = BTreeSet::from([group.dependency_key.clone()]);
            visible.extend(group.direct_dependencies.iter().filter(|dependency| inventory_keys.contains(dependency.as_str())).cloned());
            (group.dependency_key.clone(), visible)
        })
        .collect::<BTreeMap<String, BTreeSet<String>>>();
    let mut indexes = DeclarationIndexes::default();
    for entry in std::mem::take(&mut inventory.declaration_entries) {
        indexes.register(entry);
    }
    indexes.link(&visibility);

    let type_contracts = inventory.contracts.iter().filter(|contract| is_type_declaration(&contract.key)).map(|contract| &contract.key).collect::<BTreeSet<_>>();
    let empty_visible = BTreeSet::new();
    for provider in &mut inventory.providers {
        let Some(reference) = inventory.type_provider_references.get(&provider.key) else {
            continue;
        };
        let active = provider_passes_target_axis(provider, target) && provider_passes_gate_axis(provider, gate_inputs);
        let visible = visibility.get(&provider.key.dependency_key).unwrap_or(&empty_visible);
        let matches = reference.as_ref().map(|path| indexes.resolve(path, &provider.key.namespace, visible)).unwrap_or_default();
        let mut matches = matches.into_iter().filter(is_type_declaration);
        let Some(contract) = matches.next() else {
            if !active {
                continue;
            }
            return Err(PlannerError::UnknownHostProviderContract {
                provider: provider.symbol.clone(), contract: provider.contract.clone(), source_file: provider.source_file.clone(), line: provider.line,
            });
        };
        if matches.next().is_some() {
            if !active {
                continue;
            }
            return Err(PlannerError::CompileFailed {
                message: format!("ambiguous type host contract '{}' for '{}'", provider.contract, provider.symbol),
            });
        }
        if !type_contracts.contains(&contract) || contract == provider.key {
            if !active {
                continue;
            }
            return Err(PlannerError::UnknownHostProviderContract {
                provider: provider.symbol.clone(), contract: provider.contract.clone(), source_file: provider.source_file.clone(), line: provider.line,
            });
        }
        if contract.kind != provider.key.kind {
            if !active {
                continue;
            }
            return Err(PlannerError::CompileFailed {
                message: format!("type host provider '{}' changes the declaration kind of '{}'", provider.symbol, provider.contract),
            });
        }
        provider.contract_key = Some(contract);
    }

    let mut resolved_callees = BTreeMap::new();
    let resolved = inventory
        .providers
        .iter()
        .map(|provider| {
            reachable_capabilities(
                &provider.key, &inventory.declaration_capabilities, &inventory.declaration_calls, &indexes, &visibility,
                &mut resolved_callees,
            )
        })
        .collect::<Vec<_>>();
    for (provider, capabilities) in inventory.providers.iter_mut().zip(resolved) {
        provider.required_capabilities = capabilities.into_iter().collect();
    }
    Ok(())
}

fn is_type_declaration(key: &DeclarationKey) -> bool {
    use language_valkyrie::compiler::semantic::closure::DeclarationKind;
    matches!(key.kind, DeclarationKind::Class | DeclarationKind::Structure)
}

/// 从声明本体出发，沿真实 callee 边收集可达声明的能力标签。
fn reachable_capabilities(
    seed: &DeclarationKey,
    declaration_capabilities: &BTreeMap<DeclarationKey, BTreeSet<String>>,
    declaration_calls: &BTreeMap<DeclarationKey, BTreeSet<ReferencePath>>,
    indexes: &DeclarationIndexes,
    visibility: &BTreeMap<String, BTreeSet<String>>,
    resolved_callees: &mut BTreeMap<DeclarationKey, BTreeSet<DeclarationKey>>,
) -> BTreeSet<String> {
    let empty_visible = BTreeSet::new();
    let mut frontier = vec![seed.clone()];
    let mut capabilities = BTreeSet::new();
    let mut visited = BTreeSet::new();
    while let Some(key) = frontier.pop() {
        if !visited.insert(key.clone()) {
            continue;
        }
        if let Some(own) = declaration_capabilities.get(&key) {
            capabilities.extend(own.iter().cloned());
        }
        let Some(calls) = declaration_calls.get(&key) else {
            continue;
        };
        // The declaration index and visibility are frozen for the entire host inventory.
        let callees = resolved_callees.entry(key).or_insert_with_key(|caller| {
            let visible = visibility.get(&caller.dependency_key).unwrap_or(&empty_visible);
            calls.iter().flat_map(|reference| indexes.resolve(reference, &caller.namespace, visible)).collect()
        });
        frontier.extend(callees.iter().filter(|callee| !visited.contains(*callee)).cloned());
    }
    capabilities
}

fn select_host_providers(
    contracts: &[PlannedHostContract],
    providers: &[PlannedHostProvider],
    demanded_declaration_keys: Option<&BTreeSet<DeclarationKey>>,
    target: CanonicalTarget,
    gate_inputs: GateInputs<'_>,
) -> PlannerResult<(Vec<PlannedHostProvider>, Vec<PlannedHostProviderExclusion>)> {
    let available_capabilities = target_host_capability_space(target);
    let mut providers_by_contract: BTreeMap<String, Vec<&PlannedHostProvider>> = BTreeMap::new();
    let mut type_providers_by_contract: BTreeMap<&DeclarationKey, Vec<&PlannedHostProvider>> = BTreeMap::new();
    for provider in providers {
        if is_type_declaration(&provider.key) {
            if let Some(contract) = &provider.contract_key {
                type_providers_by_contract.entry(contract).or_default().push(provider);
            }
        } else {
            providers_by_contract.entry(normalized_contract_reference(&provider.contract)).or_default().push(provider);
        }
    }

    let mut selected = Vec::new();
    let mut gated_out = Vec::new();
    for contract in contracts {
        if let Some(demanded) = demanded_declaration_keys {
            if !demanded.contains(&contract.key) {
                continue;
            }
        }
        // 需求判定属于编译边界的「已解析 callee」事实，不是闭包保守超集：
        // 无候选 provider 的合同在这里只是「不选中」，缺实现的失败由
        // Compiler host binding 阶段按真实调用结构化上报。
        let candidates = if is_type_declaration(&contract.key) {
            type_providers_by_contract.get(&contract.key)
        } else {
            providers_by_contract.get(&contract.id)
        };
        let Some(candidates) = candidates else {
            continue;
        };

        let compatible: Vec<&PlannedHostProvider> = candidates
            .iter()
            .copied()
            .filter(|provider| provider_passes_target_axis(provider, target))
            .filter(|provider| provider_passes_gate_axis(provider, gate_inputs))
            .filter(|provider| provider_matches_target(provider, &available_capabilities, target))
            .collect();

        // 候选存在但都不兼容当前 target 时同样只是「不选中」：
        // 选择语义（target axis / gate axis / capability 匹配）保持不变，
        // 合同是否真的被调用由编译边界裁决。
        if compatible.is_empty() {
            // 记录被 feature gate 排除的候选：编译期 unbound-contract 诊断据此
            // 指出「provider 存在但被哪个 feature 排除」，不是凭空缺实现。
            for candidate in candidates {
                if !provider_passes_gate_axis(candidate, gate_inputs) {
                    for gate in &candidate.gate_attributes {
                        if gate.key == "feature" {
                            gated_out.push(PlannedHostProviderExclusion { provider: (*candidate).clone(), feature: gate.value.clone() });
                        }
                    }
                }
            }
            continue;
        }

        if compatible.len() > 1 {
            return Err(PlannerError::ConflictingHostProviders {
                contract: contract.id.clone(),
                providers: compatible.iter().map(|item| format!("{} at {}:{}", item.symbol, item.source_file.display(), item.line)).collect(),
            });
        }

        let chosen = compatible[0];

        let mut chosen = chosen.clone();
        chosen.contract_key = Some(contract.key.clone());
        selected.push(chosen);
    }

    Ok((selected, gated_out))
}

fn compare_host_providers(left: &PlannedHostProvider, right: &PlannedHostProvider) -> std::cmp::Ordering {
    left.contract
        .cmp(&right.contract)
        .then(left.symbol.cmp(&right.symbol))
        .then(left.source_file.cmp(&right.source_file))
        .then(left.line.cmp(&right.line))
}

pub(crate) fn normalized_contract_reference(reference: &str) -> String {
    reference.split(['.', ':']).map(str::trim).filter(|segment| !segment.is_empty()).collect::<Vec<_>>().join("::")
}

#[cfg(test)]
mod tests {
    use super::*;
    use language_valkyrie::compiler::hir::ValkyrieCompiler;

    #[test]
    fn type_contract_demands_select_only_visible_applicable_providers() {
        let root = std::env::temp_dir().join(format!("legion-type-host-demand-{}", std::process::id()));
        let mut groups = Vec::new();
        for (key, dependencies, source) in [
            ("core", vec![], "namespace common; [host_contract] structure Item {}"),
            ("unrelated", vec![], "namespace common; [host_contract] structure Item {}"),
            ("adapter", vec!["core"], r#"namespace target;
[host_provider(common::Item)] structure Representation { value: i64 }
[host_provider(common::Item)] [gate(feature = "alternate")] structure Alternate { value: bool }
"#),
            ("app", vec!["core", "adapter"], "namespace app; [export] micro keep(item: common::Item) -> i64 { return 42 }"),
        ] {
            let directory = root.join(key);
            fs::create_dir_all(&directory).unwrap();
            let path = directory.join(if key == "adapter" { "provider.v" } else { "source.v" });
            fs::write(&path, source).unwrap();
            groups.push(PlannedSemanticSourceGroup {
                dependency_key: key.into(), name: key.into(), manifest_dir: directory,
                source_files: vec![path], direct_dependencies: dependencies.into_iter().map(str::to_string).collect(), is_entry: key == "app",
            });
        }

        let target = CanonicalTarget::browser();
        let empty = BTreeSet::new();
        let inventory = collect_host_inventory(&groups, target, target.arch.as_str(), GateInputs { enabled_features: Some(&empty), ..GateInputs::default() }).unwrap();
        let [selected] = inventory.selected_providers.as_slice() else { panic!("{:?}", inventory.selected_providers) };
        assert_eq!(selected.key.name, "Representation");
        assert_eq!(selected.key.source_path, "provider.v");
        assert_eq!(selected.contract_key.as_ref().unwrap().dependency_key, "core");
        let selected = super::super::compiler_host_provider_bindings(&inventory.selected_providers).unwrap();
        let snapshot = compile_source_snapshot(&groups).unwrap();
        let closure = language_valkyrie::compiler::semantic::closure::source_group_closure_with_host_bindings(&snapshot, &selected, target.arch.as_str()).unwrap();
        assert!(closure.demanded_declarations.contains(&selected[0].provider));
        assert!(!closure.demanded_declarations.iter().any(|key| key.name == "Alternate" || key.dependency_key == "unrelated"));
        let compiler = ValkyrieCompiler::default();
        let program = compiler.compile_source_groups_to_program_with_host_bindings(&snapshot, &selected, &[], target.arch.as_str()).unwrap();
        assert_eq!(program.mir_program().linked.host_provider_type_aliases.len(), 1);
        let mut wrong_file = selected;
        wrong_file[0].contract.source_path = "unrelated.v".into();
        let error = compiler.compile_source_groups_to_program_with_host_bindings(&snapshot, &wrong_file, &[], target.arch.as_str()).unwrap_err();
        assert!(error.to_string().contains("contract does not resolve to one frozen declaration"), "{error}");
        assert!(matches!(
            collect_host_inventory(&groups, target, target.arch.as_str(), GateInputs { enabled_features: Some(&BTreeSet::from(["alternate".into()])), ..GateInputs::default() }),
            Err(PlannerError::ConflictingHostProviders { .. })
        ));
    }
}
