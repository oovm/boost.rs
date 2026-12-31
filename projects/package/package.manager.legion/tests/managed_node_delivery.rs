//! Real source-to-Node delivery through Legion's regular compilation pipeline.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::{fs, path::PathBuf, process::Command};

use compiler_emitter::emitter_backend_machine::{Win64ManagedExtensionDelivery, Win64ManagedExtensionTools, Win64ManagedRuntimeArchive};
use compiler_types::{DeclarationKey, DeclarationKind};
use data_checksum::sha2::Sha256;
use language_valkyrie::compiler::emitter::pipeline::CompilerNativeGuestBindings;
use package_manager_legion::{
    execution::{check_artifact_fresh, check_artifact_fresh_for_delivery, check_artifact_fresh_for_native_guest, read_manifest},
    legion::{CompileOptions, PlanRequest, compile, plan, resolve_platform_target},
    product::{BuildOptions, Win64NodeDelivery, Win64NodeDeliveryRequest, build_project_with_delivery},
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

    let wrong_target = build(root, &root.join("native"), "native");
    assert!(!wrong_target.success && wrong_target.artifacts.is_empty());
    assert!(wrong_target.diagnostics.iter().any(|d| d.message().contains("requires a Win64 Node-API extension")), "{:?}", wrong_target.diagnostics);

    // These roots are not called by guest code or added to the export surface.
    let source_dir = root.join("source");
    let dependency = "namespace application;\nusing std.primitive;\nprivate micro dependency() -> i64 { return 113_i64 }";
    fs::write(source_dir.join("main.v"), r#"namespace application;
using std.primitive;
[export] micro probe(seed: i64) -> i64 { return seed }
"#).unwrap();
    fs::write(source_dir.join("adapters.v"), r#"namespace application;
using std.primitive;
private micro selected() -> i64 { return dependency() }
private micro alternative() -> i64 { return dependency() }
private micro unsupported(value: ◇u8) -> ◇u8 { return value }
"#).unwrap();
    fs::write(source_dir.join("dependency.v"), dependency).unwrap();
    let key = DeclarationKey {
        dependency_key: "application".into(), source_path: "source/adapters.v".into(), namespace: vec!["application".into()],
        kind: DeclarationKind::Micro, owner: None, name: "selected".into(), member_selector: None,
    };
    let alternative = DeclarationKey { name: "alternative".into(), ..key.clone() };
    let missing = DeclarationKey { name: "missing".into(), ..key.clone() };
    let build_with_root = |output_dir: &std::path::Path, key: &DeclarationKey| {
        let mut planned = plan(PlanRequest { project_dir: root.to_owned(), output_dir: Some(output_dir.to_owned()),
            resolved: resolve_platform_target("node").unwrap() }).unwrap();
        planned.win64_managed_extension = Some(delivery.clone());
        planned.native_guest_bindings.private_callables.push(key.clone());
        compile(&planned, CompileOptions::default()).unwrap()
    };
    let output = root.join("private-root");
    let built = build_with_root(&output, &key);
    assert!(built.success, "{:?}", built.diagnostics);
    let evidence = built.evidence.unwrap();
    let public_output = root.join("public-only");
    let public = build(root, &public_output, "node");
    assert!(public.success, "{:?}", public.diagnostics);
    let public = public.evidence.unwrap();
    assert_ne!(evidence.semantic_closure_hash, public.semantic_closure_hash);
    assert_eq!(read_manifest(&public_output).unwrap().library_exports, read_manifest(&output).unwrap().library_exports);
    let artifact = built.artifacts.iter().find(|file| file.ends_with(".node")).unwrap();
    let status = Command::new("node").args(["-e", r#"
        const assert = require('node:assert/strict');
        const addon = require(process.argv[1]);
        assert.deepEqual(Object.keys(addon), ['probe']);
        assert.equal(addon.probe(-17n), -17n);
    "#, artifact]).status().unwrap();
    assert!(status.success());
    assert_eq!(read_manifest(&output).unwrap().library_exports.len(), 1);

    let fresh = |project, key: &DeclarationKey| check_artifact_fresh_for_native_guest(
        &output, "node", project, Some(&delivery), &CompilerNativeGuestBindings { private_callables: vec![key.clone()], ..Default::default() },
    );
    assert_eq!(fresh(None, &key).level, "stale");
    // Requesting the same body under the constructor role must invalidate a
    // previously valid private-root artifact, even though reachability is unchanged.
    let role = CompilerNativeGuestBindings { private_callables: vec![], utf8_input_constructor: Some(key.clone()) };
    let stale = check_artifact_fresh_for_native_guest(&output, "node", Some(root), Some(&delivery), &role);
    assert!(!stale.fresh && stale.reason.unwrap().contains("UTF-8 input binding"));
    let build_with_role = |output_dir: &std::path::Path, selected: &DeclarationKey| {
        let mut planned = plan(PlanRequest { project_dir: root.to_owned(), output_dir: Some(output_dir.to_owned()),
            resolved: resolve_platform_target("node").unwrap() }).unwrap();
        planned.win64_managed_extension = Some(delivery.clone());
        planned.native_guest_bindings.utf8_input_constructor = Some(selected.clone());
        compile(&planned, CompileOptions::default()).unwrap()
    };
    let unused = build_with_role(&root.join("unused-text-role"), &key);
    assert!(!unused.success && unused.artifacts.is_empty());
    assert!(unused.diagnostics.iter().any(|d| d.message().contains("no text inputs")), "{:?}", unused.diagnostics);
    let scalar_source = fs::read(source_dir.join("main.v")).unwrap();
    fs::write(source_dir.join("main.v"), text).unwrap();
    let wrong_constructor = build_with_role(&root.join("scalar-as-text-constructor"), &key);
    assert!(!wrong_constructor.success && wrong_constructor.artifacts.is_empty());
    assert!(wrong_constructor.diagnostics.iter().any(|d| d.message().contains("UTF-8 input constructor result")), "{:?}", wrong_constructor.diagnostics);
    fs::write(source_dir.join("main.v"), scalar_source).unwrap();
    assert!(!check_artifact_fresh_for_delivery(&output, "node", None, Some(&delivery)).fresh);
    if package_manager_legion::execution::compiler_build_identity() != "unknown" {
        let current = fresh(Some(root), &key);
        assert!(current.fresh, "{current:?}");
        for other in [&alternative, &missing] {
            let stale = fresh(Some(root), other);
            assert!(!stale.fresh && stale.reason.unwrap().contains("resolver evidence"));
        }
        let unselected = check_artifact_fresh_for_delivery(&output, "node", Some(root), Some(&delivery));
        assert!(!unselected.fresh && unselected.reason.unwrap().contains("resolver evidence"));
        fs::write(source_dir.join("dependency.v"), dependency.replace("113_i64", "114_i64")).unwrap();
        let stale = fresh(Some(root), &key);
        assert!(!stale.fresh && stale.reason.unwrap().contains("input digests"));
        let changed = build_with_root(&root.join("changed-dependency"), &key);
        assert!(changed.success, "{:?}", changed.diagnostics);
        assert_ne!(changed.evidence.unwrap().semantic_closure_hash, evidence.semantic_closure_hash);
    }
    for (name, selected, reason) in [
        ("missing-root", missing, "absent from the source inventory"),
        ("exported-root", DeclarationKey { source_path: "source/main.v".into(), name: "probe".into(), ..key.clone() }, "cannot be a guest export"),
        ("unsupported-root", DeclarationKey { name: "unsupported".into(), ..key }, "managed Win64 representation is not established"),
    ] {
        let refused = build_with_root(&root.join(name), &selected);
        assert!(!refused.success && refused.artifacts.is_empty());
        assert!(refused.diagnostics.iter().any(|d| d.message().contains(reason)), "{:?}", refused.diagnostics);
    }
}
