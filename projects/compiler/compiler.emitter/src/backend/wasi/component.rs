use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{EmitterError, Result};

/// WASI component-model preview / package train used by the shared wasm emit path.
///
/// Core wasm codegen is shared; only WIT package versions and command-world
/// exports differ between Preview2 (`wasip2`) and 0.3 (`wasip3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WasiPreview {
    /// WASI 0.2.x (`wasip2`) package train.
    #[default]
    Preview2,
    /// WASI 0.3.x (`wasip3`) package train.
    Preview3,
}

impl WasiPreview {
    /// Package version stamped onto unversioned `wasi:*` imports / exports.
    pub fn package_version(self) -> &'static str {
        match self {
            Self::Preview2 => WASI_PREVIEW2_VERSION,
            Self::Preview3 => WASI_PREVIEW3_VERSION,
        }
    }

    /// Derive preview from a host-flavor token (`wasi-component-model` / `…-p3`).
    pub fn from_host_flavor(host_flavor: &str) -> Self {
        let lower = host_flavor.to_ascii_lowercase();
        if lower.contains("wasip3") || lower.ends_with("-p3") || lower.contains("component-model-p3") { Self::Preview3 } else { Self::Preview2 }
    }
}

/// Project a resolved export or parameter name onto the component's WIT surface.
#[doc(hidden)]
pub fn project_wasi_library_identifier(raw: &str) -> Result<String> {
    let name = compiler_types::naming::camel_case_to_snake_case(raw).replace('_', "-");
    if !name.split('-').all(|part| {
        part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    }) {
        return Err(format!("`{raw}` cannot be projected to a WIT identifier"));
    }
    Ok(name)
}

/// Freeze WIT scalar types directly representable by a core function signature.
#[doc(hidden)]
pub fn wasi_library_signature(
    params: &[crate::emitter_backend_wasm::WasmTypeFact],
    result: &crate::emitter_backend_wasm::WasmTypeFact,
) -> Result<(Vec<String>, String)> {
    // Above MAX_FLAT_PARAMS the Canonical ABI uses a linear-memory parameter record.
    const MAX_FLAT_PARAMS: usize = 16;
    if params.len() > MAX_FLAT_PARAMS {
        return Err(format!("WASI library export exceeds {MAX_FLAT_PARAMS} flat Canonical ABI parameters; indirect parameters are unsupported"));
    }
    let params = params
        .iter()
        .enumerate()
        .map(|(index, ty)| wasi_library_scalar(ty, false).map(str::to_string).map_err(|reason| format!("parameter {index}: {reason}")))
        .collect::<Result<Vec<_>>>()?;
    let result = wasi_library_scalar(result, true).map_err(|reason| format!("return: {reason}"))?.to_string();
    Ok((params, result))
}

fn wasi_library_scalar(ty: &crate::emitter_backend_wasm::WasmTypeFact, result: bool) -> Result<&'static str> {
    use crate::emitter_backend_wasm::WasmTypeFact::*;
    match ty {
        Unit if result => Ok("void"),
        Boolean => Ok("bool"),
        Integer32 { signed: true } => Ok("s32"),
        Integer32 { signed: false } => Ok("u32"),
        Integer64 { signed: true } => Ok("s64"),
        Integer64 { signed: false } => Ok("u64"),
        Float32 => Ok("f32"),
        Float64 => Ok("f64"),
        _ => Err(format!("WASI library has no Canonical ABI projection for `{ty}`")),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ComponentWorld<'a> {
    Command,
    Library(&'a [super::WasmLibraryExport]),
}

impl ComponentWorld<'_> {
    fn name(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Library(_) => "library",
        }
    }
}

/// Deliver the exact interface used to package the component.
pub(crate) fn write_wit_listing(output: &Path, artifact: &str, text: &str) -> Result<String> {
    let name = format!("{artifact}.component.wit");
    let path = output.join(&name);
    fs::write(&path, text).map_err(|error| format!("写入 WIT 接口描述失败: {}: {error}", path.display()))?;
    Ok(name)
}

