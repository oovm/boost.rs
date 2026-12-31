//! HIR lowering facade: parses front-end output and produces canonical HIR
//! modules ready for call resolution and MIR lowering.

use std::{collections::BTreeMap, path::Path};

use compiler_types::{DiagnosticSource, DiagnosticSpan};

use crate::compiler::{
    driver::validation::validate_semantic_module,
    emitter::backend_contract::interop::{annotations_declare_external_import, validate_interop_surface},
    hir::{
        GenericBinderScope, hoist_anonymous_classes, lower_type_expression,
        overload::{resolve_hir_calls, validate_extractor_patterns},
        render_type_expression, validate_ast_root,
    },
    mir::{SINGLETON_CONSTRUCTOR_NAME, SINGLETON_FINALIZER_NAME},
    semantic::{
        closure::{DeclarationKey, GroupSemanticClosure, SemanticClosure, retain_demanded_declarations, source_group_closure_for_delivery},
        operator_members,
    },
    syntax::surface::{self as frontend, ValkyrieRoot},
    types::{Identifier, NamePath, SourceID, SourceSpan, hir::*},
};

mod ast_to_hir;
mod attribute_lowering;
mod collection_init;
mod contract_validation;
mod diagnostics;
pub mod errors;
mod expr_lowering;
mod generic_binders;
mod generic_instantiation;
pub mod integer_literal;
mod interpolation;
mod macro_expand;
mod match_pattern_recovery;
mod nominal_declarations;
pub mod quote_literal;
mod quote_settle;
mod source_context;
mod source_group;
mod template_const;
pub mod template_expand;
mod trait_binding;
mod vx;

pub use super::CaptureAnalyzer;
pub use errors::HirError;

// Re-export sub-module symbols at the lowering facade boundary.
pub use attribute_lowering::auto_constructor_attribute_count;
pub use diagnostics::{
    CompileWarningScope, identity_duplicated, index_exhausted, pipeline_rejected, push_compile_warning, take_compile_warnings,
};
use diagnostics::{plan_source, plan_span};

pub use contract_validation::{
    validate_block_call_contracts, validate_expr_call_contracts, validate_function_call_contracts, validate_hir_contract,
    validate_resolved_call_contracts,
};

#[doc(hidden)]
pub use nominal_declarations::validate_enum_discriminators;
pub use nominal_declarations::{
    collect_flags_layouts, collect_sum_declarations, compute_nominal_declarations, resolve_sum_variant_tag, validate_sum_type_discriminators,
};
pub use quote_settle::settle_quote_literal_captures;

pub(crate) use source_group::primary_space_imports;

pub use source_group::{
    PrimarySpaceImports, SelfOwnerPath, apply_group_alias_targets, build_generated_group, build_source_input_with_generated, collect_file_imports,
    compiled_program_from_hir_module, compose_source_input_groups, exportable_dependency_functions, file_declared_namespaces,
    file_primary_namespaces, group_file_effective_imports, primary_space_imports_of, register_root_type_alias_targets, resolve_group_alias_targets,
    root_type_alias_declarations, validate_source_groups, visible_nominal_type_names, visible_type_aliases,
};

pub use generic_binders::{
    array_owner_declaration, bind_declared_nominal_types, combined_impl_generic_context, freeze_enum_generic_binders,
    freeze_function_generic_binders, freeze_generic_binders, freeze_impl_generic_binders, freeze_module_generic_binders,
    freeze_struct_generic_binders, freeze_trait_generic_binders, lookup_owner_generics_by_declaration, lower_trait_associated_type_references,
    lower_trait_method, max_hir_callable_instance_index, max_hir_declaration_index, propagate_declared_generic_binders,
    propagate_generic_binders_in_block, propagate_generic_binders_in_expr, propagate_generic_binders_in_where_constraints,
    register_field_declarations, register_function_declarations, synthesize_parent_fields,
};

pub use generic_instantiation::{
    GenericInstantiationState, declaration_body_is_closed, instantiate_generic_callables, substitute_impl_self_declarations,
    unify_instantiation,
};
#[doc(hidden)]
pub use generic_instantiation::{MAX_FIXPOINT_ROUNDS, MAX_GENERIC_INSTANCES};

pub use attribute_lowering::{
    default_module_name, generic_parameter_names, has_modifier, imply_generic_parameter_names, lower_attribute,
    lower_attribute_argument_expression, lower_bound_identifier, lower_derives, lower_documentation, lower_field, lower_generic_parameter,
    lower_generic_parameters, lower_method_params, lower_name_path, lower_param, lower_parent, lower_trait_associated_type,
    lower_trait_path_from_type, lower_using, lower_visibility, lower_where_constraints, operator_member_name, operator_member_selector,
    tag_attribute_discriminator, text_identifier, with_source,
};

pub use ast_to_hir::AstToHir;

pub use compiler_types::compiler_input::{CompilerSourceFile, CompilerSourceGroup, CompilerSourceInput, GeneratedSourceGroup};

#[doc(hidden)]
pub use expr_lowering::{MAX_EXPRESSION_LOWERING_DEPTH, lower_term_expression};
use expr_lowering::{extract_name_path, lower_block};

use macro_expand::expand_macros_in_root;

