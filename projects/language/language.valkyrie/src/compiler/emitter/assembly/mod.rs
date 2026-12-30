//! 从唯一 `CompiledValkyrieProgram` 选择分区并交给目标适配器。
//!
//! 分区选择不重新生产语义事实；Valkyrie 通过语言 × 目标适配器准备目标输入，
//! 编排层只核对分区身份，不要求任何公共 MIR 作为成功载荷。
use compiler_emitter::{AdaptedFragmentInput, AssembledFragment, LoweredBackendInput, TargetInputRequest};
use compiler_emitter::emitter_backend_machine::Win64ManagedExtensionDelivery;
use compiler_planning::{ArtifactPartition, ArtifactPartitionPlan, PlanningError};
use compiler_target::{CanonicalTarget, Identifier, projection_policy_for_target_profile};

use super::pipeline::{clr, jvm, lane, machine, wasm};
#[cfg(feature = "ovm-lane")]
use super::pipeline::ovm;
use super::pipeline::TargetPlanError;
use crate::compiler::valkyrie_mir::CompiledValkyrieProgram;

/// 装配边界失败：身份核对失败保留一句说明，适配器失败保留结构化的
/// `TargetPlanError`（stage/instance/symbol/reason），下游不得再拍平为裸文本。
#[derive(Debug)]
pub enum AssemblyError {
    /// 分区/程序身份不一致。
    Identity(String),
    /// 语言 × 目标适配失败。
    TargetPlan {
        /// 出错的分区名。
        partition: String,
        /// 适配器产生的结构化错误。
        source: TargetPlanError,
    },
}

impl std::fmt::Display for AssemblyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Identity(message) => f.write_str(message),
            Self::TargetPlan { partition, source } => write!(f, "分区 `{partition}` 目标计划构建失败: {source}"),
        }
    }
}

impl std::error::Error for AssemblyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Identity(_) => None,
            Self::TargetPlan { source, .. } => Some(source),
        }
    }
}

/// 返回已解析的导出/入口数量；装配器不直接读取语义计划。
#[doc(hidden)]
pub fn build_output_surface_counts(compiled_program: &CompiledValkyrieProgram) -> (usize, usize) {
    let linked = &compiled_program.mir_program().linked;
    (linked.exports.len(), linked.entries.len())
}

/// 根据完整程序、目标与 projection 合同规划产物分区。
#[doc(hidden)]
pub fn plan_artifacts_from_compiled_program(
    compiled_program: &CompiledValkyrieProgram,
    target: CanonicalTarget,
) -> std::result::Result<ArtifactPartitionPlan, PlanningError> {
    let target_profile = target.to_profile(None);
    let projection_policy = projection_policy_for_target_profile(&target_profile).map_err(|error| PlanningError::SemanticContract {
        module: compiled_program.mir_program().linked.module_name.clone(),
        detail: format!("目标 projection 合同失败: {error:?}"),
    })?;
    let linked = &compiled_program.mir_program().linked;
    // Only the Win64 adapter currently consumes the selected representation
    // for class allocation, field access and roots. Do not let another lane
    // build with the fallback layout when a provider has already been selected.
    let supports_selected_aggregates = matches!((target.arch, target.specification, target.abi),
        (compiler_target::CanonicalArch::X86_64, compiler_target::CanonicalSpecification::Windows,
         Some(compiler_target::CanonicalAbi::Msvc | compiler_target::CanonicalAbi::Gnu)));
    if !supports_selected_aggregates && !linked.host_provider_type_aliases.is_empty()
        && linked.nominal_instances.values().any(|item| {
            linked.host_provider_type_aliases.contains_key(&item.declaration)
                && (item.ty != item.declaration
                    || item.semantics == crate::compiler::valkyrie_mir::linked::NominalValueSemantics::Reference)
        })
    {
        return Err(PlanningError::SemanticContract {
            module: linked.module_name.clone(),
            detail: "selected class or generic representations are not supported on this target".into(),
        });
    }
    // Whether a frozen callable has a linked name is a Valkyrie invariant.
    let exported_operations = linked.fragments.values().flat_map(|fragment| &fragment.exported_operations).chain(linked.exports.keys());
    for operation in exported_operations {
        if !linked.callable_names.contains_key(operation) {
            return Err(PlanningError::SemanticContract {
                module: linked.module_name.clone(),
                detail: format!("Valkyrie callable `{operation:?}` 缺少限定名称"),
            });
        }
    }
    let backend_registry = compiler_emitter::bundled_backend_registry_from_fragments(
        linked.fragments.values().map(|fragment| fragment.id.clone()),
        &target_profile,
        &projection_policy,
    );
    // 规划只接收有限事实的窄视图：片段只提交分区消费的窄事实（身份、公开操作、
    // 能力与入口），导入候选、调用边、导出注解与布局、字段、变体、证据都不进规划输入。
    let fragment_facts: Vec<compiler_planning::PlanningFragmentFacts<'_>> = linked
        .fragments
        .values()
        .map(|fragment| compiler_planning::PlanningFragmentFacts {
            id: &fragment.id,
            exported_operations: &fragment.exported_operations,
            required_capabilities: &[],
            entry_operation: fragment.entry_operation,
        })
        .collect();
    ArtifactPartitionPlan::from_program_view(
        compiler_planning::PlanningProgramView {
            module_name: &linked.module_name,
            fragments: &fragment_facts,
            reference_management: linked.reference_management,
            runtime_requirements: &linked.runtime_requirements,
        },
        target,
        projection_policy,
        backend_registry,
    )
}

