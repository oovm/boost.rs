use crate::{
    DriverBackendInput, DriverCompileReport, DriverCompileRequest, DriverLibraryExport, DriverRunContract, Result,
    bundled_backend_capability_descriptor,
    emitter_backend_wasi::{WasmBinaryBackend, WasmTestEntryExport},
};
use compiler_target::{
    ArtifactPurpose, EntryReturnProjection, HostProjectionBoundary, PartitionBackendRequirement, TargetBackendFamily, backends::TargetCodeGenBackend,
};

use super::BundledBackendCompiler;

/// `WASM` 家族后端编译器，统一调度 `WasmJsGlue` 与 `WasiComponent` 两种宿主边界。
pub(super) struct WasmFamilyCompiler;

/// 判断给定的后端需求是否可由 `WASM` 家族满足。
pub(super) fn supports_requirement(requirement: &PartitionBackendRequirement) -> bool {
    bundled_backend_capability_descriptor(TargetBackendFamily::Wasm).is_some_and(|descriptor| descriptor.supports_requirement(requirement))
}

impl BundledBackendCompiler for WasmFamilyCompiler {
    fn compile(&self, request: DriverCompileRequest<'_>) -> Result<DriverCompileReport> {
        let DriverBackendInput::Wasm(input) = request.input
        else {
            return Err(format!("`WASM` 家族请求必须携带 `WasmBinaryBackendInput`"));
        };
        let expected_boundary = input.host_boundary;
        if request.requirement.host_boundary != expected_boundary {
            return Err(format!(
                "`WASM` 后端输入宿主与规划需求不一致：input={:?}, requirement={:?}",
                expected_boundary, request.requirement.host_boundary
            ));
        }
        // 用途承载能力在驱动层按 descriptor 统一裁决（见 families::compile），
        // 包括 `WasiComponent` 不承载测试包的边界例外；这里只处理 wasm 用途自身
        // 的语义前提：库必须有导出面。
        let backend = WasmBinaryBackend::new();
        backend.validate(&input).map_err(|error| error.to_string())?;
        let package_as_wasi_command = input.package_as_wasi_command;
        let wasi_preview = input.wasi_preview;
        let library_surface = request.purpose == ArtifactPurpose::Library;
        // 测试包的启动身份只来自 lowering 冻结的逐入口映射；这里按条生成运行合同，
        // 不扫描 wasm 导出段、不按名字猜。
        let test_entry_exports = input.test_entry_exports.clone();
        let wasi_library = library_surface && expected_boundary == HostProjectionBoundary::WasiComponent;
        let library_spec = if library_surface {
            if input.library_wasm_exports.is_empty() {
                return Err("`artifact: library` 的 `wasm` 产物没有导出面".to_string());
            }
            let js_digest = if wasi_library { None } else { Some(required_library_invoke_digest(&input.module)?) };
            Some((js_digest, input.library_wasm_exports.clone()))
        }
        else {
            None
        };
        let output_dir = input.output_dir.clone();
        let mut artifacts = backend.compile(input, request.options).map_err(|error| error.to_string())?;
        let library_exports = match library_spec {
            Some((js_digest, exports)) => {
                use compiler_target::ArtifactKind;
                let module_name = wasm_physical_artifact_name(request.artifact_name);
                let artifact = artifacts.artifacts.iter_mut().find(|artifact| {
                    if wasi_library { artifact.kind == ArtifactKind::Library } else { artifact.name == module_name }
                }).ok_or_else(|| "Wasm backend did not deliver its loadable library artifact".to_string())?;
                artifact.kind = ArtifactKind::Library;
                let physical_artifact = artifact.path.clone();
                let abi_digest = if let Some(digest) = js_digest {
                    digest
                }
                else {
                    use data_checksum::sha2::{Digest, Sha256};
                    let wit_name = format!("{module_name}.component.wit");
                    let wit = std::fs::read(output_dir.join(&wit_name))
                        .map_err(|error| format!("Cannot read delivered WIT `{wit_name}`: {error}"))?;
                    format!("sha256-{}", Sha256::digest(&wit).iter().map(|byte| format!("{byte:02x}")).collect::<String>())
                };
                exports.iter().map(|export| project_library_export(export, &physical_artifact, &abi_digest, expected_boundary)).collect()
            }
            None => Vec::new(),
        };
        let run_contracts = if library_surface {
            Vec::new()
        }
        else if request.purpose == ArtifactPurpose::TestBundle {
            // 测试包的辅助分区（只承载程序入口、没有冻结测试导出）不产出运行
            // 合同；是否有测试入口缺失由测试构建的覆盖校验统一失败闭合。
            test_entry_exports.iter().map(|entry| wasm_test_run_contract(request.artifact_name, entry)).collect()
        }
        else {
            match request.requirement.host_boundary {
                HostProjectionBoundary::WasiComponent if !package_as_wasi_command => Vec::new(),
                boundary => vec![wasm_run_contract(request.artifact_name, boundary, wasi_preview)],
            }
        };
        Ok(DriverCompileReport { artifacts, entry_symbol: None, run_contracts, managed_abi: Vec::new(), ovm_abi: Vec::new(), library_exports })
    }
}