pub(crate) fn expand_source_group_root(root: &mut ValkyrieRoot, source: &str, arch: &str) -> Result<(), HirError> {
    expand_macros_in_root(root);
    expand_templates_in_root(root, source, arch)
}
#[doc(hidden)]
pub use template_const::{eval_const_condition, parse_const_loop_range, parse_const_range_text};
#[doc(hidden)]
pub use template_expand::DEFAULT_COMPILE_ARCH;
#[doc(hidden)]
pub use template_expand::expand_templates_in_root;
#[doc(hidden)]
pub use vx::enhance_vx_widgets;

// ---------------------------------------------------------------------------
// ValkyrieCompiler facade struct and impl — the single entry point consumers
// hold.  All heavy lifting is delegated to the sub-modules above.
// ---------------------------------------------------------------------------

struct LoweredSourceGroupClosure {
    modules: Vec<HirModule>,
    gate: crate::compiler::hir::HirMaterializationGate,
    private_instances: Vec<compiler_types::ItemInstanceId>,
    digest: String,
    selected_host_types: std::collections::BTreeMap<compiler_types::ItemId, compiler_types::ItemId>,
}

/// Minimal compiler facade that lowers parser output into HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValkyrieCompiler {
    /// Source id attached to synthesized spans during lowering.
    pub source_id: SourceID,
    /// 生成源码组（`GeneratedOnly` 入口）内，依赖导出的内建同身份别名不参与短名遮蔽。
    ///
    /// 见 [`Self::with_suppressed_imported_builtin_short_names`]；普通应用组保持既有依赖可见性。
    suppress_imported_builtin_short_names: bool,
}

impl Default for ValkyrieCompiler {
    fn default() -> Self {
        Self::new(SourceID::default())
    }
}

impl ValkyrieCompiler {
    /// Creates a compiler facade bound to a source id.
    pub fn new(source_id: SourceID) -> Self {
        Self { source_id, suppress_imported_builtin_short_names: false }
    }

    /// 生成源码组（`GeneratedOnly` 入口）专用：依赖导出的内建同身份别名不参与短名遮蔽。
    ///
    /// 生成单元的类型位置是它自己生成的宿主 ABI 面，不该被依赖包别名改写；普通应用组
    /// 仍经依赖可见性拿到别名。无内建身份的依赖别名（`usize`/`isize` 等指针宽度别名）
    /// 不受此收窄影响，照常可见。判据见 `type_lowering::short_alias_entry`。
    pub fn with_suppressed_imported_builtin_short_names(mut self) -> Self {
        self.suppress_imported_builtin_short_names = true;
        self
    }

    /// Validates an already materialized HIR module before it crosses into
    /// Semantic MIR. Cache consumers must use this instead of trusting the
    /// schema version of serialized HIR as a semantic guarantee.
    ///
    /// wire 版本是硬门：反序列化旧报文缺少版本字段（缺省为 `0`）时结构化拒绝，
    /// 不因 `serde(default)` 而静默接收。
    pub fn validate_hir_semantic_contract(&self, hir: &HirModule) -> Result<(), HirError> {
        if hir.wire_version != HIR_WIRE_VERSION {
            return Err(HirError::HirWireVersionRejected {
                found: hir.wire_version,
                expected: HIR_WIRE_VERSION,
                source: plan_source(),
                span: plan_span(),
            });
        }
        validate_interop_surface(hir).map_err(HirError::BackendContractRejected)?;
        validate_hir_contract(hir)
    }

    /// Parses source text and lowers it into a minimal HIR module.
    pub fn compile_source(&self, source: &str) -> Result<HirModule, HirError> {
        self.compile_source_with_semantic_exports(source, &[])
    }

    /// Parses source text with nominal metadata exported by resolved
    /// dependencies. This metadata is supplied by the workspace resolver,
    /// never reconstructed from dependency source text in this consumer.
    pub fn compile_source_with_semantic_exports(
        &self,
        source: &str,
        imported_semantic_exports: &[HirDependencySemanticExport],
    ) -> Result<HirModule, HirError> {
        self.compile_source_with_semantic_exports_and_name(source, imported_semantic_exports, None)
    }

    /// 在解析调用前固定 Resolver 分配的模块身份。
    pub fn compile_source_with_semantic_exports_and_name(
        &self,
        source: &str,
        imported_semantic_exports: &[HirDependencySemanticExport],
        module_name: Option<NamePath>,
    ) -> Result<HirModule, HirError> {
        let mut root = frontend::parse_source(source)?;
        expand_macros_in_root(&mut root);
        expand_templates_in_root(&mut root, source, DEFAULT_COMPILE_ARCH)?;
        let hir = source_context::with_hir_lower_source(source, || {
            self.lower_root_with_semantic_exports_and_name(&root, imported_semantic_exports, module_name)
        })?;
        self.validate_hir_semantic_contract(&hir)?;
        Ok(hir)
    }

    /// 正式源码组的第一阶段：只物化 HIR，不解析调用。
    #[doc(hidden)]
    pub fn parse_source_group_without_call_resolution(
        &self,
        source: &str,
        imported_semantic_exports: &[HirDependencySemanticExport],
        module_name: Option<NamePath>,
        arch: &str,
    ) -> Result<HirModule, HirError> {
        let mut root = frontend::parse_source(source)?;
        expand_macros_in_root(&mut root);
        expand_templates_in_root(&mut root, source, arch)?;
        let hir = source_context::with_hir_lower_source(source, || {
            AstToHir::new(self.source_id).lower_root_without_call_resolution(&root, imported_semantic_exports, module_name)
        })?;
        validate_interop_surface(&hir).map_err(HirError::BackendContractRejected)?;
        Ok(hir)
    }

