//! `CLR` 宿主相关产物。
//!
//! 负责生成 `dotnet` 宿主运行所需的辅助文件，
//! 避免命令层手写 `JSON` 文本。

use std::path::Path;

use crate::json_wire::{self, JsonValueNode};
use crate::{EmitterError, Result};

/// `dotnet` 运行时配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotNetRuntimeConfig {
    /// 运行时选项。
    pub runtime_options: DotNetRuntimeOptions,
}

/// `dotnet` 运行时选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotNetRuntimeOptions {
    /// 目标框架标识。
    pub tfm: String,
    /// 目标宿主框架。
    pub framework: DotNetFramework,
}

/// `dotnet` 宿主框架信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotNetFramework {
    /// 框架名称。
    pub name: String,
    /// 框架版本。
    pub version: String,
}

impl Default for DotNetRuntimeConfig {
    fn default() -> Self {
        Self {
            runtime_options: DotNetRuntimeOptions {
                // net8.0 matches common installed runtimes.
                tfm: "net8.0".to_string(),
                framework: DotNetFramework { name: "Microsoft.NETCore.App".to_string(), version: "8.0.0".to_string() },
            },
        }
    }
}

fn runtime_config_json(config: &DotNetRuntimeConfig) -> JsonValueNode {
    json_wire::object(vec![(
        "runtimeOptions",
        json_wire::object(vec![
            ("tfm", json_wire::string(&config.runtime_options.tfm)),
            (
                "framework",
                json_wire::object(vec![
                    ("name", json_wire::string(&config.runtime_options.framework.name)),
                    ("version", json_wire::string(&config.runtime_options.framework.version)),
                ]),
            ),
        ]),
    )])
}

/// 将 `dotnet` 运行时配置写入输出目录。
pub fn write_dotnet_runtime_config(output_dir: &Path, artifact_name: &str) -> Result<()> {
    let runtime_config_path = output_dir.join(format!("{}.runtimeconfig.json", artifact_name));
    let runtime_config = runtime_config_json(&DotNetRuntimeConfig::default());

    std::fs::write(
        &runtime_config_path,
        format!("{}\n", json_wire::encode_pretty(&runtime_config)),
    )
    .map_err(|e| format!("写入运行时配置失败：{}: {e}", runtime_config_path.display()))
}

/// Framework assemblies resolved by the host without a local app-directory DLL.
fn is_framework_assembly(name: &str) -> bool {
    matches!(
        name,
        "mscorlib"
            | "netstandard"
            | "System.Runtime"
            | "System.Private.CoreLib"
            | "System.Runtime.Extensions"
            | "System.Runtime.InteropServices"
            | "System.Console"
    )
}

fn library_entry() -> JsonValueNode {
    json_wire::object(vec![
        ("type", json_wire::string("project")),
        ("serviceable", json_wire::boolean(false)),
        ("sha512", json_wire::string("")),
    ])
}

fn runtime_asset_entry(dll_name: &str) -> JsonValueNode {
    json_wire::object(vec![(
        "runtime",
        json_wire::object(vec![(
            dll_name,
            json_wire::object(vec![
                ("assemblyVersion", json_wire::string("4.0.0.0")),
                ("fileVersion", json_wire::string("4.0.0.0")),
            ]),
        )]),
    )])
}

/// Write a minimal `.deps.json` so `dotnet` can resolve local AssemblyRefs
/// next to the generated executable.
///
/// Seed PE AssemblyRefs use major version `4.0.0.0`; local project DLLs should match.
pub fn write_dotnet_deps_json(output_dir: &Path, artifact_name: &str, assembly_externs: &[String]) -> Result<()> {
    let local_deps: Vec<&str> = assembly_externs.iter().map(String::as_str).filter(|name| !is_framework_assembly(name)).collect();
    if local_deps.is_empty() {
        return Ok(());
    }

    let runtime_target = ".NETCoreApp,Version=v8.0";
    let app_id = format!("{artifact_name}/1.0.0");

    let mut app_target = vec![
        (
            "runtime",
            json_wire::object(vec![(format!("{artifact_name}.exe"), json_wire::object(Vec::<(&str, JsonValueNode)>::new()))]),
        ),
    ];
    let mut app_dependencies = Vec::new();
    let mut targets_runtime = Vec::new();
    let mut libraries = Vec::new();

    for dep in &local_deps {
        let dep_id = format!("{dep}/4.0.0");
        app_dependencies.push((dep_id.clone(), json_wire::string("4.0.0")));
        targets_runtime.push((dep_id.clone(), runtime_asset_entry(&format!("{dep}.dll"))));
        libraries.push((dep_id, library_entry()));
    }
    app_target.push(("dependencies", json_wire::object(app_dependencies)));
    targets_runtime.push((app_id.clone(), json_wire::object(app_target)));
    libraries.push((app_id, library_entry()));

    let root = json_wire::object(vec![
        (
            "runtimeTarget",
            json_wire::object(vec![
                ("name", json_wire::string(runtime_target)),
                ("signature", json_wire::string("")),
            ]),
        ),
        ("compilationOptions", json_wire::object(Vec::<(&str, JsonValueNode)>::new())),
        (
            "targets",
            json_wire::object(vec![(runtime_target, json_wire::object(targets_runtime))]),
        ),
        ("libraries", json_wire::object(libraries)),
    ]);

    let deps_path = output_dir.join(format!("{artifact_name}.deps.json"));
    let text = json_wire::encode_pretty(&root);
    std::fs::write(&deps_path, format!("{text}\n"))
        .map_err(|e| format!("写入依赖配置失败：{}: {e}", deps_path.display()))
}