/// Valkyrie × 目标适配器：把已验证的 Valkyrie 程序映射为平台输入。
///
/// 平台身份与产物/宿主合同只从 `TargetInputRequest::resolved` 进入；适配器
/// 不再单独保存四元组，合同与平台不会在这里分叉。
///
/// 适配器只借用前端已编译程序与分区身份：**不**在装配阶段预构造跨目标计划。
/// 目标计划在 [``AdaptedFragmentInput::prepare``] 收到冻结目标之后才按
/// `request.resolved` 构造，因此不存在「拿到 `TargetInputRequest` 之前就已有
/// 一份共享可执行程序」的路径。
struct ValkyrieTargetAdapter<'a> {
    partition: ArtifactPartition,
    compiled_program: &'a CompiledValkyrieProgram,
    roots: Vec<compiler_types::ItemInstanceId>,
    win64_managed_extension: Option<&'a Win64ManagedExtensionDelivery>,
    private_delivery_instances: &'a [compiler_types::ItemInstanceId],
    utf8_input_constructor: Option<compiler_types::ItemInstanceId>,
}

impl AdaptedFragmentInput for ValkyrieTargetAdapter<'_> {
    fn partition(&self) -> &ArtifactPartition {
        &self.partition
    }

    fn prepare(&self, request: &TargetInputRequest<'_>) -> compiler_emitter::Result<LoweredBackendInput> {
        if request.backend_family == compiler_target::TargetBackendFamily::MachineCode {
            // 机器码 lane 直接消费语言 MIR：公共 IR 中间计划已删除。纵链两段式不变——
            // 语言侧产出目标私有输入，emitter 装配服务只做编码 + 容器 + 自检，
            // 不自行拼接机器码。
            let ctx = lane::build_lane_context_with_private_callables(
                self.compiled_program, &self.partition.fragment, &self.roots, self.private_delivery_instances,
            )
                .map_err(|error| format!("分区 `{}` 目标计划构建失败: {error}", self.partition.name))?;
            if request.artifact_purpose == compiler_target::ArtifactPurpose::Library {
                // 普通共享库：导出面就是交付合同，没有进程入口，也不绑定宿主模块。
                let library_input = machine::library::build_library_input(&ctx, &request.resolved)?;
                let lowered = compiler_emitter::emitter_backend_machine::assemble_x64_library_image(&library_input)?;
                return Ok(LoweredBackendInput::machine(compiler_emitter::emitter_backend_machine::MachineImageBackendInput {
                    executable: lowered.executable,
                    output_dir: request.output_dir.to_path_buf(),
                    // 普通共享库没有单一入口：交付合同是导出索引，不拿首导出冒充入口。
                    entry_symbol: None,
                    artifact_extension: Some(lowered.artifact_extension),
                    host_exports: lowered
                        .exports
                        .into_iter()
                        .map(|export| compiler_emitter::emitter_backend_machine::MachineHostExport {
                            source_name: export.source_name,
                            public_name: export.public_name,
                            parameters: export.parameters,
                            parameter_names: export.parameter_names,
                            returns: export.returns,
                        })
                        .collect(),
                    host_module: None,
                }));
            }
            if request.artifact_purpose == compiler_target::ArtifactPurpose::HostExtension {
                let product = compiler_emitter::emitter_backend_machine::X64ProductTarget::from_resolved(&request.resolved)
                    .map_err(|error| format!("宿主扩展目标不合法：{error}"))?;
                let extension_input = machine::extension::build_extension_input(
                    &ctx, &request.resolved, self.win64_managed_extension.is_some(), self.utf8_input_constructor,
                )?;
                let lowered = match self.win64_managed_extension {
                    Some(delivery) => delivery.assemble(&extension_input)?,
                    None => compiler_emitter::emitter_backend_machine::assemble_x64_extension_image(&extension_input)?,
                };
                return Ok(LoweredBackendInput::machine(compiler_emitter::emitter_backend_machine::MachineImageBackendInput {
                    executable: lowered.executable,
                    output_dir: request.output_dir.to_path_buf(),
                    entry_symbol: Some(lowered.entry_symbol),
                    artifact_extension: Some(lowered.artifact_extension),
                    host_exports: lowered.host_exports,
                    host_module: product.host_module(),
                })
                // CPython 产物基名取归一化模块名：文件名、`PyInit_<module>`、
                // 清单与宿主 `import` 同值；工程名本身保持不变。
                .with_artifact_base_name(lowered.module_name));
            }
            // 原生可执行交付：先降成目标私有 x86-64 输入，再交装配服务。
            let program_input = machine::exe::build_program_input(&ctx, &request.resolved, request.artifact_purpose)?;
            let entry = ctx
                .fragment()
                .entry_operation
                .and_then(|instance| lane::entry_symbol(&ctx, &instance))
                .ok_or_else(|| "原生可执行交付缺少冻结的入口身份：计划未给出入口操作的 ABI 名".to_string())?;
            let lowered = compiler_emitter::emitter_backend_machine::assemble_x64_program_image(&program_input)?;
            return Ok(LoweredBackendInput::machine(compiler_emitter::emitter_backend_machine::MachineImageBackendInput {
                executable: lowered.executable,
                output_dir: request.output_dir.to_path_buf(),
                entry_symbol: Some(entry),
                artifact_extension: None,
                host_exports: Vec::new(),
                host_module: None,
            }));
        }
        #[cfg(feature = "ovm-lane")]
        if request.backend_family == compiler_target::TargetBackendFamily::Ovm {
            // OVM lane 直接消费语言 MIR：公共 IR 中间计划已删除。纵链两段式不变——
            // 语言侧产出目标私有输入，emitter 装配服务只做模块形状自检与容器编码。
            let ctx = lane::build_lane_context(self.compiled_program, &self.partition.fragment, &self.roots)
                .map_err(|error| format!("分区 `{}` 目标计划构建失败: {error}", self.partition.name))?;
            let program_input = ovm::build_ovm_program_input(&ctx)
                .map_err(|error| format!("分区 `{}` 目标计划构建失败: {error}", self.partition.name))?;
            let (ovm_module, abi_contract) = compiler_emitter::emitter_backend_vm::assemble_ovm_module(&program_input)?;
            return Ok(LoweredBackendInput::ovm(compiler_emitter::OvmBackendInput {
                ovm_module: Some(ovm_module),
                abi_contract,
                library_public_exports: ovm::library_public_export_names(&ctx),
                output_dir: request.output_dir.to_path_buf(),
            })
            // 产物基名沿用旧公共路径的合同：入口操作 ABI 名末段清洗；无入口时
            // 回落工程名（`with_artifact_base_name(None)` 不覆盖）。
            .with_artifact_base_name(entry_artifact_name(&ctx)));
        }
        if request.backend_family == compiler_target::TargetBackendFamily::Jvm {
            // JVM lane 直接消费语言 MIR：公共 IR 中间计划已删除。纵链两段式不变——
            // 语言侧产出目标私有输入，emitter 装配服务只做 companion 唯一性自检并封装主类。
            let ctx = lane::build_lane_context(self.compiled_program, &self.partition.fragment, &self.roots)
                .map_err(|error| format!("分区 `{}` 目标计划构建失败: {error}", self.partition.name))?;
            let program_input = jvm::build_jvm_program_input(&ctx)
                .map_err(|error| format!("分区 `{}` 目标计划构建失败: {error}", self.partition.name))?;
            let lowered = compiler_emitter::emitter_backend_jvm::assemble_jvm_class(&program_input)?;
            return Ok(LoweredBackendInput::jvm(compiler_emitter::emitter_backend_jvm::JvmBinaryBackendInput {
                class_file: lowered.class_file,
                output_dir: request.output_dir.to_path_buf(),
                emit_class_file: false,
                companion_classes: lowered.companion_classes,
                managed_abi: lowered.managed_abi,
                entry_launcher: lowered.entry_launcher,
                run_contracts: Vec::new(),
            })
            // 产物基名沿用旧公共路径的合同：入口操作 ABI 名末段清洗；无入口时
            // 回落工程名（`with_artifact_base_name(None)` 不覆盖）。
            .with_artifact_base_name(entry_artifact_name(&ctx)));
        }
        if request.backend_family == compiler_target::TargetBackendFamily::Clr {
            // CLR lane 直接消费语言 MIR：公共 IR 中间计划已删除。纵链两段式不变——
            // 语言侧产出目标私有输入，emitter 装配服务只做模块非空自检并封装。
            let ctx = lane::build_lane_context(self.compiled_program, &self.partition.fragment, &self.roots)
                .map_err(|error| format!("分区 `{}` 目标计划构建失败: {error}", self.partition.name))?;
            let program_input = clr::build_clr_program_input(&ctx)
                .map_err(|error| format!("分区 `{}` 目标计划构建失败: {error}", self.partition.name))?;
            let lowered = compiler_emitter::emitter_backend_clr::assemble_clr_module(&program_input)?;
            // 库导出面自带合成入口点，仍必须写成 `.dll`；无导出的可执行镜像继续
            // 按 `is_entry_point` 推断 `.exe`。
            let image_kind = lowered.managed_abi.as_ref().map(|_| compiler_target::backends::clr::ClrImageKind::DynamicLibrary);
            return Ok(LoweredBackendInput::clr(compiler_emitter::emitter_backend_clr::ClrBinaryBackendInput {
                module: lowered.module,
                output_dir: request.output_dir.to_path_buf(),
                image_kind,
                managed_abi: lowered.managed_abi,
                run_contracts: Vec::new(),
            })
            // 产物基名沿用旧公共路径的合同：入口操作 ABI 名末段清洗；无入口时
            // 回落工程名（`with_artifact_base_name(None)` 不覆盖）。
            .with_artifact_base_name(entry_artifact_name(&ctx)));
        }
        if request.backend_family == compiler_target::TargetBackendFamily::Wasm {
            // Wasm lane 已切到语言直出（`pipeline/wasm`）：合同门、私有结算与交付
            // 事实都在语言侧一次完成，公共 IR 解释阶段已删除。这里只装配 emitter 的
            // wasm 编码服务（段编码、自定义段装配、模块形状自检）。
            let ctx = lane::build_lane_context(self.compiled_program, &self.partition.fragment, &self.roots)
                .map_err(|error| format!("分区 `{}` 目标计划构建失败: {error}", self.partition.name))?;
            let program_input = wasm::build_wasm_program_input(
                &ctx,
                request.host_boundary,
                // 预览代按解析后的 ABI 字段判定（01 §2.4）：WASI 组件即 Preview 3，
                // 不再从 host_flavor 文本反推。
                if request.resolved.platform.resolved_abi().is_wasi_component() {
                    compiler_emitter::emitter_backend_wasi::WasiPreview::Preview3
                }
                else {
                    compiler_emitter::emitter_backend_wasi::WasiPreview::default()
                },
                request.wasm_package_kind,
                request.artifact_purpose,
            )
            .map_err(|error| format!("分区 `{}` 目标计划构建失败: {error}", self.partition.name))?;
            let (module, imports) = compiler_emitter::emitter_backend_wasm::assemble_wasm_module(&program_input)?;
            return Ok(LoweredBackendInput::wasm(compiler_emitter::emitter_backend_wasi::WasmBinaryBackendInput {
                module,
                output_dir: request.output_dir.to_path_buf(),
                host_boundary: request.host_boundary,
                imports,
                package_as_wasi_command: program_input.package_as_wasi_command(),
                wasi_preview: program_input.wasi_preview(),
                library_wasm_exports: program_input.library_wasm_exports().to_vec(),
                wasm_package_kind: program_input.wasm_package_kind(),
                host_entry_export: program_input.host_entry_export().map(str::to_string),
                test_entry_exports: program_input.test_entry_exports().to_vec(),
            })
            // 产物基名沿用旧公共路径的合同：入口操作 ABI 名末段清洗；无入口时
            // 回落工程名（`with_artifact_base_name(None)` 不覆盖）。
            .with_artifact_base_name(entry_artifact_name(&ctx)));
        }
        // 五条后端 lane 已全部切到语言侧直出目标私有输入，公共 IR 兼容回退已删除。
        // 未支持的 backend family 在此失败闭合，禁止回退旧共享计划成功路径。
        Err(format!(
            "分区 `{}` 的 backend family `{:?}` 没有已验证的语言侧 lane：公共 IR 兼容路径已删除，拒绝回退旧共享计划",
            self.partition.name, request.backend_family
        ))
    }
}