    /// Parses a source file and lowers it into a minimal HIR module.
    pub fn compile_path(&self, path: &Path) -> Result<HirModule, HirError> {
        let source = std::fs::read_to_string(path).map_err(|e| HirError::SourceReadFailed {
            path: path.display().to_string(),
            kind: e.kind(),
            source: plan_source(),
            span: plan_span(),
        })?;
        self.compile_source(&source)
    }

    /// Parses `.vx` source (Valkyrie + X-Grammar) and lowers into HIR with `view` → `render` normalization.
    pub fn compile_vx_source(&self, source: &str) -> Result<HirModule, HirError> {
        Err(HirError::VxUnsupported)
    }

    /// Parses a `.vx` file and lowers it into HIR with `view` → `render` normalization.
    pub fn compile_vx_path(&self, path: &Path) -> Result<HirModule, HirError> {
        let source = std::fs::read_to_string(path).map_err(|e| HirError::SourceReadFailed {
            path: path.display().to_string(),
            kind: e.kind(),
            source: plan_source(),
            span: plan_span(),
        })?;
        self.compile_vx_source(&source)
    }

    /// 集成测试夹具：将单一源码降低为成功载荷。
    #[doc(hidden)]
    pub fn compile_source_to_program(&self, source: &str) -> Result<crate::compiler::valkyrie_mir::CompiledValkyrieProgram, HirError> {
        let hir_module = self.compile_source(source)?;
        compiled_program_from_hir_module(hir_module)
    }

    /// 从完整依赖顺序的源码快照构建一个语义闭包。
    #[doc(hidden)]
    pub fn compile_source_groups_to_program(
        &self,
        groups: &[CompilerSourceGroup],
    ) -> Result<crate::compiler::valkyrie_mir::CompiledValkyrieProgram, HirError> {
        self.compile_source_groups_to_program_with_host_bindings(groups, &[], &[], DEFAULT_COMPILE_ARCH)
    }

    /// 从「应用组 + 独立生成组」的完整输入构建程序。
    #[doc(hidden)]
    pub fn compile_source_input_to_program_with_host_bindings(
        &self,
        input: &CompilerSourceInput,
        host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
        gated_out_host_providers: &[crate::compiler::emitter::pipeline::CompilerGatedOutHostProvider],
        arch: &str,
    ) -> Result<crate::compiler::valkyrie_mir::CompiledValkyrieProgram, HirError> {
        let groups = compose_source_input_groups(input)?;
        self.compile_source_groups_to_program_with_host_bindings(&groups, host_bindings, gated_out_host_providers, arch)
    }

    /// 从完整依赖顺序的源码快照构建语义闭包，并应用 Resolver 选定的 host provider 绑定。
    ///
    /// `gated_out_host_providers` 是 Resolver 记录的「provider 存在但被 feature gate 排除」
    /// 诊断事实，只用于编译边界 unbound-contract 失败的诊断渲染，不参与选择语义。
    #[doc(hidden)]
    pub fn compile_source_groups_to_program_with_host_bindings(
        &self,
        groups: &[CompilerSourceGroup],
        host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
        gated_out_host_providers: &[crate::compiler::emitter::pipeline::CompilerGatedOutHostProvider],
        arch: &str,
    ) -> Result<crate::compiler::valkyrie_mir::CompiledValkyrieProgram, HirError> {
        self.compile_source_groups_with_private_callables(groups, host_bindings, gated_out_host_providers, &[], arch)
            .map(|(program, _, _)| program)
    }

    /// Compile additional adapter-owned roots without promoting them to the artifact surface.
    pub(crate) fn compile_source_groups_with_private_callables(
        &self,
        groups: &[CompilerSourceGroup],
        host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
        gated_out_host_providers: &[crate::compiler::emitter::pipeline::CompilerGatedOutHostProvider],
        private_callables: &[DeclarationKey],
        arch: &str,
    ) -> Result<(crate::compiler::valkyrie_mir::CompiledValkyrieProgram, Vec<compiler_types::ItemInstanceId>, String), HirError> {
        let closure = source_group_closure_for_delivery(groups, host_bindings, private_callables, arch, false)?;
        self.compile_source_group_closure(groups, host_bindings, gated_out_host_providers, private_callables, arch, closure)
    }

