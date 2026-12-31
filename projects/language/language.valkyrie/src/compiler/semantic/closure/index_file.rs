use std::collections::BTreeSet;

use compiler_types::{
    combined_content_hash,
    compiler_input::{
        DeclarationIndexEntry, DeclarationKey, DeclarationKind, DeclarationLink, EntryPointKind, MemberSelector, ReferencePath,
    },
};

use crate::compiler::{
    hir::lowering::{PrimarySpaceImports, expand_source_group_root, primary_space_imports},
    syntax::surface::{ast, parse_source_with_identity},
};

use super::primitive_identity::PrimitiveIdentityPath;
use super::{ScopedReference, collect::collect_items};

pub struct IndexedFile {
    pub source_digest: String,
    pub primary_space_imports: Option<PrimarySpaceImports>,
    pub declarations: Vec<DeclarationIndexEntry>,
    /// 变体名 → 拥有该变体的 sum/unite 声明。
    pub variant_members: Vec<(String, DeclarationKey)>,
    /// 携带 `[primitive("…")]` 注解的声明身份 → 注解给出的身份字符串。
    pub primitive_identities: Vec<(DeclarationKey, PrimitiveIdentityPath)>,
    /// 文件级语句（`using`、顶层 `let`/表达式）的自由名引用。
    pub module_references: BTreeSet<ScopedReference>,
    pub(super) utf8_roles: Vec<(DeclarationKey, Option<ReferencePath>)>,
    pub(super) array_construction_roles: Vec<(DeclarationKey, Option<ReferencePath>)>,
    pub(super) potential_text_literals: BTreeSet<DeclarationKey>,
    pub(super) module_has_potential_text_literal: bool,
    pub(super) potential_array_literals: BTreeSet<DeclarationKey>,
    pub(super) module_has_potential_array_literal: bool,
    /// 文件级语句的成员选择条件；与声明级选择条件一样只参与成员提升。
    pub module_selectors: BTreeSet<MemberSelector>,
    /// 首参为 `self` 的自由 `micro` 声明身份：方法位置调用的候选来源。
    pub extension_functions: BTreeSet<DeclarationKey>,
}

pub fn index_source_file(dependency_key: &str, path: &str, source: &str, arch: &str) -> Result<IndexedFile, String> {
    let mut root = parse_source_with_identity(source, path).map_err(|error| error.to_string())?;
    // TGrammar 模板分支必须按编译架构展开后再建索引：入口声明可能只在某个分支里，
    // 直接索引模板节点会让 `[export]` / `[main]` 在索引阶段不可见。
    expand_source_group_root(&mut root, source, arch).map_err(|error| error.to_string())?;
    let mut indexed = index_parsed_root(dependency_key, path, source, &root);
    indexed.primary_space_imports = primary_space_imports(&root);
    Ok(indexed)
}

/// 对已解析的 AST 建档，供装配层在解析 host inventory 的同一棵树上复用声明索引事实。
///
/// 与 [`index_source_file`] 的区别只在入口：模板展开由调用方决定。装配层的 provider
/// 库存本就按未展开 AST 收集，调用边闭包与它保持同一棵树，避免「库存看到 A、索引看到 B」。
pub fn index_parsed_root(dependency_key: &str, path: &str, source: &str, root: &crate::compiler::syntax::surface::ValkyrieRoot) -> IndexedFile {
    let mut builder = FileBuilder::new(dependency_key, path);
    collect_items(&mut builder, &[], &root.items);
    IndexedFile {
        source_digest: combined_content_hash(&[source]),
        primary_space_imports: None,
        declarations: builder.declarations,
        variant_members: builder.variant_members,
        primitive_identities: builder.primitive_identities,
        module_references: builder.module_references,
        module_selectors: builder.module_selectors,
        extension_functions: builder.extension_functions,
        utf8_roles: builder.utf8_roles,
        array_construction_roles: builder.array_construction_roles,
        potential_array_literals: builder.potential_array_literals,
        module_has_potential_array_literal: builder.module_has_potential_array_literal,
        potential_text_literals: builder.potential_text_literals,
        module_has_potential_text_literal: builder.module_has_potential_text_literal,
    }
}

/// 单个文件索引过程中收集到的声明与文件级引用。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileBuilder {
    dependency_key: String,
    source_path: String,
    declarations: Vec<DeclarationIndexEntry>,
    pub variant_members: Vec<(String, DeclarationKey)>,
    pub primitive_identities: Vec<(DeclarationKey, PrimitiveIdentityPath)>,
    module_references: BTreeSet<ScopedReference>,
    module_selectors: BTreeSet<MemberSelector>,
    import_paths: BTreeSet<String>,
    pub extension_functions: BTreeSet<DeclarationKey>,
    pub(super) utf8_roles: Vec<(DeclarationKey, Option<ReferencePath>)>,
    pub(super) array_construction_roles: Vec<(DeclarationKey, Option<ReferencePath>)>,
    potential_text_literals: BTreeSet<DeclarationKey>,
    module_has_potential_text_literal: bool,
    potential_array_literals: BTreeSet<DeclarationKey>,
    module_has_potential_array_literal: bool,
}