fn write_component_wit_package(
    package_dir: &Path,
    wit_text: &str,
    imports: &[(String, String)],
    preview: WasiPreview,
    world: ComponentWorld<'_>,
) -> Result<()> {
    fs::create_dir_all(package_dir.join("deps")).map_err(|e| format!("创建 WIT package 目录失败：{}: {e}", package_dir.display()))?;

    let wit_path = package_dir.join("component.wit");
    fs::write(&wit_path, wit_text).map_err(|e| format!("写入 `WIT` 接口描述失败：{}: {e}", wit_path.display()))?;

    for (file_name, dependency_text) in build_world_dependency_documents(imports, preview, world) {
        let dependency_path = package_dir.join("deps").join(file_name);
        fs::write(&dependency_path, dependency_text).map_err(|e| format!("写入 `WIT` 依赖失败：{}: {e}", dependency_path.display()))?;
    }

    Ok(())
}

pub(crate) fn package_core_wasm_as_component(
    core_wasm_path: &Path,
    output_path: &Path,
    wit_text: &str,
    imports: &[(String, String)],
    preview: WasiPreview,
    world: ComponentWorld<'_>,
) -> Result<()> {
    // All tool inputs use absolute paths because wasm-tools has its own working directory.
    let output_parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    let output_parent = fs::canonicalize(output_parent).map_err(|e| format!("无法解析 WASI component 输出目录: {e}"))?;
    let output_path = output_parent.join(output_path.file_name().unwrap_or_default());
    let core_wasm_path = fs::canonicalize(core_wasm_path).map_err(|e| format!("无法解析 WASI core wasm 路径: {e}"))?;
    // The WIT dependency tree and embedded core are packaging inputs. Only the
    // finished component and the separate WIT listing belong to delivery.
    let scratch = ComponentScratch::create(&output_parent)?;
    let wit_package_path = scratch.0.join("wit");
    write_component_wit_package(&wit_package_path, wit_text, imports, preview, world)?;
    let embedded_path = scratch.0.join("embedded.core.wasm");

    run_wasm_tools(
        [
            "component",
            "embed",
            wit_package_path.to_string_lossy().as_ref(),
            core_wasm_path.to_string_lossy().as_ref(),
            "--world",
            world.name(),
            "-o",
            embedded_path.to_string_lossy().as_ref(),
        ],
        Some(output_parent.as_path()),
        "将 WIT 元数据嵌入 core wasm 失败",
    )?;

    run_wasm_tools(
        ["component", "new", embedded_path.to_string_lossy().as_ref(), "-o", output_path.to_string_lossy().as_ref()],
        Some(output_parent.as_path()),
        "将嵌入元数据的 core wasm 封装为 component 失败",
    )?;

    scratch.remove()
}

struct ComponentScratch(std::path::PathBuf);

impl ComponentScratch {
    fn create(parent: &Path) -> Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = parent.join(format!(".wasi-component-{}-{seq}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("创建 component 暂存目录失败: {}: {error}", dir.display())),
            }
        }
    }

    fn remove(mut self) -> Result<()> {
        fs::remove_dir_all(&self.0).map_err(|error| format!("清理 component 暂存目录失败: {}: {error}", self.0.display()))?;
        self.0.clear();
        Ok(())
    }
}

