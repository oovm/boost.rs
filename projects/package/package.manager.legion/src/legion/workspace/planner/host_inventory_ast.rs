//! 从 syntax tree 收集 host contract / provider inventory（禁止文本行扫描）。

use std::{collections::BTreeSet, path::Path};

use language_valkyrie::compiler::{
    semantic::{
        closure::{
            DeclarationKey, DeclarationKind, ReferencePath, References, collect_method, collect_micro, imply_owner_name, micro_declaration_key, name_path_segments,
        },
        operator_members,
    },
    syntax::surface::{
        ValkyrieRoot,
        ast::{Attribute, Block, ImplyDeclaration, MethodDeclaration, MicroDeclaration, StatementNode, TermExpression},
        namespace_is_declaration_only, namespace_items,
    },
};

use super::{
    ast_attributes::{
        foreign_bindings_from_attributes, gate_attributes_from_items, has_host_contract_attribute, host_provider_contract_targets,
        when_attributes_from_items,
    },
    capability::required_capabilities_from_foreign_bindings,
    host::HostInventory,
    types::{PlannedHostContract, PlannedHostProvider},
};

pub(crate) fn collect_host_inventory_from_root(
    dependency_key: &str,
    source_path: &str,
    source_file: &Path,
    source: &str,
    root: &ValkyrieRoot,
    inventory: &mut HostInventory,
) {
    collect_host_from_items(dependency_key, source_path, source_file, source, &[], &root.items, inventory);
}

fn collect_host_from_items(
    dependency_key: &str,
    source_path: &str,
    source_file: &Path,
    source: &str,
    namespace: &[String],
    items: &[StatementNode],
    inventory: &mut HostInventory,
) {
    let mut current_namespace = namespace.to_vec();
    for item in items {
        match item {
            StatementNode::Namespace(namespace_decl) => {
                let declared = name_path_segments(&namespace_decl.name);
                if namespace_is_declaration_only(namespace_decl) {
                    current_namespace = declared;
                }
                else {
                    collect_host_from_items(
                        dependency_key,
                        source_path,
                        source_file,
                        source,
                        &declared,
                        namespace_items(namespace_decl),
                        inventory,
                    );
                }
            }
            StatementNode::Class(class) => {
                register_type_hosts(dependency_key, source_path, source_file, source, &current_namespace, &class.name.name,
                    DeclarationKind::Class, &class.annotations, &class.span, inventory);
                collect_type_members(
                    dependency_key,
                    source_path,
                    source_file,
                    source,
                    &current_namespace,
                    &class.name.name,
                    DeclarationKind::Class,
                    &class.body.methods,
                    inventory,
                );
            }
            StatementNode::Structure(structure) => {
                register_type_hosts(dependency_key, source_path, source_file, source, &current_namespace, &structure.name.name,
                    DeclarationKind::Structure, &structure.annotations, &structure.span, inventory);
                collect_type_members(
                    dependency_key,
                    source_path,
                    source_file,
                    source,
                    &current_namespace,
                    &structure.name.name,
                    DeclarationKind::Structure,
                    &structure.body.methods,
                    inventory,
                );
            }
            StatementNode::Trait(trait_decl) => {
                collect_type_members(
                    dependency_key,
                    source_path,
                    source_file,
                    source,
                    &current_namespace,
                    &trait_decl.name.name,
                    DeclarationKind::Method,
                    &trait_decl.body.methods,
                    inventory,
                );
            }
            StatementNode::Imply(imply) => {
                collect_imply_hosts(dependency_key, source_path, source_file, source, &current_namespace, imply, inventory)
            }
            StatementNode::Micro(micro) => {
                register_micro_hosts(
                    dependency_key,
                    source_path,
                    source_file,
                    source,
                    &current_namespace,
                    None,
                    DeclarationKind::Micro,
                    micro,
                    inventory,
                );
            }
            StatementNode::Statement(inner) => {
                collect_host_from_items(
                    dependency_key,
                    source_path,
                    source_file,
                    source,
                    &current_namespace,
                    std::slice::from_ref(inner.as_ref()),
                    inventory,
                );
            }
            _ => {}
        }
    }
}