impl FileBuilder {
    fn new(dependency_key: &str, source_path: &str) -> Self {
        Self { dependency_key: dependency_key.to_string(), source_path: source_path.to_string(), ..Self::default() }
    }

    pub fn register(
        &mut self,
        namespace: &[String],
        kind: DeclarationKind,
        name: &str,
        owner: Option<&str>,
        link: Option<DeclarationLink>,
        entry_point: Option<EntryPointKind>,
        references: References,
    ) -> DeclarationKey {
        let key = DeclarationKey {
            dependency_key: self.dependency_key.clone(),
            source_path: self.source_path.clone(),
            namespace: namespace.to_vec(),
            kind,
            owner: owner.map(str::to_string),
            name: name.to_string(),
            member_selector: None,
        };
        if references.has_potential_text_literal {
            self.potential_text_literals.insert(key.clone());
        }
        if references.has_potential_array_literal {
            self.potential_array_literals.insert(key.clone());
        }
        self.declarations.push(DeclarationIndexEntry {
            key: key.clone(),
            link,
            entry_point,
            references: references.paths,
            selectors: references.selectors,
            import_paths: references.imports,
            member_selector: None,
        });
        key
    }

    /// 登记成员声明：身份名是选择条件的唯一文本物化，成员选择条件本身结构保存。
    pub fn register_member(
        &mut self,
        namespace: &[String],
        kind: DeclarationKind,
        selector: MemberSelector,
        owner: Option<&str>,
        link: Option<DeclarationLink>,
        entry_point: Option<EntryPointKind>,
        references: References,
    ) -> DeclarationKey {
        let name = selector.canonical_member_name();
        let key = DeclarationKey {
            dependency_key: self.dependency_key.clone(),
            source_path: self.source_path.clone(),
            namespace: namespace.to_vec(),
            kind,
            owner: owner.map(str::to_string),
            name,
            member_selector: Some(selector.clone()),
        };
        if references.has_potential_text_literal {
            self.potential_text_literals.insert(key.clone());
        }
        if references.has_potential_array_literal {
            self.potential_array_literals.insert(key.clone());
        }
        self.declarations.push(DeclarationIndexEntry {
            key: key.clone(),
            link,
            entry_point,
            references: references.paths,
            selectors: references.selectors,
            import_paths: references.imports,
            member_selector: Some(selector),
        });
        key
    }

    /// 登记首参为 `self` 的自由 `micro`：它只能被方法位置调用命中，
    /// 名字引用图无法从 `.name()` 得到这条声明，必须由闭包按选择名单独提升。
    pub fn register_extension_function(&mut self, key: DeclarationKey) {
        self.extension_functions.insert(key);
    }

    /// 登记声明携带的 `[primitive("…")]` 自举身份。
    ///
    /// 这里只保存「声明身份 → 注解字符串」的原始配对；形态校验与唯一性建表
    /// 在整个 inventory 完成后由 `build_primitive_identity_table` 统一执行。
    pub fn register_primitive_identity(&mut self, key: DeclarationKey, identity: PrimitiveIdentityPath) {
        self.primitive_identities.push((key, identity));
    }

    pub fn register_module_references(&mut self, namespace: &[String], references: References) {
        for path in references.paths {
            self.module_references.insert((namespace.to_vec(), path));
        }
        self.module_has_potential_text_literal |= references.has_potential_text_literal;
        self.module_has_potential_array_literal |= references.has_potential_array_literal;
        self.module_selectors.extend(references.selectors);
        self.import_paths.extend(references.imports);
    }
}

/// 单个声明（或文件级语句）引用的自由名路径、成员选择名与 import 路径。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct References {
    pub paths: BTreeSet<ReferencePath>,
    /// 真实调用点的 callee 路径；与 `paths` 同一次遍历产生，但不含类型/名字出现。
    ///
    /// 装配层的宿主能力闭包沿这张表传播：能力只来自「被调用」的声明，不来自
    /// 「被提到」的声明。解析仍由同一个声明索引与可见性合同完成。
    pub calls: BTreeSet<ReferencePath>,
    /// 成员选择条件；只能与拥有聚合身份结合参与成员提升，不参与自由名解析。
    pub selectors: BTreeSet<MemberSelector>,
    pub imports: BTreeSet<String>,
    pub(super) has_potential_text_literal: bool,
    pub(super) has_potential_array_literal: bool,
}

pub fn name_path_segments(path: &ast::NamePath) -> Vec<String> {
    path.parts.iter().map(|part| part.name.clone()).collect()
}