/// 一条测试包的运行合同：逻辑入口是冻结的测试名，物理入口是同次写出的 `.mjs`
/// 启动壳，argv 把冻结的逻辑名交给启动壳查表。
fn wasm_test_run_contract(artifact_name: &str, entry: &WasmTestEntryExport) -> DriverRunContract {
    let physical_name = wasm_physical_artifact_name(artifact_name);
    DriverRunContract {
        logical_entry: entry.logical_name.clone(),
        physical_entry: format!("{}.mjs", physical_name),
        boundary: HostProjectionBoundary::WasmJsGlue,
        // 启动壳把测试入口的返回值作为 node 进程退出码交付（低 8 位截断）。
        return_projection: EntryReturnProjection::ProcessExitCode,
        launch: vec!["node".to_string(), "{artifact}".to_string(), entry.logical_name.clone()],
        validate: format!("node --check {}.mjs", physical_name),
    }
}

fn wasm_run_contract(
    artifact_name: &str,
    boundary: HostProjectionBoundary,
    wasi_preview: crate::emitter_backend_wasi::WasiPreview,
) -> DriverRunContract {
    let physical_name = wasm_physical_artifact_name(artifact_name);
    match boundary {
        HostProjectionBoundary::WasmJsGlue => DriverRunContract {
            logical_entry: "main".to_string(),
            physical_entry: format!("{}.mjs", physical_name),
            boundary: HostProjectionBoundary::WasmJsGlue,
            // 启动壳把入口返回值作为 node 进程退出码交付（低 8 位截断）。
            return_projection: EntryReturnProjection::ProcessExitCode,
            launch: vec!["node".to_string(), "{artifact}".to_string()],
            validate: format!("node {}.mjs", physical_name),
        },
        HostProjectionBoundary::WasiComponent => {
            let p3_flag = match wasi_preview {
                crate::emitter_backend_wasi::WasiPreview::Preview3 => " -S p3",
                crate::emitter_backend_wasi::WasiPreview::Preview2 => "",
            };
            // 运行契约只包含“在宿主上跑起来”所必需的选项：`-W gc` 是 wasm-gc
            // 语义前提，`-W max-memory-size` 是产品内存上限。`wmemcheck` 是
            // 诊断开关（stock wasmtime 默认未编译该特性），不能进入默认运行路径，
            // 否则声明的契约在标准宿主上直接失败。
            let mut launch = vec![
                "wasmtime".to_string(),
                "run".to_string(),
                "-W".to_string(),
                "gc".to_string(),
                "-W".to_string(),
                "max-memory-size=16777216".to_string(),
            ];
            if wasi_preview == crate::emitter_backend_wasi::WasiPreview::Preview3 {
                launch.push("-S".to_string());
                launch.push("p3".to_string());
            }
            launch.push("{artifact}".to_string());
            DriverRunContract {
                logical_entry: "_start".to_string(),
                physical_entry: format!("{}.wasi", physical_name),
                boundary: HostProjectionBoundary::WasiComponent,
                // WASI `_start` 没有返回值：进程状态只有成功/失败退出码，无入口结果可观测。
                return_projection: EntryReturnProjection::NoReturnValue,
                launch,
                validate: format!("wasmtime run -W gc -W max-memory-size=16777216{p3_flag} {}.wasi", physical_name),
            }
        }
        other => unreachable!("unexpected wasm host boundary: {:?}", other),
    }
}