fn register_type_hosts(
    dependency_key: &str,
    source_path: &str,
    source_file: &Path,
    source: &str,
    namespace: &[String],
    name: &str,
    kind: DeclarationKind,
    annotations: &[Attribute],
    span: &data_text_core::Range<usize>,
    inventory: &mut HostInventory,
) {
    let contract = has_host_contract_attribute(annotations);
    let mut providers = annotations.iter().filter(|attribute| attribute.name.name == "host_provider");
    let provider = providers.next();
    if !contract && provider.is_none() {
        return;
    }
    let key = declaration_key(dependency_key, source_path, namespace, None, kind, name, None);
    let qualified = qualified_declaration_name(namespace, None, name);
    let line = line_number(source, span);
    if contract {
        inventory.contracts.push(PlannedHostContract {
            id: qualified.clone(),
            key: key.clone(),
            source_file: source_file.to_path_buf(),
            line,
            has_local_fallback_body: !annotations.iter().any(|item| item.name.name == "opaque"),
        });
    }
    if let Some(attribute) = provider {
        let path = match attribute.args.as_slice() {
            [argument] if !contract && providers.next().is_none() && argument.key.is_none() => match &argument.value {
                TermExpression::NamePath(path) => Some(name_path_segments(path)),
                _ => None,
            },
            _ => None,
        };
        inventory.type_provider_references.insert(key.clone(), path.clone());
        push_provider(path.map(|path| path.join("::")).unwrap_or_default(), &qualified, &key, source_file, annotations, line, inventory);
    }
}

fn collect_type_members(
    dependency_key: &str,
    source_path: &str,
    source_file: &Path,
    source: &str,
    namespace: &[String],
    owner: &str,
    kind: DeclarationKind,
    methods: &[MethodDeclaration],
    inventory: &mut HostInventory,
) {
    for method in methods {
        register_method_hosts(dependency_key, source_path, source_file, source, namespace, Some(owner), kind, method, inventory);
    }
}

fn collect_imply_hosts(
    dependency_key: &str,
    source_path: &str,
    source_file: &Path,
    source: &str,
    namespace: &[String],
    imply: &ImplyDeclaration,
    inventory: &mut HostInventory,
) {
    let owner = imply_owner_name(imply);
    for method in &imply.methods {
        register_method_hosts(
            dependency_key,
            source_path,
            source_file,
            source,
            namespace,
            owner.as_deref(),
            DeclarationKind::ImplyMethod,
            method,
            inventory,
        );
    }
}

fn register_method_hosts(
    dependency_key: &str,
    source_path: &str,
    source_file: &Path,
    source: &str,
    namespace: &[String],
    owner: Option<&str>,
    owner_kind: DeclarationKind,
    method: &MethodDeclaration,
    inventory: &mut HostInventory,
) {
    let annotations = &method.annotations;

    let selector = operator_members::declared_selector(&method.name.name, annotations);
    let name = selector.canonical_member_name();
    let kind = if owner_kind == DeclarationKind::ImplyMethod { DeclarationKind::ImplyMethod } else { DeclarationKind::Method };
    let key = declaration_key(dependency_key, source_path, namespace, owner, kind, &name, Some(selector));
    let mut references = References::default();
    collect_method(method, &mut references);
    record_declaration_capabilities(&key, annotations, references.calls, inventory);

    if !has_host_contract_attribute(annotations) && host_provider_contract_targets(annotations, source).is_empty() {
        return;
    }

    let qualified = qualified_declaration_name(namespace, owner, &name);
    let line = line_number(source, &method.span);

    if has_host_contract_attribute(annotations) {
        inventory.contracts.push(PlannedHostContract {
            id: qualified.clone(),
            key: key.clone(),
            source_file: source_file.to_path_buf(),
            line,
            has_local_fallback_body: method_has_local_fallback(method),
        });
    }

    register_providers_for_declaration(
        dependency_key,
        source_path,
        source_file,
        source,
        namespace,
        owner,
        kind,
        &name,
        &qualified,
        &key,
        annotations,
        line,
        inventory,
    );
}

fn register_micro_hosts(
    dependency_key: &str,
    source_path: &str,
    source_file: &Path,
    source: &str,
    namespace: &[String],
    owner: Option<&str>,
    kind: DeclarationKind,
    micro: &MicroDeclaration,
    inventory: &mut HostInventory,
) {
    let annotations = &micro.annotations;

    let key = micro_declaration_key(dependency_key, source_path, namespace, &micro.name.name);
    let name = &key.name;
    let mut references = References::default();
    collect_micro(micro, &mut references);
    record_declaration_capabilities(&key, annotations, references.calls, inventory);

    if !has_host_contract_attribute(annotations) && host_provider_contract_targets(annotations, source).is_empty() {
        return;
    }

    let qualified = qualified_declaration_name(namespace, owner, name);
    let line = line_number(source, &micro.span);

    if has_host_contract_attribute(annotations) {
        inventory.contracts.push(PlannedHostContract {
            id: qualified.clone(),
            key: key.clone(),
            source_file: source_file.to_path_buf(),
            line,
            has_local_fallback_body: micro_has_local_fallback(micro),
        });
    }

    register_providers_for_declaration(
        dependency_key,
        source_path,
        source_file,
        source,
        namespace,
        owner,
        kind,
        name,
        &qualified,
        &key,
        annotations,
        line,
        inventory,
    );
}

