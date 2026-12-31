//! 面向宿主的 Valkyrie 结构化产品 API。
//!
//! 这些类型只描述规划与编译执行的选项和结果，
//! 不依赖任何宿主绑定。复合语言的测试与 Asgard 静态交付入口在 `package.manager.asgard::product`。

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
};

use compiler_emitter::emitter_backend_machine::{Win64ManagedExtensionDelivery, Win64ManagedExtensionTools, Win64ManagedRuntimeArchive};
use data_encoding::representation::Hex;

use crate::{
    execution::{Freshness, check_artifact_fresh_for_delivery},
    legion::{CompileOptions, LegionError, PlanRequest, ResolvedTarget, api::plan_with_delivery, compile, resolve_platform_target},
};

/// 栈大小为产品编译线程预留的深度，避免深递归 lowering 打穿默认线程栈。
const WORKER_STACK_SIZE: usize = 64 * 1024 * 1024;

/// 单个语义源码组摘要。
#[derive(Debug, Clone)]
pub struct SemanticGroupItem {
    /// 语义源码组对应的依赖键。
    pub dependency_key: String,
    /// 该组包含的源码文件数。
    pub file_count: u32,
}

/// 规划入参。
#[derive(Debug, Clone)]
pub struct PlanOptions {
    /// 项目目录。
    pub project_dir: PathBuf,
    /// 编译目标平台字符串，缺省为 `clr`。
    pub target: Option<String>,
}

/// 规划结果。
#[derive(Debug, Clone)]
pub struct PlanOutcome {
    /// 是否成功。
    pub ok: bool,
    /// 失败时的错误描述。
    pub error: Option<String>,
    /// 项目名。
    pub project: Option<String>,
    /// 编译目标平台字符串。
    pub target: Option<String>,
    /// workspace 根目录路径。
    pub workspace_root: Option<String>,
    /// 产物输出目录路径。
    pub output_dir: Option<String>,
    /// 参与构建的源码文件数。
    pub source_count: u32,
    /// 语义源码组数量。
    pub semantic_group_count: u32,
    /// 直接依赖数量。
    pub dependency_count: u32,
    /// 各语义源码组摘要。
    pub groups: Vec<SemanticGroupItem>,
}

/// 构建入参。
#[derive(Debug, Clone)]
pub struct BuildOptions {
    /// 项目目录。
    pub project_dir: PathBuf,
    /// 编译目标平台字符串，缺省为 `clr`。
    pub target: Option<String>,
    /// 产物输出目录，缺省由规划决定。
    pub output_dir: Option<PathBuf>,
}

/// Explicit request for the independent tracing heap in a Win64 Node delivery.
/// This is never inferred from the Node host contract.
#[derive(Debug, Clone)]
pub struct Win64NodeDeliveryRequest {
    /// Absolute path to the selected runtime archive.
    pub runtime_archive: PathBuf,
    /// Expected SHA-256 of the runtime archive as 64 hexadecimal digits.
    pub runtime_sha256: String,
    /// Absolute path to the selected linker.
    pub linker: PathBuf,
    /// Absolute path to the selected librarian.
    pub librarian: PathBuf,
    /// Absolute path to the selected x64 Kernel32 import library.
    pub kernel32: PathBuf,
}

/// Checked runtime shared by product build and verification.
#[derive(Debug, Clone)]
pub struct Win64NodeDelivery(Win64ManagedExtensionDelivery);

impl Win64NodeDelivery {
    /// Read and verify the selected runtime. Source bindings belong to the
    /// selected representation, not to this host request.
    pub fn verify(request: Win64NodeDeliveryRequest) -> Result<Self, String> {
        let invalid_digest = "Win64 runtime SHA-256 must contain 64 hexadecimal digits";
        if request.runtime_sha256.len() != 64 {
            return Err(invalid_digest.into());
        }
        let decoded = Hex::strict().decode(request.runtime_sha256.as_bytes()).map_err(|_| invalid_digest)?;
        let expected = decoded.value.try_into().map_err(|_| invalid_digest)?;
        if !request.runtime_archive.is_absolute() {
            return Err("Win64 runtime archive path must be absolute".into());
        }
        let bytes = fs::read(&request.runtime_archive)
            .map_err(|error| format!("read Win64 runtime archive {}: {error}", request.runtime_archive.display()))?;
        let archive = Win64ManagedRuntimeArchive::verify(bytes, expected)?;
        let managed = Win64ManagedExtensionDelivery::new(archive, Win64ManagedExtensionTools {
            linker: &request.linker, librarian: &request.librarian, kernel32: &request.kernel32,
        })?;
        Ok(Self(managed))
    }

    /// Verify against current project inputs and the same delivery used to build.
    #[must_use]
    pub fn check_artifact_fresh(&self, output_dir: &Path, target: &str, project_dir: Option<&Path>) -> Freshness {
        check_artifact_fresh_for_delivery(output_dir, target, project_dir, Some(&self.0))
    }
}