/// 从 `.wasm` 的 `nyar.library_invoke` 自定义段读取 ABI digest。
///
/// 该段由 lowering 在库模式下写入；本函数只读取已冻结事实，不重新推导。
fn library_invoke_digest(module: &crate::emitter_backend_wasi::WasmBinaryModule) -> Option<String> {
    let section = module.sections.iter().find(|section| section.name.as_deref() == Some("nyar.library_invoke"))?;
    let payload: serde_json::Value = serde_json::from_slice(&section.bytes).ok()?;
    payload.get("abi_digest")?.as_str().map(str::to_string)
}

/// 库交付清单要求真实的 ABI digest。
///
/// digest 是宿主校验 `nyar.library_invoke` 版本与形状的事实；段缺失、JSON 无效或
/// 字段缺失时不得以空串冒充已冻结指纹——空串会被消费侧当成“没有约束”而跳过校验。
fn required_library_invoke_digest(module: &crate::emitter_backend_wasi::WasmBinaryModule) -> Result<String> {
    library_invoke_digest(module).ok_or_else(|| {
        "`artifact: library` 的 `wasm` 模块缺少可解析的 `nyar.library_invoke` ABI digest：库导出清单不得以空 digest 冒充已冻结 ABI".to_string()
    })
}

/// 将 lowering 冻结的 wasm 库导出投影为驱动层清单条目。
///
/// 签名（载体标签 / 形参名 / 返回标签）已在 lowering 由冻结 ABI 定案，这里只做
/// 纯映射：`Some([])` 表示已冻结的零形参，绝不回落为 `None`。
fn project_library_export(
    export: &crate::emitter_backend_wasi::WasmLibraryExport,
    physical_artifact: &str,
    abi_digest: &str,
    boundary: HostProjectionBoundary,
) -> DriverLibraryExport {
    let (invocation, abi) = match boundary {
        HostProjectionBoundary::WasiComponent => ("wasi component export", "wasi-component"),
        _ => ("wasm callExport", "wasm"),
    };
    DriverLibraryExport {
        logical_name: export.public_name.clone(),
        source_name: export.source_name.clone(),
        physical_artifact: physical_artifact.to_string(),
        invocation: invocation.to_string(),
        abi_digest: abi_digest.to_string(),
        abi: abi.to_string(),
        parameters: Some(export.parameters.clone()),
        parameter_names: Some(export.parameter_names.clone()),
        returns: Some(export.returns.clone()),
    }
}