fn register_providers_for_declaration(
    dependency_key: &str,
    source_path: &str,
    source_file: &Path,
    source: &str,
    namespace: &[String],
    owner: Option<&str>,
    kind: DeclarationKind,
    name: &str,
    qualified_symbol: &str,
    key: &DeclarationKey,
    annotations: &[language_valkyrie::compiler::syntax::surface::ast::Attribute],
    line: usize,
    inventory: &mut HostInventory,
) {
    for contract in host_provider_contract_targets(annotations, source) {
        let contract = if contract.contains('.') || contract.contains(':') || namespace.is_empty() {
            contract
        } else {
            format!("{}::{}", namespace.join("::"), contract)
        };
        push_provider(contract, qualified_symbol, key, source_file, annotations, line, inventory);
    }
}

fn push_provider(
    contract: String,
    qualified_symbol: &str,
    key: &DeclarationKey,
    source_file: &Path,
    annotations: &[Attribute],
    line: usize,
    inventory: &mut HostInventory,
) {
    let foreign_bindings = foreign_bindings_from_attributes(annotations);
    inventory.providers.push(PlannedHostProvider {
        contract,
        contract_key: None,
        symbol: qualified_symbol.to_string(),
        key: key.clone(),
        source_file: source_file.to_path_buf(),
        line,
        required_capabilities: required_capabilities_from_foreign_bindings(&foreign_bindings),
        foreign_bindings: foreign_bindings.iter().map(|binding| binding.display()).collect(),
        when_attributes: when_attributes_from_items(annotations),
        gate_attributes: gate_attributes_from_items(annotations),
    });
}

/// 记录声明的能力来源与真实调用边，供装配层在完整 inventory 上做传递闭包。
///
/// 这里保存的是**声明事实**：自身 foreign binding 与体内 callee 路径。解析与可见性
/// 由同一份 `DeclarationIndexes` 完成，与语义闭包共享，不在本层做名字白名单。
fn record_declaration_capabilities(
    key: &DeclarationKey,
    annotations: &[language_valkyrie::compiler::syntax::surface::ast::Attribute],
    calls: BTreeSet<ReferencePath>,
    inventory: &mut HostInventory,
) {
    let capabilities = required_capabilities_from_foreign_bindings(&foreign_bindings_from_attributes(annotations));
    if !capabilities.is_empty() {
        inventory.declaration_capabilities.insert(key.clone(), capabilities.into_iter().collect());
    }
    if !calls.is_empty() {
        inventory.declaration_calls.insert(key.clone(), calls);
    }
}

fn declaration_key(
    dependency_key: &str,
    source_path: &str,
    namespace: &[String],
    owner: Option<&str>,
    kind: DeclarationKind,
    name: &str,
    member_selector: Option<language_valkyrie::compiler::semantic::operator_members::MemberSelector>,
) -> DeclarationKey {
    DeclarationKey {
        dependency_key: dependency_key.to_string(),
        source_path: source_path.to_string(),
        namespace: namespace.to_vec(),
        kind,
        owner: owner.map(str::to_string),
        name: name.to_string(),
        member_selector,
    }
}

fn qualified_declaration_name(namespace: &[String], owner: Option<&str>, symbol_name: &str) -> String {
    namespace.iter().map(String::as_str).chain(owner).chain(std::iter::once(symbol_name)).collect::<Vec<_>>().join("::")
}

fn line_number(source: &str, span: &data_text_core::Range<usize>) -> usize {
    source.get(..span.start).map(|prefix| prefix.bytes().filter(|byte| *byte == b'\n').count() + 1).unwrap_or(1)
}

fn method_has_local_fallback(method: &MethodDeclaration) -> bool {
    method.body.as_ref().is_some_and(block_has_executable_body)
}

fn micro_has_local_fallback(micro: &MicroDeclaration) -> bool {
    !micro.is_abstract && block_has_executable_body(&micro.body)
}

fn block_has_executable_body(block: &Block) -> bool {
    !block.statements.is_empty()
}