    pub(crate) fn compile_source_group_closure(
        &self,
        groups: &[CompilerSourceGroup],
        host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
        gated_out_host_providers: &[crate::compiler::emitter::pipeline::CompilerGatedOutHostProvider],
        private_callables: &[DeclarationKey],
        arch: &str,
        closure: SemanticClosure,
    ) -> Result<(crate::compiler::valkyrie_mir::CompiledValkyrieProgram, Vec<compiler_types::ItemInstanceId>, String), HirError> {
        let entry_indices = groups.iter().enumerate().filter(|(_, group)| group.is_entry).map(|(index, _)| index).collect::<Vec<_>>();
        let LoweredSourceGroupClosure { modules: mut hir_groups, gate, private_instances, digest: closure_hash, selected_host_types } =
            self.lower_source_group_closure(groups, host_bindings, private_callables, arch, closure)?;
        if hir_groups.is_empty() {
            return Err(HirError::EmptySemanticSourceGroupPlan { source: plan_source(), span: plan_span() });
        }
        // 程序载荷归最后一个入口组（标准装配即物理末组；测试装配把依赖入口的
        // 发行版默认 SDK 追加在入口之后，入口仍是载荷持有者），其余组按依赖降 MIR
        // 后链接进来。无入口组时保持物理末组。
        let final_index = entry_indices.last().copied().unwrap_or(hir_groups.len() - 1);
        let final_hir = hir_groups.remove(final_index);
        let all_hirs = std::iter::once(&final_hir).chain(hir_groups.iter()).collect::<Vec<_>>();
        let mut layout_diagnostics = Vec::new();
        let declaration_layouts = crate::compiler::mir::ssa::compute_program_declaration_layouts(&all_hirs, &mut layout_diagnostics);
        let host_runtime = crate::compiler::mir::ssa::contracts::allocate_program_host_runtime(&all_hirs);
        let dispatch = crate::compiler::mir::ssa::generic_call_instantiation::collect_dispatch_entries(&all_hirs);
        let mut mir_groups = hir_groups
            .iter()
            .map(|hir| {
                crate::compiler::mir::MirLowerer::lower_module_semantic_with_host(
                    hir, Some(&host_runtime), false, &dispatch, Some(&gate), Some(&declaration_layouts), &selected_host_types,
                )
            })
            .collect::<Vec<_>>();
        let mut final_mir = crate::compiler::mir::MirLowerer::lower_module_semantic_with_host(
            &final_hir, Some(&host_runtime), true, &dispatch, Some(&gate), Some(&declaration_layouts), &selected_host_types,
        );
        final_mir.diagnostics.append(&mut layout_diagnostics);
        final_mir.link_sources = groups
            .iter()
            .flat_map(|group| group.link_sources.iter().map(|source| crate::compiler::mir::MirLinkSource { path: source.path.clone(), source: source.source.clone() }))
            .collect();
        for index in entry_indices {
            if index != final_index {
                // `final_hir` 已从 `hir_groups` 摘除：其后各组在依赖序列中的下标前移一位。
                let dependency_index = if index < final_index { index } else { index - 1 };
                crate::compiler::emitter::pipeline::merge_entry_group_surface(&mut final_mir, &mir_groups[dependency_index])?;
            }
        }
        let modules = || std::iter::once(&final_mir).chain(mir_groups.iter());
        // Include sum declarations from every dependency, including open declaration identities.
        let type_identities = crate::compiler::mir::ssa::type_identity_table(
            modules().flat_map(|module| &module.functions),
            modules().flat_map(|module| &module.external_calls),
            modules().flat_map(|module| &module.structs),
            modules().flat_map(|module| &module.sum_types),
        );
        final_mir.type_identities = std::sync::Arc::new(type_identities);
        for module in &mut mir_groups {
            module.type_identities = final_mir.type_identities.clone();
        }
        crate::compiler::emitter::pipeline::prune_unselected_host_provider_external_calls(
            &mut mir_groups,
            &mut final_mir,
            &all_hirs,
            host_bindings,
        )?;
        if !mir_groups.is_empty() {
            crate::compiler::emitter::pipeline::link_reachable_dependency_mir_with_private_callables(
                &mut final_mir,
                &mir_groups,
                &std::collections::BTreeMap::new(),
                &private_instances,
            )?;
        }
        let resolved_host_bindings = crate::compiler::emitter::pipeline::resolve_host_provider_bindings(
            &all_hirs, host_bindings, &selected_host_types, final_mir.array_owner_declaration,
        )?;
        let host_binding_remaps = crate::compiler::emitter::pipeline::apply_host_provider_bindings(
            &mut final_mir,
            &mir_groups,
            &resolved_host_bindings,
            gated_out_host_providers,
        )?;
        // provider 依赖闭包：链接 BFS 在重映射前不可达 provider，其函数体引用的 wasm 导入
        // 与本地 helper 不会随定义迁入消费模块。绑定安装后由同一 BFS 再走一遍闭合闭包；
        // 合同调用已全部改写为 provider 身份，退役合同体不会被重新拉入。
        // 首轮链接迁入消费模块的依赖体副本已被同一改写表重写，二次链接必须携带该事实
        // 才能把依赖原件规范化到绑定后状态并核对冻结身份下的唯一副本。
        if !mir_groups.is_empty() && !resolved_host_bindings.is_empty() {
            crate::compiler::emitter::pipeline::link_reachable_dependency_mir_with_private_callables(
                &mut final_mir,
                &mir_groups,
                &host_binding_remaps,
                &private_instances,
            )?;
        }
        // 链接迁入的 provider 闭包函数带来首轮表外的类型事实（如 `Option<bool>` 实例）：
        // canonical 只消费 final 模块的身份表，二次链接后按最终载荷重建一次，
        // 不在链接前预建超集，也不允许后端按拼写回猜 identity。
        let modules = || std::iter::once(&final_mir).chain(mir_groups.iter());
        final_mir.type_identities = crate::compiler::mir::ssa::type_identity_table(
            modules().flat_map(|module| &module.functions),
            modules().flat_map(|module| &module.external_calls),
            modules().flat_map(|module| &module.structs),
            &final_mir.sum_types,
        )
        .into();
        // 二次链接会把 provider 转发体可达的依赖实现重新迁入消费模块；这些函数体不在
        // `apply_host_provider_bindings` 的改写范围内。门禁必须在链接后重跑：残留的空
        // host 链接要以带合同名与实例号的结构化错误暴露，而不是落到后端 panic。
        // 判据与本门禁唯一实现同源，不另设平行口径。
        crate::compiler::emitter::pipeline::enforce_resolved_host_contract_bindings(
            &final_mir,
            gated_out_host_providers,
            &resolved_host_bindings,
        )?;
        // 依赖组的 MIR lowering 诊断同样必须进入统一校验边界，不能在链接后静默丢弃；
        // 否则被占位替换的非法表达式会带着 Unit/Unreachable 进入机器降级并在运行时陷阱。
        for module in &mir_groups {
            final_mir.diagnostics.extend(module.diagnostics.iter().cloned());
        }
        let program = crate::compiler::emitter::pipeline::compile_linked_semantic_mir(&final_mir).map_err(pipeline_rejected)?;
        for instance in &private_instances {
            if !program.mir_program().mir.functions.contains_key(instance) {
                return Err(frontend::ParseError::Invalid {
                    message: format!("private callable instance `{instance}` has no linked guest body"), span: None,
                }.into());
            }
        }
        Ok((program, private_instances, closure_hash))
    }