impl Drop for ComponentScratch {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn run_wasm_tools<const N: usize>(args: [&str; N], cwd: Option<&Path>, failure_message: &str) -> Result<()> {
    let mut command = Command::new("wasm-tools");
    command.args(args);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let output = command.output().map_err(|e| format!("调用 `wasm-tools` 失败: {e}"))?;
    if output.status.success() {
        return Ok(());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!("{failure_message}\ncommand: wasm-tools {}\nstdout:\n{}\nstderr:\n{}", args.join(" "), stdout, stderr,))
}

#[doc(hidden)]
pub fn build_component_wit_document(artifact_name: &str, imports: &[(String, String)]) -> String {
    build_component_wit_document_for(artifact_name, imports, WasiPreview::Preview2)
}

#[doc(hidden)]
pub fn build_component_wit_document_for(artifact_name: &str, imports: &[(String, String)], preview: WasiPreview) -> String {
    build_world_wit(artifact_name, imports, preview, ComponentWorld::Command)
}

pub(crate) fn build_world_wit(artifact_name: &str, imports: &[(String, String)], preview: WasiPreview, world: ComponentWorld<'_>) -> String {
    let version = preview.package_version();
    let package_name = format!("nyar:{}@0.1.0", sanitize_wit_package_segment(artifact_name));
    let local_interfaces = collect_local_interfaces(imports);
    let external_modules = collect_external_import_modules_for(imports, preview);
    let mut wit = String::new();
    wit.push_str(&format!("package {};\n\n", package_name));

    for (interface_name, fields) in &local_interfaces {
        wit.push_str(&format!("interface {} {{\n", interface_name));
        for field in fields {
            wit.push_str(&wit_func_stub_line("", interface_name.as_str(), field.as_str()));
        }
        wit.push_str("}\n\n");
    }

    wit.push_str(&format!("world {} {{\n", world.name()));
    for (interface_name, _) in &local_interfaces {
        wit.push_str(&format!("  import {};\n", interface_name));
    }
    for module in &external_modules {
        wit.push_str(&format!("  import {};\n", module));
    }
    match world {
        ComponentWorld::Command => wit.push_str(&format!("  export wasi:cli/run@{version};\n")),
        ComponentWorld::Library(exports) => {
            for export in exports {
                let params = export.parameter_names.iter().zip(&export.parameters)
                    .map(|(name, ty)| format!("%{name}: {ty}")).collect::<Vec<_>>().join(", ");
                let result = if export.returns == "void" { String::new() } else { format!(" -> {}", export.returns) };
                wit.push_str(&format!("  export %{}: func({params}){result};\n", export.public_name));
            }
        }
    }
    wit.push_str("}\n");
    wit
}

/// WASI Preview2 package version used for command-world linking with wasmtime.
pub(crate) const WASI_PREVIEW2_VERSION: &str = "0.2.12";

/// WASI 0.3 (`wasip3`) package version used for command-world linking with wasmtime `-S p3`.
pub(crate) const WASI_PREVIEW3_VERSION: &str = "0.3.0";

/// Core export name for `wasi:cli/run#run` (wit-bindgen / wasmtime convention).
pub(crate) fn wasi_cli_run_export_name() -> String {
    wasi_cli_run_export_name_for(WasiPreview::Preview2)
}

pub(crate) fn wasi_cli_run_export_name_for(preview: WasiPreview) -> String {
    format!("wasi:cli/run@{}#run", preview.package_version())
}

/// Attach the default Preview2 package version to unversioned `wasi:*` import modules.
pub(crate) fn wasi_versioned_import_module(module: &str) -> String {
    wasi_versioned_import_module_for(module, WasiPreview::Preview2)
}

/// Attach a preview-specific package version to unversioned `wasi:*` import modules.
#[doc(hidden)]
pub fn wasi_versioned_import_module_for(module: &str, preview: WasiPreview) -> String {
    if module.contains('@') || !module.starts_with("wasi:") {
        return module.to_string();
    }
    format!("{module}@{}", preview.package_version())
}

/// Adapt a source-level WASI import `(module, field)` to the selected package train.
///
/// **p3-first:** Preview3 targets emit / link against WASI 0.3 WIT (`wasmtime -S p3`).
/// Legacy Preview1/Preview2 names are remapped to their 0.3 counterparts — they are not
/// kept as a long-term guest ABI.
///
/// Preview3 remaps:
/// - clocks: `resolution` → `get-resolution`; `wall-clock` → `system-clock`
/// - console: `wasi:io/streams#blocking-write-and-flush` → `wasi:cli/stdout#write-via-stream`
///   (p3 has no `wasi:io`; stdout is stream/future based)
///
/// Returns `None` only when an import has no honest p3 equivalent yet (should be rare).
#[doc(hidden)]
pub fn wasi_adapt_import_for_preview(module: &str, field: &str, preview: WasiPreview) -> Option<(String, String)> {
    match preview {
        WasiPreview::Preview2 => Some((module.to_string(), field.to_string())),
        WasiPreview::Preview3 => {
            let bare = module.split('@').next().unwrap_or(module);
            // p2 wasi:io → p3 wasi:cli stdout/stderr stream writes
            if bare == "wasi:io/streams" && field == "blocking-write-and-flush" {
                return Some(("wasi:cli/stdout".to_string(), "write-via-stream".to_string()));
            }
            if bare.starts_with("wasi:io/") {
                // Remaining wasi:io/* has no p3 twin; omit rather than emit a dead p2 import.
                return None;
            }
            let adapted_module = if bare == "wasi:clocks/wall-clock" || bare.starts_with("wasi:clocks/wall-clock@") {
                bare.replacen("wall-clock", "system-clock", 1)
            }
            else {
                bare.to_string()
            };
            let adapted_field =
                if field == "resolution" && (adapted_module.contains("monotonic-clock") || adapted_module.contains("system-clock")) {
                    "get-resolution"
                }
                else {
                    field
                };
            Some((adapted_module, adapted_field.to_string()))
        }
    }
}

/// Bare module names (`env`, …) become same-package WIT interfaces.
fn collect_local_interfaces(imports: &[(String, String)]) -> BTreeMap<String, Vec<String>> {
    let mut local: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (module, field) in imports {
        if split_wit_import_module(module).is_some() {
            continue;
        }
        let interface_name = sanitize_wit_identifier(module);
        let fields = local.entry(interface_name).or_default();
        let field_name = sanitize_wit_identifier(field);
        if !fields.contains(&field_name) {
            fields.push(field_name);
        }
    }
    local
}

/// `package/interface` style modules (`wasi:io/streams`, …) are world-imported as-is
/// (with preview-specific versions attached for unversioned `wasi:*` modules).
fn collect_external_import_modules(imports: &[(String, String)]) -> Vec<String> {
    collect_external_import_modules_for(imports, WasiPreview::Preview2)
}

fn collect_external_import_modules_for(imports: &[(String, String)], preview: WasiPreview) -> Vec<String> {
    let mut modules = Vec::new();
    for (module, _) in imports {
        if split_wit_import_module(module).is_none() {
            continue;
        }
        let versioned = wasi_versioned_import_module_for(module, preview);
        if !modules.contains(&versioned) {
            modules.push(versioned);
        }
    }
    modules
}

#[doc(hidden)]
pub fn build_dependency_documents(imports: &[(String, String)]) -> Vec<(String, String)> {
    build_dependency_documents_for(imports, WasiPreview::Preview2)
}

#[doc(hidden)]
pub fn build_dependency_documents_for(imports: &[(String, String)], preview: WasiPreview) -> Vec<(String, String)> {
    build_world_dependency_documents(imports, preview, ComponentWorld::Command)
}

fn build_world_dependency_documents(imports: &[(String, String)], preview: WasiPreview, world: ComponentWorld<'_>) -> Vec<(String, String)> {
    let mut dependency_map: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for (module, field) in imports {
        let versioned = wasi_versioned_import_module_for(module, preview);
        let Some((package_name, interface_name)) = split_wit_import_module(&versioned)
        else {
            continue;
        };
        let package_interfaces = dependency_map.entry(package_name).or_default();
        let fields = package_interfaces.entry(interface_name).or_default();
        let field_name = sanitize_wit_identifier(field);
        if !fields.contains(&field_name) {
            fields.push(field_name);
        }
    }

    // Command world always exports wasi:cli/run; ensure the package document defines it.
    let cli_package = format!("wasi:cli@{}", preview.package_version());
    if matches!(world, ComponentWorld::Command) {
        dependency_map.entry(cli_package.clone()).or_default().entry("run".to_string()).or_default();
    }

    // WASI 0.3 cli stdout/stderr/stdin use `error-code` from `wasi:cli/types`.
    if preview == WasiPreview::Preview3 {
        if let Some(cli) = dependency_map.get_mut(&cli_package) {
            let needs_types = ["stdout", "stderr", "stdin"].iter().any(|name| cli.contains_key(*name));
            if needs_types {
                cli.entry("types".to_string()).or_default();
            }
        }
    }

    dependency_map
        .into_iter()
        .map(|(package_name, interfaces)| {
            let file_stem = package_name.replace('@', "-").replace(':', "-");
            let file_name = format!("{file_stem}.wit");
            let mut wit = String::new();
            wit.push_str(&format!("package {};\n\n", package_name));
            let is_cli_p3 = package_name == format!("wasi:cli@{}", WASI_PREVIEW3_VERSION);
            for (interface_name, fields) in interfaces {
                wit.push_str(&format!("interface {} {{\n", interface_name));
                // wall/system-clock WIT datetime record (flat core lowering is (i64,i32)).
                if matches!(interface_name.as_str(), "wall-clock" | "system-clock") {
                    wit.push_str("  record datetime {\n");
                    wit.push_str("    seconds: u64,\n");
                    wit.push_str("    nanoseconds: u32,\n");
                    wit.push_str("  }\n");
                }
                // Official wasi:cli@0.3 types (wasmtime HostWithStore error-code).
                if is_cli_p3 && interface_name == "types" {
                    wit.push_str("  enum error-code {\n");
                    wit.push_str("    io,\n");
                    wit.push_str("    illegal-byte-sequence,\n");
                    wit.push_str("    pipe,\n");
                    wit.push_str("  }\n");
                    wit.push_str("}\n\n");
                    continue;
                }
                if is_cli_p3 && matches!(interface_name.as_str(), "stdout" | "stderr" | "stdin") {
                    wit.push_str("  use types.{error-code};\n");
                }
                if interface_name == "run" && fields.is_empty() {
                    // p3 command world: async run; p2 remains sync result.
                    if is_cli_p3 {
                        wit.push_str("  run: async func() -> result;\n");
                    }
                    else {
                        wit.push_str("  run: func() -> result;\n");
                    }
                }
                else {
                    for field in fields {
                        wit.push_str(&wit_func_stub_line(&package_name, interface_name.as_str(), field.as_str()));
                    }
                }
                wit.push_str("}\n\n");
            }
            (file_name, wit)
        })
        .collect()
}

fn wit_func_stub_line(package_name: &str, interface_name: &str, field: &str) -> String {
    // Honest WASI Preview2 / Preview3 signatures for interfaces we know how to lower;
    // remaining stubs stay `(s32)->s32` until Canonical ABI is complete.
    if package_name.starts_with("wasi:cli@") && interface_name == "environment" && field == "get-arguments" {
        return format!("  {field}: func() -> list<string>;\n");
    }
    let is_cli_p3 = package_name == format!("wasi:cli@{}", WASI_PREVIEW3_VERSION);
    // Preview2 stdout/stderr are already lowered from the component-model
    // stream/future signature. Keep that shape in WIT so wasm-tools can
    // resolve the generated `[stream-*]write-via-stream` imports.
    if package_name == format!("wasi:cli@{}", WASI_PREVIEW2_VERSION)
        && matches!(interface_name, "stdout" | "stderr")
        && field == "write-via-stream"
    {
        return format!("  {field}: func(data: stream<u8>) -> future<result>;\n");
    }
    // Official WASI 0.3 / wasmtime p3 HostWithStore:
    //   write-via-stream: func(data: stream<u8>) -> future<result<_, error-code>>;
    // NOT `async func(...) -> result` (that mismatches the host linker).
    if is_cli_p3 && matches!(interface_name, "stdout" | "stderr") && field == "write-via-stream" {
        return format!("  {field}: func(data: stream<u8>) -> future<result<_, error-code>>;\n");
    }
    // Official WASI 0.3 stdin:
    //   read-via-stream: func() -> tuple<stream<u8>, future<result<_, error-code>>>;
    if is_cli_p3 && interface_name == "stdin" && field == "read-via-stream" {
        return format!("  {field}: func() -> tuple<stream<u8>, future<result<_, error-code>>>;\n");
    }
    // wall/system-clock: honest datetime (core flat (i64,i32)); memory-record cabi still absent.
    if package_name.starts_with("wasi:clocks@")
        && matches!(interface_name, "wall-clock" | "system-clock")
        && matches!(field, "now" | "resolution" | "get-resolution")
    {
        return format!("  {field}: func() -> datetime;\n");
    }
    // monotonic-clock: instant / duration are u64.
    if package_name.starts_with("wasi:clocks@") && matches!(field, "now" | "resolution" | "get-resolution") {
        return format!("  {field}: func() -> u64;\n");
    }
    format!("  {field}: func(arg0: s32) -> s32;\n")
}

fn split_wit_import_module(module: &str) -> Option<(String, String)> {
    let (module_path, version) = match module.rsplit_once('@') {
        Some((path, ver)) if path.contains('/') => (path, Some(ver)),
        _ => (module, None),
    };
    let (package_name, interface_name) = module_path.rsplit_once('/')?;
    let package = match version {
        Some(ver) => format!("{package_name}@{ver}"),
        None => package_name.to_string(),
    };
    Some((package, sanitize_wit_identifier(interface_name)))
}

fn sanitize_wit_identifier(raw: &str) -> String {
    let mut sanitized = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            sanitized.push(ch.to_ascii_lowercase());
        }
        else {
            sanitized.push('-');
        }
    }

    while sanitized.contains("--") {
        sanitized = sanitized.replace("--", "-");
    }
    let sanitized = sanitized.trim_matches('-').to_string();

    if sanitized.is_empty() {
        return "generated".to_string();
    }

    if sanitized.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        return format!("generated-{}", sanitized);
    }

    sanitized
}

fn sanitize_wit_package_segment(raw: &str) -> String {
    let mut sanitized = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' {
            sanitized.push(ch.to_ascii_lowercase());
        }
        else {
            sanitized.push('-');
        }
    }

    // WIT package ids reject empty kebab segments (`--`); collapse like identifiers.
    while sanitized.contains("--") {
        sanitized = sanitized.replace("--", "-");
    }
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() { "generated".to_string() } else { trimmed.to_string() }
}