/// 构建结果。
#[derive(Debug, Clone)]
pub struct BuildOutcome {
    /// 是否成功。
    pub ok: bool,
    /// 失败时的错误描述。
    pub error: Option<String>,
    /// 项目名。
    pub project: Option<String>,
    /// 编译目标平台字符串。
    pub target: Option<String>,
    /// 产物输出目录路径。
    pub output_dir: Option<String>,
    /// 落盘产物路径列表。
    pub artifacts: Vec<String>,
    /// 产物入口符号名（可能为空）。
    pub entry_symbol: Option<String>,
}

/// 解析 workspace 并输出 build plan（不进入编译）。
#[must_use]
pub fn plan_project(options: &PlanOptions) -> PlanOutcome {
    plan_project_with_delivery(options, None)
}

/// Resolve the same active sources and providers as a build with this delivery.
#[must_use]
pub fn plan_project_with_delivery(options: &PlanOptions, delivery: Option<&Win64NodeDelivery>) -> PlanOutcome {
    let resolved = match parse_target(options.target.as_deref()) {
        Ok(resolved) => resolved,
        Err(error) => return PlanOutcome::failed(error),
    };
    match plan_with_delivery(PlanRequest { project_dir: options.project_dir.clone(), resolved, output_dir: None }, delivery.map(|delivery| delivery.0.clone())) {
        Ok(build_plan) => {
            let compilable = build_plan.is_compilable();
            PlanOutcome {
                ok: compilable,
                error: if compilable { None } else { Some("no source files or plan diagnostics contain errors".into()) },
                project: Some(build_plan.project),
                target: Some(build_plan.target),
                workspace_root: Some(build_plan.workspace_root),
                output_dir: Some(build_plan.output_dir),
                source_count: build_plan.source_count.min(u32::MAX as usize) as u32,
                semantic_group_count: build_plan.semantic_group_count.min(u32::MAX as usize) as u32,
                dependency_count: build_plan.dependency_count.min(u32::MAX as usize) as u32,
                groups: build_plan
                    .groups
                    .into_iter()
                    .map(|group| SemanticGroupItem {
                        dependency_key: group.dependency_key,
                        file_count: group.file_count.min(u32::MAX as usize) as u32,
                    })
                    .collect(),
            }
        }
        Err(report) => PlanOutcome::failed(format!("{report:?}")),
    }
}

/// 编译项目并落盘产物。
#[must_use]
pub fn build_project(options: &BuildOptions) -> BuildOutcome {
    build_project_with_delivery(options, None)
}

/// Compile through the standard product path with an optional checked runtime delivery.
#[must_use]
pub fn build_project_with_delivery(options: &BuildOptions, delivery: Option<&Win64NodeDelivery>) -> BuildOutcome {
    let resolved = match parse_target(options.target.as_deref()) {
        Ok(resolved) => resolved,
        Err(error) => return BuildOutcome::failed(error),
    };
    let project_dir = options.project_dir.clone();
    let output_dir = options.output_dir.clone();
    let delivery = delivery.cloned();
    let worker = thread::Builder::new()
        .name("legion-build".into())
        .stack_size(WORKER_STACK_SIZE)
        .spawn(move || {
            let build_plan = plan_with_delivery(PlanRequest { project_dir, resolved, output_dir }, delivery.map(|delivery| delivery.0))
                .map_err(LegionError::Planner)?;
            compile(&build_plan, CompileOptions::default())
        })
        .expect("failed to spawn legion build thread");
    match worker.join().expect("legion build thread panicked") {
        Ok(report) => {
            if !report.success {
                let message =
                    report.diagnostics.first().map(|diagnostic| diagnostic.message().to_owned()).unwrap_or_else(|| "compile failed".into());
                return BuildOutcome {
                    ok: false,
                    error: Some(message),
                    project: Some(report.project),
                    target: Some(report.target),
                    output_dir: Some(report.output_dir),
                    artifacts: report.artifacts,
                    entry_symbol: report.entry_symbol,
                };
            }
            BuildOutcome {
                ok: true,
                error: None,
                project: Some(report.project),
                target: Some(report.target),
                output_dir: Some(report.output_dir),
                artifacts: report.artifacts,
                entry_symbol: report.entry_symbol,
            }
        }
        Err(report) => BuildOutcome::failed(format!("{report:?}")),
    }
}

/// 解析作者面目标标签为完整冻结目标（平台身份 + 产物/宿主合同）。
///
/// `native` / `node` / `python` 都经同一套平台解析展开；宿主合同随结果一起进入
/// 后续阶段，不能只取平台四元组再让下游按标签或后缀猜产物形态。
fn parse_target(target: Option<&str>) -> Result<ResolvedTarget, String> {
    let raw = target.unwrap_or("clr");
    resolve_platform_target(raw).map_err(|error| target_error_message(&error))
}

fn target_error_message(error: &LegionError) -> String {
    error.to_string()
}

impl PlanOutcome {
    fn failed(error: String) -> Self {
        Self {
            ok: false,
            error: Some(error),
            project: None,
            target: None,
            workspace_root: None,
            output_dir: None,
            source_count: 0,
            semantic_group_count: 0,
            dependency_count: 0,
            groups: Vec::new(),
        }
    }
}

impl BuildOutcome {
    fn failed(error: String) -> Self {
        Self { ok: false, error: Some(error), project: None, target: None, output_dir: None, artifacts: Vec::new(), entry_symbol: None }
    }
}