    #[doc(hidden)]
    pub fn resolve_source_groups(&self, groups: &[CompilerSourceGroup], arch: &str) -> Result<Vec<HirModule>, HirError> {
        self.resolve_source_groups_with_host_bindings(groups, &[], arch)
    }

    /// 从完整依赖顺序的源码快照构建语义闭包，并把 Resolver 选定的 host provider 声明纳入 body lowering。
    pub fn resolve_source_groups_with_host_bindings(
        &self,
        groups: &[CompilerSourceGroup],
        host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
        arch: &str,
    ) -> Result<Vec<HirModule>, HirError> {
        self.resolve_source_groups_with_materialization_gate(groups, host_bindings, arch).map(|(modules, _gate)| modules)
    }

    /// 源码组名是点分包名（如 `std.adaptor.wasm`）；HIR 名称路径逐段保存。
    ///
    /// 组作用域的前缀比较按段进行，把点分包名塞进单个 `Identifier` 会让
    /// `std.adaptor.wasm` 与声明 namespace 的 `std` 永远不相等，同包不同
    /// namespace 的无限定调用因此不可见。这里统一在入口处拆段。
    fn source_group_name_path(name: &str) -> NamePath {
        let parts = name.split('.').filter(|segment| !segment.is_empty()).map(Identifier::new).collect::<Vec<_>>();
        NamePath::new(parts)
    }

    /// 构建语义闭包并返回物化可达性门。
    ///
    /// 门在调用解析之后、单态化之前于 HIR 冻结调用图上求根可达闭包；
    /// 不可达 callable 不得进入泛型实例化、MIR 降低与后端物化集合。
    /// 闭包上界与 closure hash 不受门影响。
    pub fn resolve_source_groups_with_materialization_gate(
        &self,
        groups: &[CompilerSourceGroup],
        host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
        arch: &str,
    ) -> Result<(Vec<HirModule>, crate::compiler::hir::HirMaterializationGate), HirError> {
        let closure = source_group_closure_for_delivery(groups, host_bindings, &[], arch, false)?;
        self.lower_source_group_closure(groups, host_bindings, &[], arch, closure)
            .map(|lowered| (lowered.modules, lowered.gate))
    }

