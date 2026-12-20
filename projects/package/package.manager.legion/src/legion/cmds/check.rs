use crate::legion::{
    cmds::{
        build::compile_arch,
        error::{LegionError, LegionResult},
        project_input::resolve_project_path,
    },
    workspace::{
        planner::{BuildPlan, BuildRequest, WorkspaceResolver, compiler_gated_out_host_providers, compiler_host_provider_bindings},
        source_snapshot::compile_source_snapshot,
    },
};
use compiler_target::{ArtifactContract, ArtifactPurpose};
use compiler_types::compiler_input::CompilerSourceInput;
use language_valkyrie::compiler::emitter::pipeline::{CompilerBuildContext, check_source_groups};
use language_valkyrie::compiler::hir::lowering::ValkyrieCompiler;
use std::process::ExitCode;

/// `legion check` arguments.
#[derive(Debug, Clone)]
pub struct CheckArgs {
    /// Project directory.
    pub project_dir: std::path::PathBuf,
    /// 已冻结的解析目标（与 build 同一事实源：平台身份 + 产物/宿主合同）。
    pub resolved: crate::legion::ResolvedTarget,
    /// Verbose progress.
    pub verbose: bool,
}

/// Run `legion check`：与 build 共用规划、源码快照与前端/MIR 验证，但不写出产物。
pub fn run(args: &CheckArgs) -> LegionResult<ExitCode> {
    let args = args.clone();
    crate::legion::cmds::run_with_driver_stack(move || run_inner(&args))
}

fn run_inner(args: &CheckArgs) -> LegionResult<ExitCode> {
    let project_input = resolve_project_path(&args.project_dir)?;
    let workspace = WorkspaceResolver::discover_for_project(&project_input)?;
    if workspace.is_workspace_only_root(&project_input) {
        return check_workspace_members(args, &workspace);
    }
    let request =
        BuildRequest { project_dir: project_input, resolved: args.resolved.clone(), output_dir: None, ..Default::default() };
    let plan = workspace.build_plan(&request)?;
    check_plan(&plan, args.verbose)?;
    Ok(ExitCode::SUCCESS)
}

fn check_workspace_members(args: &CheckArgs, workspace: &WorkspaceResolver) -> LegionResult<ExitCode> {
    let mut failures = Vec::new();
    let mut checked = 0usize;
    for project_dir in workspace.legions_member_dirs() {
        let request = BuildRequest {
            project_dir: project_dir.clone(),
            resolved: args.resolved.clone(),
            output_dir: None,
            ..Default::default()
        };
        match workspace.build_plan(&request) {
            Ok(plan) => {
                checked += 1;
                if let Err(error) = check_plan(&plan, args.verbose) {
                    failures.push(format!("{}: {error}", project_dir.display()));
                }
            }
            Err(crate::legion::workspace::planner::PlannerError::MissingBuildTarget { .. }) => {}
            Err(error) => failures.push(format!("{}: {error}", project_dir.display())),
        }
    }
    if checked == 0 && failures.is_empty() {
        return Err(LegionError::msg("workspace 没有可检查成员"));
    }
    if failures.is_empty() {
        Ok(ExitCode::SUCCESS)
    }
    else {
        for failure in &failures {
            eprintln!("workspace check failure: {failure}");
        }
        Ok(ExitCode::FAILURE)
    }
}

fn check_plan(plan: &BuildPlan, verbose: bool) -> LegionResult<()> {
    if plan.project.source_files.is_empty() {
        return Err(LegionError::msg("没有找到任何源码文件"));
    }
    if verbose {
        println!("workspace: {}", crate::legion::cmds::path_for_cli_log(&plan.workspace_root));
        println!("project: {}", plan.project.name);
        println!("target: {}", plan.project.build_target.target);
        println!("sources: {}", plan.project.source_files.len());
    }
    let host_extension = matches!(plan.project.resolved.contract, ArtifactContract::NodeApi | ArtifactContract::Cpython(_));
    let artifact_purpose = if plan.project.is_test {
        if host_extension {
            return Err(LegionError::msg("宿主扩展产物不能作为测试构建：测试运行器没有宿主装载链"));
        }
        ArtifactPurpose::TestBundle
    }
    else if host_extension {
        match plan.project.artifact_kind {
            crate::legion::workspace::manifest::ProjectArtifactKind::Library => ArtifactPurpose::HostExtension,
            crate::legion::workspace::manifest::ProjectArtifactKind::Binary => {
                return Err(LegionError::msg("宿主扩展不接受程序入口：把产物声明为 library 并以导出面提供宿主 API"));
            }
        }
    }
    else {
        match plan.project.artifact_kind {
            crate::legion::workspace::manifest::ProjectArtifactKind::Library => ArtifactPurpose::Library,
            crate::legion::workspace::manifest::ProjectArtifactKind::Binary => ArtifactPurpose::Application,
        }
    };
    let wasm_package_kind =
        if matches!(artifact_purpose, ArtifactPurpose::TestBundle | ArtifactPurpose::Library) {
            compiler_emitter::backend::wasi::WasmPackageKind::Library
        }
        else {
            compiler_emitter::backend::wasi::WasmPackageKind::Binary
        };
    let source_groups = compile_source_snapshot(&plan.project.semantic_source_groups)?;
    let host_bindings =
        compiler_host_provider_bindings(&plan.project.selected_host_providers).map_err(|error| LegionError::msg(error.to_string()))?;
    let gated_out_host_providers = compiler_gated_out_host_providers(&plan.project.gated_out_host_providers);
    let context = CompilerBuildContext::new(compile_arch(plan), plan.project.resolved.clone(), wasm_package_kind)
        .with_artifact_purpose(artifact_purpose)
        .with_test_entries(plan.project.test_entries.clone())
        .with_selected_host_providers(host_bindings)
        .with_gated_out_host_providers(gated_out_host_providers);
    let input = CompilerSourceInput::application(source_groups);
    match check_source_groups(&ValkyrieCompiler::default(), &input, &context) {
        Ok(()) => {
            let _ = language_valkyrie::compiler::diagnostics::pending::take_pending_diagnostics();
            println!("check: ok");
            Ok(())
        }
        Err(error) => Err(super::build::compile_error_with_diagnostics(error, plan)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn check_validates_without_writing_artifacts() {
        let root = std::env::temp_dir().join(format!("legion-check-smoke-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("source")).unwrap();
        fs::write(root.join("legions.von"), "{ name: \"check-smoke\", members: [] }\n").unwrap();
        fs::write(root.join("legion.von"), "{ name: \"check-smoke\", artifact: \"library\", build: [{ target: \"wasm\" }] }\n").unwrap();
        fs::write(root.join("source").join("primitive.v"), "namespace std.primitive;\n[primitive(\"std::primitive::i64\")] structure i64 { }\n").unwrap();
        fs::write(
            root.join("source").join("lib.v"),
            "namespace app;\n[export]\nmicro echo_value(value: i64) -> i64 { return value }\n",
        )
        .unwrap();
        let resolved = crate::legion::resolve_platform_target("wasm").unwrap();
        let args = CheckArgs { project_dir: root.clone(), resolved, verbose: false };
        assert_eq!(run(&args).unwrap(), ExitCode::SUCCESS);
        assert!(!root.join("dist").exists(), "check must not write build artifacts");
        let _ = fs::remove_dir_all(&root);
    }
}