/// 入口产物基名：入口操作 ABI 名末段清洗（与旧公共路径 `entry_artifact_name` 同合同）。
fn entry_artifact_name(ctx: &lane::LaneContext) -> Option<String> {
    let name = ctx.fragment().entry_operation.and_then(|instance| ctx.abi_name(&instance))?;
    let tail = name.parts().last()?.as_str();
    let sanitized = tail.chars().map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' }).collect::<String>();
    (!sanitized.is_empty()).then_some(sanitized)
}

/// 从指定分区装配目标载荷，拒绝任何与链接身份不一致的计划。
#[doc(hidden)]
pub fn assemble_fragment<'a>(
    compiled_program: &'a CompiledValkyrieProgram,
    plan: &ArtifactPartitionPlan,
    partition_index: usize,
) -> std::result::Result<AssembledFragment<'a>, AssemblyError> {
    assemble_fragment_with_delivery(compiled_program, plan, partition_index, None, &[], None)
}

pub(crate) fn assemble_fragment_with_delivery<'a>(
    compiled_program: &'a CompiledValkyrieProgram,
    plan: &ArtifactPartitionPlan,
    partition_index: usize,
    win64_managed_extension: Option<&'a Win64ManagedExtensionDelivery>,
    private_delivery_instances: &'a [compiler_types::ItemInstanceId],
    utf8_input_constructor: Option<compiler_types::ItemInstanceId>,
) -> std::result::Result<AssembledFragment<'a>, AssemblyError> {
    if plan.module_name.to_string() != compiled_program.mir_program().linked.module_name {
        return Err(AssemblyError::Identity(format!("前端计划与分区计划不匹配")));
    }
    if partition_index >= plan.partitions.len() {
        return Err(AssemblyError::Identity(format!("分区索引 `{partition_index}` 超出范围")));
    }
    let partition = &plan.partitions[partition_index];
    let linked = &compiled_program.mir_program().linked;
    let fragment = linked
        .fragments
        .get(&partition.fragment)
        .ok_or_else(|| AssemblyError::Identity(format!("分区 `{}` 对应的语义片段不存在", partition.name)))?;
    if partition.exported_operations != fragment.exported_operations
        || partition.entry_operation != fragment.entry_operation
    {
        return Err(AssemblyError::Identity(format!("分区 `{}` 的 callable 身份与片段合同不一致", partition.name)));
    }

    if fragment.requires_suspend {
        return Err(AssemblyError::Identity(format!("分区 `{}` 要求 suspend，但 Compiler 尚未提供已验证的 suspend 合同", partition.name)));
    }

    let mut roots = partition.exported_operations.clone();
    if let Some(entry) = partition.entry_operation
        && !roots.contains(&entry)
    {
        roots.push(entry);
    }

    // 目标计划不在此处构造：适配器只持有已编译程序与分区身份，等编排层交出
    // 冻结目标后在 `prepare` 内按 `request.resolved` 构造目标输入。
    // sum tag 的物理宽度是各 lane 自己的事实，不由编排层按 backend family
    // 预先取好传给语言适配器。
    Ok(AssembledFragment {
        partition: partition.clone(),
        input: Box::new(ValkyrieTargetAdapter { partition: partition.clone(), compiled_program, roots, win64_managed_extension, private_delivery_instances, utf8_input_constructor }),
    })
}
