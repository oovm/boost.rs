//! Compiler 生成的完整目标编译 bundle。
//!
//! Legion 与其他装配层只能提交源码快照和目标合同；分区规划、fragment
//! assembly 以及目标私有输入都在 Compiler 内完成。

use super::error::{PipelineError, PipelineResult};
use compiler_emitter::{FrontendBuildBundle, PlannedArtifactPartitionsView};
use compiler_planning::ArtifactPartitionPlan;
use compiler_target::TargetBackendFamily;
use std::path::Path;

use crate::compiler::{
    emitter::assembly::{assemble_fragment_with_delivery, build_output_surface_counts, plan_artifacts_from_compiled_program},
    hir::lowering::{CompilerSourceGroup, CompilerSourceInput, HirError, ValkyrieCompiler},
    semantic::closure::source_group_closure_for_delivery,
};

use super::{context::{CompilerBuildContext, CompilerNativeGuestBindings}, evidence::CompilerCompileEvidence};

/// Wasm artifact surface 合同校验失败（结构化，不包装成 Display 文本）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactSurfaceError {
    /// `artifact: library` 要求至少一个已解析的 export。
    LibraryMissingExport,
    /// `artifact: binary` 要求一个已解析的 main entry。
    BinaryMissingEntry,
}

impl std::fmt::Display for ArtifactSurfaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LibraryMissingExport => f.write_str("`artifact: library` requires at least one resolved export"),
            Self::BinaryMissingEntry => f.write_str("`artifact: binary` requires a resolved main entry"),
        }
    }
}

impl std::error::Error for ArtifactSurfaceError {}

/// 完整目标产物与编译证据。
#[derive(Debug)]
pub struct CompilerArtifactReport {
    /// 驱动层产物报告。
    pub driver: compiler_emitter::DriverCompileReport,
    /// 可复现的编译证据。
    pub evidence: CompilerCompileEvidence,
}

/// Compiler 已完成语义分析、表示规划和分区装配的目标输入 bundle。
#[doc(hidden)]
pub struct CompilerBuildBundle {
    compiled_program: crate::compiler::valkyrie_mir::CompiledValkyrieProgram,
    semantic_closure_hash: String,
    artifact_plan: ArtifactPartitionPlan,
    artifact_purpose: compiler_target::ArtifactPurpose,
    wasm_package_kind: compiler_emitter::emitter_backend_wasi::WasmPackageKind,
    resolved: compiler_target::ResolvedTarget,
    win64_managed_extension: Option<compiler_emitter::emitter_backend_machine::Win64ManagedExtensionDelivery>,
    private_delivery_instances: Vec<compiler_types::ItemInstanceId>,
    utf8_input_constructor: Option<compiler_types::ItemInstanceId>,
    utf8_input_binding: String,
    test_entry_names: Vec<String>,
}

impl CompilerBuildBundle {
    /// 返回已由 Canonical 成功载荷确认的导出和入口数量。
    #[doc(hidden)]
    pub fn surface_counts(&self) -> (usize, usize) {
        build_output_surface_counts(&self.compiled_program)
    }
}

/// 从 Resolver 提供的源码组生产唯一目标 bundle；外部测试入口。
#[doc(hidden)]
pub fn compile_source_groups_to_backend_bundle(
    compiler: &ValkyrieCompiler,
    groups: &[CompilerSourceGroup],
    context: &CompilerBuildContext,
) -> PipelineResult<CompilerBuildBundle> {
    use compiler_emitter::emitter_backend_machine::X64Platform;
    if context.win64_managed_extension.is_some() && (context.artifact_purpose != compiler_target::ArtifactPurpose::HostExtension
        || context.resolved.contract != compiler_target::ArtifactContract::NodeApi
        || !X64Platform::from_canonical(context.resolved.platform).is_ok_and(X64Platform::is_windows))
    {
        return Err(PipelineError::msg("selected managed runtime requires a Win64 Node-API extension"));
    }
    // 编译单元入口清空诊断暂存汇：本单元内各检查阶段记录的可恢复诊断
    // 都属于本单元，失败路径由调用方一次性取出渲染，不带上一单元的残留。
    crate::compiler::diagnostics::pending::clear_pending_diagnostics();
    let closure = source_group_closure_for_delivery(groups, &context.selected_host_providers, &[], &context.arch,
        context.win64_managed_extension.is_some()).map_err(HirError::from)?;
    let guest_bindings = CompilerNativeGuestBindings { utf8_input_constructor: closure.win64_node_utf8_input.clone(), ..Default::default() };
    let private_roots = guest_bindings.roots();
    let (compiled_program, private_delivery_instances, semantic_closure_hash) = compiler.compile_source_group_closure(
        groups,
        &context.selected_host_providers,
        &context.gated_out_host_providers,
        &private_roots,
        &context.arch,
        closure,
    )?;
    // 产物化前的最终边界：任何阶段遗留在暂存汇中的 Error 级诊断都必须在产物落盘前收口，
    // 不允许带被丢弃项的编译单元产出产物。
    crate::compiler::hir::lowering::HirError::reject_pending_errors()?;
    let artifact_plan = plan_artifacts_from_compiled_program(&compiled_program, context.resolved.platform.clone())?;
    let utf8_input_constructor = guest_bindings.resolved_utf8_constructor(&private_roots, &private_delivery_instances)
        .map_err(PipelineError::msg)?;
    let bundle = CompilerBuildBundle {
        compiled_program,
        semantic_closure_hash,
        artifact_plan,
        artifact_purpose: context.artifact_purpose,
        wasm_package_kind: context.wasm_package_kind,
        resolved: context.resolved.clone(),
        win64_managed_extension: context.win64_managed_extension.clone(),
        private_delivery_instances,
        utf8_input_constructor,
        utf8_input_binding: guest_bindings.utf8_input_binding_digest(),
        test_entry_names: context.test_entry_names.clone(),
    };
    validate_artifact_surface(&bundle)?;
    Ok(bundle)
}