/// 将逻辑产物名规范化为 `WASM` 物理产物名。
///
/// 通用规则：直接使用 `artifact_name` 作为物理产物名，不对任何项目名做特殊分支。
/// 此函数是 `DriverRunContract` 引用物理文件名的唯一来源，必须与
/// `backend::wasi::canonical_wasm_artifact_stem` 产出相同的结果。
fn wasm_physical_artifact_name(artifact_name: &str) -> String {
    artifact_name.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn export(parameters: &[&str], parameter_names: &[&str], returns: &str) -> crate::emitter_backend_wasi::WasmLibraryExport {
        crate::emitter_backend_wasi::WasmLibraryExport {
            source_name: "two_sum".to_string(),
            public_name: "twoSum".to_string(),
            parameters: parameters.iter().map(|carrier| carrier.to_string()).collect(),
            parameter_names: parameter_names.iter().map(|name| name.to_string()).collect(),
            returns: returns.to_string(),
        }
    }

    /// 冻结签名必须原样投影为 `Some(...)`，不得回落为 `None`。
    #[test]
    fn library_export_projects_frozen_signature() {
        let projected = project_library_export(&export(&["i32", "handle"], &["nums", "target"], "i64"), "app.wasm", "digest", HostProjectionBoundary::WasmJsGlue);
        assert_eq!(projected.logical_name, "twoSum");
        assert_eq!(projected.source_name, "two_sum");
        assert_eq!(projected.parameters, Some(vec!["i32".to_string(), "handle".to_string()]));
        assert_eq!(projected.parameter_names, Some(vec!["nums".to_string(), "target".to_string()]));
        assert_eq!(projected.returns, Some("i64".to_string()));
        assert_eq!(projected.physical_artifact, "app.wasm");
        assert_eq!(projected.abi_digest, "digest");
    }

    /// 零形参是已冻结事实 `Some([])`，不是签名缺失 `None`。
    #[test]
    fn zero_parameter_export_stays_frozen_empty_vector() {
        let projected = project_library_export(&export(&[], &[], "void"), "lib.wasm", "digest", HostProjectionBoundary::WasmJsGlue);
        assert_eq!(projected.parameters, Some(Vec::new()));
        assert_eq!(projected.parameter_names, Some(Vec::new()));
        assert_eq!(projected.returns, Some("void".to_string()));
    }

    /// 库清单的 ABI digest 必须是真实事实：段缺失、字段缺失都失败闭合。
    #[test]
    fn missing_library_invoke_digest_fails_closed() {
        let module = crate::emitter_backend_wasi::WasmBinaryModule::new();
        let error = required_library_invoke_digest(&module).expect_err("缺失 `nyar.library_invoke` 不得默认空 digest");
        assert!(error.contains("nyar.library_invoke"), "{error}");

        let mut without_digest = crate::emitter_backend_wasi::WasmBinaryModule::new();
        without_digest.push_custom_section("nyar.library_invoke", br#"{"version":0}"#.to_vec());
        assert!(required_library_invoke_digest(&without_digest).is_err(), "缺 `abi_digest` 字段不得默认空 digest");
    }

    /// 合法段读出的 digest 原样投影，不做任何改写。
    #[test]
    fn library_invoke_digest_is_projected_verbatim() {
        let mut module = crate::emitter_backend_wasi::WasmBinaryModule::new();
        module.push_custom_section("nyar.library_invoke", br#"{"version":0,"abi_digest":"sha256-abc"}"#.to_vec());
        assert_eq!(required_library_invoke_digest(&module), Ok("sha256-abc".to_string()));
    }

    /// 测试包的运行合同按冻结入口逐条产出：逻辑入口是测试名，物理入口是同一次
    /// 写出的 `.mjs` 启动壳，argv 把冻结测试名交给启动壳查表。
    #[test]
    fn test_bundle_contracts_use_frozen_entry_names() {
        let entry = crate::emitter_backend_wasi::WasmTestEntryExport {
            logical_name: "tests::passes".to_string(),
            export_name: "tests_passes".to_string(),
        };
        let contract = wasm_test_run_contract("app", &entry);
        assert_eq!(contract.logical_entry, "tests::passes");
        assert_eq!(contract.physical_entry, "app.mjs");
        assert_eq!(contract.boundary, HostProjectionBoundary::WasmJsGlue);
        assert_eq!(contract.launch, vec!["node".to_string(), "{artifact}".to_string(), "tests::passes".to_string()]);
        assert_eq!(contract.validate, "node --check app.mjs");
    }
}