    fn lower_source_group_closure(
        &self,
        groups: &[CompilerSourceGroup],
        host_bindings: &[crate::compiler::emitter::pipeline::CompilerHostProviderBinding],
        private_callables: &[DeclarationKey],
        arch: &str,
        closure: SemanticClosure,
    ) -> Result<LoweredSourceGroupClosure, HirError> {
        validate_source_groups(groups)?;
        // 闭包索引解析是批处理编译的第一阶段边界：解析恢复丢弃的项必须在此收口。
        // 索引覆盖闭包内全部库存文件，任何文件的丢项都意味着声明索引缺事实；
        // 不允许缺项事实进入 HIR 物化而演变成下游误导性级联错误。
        HirError::reject_pending_errors()?;
        let mut exports = std::collections::BTreeMap::<String, HirDependencySemanticExport>::new();
        let mut hir_groups = Vec::with_capacity(groups.len());
        let mut next_declaration = 0u32;
        let mut next_instance = 0u32;
        let mut next_field = 0u32;
        for (group, selection) in groups.iter().zip(&closure.groups) {
            let dependency_exports = group
                .direct_dependencies
                .iter()
                .map(|name| {
                    exports.get(name).cloned().ok_or_else(|| HirError::DependencyExportUnavailable {
                        group: group.name.clone(),
                        dependency: name.clone(),
                        source: plan_source(),
                        span: plan_span(),
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let foundation_imports = group.direct_dependencies.iter().find(|key| crate::compiler::foundation::is_foundation_group(key))
                .and_then(|key| exports.get(key)).map(source_group::foundation_imports).unwrap_or_default();
            let mut hir_module = self.parse_source_files_without_call_resolution(
                group,
                selection,
                &closure.primitive_identities,
                &dependency_exports,
                &foundation_imports,
                Some(Self::source_group_name_path(&group.name)),
                arch,
            )?;
            hir_module.dependency_key = group.dependency_key.clone();
            hir_module.source_path = group.sources.first().map(|file| file.path.clone()).unwrap_or_else(|| format!("{}.v", group.name));
            register_function_declarations(&mut hir_module, &mut next_declaration, &mut next_instance)?;
            // 父类槽位先于字段身份登记合成，保证 `parent_declarations` 与 HIR 字段空间同口径。
            synthesize_parent_fields(&mut hir_module)?;
            register_field_declarations(&mut hir_module, &mut next_field)?;
            // lambda 环境身份先回填、再冻结泛型 binder：环境实参以 `Named`
            // 占位书写，由外层 callable 的泛型声明在冻结期绑定同一 bearer。
            crate::compiler::hir::bind_lambda_environments(&mut hir_module);
            // 名义身份先于 binder 冻结：impl 成员的 owner binder 依赖已解析的 target。
            bind_declared_nominal_types(&mut hir_module)?;
            freeze_module_generic_binders(&mut hir_module)?;
            trait_binding::bind_trait_declarations(&mut hir_module)?;
            // 集合字面量转换跑在 trait 绑定之后、本组导出快照与调用解析之前：
            // 依赖组的合同事实已经随 `dependency_exports` 进入 `imported_semantic_exports`，
            // 而本组 export 尚未构建，转换只改体内表达式、不扰动声明面导出事实。
            collection_init::transform_collection_literals(&mut hir_module)?;
            // 插值脱糖与集合字面量同阶段：都在调用解析之前把语法糖改写成普通调用，
            // 新增的 `display` / `infix +` 调用由随后的统一解析冻结身份。
            interpolation::desugar_string_interpolations(&mut hir_module)?;
            let export = HirDependencySemanticExport {
                module: Self::source_group_name_path(&group.name),
                functions: exportable_dependency_functions(&hir_module.functions),
                structs: hir_module.structs.clone(),
                enums: hir_module.enums.clone(),
                flags: hir_module.flags.clone(),
                traits: hir_module.traits.clone(),
                type_aliases: hir_module.type_aliases.clone(),
                impls: hir_module.impls.clone(),
            };
            if exports.insert(group.dependency_key.clone(), export).is_some() {
                return Err(HirError::DependencyExportIdentityCollision {
                    dependency_key: group.dependency_key.clone(),
                    source: plan_source(),
                    span: plan_span(),
                });
            }
            hir_groups.push(hir_module);
        }
        for hir in &mut hir_groups {
            resolve_hir_calls(hir)?;
            // 与单模块入口同一 HIR 唯一定型门：形参合同冻结后、单态化之前结算引号捕获。
            settle_quote_literal_captures(hir)?;
        }
        // 各组源文件解析与 HIR 物化完成后的第二阶段边界：同上，带 Error 级诊断即收口。
        HirError::reject_pending_errors()?;
        // 单态化固定点必须在全部源码组的调用解析之后、语义合同校验与 MIR 之前运行。
        // 物化可达性门在冻结调用图上先求声明闭包，单态化只按门内 callable 的调用点
        // 与导出面 glue 种子铸造实例；实例集合在单态化回填完成后收口。
        let private_callables = crate::compiler::emitter::pipeline::resolve_private_callables(&hir_groups, private_callables)?;
        let mut gate = crate::compiler::hir::reachability::compute_hir_materialization_gate_with_private_callables(
            &hir_groups, host_bindings, &private_callables,
        )?;
        // Resolver 绑定先给出泛型 provider 的播种映射：合同调用点的具体代入
        // 在固定点内同时铸造 provider 闭合副本，绑定配对才有同签名实现可指。
        let provider_seeds = crate::compiler::emitter::pipeline::host_provider_instantiation_seeds(&hir_groups, host_bindings)?;
        let selected_host_types = crate::compiler::emitter::pipeline::resolve_host_type_bindings(
            &hir_groups.iter().collect::<Vec<_>>(), host_bindings,
        )?;
        // 声明集与实例集在单态化固定点内同口径收口：物化门在最终固定点才把
        // 「实例已达」的 callable 声明补进声明集（witness/单态化副本不回填声明身份），
        // 这些声明必须先回到泛型实例化再降 MIR。否则其体内调用点保留 `instance: None`，
        // MIR 只会退化成 Unit 占位，直到链接期或合同校验才失败。
        // 两个集合只增不减，按同一固定点迭代至稳定。
        let mut rounds = 0usize;
        let mut instantiation_state = generic_instantiation::GenericInstantiationState::default();
        loop {
            let declarations_before = gate.reachable_declarations().len();
            let instances_before = gate.reachable_instances().len();
            instantiate_generic_callables(&mut hir_groups, Some(&gate), &provider_seeds, &selected_host_types, &mut instantiation_state)?;
            gate.finalize_instances(&hir_groups);
            rounds += 1;
            if gate.reachable_declarations().len() == declarations_before && gate.reachable_instances().len() == instances_before {
                break;
            }
            if rounds >= MAX_FIXPOINT_ROUNDS {
                return Err(HirError::GenericInstantiationLimitExceeded {
                    kind: errors::GenericInstantiationLimitKind::Rounds,
                    limit: MAX_FIXPOINT_ROUNDS,
                    actual: rounds,
                    top_growth: Vec::new(),
                    source: plan_source(),
                    span: plan_span(),
                });
            }
        }
        for hir in &hir_groups {
            validate_extractor_patterns(hir)?;
            self.validate_hir_semantic_contract(hir)?;
        }
        let digest = crate::compiler::emitter::pipeline::complete_semantic_closure_hash(groups, closure.digest);
        Ok(LoweredSourceGroupClosure {
            modules: hir_groups,
            gate,
            private_instances: private_callables.into_iter().map(|(_, instance)| instance).collect(),
            digest,
            selected_host_types,
        })
    }

    fn parse_source_files_without_call_resolution(
        &self,
        group: &CompilerSourceGroup,
        selection: &GroupSemanticClosure,
        primitive_identities: &crate::compiler::semantic::closure::PrimitiveIdentityTable,
        imported_semantic_exports: &[HirDependencySemanticExport],
        foundation_imports: &[crate::compiler::types::hir::HirImport],
        module_name: Option<NamePath>,
        arch: &str,
    ) -> Result<HirModule, HirError> {
        if selection.body_lowering_source_paths.is_empty() && selection.body_lowering_declarations.is_empty() {
            return AstToHir::new(self.source_id).lower_root_without_call_resolution(
                &ValkyrieRoot { items: Vec::new() },
                imported_semantic_exports,
                module_name,
            );
        }
        let mut prepared = Vec::new();
        for file in &group.sources {
            if !selection.body_lowering_source_paths.contains(&file.path) {
                continue;
            }
            let root = self.prepare_source_file_root(group, selection, file, arch)?;
            prepared.push((file, root));
        }
        if prepared.is_empty() {
            return Err(HirError::NoBodySourceInGroup {
                dependency_key: group.dependency_key.clone(),
                source: DiagnosticSource { id: group.dependency_key.clone(), revision: None },
                span: DiagnosticSpan { start: 0, end: 0 },
            }
            .into());
        }
        validate_primary_namespace_uniqueness(&prepared)?;
        let roots = prepared.iter().map(|(_, root)| root).collect::<Vec<_>>();
        // 每文件有效导入集：本文件显式 `using` + 同命名空间主空间（`namespace!`）文件的
        // `using` 共享（合同 §4.2）。普通文件的 `using` 不进入兄弟文件的装配。
        // 未进入 body lowering 的主空间文件直接复用闭包索引中的共享导入。
        let mut primaries = primary_space_imports_of(&roots);
        primaries.extend(selection.primary_space_imports_without_bodies.iter().cloned());
        let mut file_imports = group_file_effective_imports(&roots, &primaries);
        for imports in &mut file_imports {
            imports.extend_from_slice(foundation_imports);
        }
        // 别名目标按声明文件自身的作用域预解析：消费者帧只填入已冻结目标，
        // 兄弟别名目标引用的名字不再借消费者作用域判定可见性。
        let alias_targets = resolve_group_alias_targets(
            &roots,
            imported_semantic_exports,
            &file_imports,
            self.suppress_imported_builtin_short_names && group.is_entry,
        )?;
        let mut merged: Option<HirModule> = None;
        // 每个源文件分配独立 `SourceID`，span 自带文件身份；诊断按 `diagnostic_sources`
        // 表回查真实文件路径，而不是整组共享入口文件身份。
        for (index, (file, root)) in prepared.iter().enumerate() {
            let file_source_id = SourceID { version_id: self.source_id.version_id.wrapping_add(index as u32) };
            // 名义类型与别名作用域按当前文件装配：本文件声明恒短名可见，同组兄弟声明与
            // 依赖导出仅在本文件（含主空间共享）显式 `using` 时才短名可见，避免
            // 「全图存在」被当成「当前文件可见」。
            let _type_alias_scope = crate::compiler::hir::ModuleTypeAliasScope::enter(
                visible_type_aliases(&roots, root, imported_semantic_exports, &file_imports[index]),
                self.suppress_imported_builtin_short_names && group.is_entry,
            );
            let _nominal_scope =
                crate::compiler::hir::NominalTypeScope::enter(visible_nominal_type_names(&roots, root, imported_semantic_exports, &file_imports[index]));
            apply_group_alias_targets(&roots, root, &alias_targets);
            let mut module = self.lower_prepared_source_file(
                file,
                root,
                imported_semantic_exports,
                module_name.clone(),
                file_source_id,
                primitive_identities,
                &group.dependency_key,
            ).map_err(|mut error| {
                if let HirError::TypeNotFound { source, .. } = &mut error {
                    source.id = format!("{}::{}", group.dependency_key, file.path);
                }
                error
            })?;
            module.diagnostic_sources.insert(file_source_id.version_id, file.path.clone());
            for scope in &mut module.files {
                scope.path = file.path.clone();
                scope.imports.extend_from_slice(foundation_imports);
            }
            if let Some(target) = &mut merged {
                target.diagnostic_sources.extend(module.diagnostic_sources);
                target.files.extend(module.files);
                target.primary_imports.extend(module.primary_imports);
                target.warnings.extend(module.warnings);
                target.submodules.extend(module.submodules);
                target.functions.extend(module.functions);
                target.structs.extend(module.structs);
                target.enums.extend(module.enums);
                target.flags.extend(module.flags);
                target.traits.extend(module.traits);
                target.impls.extend(module.impls);
                target.type_functions.extend(module.type_functions);
                target.type_families.extend(module.type_families);
                target.widgets.extend(module.widgets);
                target.singletons.extend(module.singletons);
                target.statements.extend(module.statements);
                target.type_aliases.extend(module.type_aliases);
            }
            else {
                merged = Some(module);
            }
        }
        let hir = merged.expect("prepared source files imply a merged HirModule");
        validate_interop_surface(&hir).map_err(HirError::BackendContractRejected)?;
        Ok(hir)
    }

    /// 解析一个源文件并完成宏/模板展开；别名收集与 HIR lowering 都在展开结果上进行。
    fn prepare_source_file_root(
        &self,
        group: &CompilerSourceGroup,
        selection: &GroupSemanticClosure,
        file: &CompilerSourceFile,
        arch: &str,
    ) -> Result<ValkyrieRoot, HirError> {
        let mut root = self.prepare_nominal_inventory_root(group, file, arch)?;
        retain_demanded_declarations(&mut root.items, &group.dependency_key, &file.path, &selection.body_lowering_declarations);
        Ok(root)
    }

    /// 解析组内单个文件并展开宏/模板，供名义类型 inventory 与 body lowering 共用。
    fn prepare_nominal_inventory_root(
        &self,
        group: &CompilerSourceGroup,
        file: &CompilerSourceFile,
        arch: &str,
    ) -> Result<ValkyrieRoot, HirError> {
        let mut root = frontend::parse_source_with_identity(&file.source, &file.path).map_err(|parse_err| HirError::SourceFileRejected {
            dependency_key: group.dependency_key.clone(),
            path: file.path.clone(),
            error: parse_err,
        })?;
        expand_source_group_root(&mut root, &file.source, arch)?;
        Ok(root)
    }

    /// 降低一个已解析并展开的源文件；类型别名作用域由调用方按组建立。
    fn lower_prepared_source_file(
        &self,
        file: &CompilerSourceFile,
        root: &ValkyrieRoot,
        imported_semantic_exports: &[HirDependencySemanticExport],
        module_name: Option<NamePath>,
        file_source_id: SourceID,
        primitive_identities: &crate::compiler::semantic::closure::PrimitiveIdentityTable,
        dependency_key: &str,
    ) -> Result<HirModule, HirError> {
        source_context::with_hir_lower_source(&file.source, || {
            AstToHir::new(file_source_id)
                .with_primitive_identities(primitive_identities, dependency_key, &file.path)
                .lower_prepared_root(root, imported_semantic_exports, module_name)
        })
    }

    /// Lowers parser output into a HIR module.
    pub fn lower_root(&self, root: &ValkyrieRoot) -> Result<HirModule, HirError> {
        self.lower_root_with_semantic_exports(root, &[])
    }

    /// Lowers parser output with resolved nominal dependency exports in scope.
    pub fn lower_root_with_semantic_exports(
        &self,
        root: &ValkyrieRoot,
        imported_semantic_exports: &[HirDependencySemanticExport],
    ) -> Result<HirModule, HirError> {
        AstToHir::new(self.source_id).lower_root_with_semantic_exports(root, imported_semantic_exports)
    }

    /// 在 HIR 调用解析前覆盖模块身份。
    pub fn lower_root_with_semantic_exports_and_name(
        &self,
        root: &ValkyrieRoot,
        imported_semantic_exports: &[HirDependencySemanticExport],
        module_name: Option<NamePath>,
    ) -> Result<HirModule, HirError> {
        AstToHir::new(self.source_id).lower_root_with_semantic_exports_and_name(root, imported_semantic_exports, module_name)
    }
}

/// 主空间唯一性按解析后的命名空间身份判定：同一命名空间最多一个 `namespace!`，
/// 不同命名空间可各自声明主空间（见 01 §4.4 用户裁定）。
///
/// 组内文件目前仍合并为一个 `HirModule`，因此唯一性只能在合并前按文件根的显式
/// `namespace!` 身份统计，不能依赖模块名或文件顺序；命名空间身份取声明的完整路径
/// （含外层 namespace 前缀），末段同名但路径不同不算冲突。
fn validate_primary_namespace_uniqueness(
    prepared: &[(&CompilerSourceFile, crate::compiler::syntax::surface::ValkyrieRoot)],
) -> Result<(), HirError> {
    let mut first: BTreeMap<String, (String, usize, usize)> = BTreeMap::new();
    let mut duplicates: Vec<String> = Vec::new();
    let mut last: Option<(String, usize, usize)> = None;
    for (file, root) in prepared {
        let mut found = Vec::new();
        collect_primary_namespaces(&root.items, &file.path, &mut Vec::new(), &mut found);
        for (identity, path, start, end) in found {
            if first.contains_key(&identity) {
                if !duplicates.contains(&identity) {
                    duplicates.push(identity);
                }
                last = Some((path, start, end));
            }
            else {
                first.insert(identity, (path, start, end));
            }
        }
    }
    if !duplicates.is_empty() {
        let (path, start, end) = last.unwrap_or_else(|| ("<ast>".into(), 0, 0));
        return Err(HirError::DuplicatePrimaryNamespace {
            namespaces: duplicates,
            source: compiler_types::DiagnosticSource { id: path, revision: None },
            span: compiler_types::DiagnosticSpan { start, end },
        });
    }
    Ok(())
}

fn collect_primary_namespaces(
    items: &[crate::compiler::syntax::surface::ast::StatementNode],
    file_path: &str,
    prefix: &mut Vec<String>,
    out: &mut Vec<(String, String, usize, usize)>,
) {
    for item in items {
        let crate::compiler::syntax::surface::ast::StatementNode::Namespace(namespace) = item
        else {
            continue;
        };
        let mut segments = prefix.clone();
        segments.extend(namespace.name.parts.iter().map(|part| part.name.clone()));
        let identity = segments.join("::");
        if crate::compiler::hir::lowering::attribute_lowering::namespace_is_primary(namespace) {
            out.push((identity, file_path.to_string(), namespace.span.start, namespace.span.end));
        }
        if namespace.body.is_some() {
            let saved = prefix.len();
            prefix.extend(namespace.name.parts.iter().map(|part| part.name.clone()));
            collect_primary_namespaces(crate::compiler::syntax::surface::namespace_items(namespace), file_path, prefix, out);
            prefix.truncate(saved);
        }
    }
}