/// 从完整源码输入（应用组 + 独立生成组）生产目标产物报告。
///
/// 生成源码在这里合成到唯一源码闭包；不存在绕过生成组证据的产物路径。
pub fn compile_source_groups_to_artifacts(
    compiler: &ValkyrieCompiler,
    input: &CompilerSourceInput,
    context: &CompilerBuildContext,
    output_dir: &Path,
    project_name: &str,
    emit_wat_sidecar: bool,
    generate_runtime_config: bool,
) -> PipelineResult<CompilerArtifactReport> {
    let groups = crate::compiler::hir::lowering::compose_source_input_groups(input)?;
    let bundle = compile_source_groups_to_backend_bundle(compiler, &groups, context)?;
    let mut evidence = CompilerCompileEvidence::from_compiled_closure(
        bundle.semantic_closure_hash.clone(),
        &input.generated,
        &bundle.compiled_program,
        &context.selected_host_providers,
    );
    if let Some(delivery) = &bundle.win64_managed_extension {
        evidence.win64_managed_runtime_sha256 = delivery.runtime_sha256().to_owned();
        evidence.native_guest_utf8_input_binding = bundle.utf8_input_binding.clone();
    }
    let driver = compiler_emitter::compile_frontend_bundle_with_bundled_backends(
        &bundle,
        output_dir,
        project_name,
        emit_wat_sidecar,
        generate_runtime_config,
    )?;
    Ok(CompilerArtifactReport { driver, evidence })
}

fn validate_artifact_surface(bundle: &CompilerBuildBundle) -> PipelineResult<()> {
    let (export_count, entry_count) = bundle.surface_counts();
    // 「library 必须有导出面」是全 lane 合同：OVM / JVM / CLR 不得回落 `main`
    // 或静默产出空运行契约。
    if bundle.artifact_purpose == compiler_target::ArtifactPurpose::Library && export_count == 0 {
        return Err(PipelineError::Surface(ArtifactSurfaceError::LibraryMissingExport));
    }
    // 宿主扩展的交付面就是冻结导出面：空导出面没有可装载的宿主 API。
    if bundle.artifact_purpose == compiler_target::ArtifactPurpose::HostExtension && export_count == 0 {
        return Err(PipelineError::Surface(ArtifactSurfaceError::LibraryMissingExport));
    }
    // 测试包必须至少有一个 `[test]` 入口身份。
    if bundle.artifact_purpose == compiler_target::ArtifactPurpose::TestBundle && bundle.test_entry_names.is_empty() {
        return Err(PipelineError::Surface(ArtifactSurfaceError::BinaryMissingEntry));
    }
    // 应用入口检查仍只约束 wasm（其余 lane 的 host 入口由各自后端按用途冻结）。
    if bundle.artifact_purpose == compiler_target::ArtifactPurpose::Application
        && bundle.artifact_plan.target.to_profile(None).backend_family == TargetBackendFamily::Wasm
        && bundle.wasm_package_kind == compiler_emitter::emitter_backend_wasi::WasmPackageKind::Binary
        && entry_count == 0
    {
        return Err(PipelineError::Surface(ArtifactSurfaceError::BinaryMissingEntry));
    }
    Ok(())
}

impl FrontendBuildBundle for CompilerBuildBundle {
    fn planned_partitions(&self) -> &dyn PlannedArtifactPartitionsView {
        self
    }

    fn artifact_purpose(&self) -> compiler_target::ArtifactPurpose {
        self.artifact_purpose
    }

    fn wasm_package_kind(&self) -> compiler_emitter::emitter_backend_wasi::WasmPackageKind {
        self.wasm_package_kind
    }

    fn resolved_target(&self) -> compiler_target::ResolvedTarget {
        self.resolved.clone()
    }

    fn test_entry_names(&self) -> Vec<String> {
        self.test_entry_names.clone()
    }

    fn assemble_fragment_for_partition(
        &self,
        partition_index: usize,
    ) -> std::result::Result<compiler_emitter::AssembledFragment<'_>, compiler_emitter::EmitterError> {
        assemble_fragment_with_delivery(&self.compiled_program, &self.artifact_plan, partition_index,
            self.win64_managed_extension.as_ref(), &self.private_delivery_instances, self.utf8_input_constructor)
            .map_err(|error| error.to_string())
    }

    fn target_host_flavor(&self) -> Option<String> {
        Some(self.artifact_plan.target.to_profile(None).host_flavor)
    }
}

impl PlannedArtifactPartitionsView for CompilerBuildBundle {
    fn primary_partition_name(&self) -> Option<String> {
        self.artifact_plan
            .partitions
            .iter()
            .find(|partition| partition.entry_operation.is_some())
            .map(|partition| partition.name.clone())
            .or_else(|| {
                self.artifact_plan
                    .partitions
                    .iter()
                    .find(|partition| partition.name.ends_with("::functions"))
                    .map(|partition| partition.name.clone())
            })
            .or_else(|| self.artifact_plan.partitions.first().map(|partition| partition.name.clone()))
    }

    fn partition_count(&self) -> usize {
        self.artifact_plan.partitions.len()
    }

    fn partition(&self, partition_index: usize) -> Option<&compiler_planning::ArtifactPartition> {
        self.artifact_plan.partitions.get(partition_index)
    }

    fn backend_requirement(&self, partition_index: usize) -> Option<compiler_target::PartitionBackendRequirement> {
        self.artifact_plan.backend_requirement(partition_index)
    }
}
