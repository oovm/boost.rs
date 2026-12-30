//! Real source-to-Node delivery through Legion's regular compilation pipeline.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::{fs, path::PathBuf, process::Command};

use compiler_emitter::emitter_backend_machine::{Win64ManagedExtensionDelivery, Win64ManagedExtensionTools, Win64ManagedRuntimeArchive};
use data_checksum::sha2::Sha256;
use package_manager_legion::{
    execution::{check_artifact_fresh, check_artifact_fresh_for_delivery},
    legion::{CompileOptions, PlanRequest, compile, plan, resolve_platform_target},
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
        let mut plan = plan(PlanRequest { project_dir: project.to_owned(), output_dir: Some(output_dir.to_owned()),
            resolved: resolve_platform_target(target).unwrap() }).unwrap();
        plan.win64_managed_extension = Some(delivery.clone());
        compile(&plan, CompileOptions::default()).unwrap()
    };
    fs::write(root.join("source/main.v"), source).unwrap();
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

    let wrong_target = build(root, &root.join("native"), "native");
    assert!(!wrong_target.success && wrong_target.artifacts.is_empty());
    assert!(wrong_target.diagnostics.iter().any(|d| d.message().contains("requires a Win64 Node-API extension")), "{:?}", wrong_target.diagnostics);
}
