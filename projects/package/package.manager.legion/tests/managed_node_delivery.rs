//! Real source-to-Node delivery through Legion's regular compilation pipeline.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::{fs, io::Write, path::PathBuf, process::Command};

use compiler_emitter::emitter_backend_machine::{Win64ManagedExtensionDelivery, Win64ManagedExtensionTools, Win64ManagedRuntimeArchive};
use data_checksum::sha2::Sha256;
use package_manager_legion::{
    execution::{check_artifact_fresh, check_artifact_fresh_for_delivery},
    legion::{CompileOptions, PlanRequest, api::plan_with_delivery, compile, resolve_platform_target},
    product::{BuildOptions, PlanOptions, Win64NodeDelivery, Win64NodeDeliveryRequest, build_project_with_delivery, plan_project_with_delivery},
};

#[test]
#[ignore = "requires a selected GC archive, MSVC linker and librarian, Windows SDK, and Node"]
fn legion_delivers_managed_win64_node_from_source() {
    let path = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let bytes = fs::read(path("NYAR_GC_STATIC_ARCHIVE")).unwrap();
    let digest = Sha256::digest(&bytes).into();
    let archive = Win64ManagedRuntimeArchive::verify(bytes, digest).unwrap();
    let link = path("NYAR_WIN64_LINK");
    let librarian = path("NYAR_WIN64_LIB");
    let kernel32 = path("NYAR_WIN64_KERNEL32");
    let delivery = Win64ManagedExtensionDelivery::new(archive, Win64ManagedExtensionTools {
        linker: &link, librarian: &librarian, kernel32: &kernel32,
    }).unwrap();

    let folder = boost_fs::temp::create_folder().unwrap();
    let root = folder.path();
    fs::create_dir(root.join("source")).unwrap();
    fs::write(root.join("legions.von"), r#"{ name: "isolated", members: [] }"#).unwrap();
    fs::write(root.join("legion.von"), r#"{ name: "application", version: "workspace", artifact: "library", build: [{ target: "x86_64-pc-windows-msvc" }] }"#).unwrap();
    let source = r#"namespace application;
using std.primitive;
class Cell { value: i64 }
structure Pair { cell: Cell, number: i64 }
[runtime("object/v0", "same_object")] micro compares_aliases(a: Cell, b: Cell): bool
micro make(seed: i64) -> Pair { return Pair { cell: Cell { value: seed }, number: 37_i64 } }
[export] micro probe(seed: i64, captured: bool) -> i64 {
    let pair: Pair = make(seed)
    let mut copy: Pair = pair
    copy.number = 18_i64
    let mut alias: Cell = copy.cell
    alias.value = 5_i64
    let original: Cell = pair.cell
    if compares_aliases(alias, original) {} else { return 0 }
    let other: Cell = Cell { value: alias.value }
    if compares_aliases(other, original) { return 1 }
    let read: micro() -> i64 = micro() -> i64 { return original.value }
    if captured { return read() }
    return pair.number
}
"#;
    let build = |project: &std::path::Path, output_dir: &std::path::Path, target: &str| {
        let plan = plan_with_delivery(PlanRequest { project_dir: project.to_owned(), output_dir: Some(output_dir.to_owned()),
            resolved: resolve_platform_target(target).unwrap() }, Some(delivery.clone()));
        compile(&plan.unwrap(), CompileOptions::default()).unwrap()
    };
    fs::write(root.join("source/main.v"), source).unwrap();
    let request = Win64NodeDeliveryRequest {
        runtime_archive: path("NYAR_GC_STATIC_ARCHIVE"),
        runtime_sha256: delivery.runtime_sha256().to_string(),
        linker: link.clone(), librarian: librarian.clone(), kernel32: kernel32.clone(),
    };
    let checked_delivery = Win64NodeDelivery::verify(request.clone()).unwrap();
    let product_output = root.join("product-managed");
    let product = build_project_with_delivery(&BuildOptions {
        project_dir: root.to_owned(), target: Some("node".into()), output_dir: Some(product_output.clone()),
    }, Some(&checked_delivery));
    assert!(product.ok, "{:?}", product.error);
    let artifact = product.artifacts.iter().find(|file| file.ends_with(".node")).unwrap();
    assert!(Command::new("node").args(["-e", "require('node:assert/strict').equal(require(process.argv[1]).probe(17n, true), 5n);", artifact]).status().unwrap().success());
    let current = checked_delivery.check_artifact_fresh(&product_output, "node", Some(root));
    assert_eq!(current.level, "fully-verified", "{current:?}");
    let omitted = check_artifact_fresh(&product_output, "node", Some(root));
    assert!(!omitted.fresh && omitted.reason.unwrap().contains("managed runtime"));
    let other_path = root.join("other-runtime.lib");
    let mut other_bytes = fs::read(&request.runtime_archive).unwrap();
    other_bytes.push(0); // Verify freshness only; never link a modified runtime.
    fs::write(&other_path, &other_bytes).unwrap();
    let other = Win64NodeDeliveryRequest { runtime_archive: other_path, ..request };
    assert!(Win64NodeDelivery::verify(other.clone()).unwrap_err().contains("does not match"));
    let other = Win64NodeDelivery::verify(Win64NodeDeliveryRequest {
        runtime_sha256: Sha256::digest(&other_bytes).iter().map(|byte| format!("{byte:02x}")).collect(), ..other
    }).unwrap();
    let stale = other.check_artifact_fresh(&product_output, "node", Some(root));
    assert!(!stale.fresh && stale.reason.unwrap().contains("managed runtime"));
    let output = root.join("managed");
    let built = build(root, &output, "node");
    assert!(built.success, "{:?}", built.diagnostics);
    let evidence = built.evidence.unwrap_or_else(|| {
        let source = fs::read_to_string(output.join("compile-evidence.txt")).unwrap();
        let error = package_manager_legion::legion::parse_von::<language_valkyrie::compiler::emitter::pipeline::CompilerCompileEvidence>(&source).unwrap_err();
        panic!("invalid serialized compile evidence: {error}: {source}");
    });
    assert_eq!(evidence.win64_managed_runtime_sha256, delivery.runtime_sha256());
    let artifact = built.artifacts.iter().find(|file| file.ends_with(".node")).unwrap();
    let status = Command::new("node").args(["-e", r#"
        const assert = require('node:assert/strict');
        const addon = require(process.argv[1]);
        for (let index = 0n; index < 1024n; ++index) {
            assert.equal(addon.probe(index, true), 5n);
            assert.equal(addon.probe(index, false), 37n);
        }
    "#, artifact]).status().unwrap();
    assert!(status.success());
    assert!(!output.join("guest.obj").exists() && !output.join("nyar-gc-v0.lib").exists());
    let freshness = check_artifact_fresh_for_delivery(&output, "node", Some(root), Some(&delivery));
    if package_manager_legion::execution::compiler_build_identity() == "unknown" {
        assert!(!freshness.fresh && freshness.reason.unwrap().contains("compiler build identity"));
    } else {
        assert!(freshness.fresh, "{freshness:?}");
    }
    let default = check_artifact_fresh(&output, "node", Some(root));
    assert!(!default.fresh && default.reason.unwrap().contains("managed runtime"));
    let mut different_bytes = fs::read(path("NYAR_GC_STATIC_ARCHIVE")).unwrap();
    different_bytes.push(0); // Only used for the negative freshness check, never linked.
    let different_digest = Sha256::digest(&different_bytes).into();
    let different = Win64ManagedExtensionDelivery::new(Win64ManagedRuntimeArchive::verify(different_bytes, different_digest).unwrap(),
        Win64ManagedExtensionTools { linker: &link, librarian: &librarian, kernel32: &kernel32 }).unwrap();
    let stale = check_artifact_fresh_for_delivery(&output, "node", Some(root), Some(&different));
    assert!(!stale.fresh && stale.reason.unwrap().contains("managed runtime"));

    let scalar = r#"namespace application;
using std.primitive;
[c("fixture.lib", "scalar_sum")]
micro scalar_sum(left: i64, right: i64) -> i64
[export] micro probe(seed: i64) -> i64 { return scalar_sum(seed, 31_i64) }
"#;
    fs::write(root.join("source/main.v"), scalar).unwrap();
    let assembly = root.join("source/scalar.s");
    let leaf = r#"# target x86_64-pc-windows-msvc
# library fixture.lib
# prototype int64_t int64_t int64_t
.globl scalar_sum
scalar_sum:
    mov rax, rcx
    add rax, rdx
    ret
"#;
    fs::write(&assembly, leaf).unwrap();
    let static_build = build(root, &root.join("scalar-leaf"), "node");
    assert!(static_build.success, "{:?}", static_build.diagnostics);
    let artifact = static_build.artifacts.iter().find(|file| file.ends_with(".node")).unwrap();
    let status = Command::new("node").args(["-e", r#"
        const assert = require('node:assert/strict');
        const addon = require(process.argv[1]);
        for (const seed of [0n, -46n, 2n ** 63n - 1n])
            assert.equal(addon.probe(seed), BigInt.asIntN(64, seed + 31n));
    "#, artifact]).status().unwrap();
    assert!(status.success());

    fs::write(&assembly, leaf.replace("mov rax, rcx", "mov rax, [rcx]")).unwrap();
    let memory_operand = build(root, &root.join("memory-operand"), "node");
    assert!(!memory_operand.success && memory_operand.artifacts.is_empty());
    assert!(memory_operand.diagnostics.iter().any(|d| d.message().contains("[rcx]")), "{:?}", memory_operand.diagnostics);

    fs::write(&assembly, leaf.replace("prototype int64_t", "prototype uint64_t")).unwrap();
    let wrong_signature = build(root, &root.join("wrong-signature"), "node");
    assert!(!wrong_signature.success && wrong_signature.artifacts.is_empty());
    assert!(wrong_signature.diagnostics.iter().any(|d| d.message().contains("is not a scalar leaf")), "{:?}", wrong_signature.diagnostics);
    fs::remove_file(assembly).unwrap();

    let text = r#"namespace application;
using std.primitive;
[export] micro probe(text: utf8) -> i64 { return 42 }
"#;
    fs::write(root.join("source/main.v"), text).unwrap();
    let unsupported = build(root, &root.join("unsupported"), "node");
    assert!(!unsupported.success && unsupported.artifacts.is_empty());
    assert!(unsupported.diagnostics.iter().any(|d| d.message().contains("verified guest text boundary binding")), "{:?}", unsupported.diagnostics);

    let wrong_target = plan_with_delivery(PlanRequest { project_dir: root.to_owned(), output_dir: Some(root.join("native")),
        resolved: resolve_platform_target("native").unwrap() }, Some(delivery.clone()));
    assert!(wrong_target.unwrap_err().to_string().contains("requires a Win64 Node-API extension"));

    // An ordinary private body is neither an export nor a construction binding.
    // Leave an unsupported private body beside the entry to exercise demand pruning.
    let decoy = source.replace("class Cell", "private micro utf8_from_host_window(value: ◇u8) -> ◇u8 { return value }
class Cell");
    fs::write(root.join("source/main.v"), decoy).unwrap();
    let output = root.join("unselected-private-body");
    let built = build(root, &output, "node");
    assert!(built.success, "{:?}", built.diagnostics);
    assert!(built.evidence.unwrap().native_guest_utf8_input_binding.is_empty());
    let artifact = built.artifacts.iter().find(|file| file.ends_with(".node")).unwrap();
    let status = Command::new("node").args(["-e", r#"
        const assert = require('node:assert/strict');
        const addon = require(process.argv[1]);
        assert.deepEqual(Object.keys(addon), ['probe']);
        assert.equal(addon.probe(17n, true), 5n);
    "#, artifact]).status().unwrap();
    assert!(status.success());

    // Even the same spelling in a text-consuming project cannot grant the role.
    fs::write(root.join("source/main.v"), format!("{text}
private micro utf8_from_host_window(input: utf8) -> utf8 {{ return input }}")).unwrap();
    let refused = build(root, &root.join("decoy-constructor"), "node");
    assert!(!refused.success && refused.artifacts.is_empty());
    assert!(refused.diagnostics.iter().any(|d| d.message().contains("verified guest text boundary binding")), "{:?}", refused.diagnostics);
    let impersonating = format!("{text}\n[win64_node_utf8_input(std::text::Utf8Text)]\nprivate micro named_role(input: utf8) -> utf8 {{ return input }}");
    fs::write(root.join("source/main.v"), impersonating).unwrap();
    let outside_owner = build_project_with_delivery(&BuildOptions {
        project_dir: root.to_owned(), target: Some("node".into()), output_dir: Some(root.join("outside-owner")),
    }, Some(&checked_delivery));
    assert!(!outside_owner.ok && outside_owner.artifacts.is_empty(), "{outside_owner:?}");
    assert!(outside_owner.error.unwrap().contains("verified guest text boundary binding"));
}

#[test]
#[ignore = "requires a selected GC archive, MSVC linker and librarian, Windows SDK, and Node"]
fn native_heap_selection_is_shared_by_source_provider_and_freshness() {
    use package_manager_legion::legion::workspace::planner::{BuildRequest, WorkspaceResolver};

    let path = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let runtime_archive = path("NYAR_GC_STATIC_ARCHIVE");
    let delivery = Win64NodeDelivery::verify(Win64NodeDeliveryRequest {
        runtime_sha256: Sha256::digest(&fs::read(&runtime_archive).unwrap()).iter().map(|byte| format!("{byte:02x}")).collect(),
        runtime_archive,
        linker: path("NYAR_WIN64_LINK"), librarian: path("NYAR_WIN64_LIB"), kernel32: path("NYAR_WIN64_KERNEL32"),
    }).unwrap();
    let folder = boost_fs::temp::create_folder().unwrap();
    let root = folder.path();
    let app = root.join("app");
    let adapter = root.join("adapter");
    fs::write(root.join("legions.von"), r#"{ name: "isolated", members: ["core", "adapter", "app"] }"#).unwrap();
    for (name, dependencies, source) in [
        ("core", "{}", r#"namespace core;
[host_contract] micro value(seed: i64) -> i64
"#),
        ("adapter", r#"{ core: "workspace" }"#, r#"namespace adapter;
[host_provider(core::value)] [gate(native_heap = "unselected")]
private micro ordinary(seed: i64) -> i64 { return 9_i64 }
[host_provider(core::value)] [gate(native_heap = "tracing")]
private micro tracing(seed: i64) -> i64 { return tracing_value(seed) }
"#),
        ("app", r#"{ core: "workspace", adapter: "workspace" }"#, r#"namespace application;
[export] micro probe(seed: i64) -> i64 { return core::value(seed) }
"#),
    ] {
        let project = root.join(name);
        fs::create_dir_all(project.join("source")).unwrap();
        fs::write(project.join("legion.von"), format!(r#"{{ name: "{name}", artifact: "library", dependencies: {dependencies}, build: [{{ target: "x86_64-pc-windows-msvc" }}] }}"#)).unwrap();
        fs::write(project.join("source/main.v"), source).unwrap();
    }
    let tracing_file = adapter.join("source/tracing.v");
    fs::write(&tracing_file, r#"[gate(native_heap = "tracing")]
namespace adapter;
private micro tracing_value(seed: i64) -> i64 { return 42_i64 }
"#).unwrap();

    // Even names shaped like a condition or its value are ordinary features.
    let workspace = WorkspaceResolver::discover_for_project(&app).unwrap();
    let request = BuildRequest {
        project_dir: app.clone(), resolved: resolve_platform_target("node").unwrap(),
        enabled_features: ["tracing", "native_heap:tracing", "host_abi:node-api"].into_iter().map(str::to_owned).collect(),
        ..BuildRequest::default()
    };
    let plain = workspace.build_plan(&request).unwrap();
    assert!(plain.project.source_files.iter().all(|path| !path.ends_with("tracing.v")));
    assert_eq!(plain.project.selected_host_providers.iter().map(|p| p.key.name.as_str()).collect::<Vec<_>>(), ["ordinary"]);
    let native = workspace.build_plan(&BuildRequest { resolved: resolve_platform_target("x86_64-pc-windows-msvc").unwrap(), ..request }).unwrap();
    assert!(native.project.source_files.iter().all(|path| !path.ends_with("tracing.v")));
    assert_eq!(native.project.selected_host_providers.iter().map(|p| p.key.name.as_str()).collect::<Vec<_>>(), ["ordinary"]);

    let options = PlanOptions { project_dir: app.clone(), target: Some("node".into()) };
    let ordinary_plan = plan_project_with_delivery(&options, None);
    let tracing_plan = plan_project_with_delivery(&options, Some(&delivery));
    assert!(ordinary_plan.ok && tracing_plan.ok, "{ordinary_plan:?}; {tracing_plan:?}");
    assert_eq!(tracing_plan.source_count, ordinary_plan.source_count + 1);
    let native = plan_project_with_delivery(&PlanOptions { target: Some("x86_64-pc-windows-msvc".into()), ..options }, Some(&delivery));
    assert!(!native.ok && native.error.unwrap().contains("requires a Win64 Node-API extension"));

    for (directory, selected, expected) in [("ordinary", None, "9"), ("tracing", Some(&delivery), "42")] {
        let output = root.join(directory);
        let built = build_project_with_delivery(&BuildOptions { project_dir: app.clone(), target: Some("node".into()), output_dir: Some(output.clone()) }, selected);
        assert!(built.ok, "{directory}: {:?}", built.error);
        let artifact = built.artifacts.iter().find(|file| file.ends_with(".node")).unwrap();
        let node = Command::new("node").args(["-e", "require('node:assert/strict').equal(BigInt(require(process.argv[1]).probe(0n)), BigInt(process.argv[2]));", artifact, expected]).output().unwrap();
        assert!(node.status.success(), "{}", String::from_utf8_lossy(&node.stderr));
        if selected.is_some() {
            let fresh = delivery.check_artifact_fresh(&output, "node", Some(&app));
            assert_eq!(fresh.level, "fully-verified", "{fresh:?}");
            let wrong = check_artifact_fresh(&output, "node", Some(&app));
            assert!(!wrong.fresh, "{wrong:?}");
        }
    }

    fs::OpenOptions::new().append(true).open(tracing_file).unwrap().write_all(br#"
[host_provider(core::value)]
private micro competing(seed: i64) -> i64 { return 88_i64 }
"#).unwrap();
    let output = root.join("conflicting");
    let conflict = build_project_with_delivery(&BuildOptions { project_dir: app.clone(), target: Some("node".into()), output_dir: Some(output) }, Some(&delivery));
    assert!(!conflict.ok && conflict.artifacts.is_empty(), "{conflict:?}");
    assert!(conflict.error.unwrap().contains("competing"));
    assert!(workspace.build_plan(&BuildRequest {
        project_dir: app.clone(), resolved: resolve_platform_target("node").unwrap(), ..BuildRequest::default()
    }).is_ok());
}
