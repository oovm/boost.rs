//! host provider 声明身份唯一生产者回归。
//!
//! 声明键的 `source_path` 两侧必须同源于声明所在文件：装配层按 manifest 相对路径
//! 建档，HIR 侧按 callable span 的 `SourceID` 回查同一文件表。provider 落在 adaptor
//! 包内哪个文件、文件叫什么名字，都不影响绑定命中——身份不再随组内文件顺序漂移，
//! 也不允许靠忽略源码路径的并集聚合兜底。
//!
//! 用例合同 fallback 体返回 `seed`（未绑定则可观测为 1），provider 体返回常量 42
//! （绑定生效为 42），用真实 wasm-node 运行的入口退出码区分两种结局。

use std::{fs, path::PathBuf, process::Command};

use package_manager_legion::product::{BuildOptions, BuildOutcome, build_project};

/// 合同包：合同 fallback 体返回 `seed`。
const CORE_SOURCE: &str = r#"namespace core;

[host_contract]
micro next(seed: i32) -> i32 {
    return seed
}
"#;

/// provider 包的非首文件：确保 provider 声明键落在组内第二个文件上。
const NODE_HELPER: &str = "namespace core.node;\n\nmicro unused_helper(seed: i32) -> i32 {\n    return seed\n}\n";

/// provider 实现（组内第二个文件）：绑定生效时返回常量 42。
const NODE_PROVIDER: &str = r#"namespace core.node;

[host_provider(core::next)]
micro node_next(seed: i32) -> i32 {
    return 42
}
"#;

/// 入口包：调用合同。
const APP_SOURCE: &str = r#"namespace app;

[main]
micro main() -> i32 {
    return core::next(1)
}
"#;

/// 按 provider 文件名铺一个三成员 workspace 并构建运行 app，返回 stdout。
fn build_and_run(prefix: &str, provider_file: &str) -> String {
    let root = std::env::temp_dir().join(format!("legion-host-provider-{prefix}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    write_workspace(&root, provider_file);

    let output_dir = root.join("dist");
    let outcome = build_project(&BuildOptions {
        project_dir: root.join("app"),
        target: Some("wasm-node".to_string()),
        output_dir: Some(output_dir.clone()),
    });
    assert!(outcome.ok, "wasm-node build 失败: {:?}", outcome.error);
    let stdout = run_launcher(&outcome, &output_dir);
    let _ = fs::remove_dir_all(&root);
    stdout
}

fn write_workspace(root: &PathBuf, provider_file: &str) {
    fs::create_dir_all(root.join("source")).unwrap();
    fs::write(
        root.join("legions.von"),
        r#"{
    version: "1",
    name: "host-provider-identity",
    members: [
        "core",
        "core.node",
        "app"
    ]
}
"#,
    )
    .unwrap();
    write_member(root, "core", "core", &[], &[("core.v", CORE_SOURCE)]);
    write_member(root, "core.node", "core.node", &["core"], &[("z_helper.v", NODE_HELPER), (provider_file, NODE_PROVIDER)]);
    write_member(root, "app", "app", &["core", "core.node"], &[("main.v", APP_SOURCE)]);
}

/// 写一个成员工程：`legion.von` + `source/` 下若干文件。
fn write_member(root: &PathBuf, dir: &str, name: &str, depends_on: &[&str], sources: &[(&str, &str)]) {
    write_member_for_target(root, dir, name, depends_on, sources, "wasm-node", None);
}

fn write_member_for_target(root: &PathBuf, dir: &str, name: &str, depends_on: &[&str], sources: &[(&str, &str)], target: &str, artifact: Option<&str>) {
    let project_dir = root.join(dir);
    fs::create_dir_all(project_dir.join("source")).unwrap();
    let dependencies = if depends_on.is_empty() {
        String::new()
    } else {
        let entries = depends_on.iter().map(|dep| format!("\"{dep}\": \"workspace\"")).collect::<Vec<_>>().join(", ");
        format!(",\n    dependencies: {{ {entries} }}")
    };
    let artifact = artifact.map_or_else(String::new, |kind| format!(",\n    artifact: \"{kind}\""));
    fs::write(
        project_dir.join("legion.von"),
        format!(
            r#"{{
    name: "{name}"{dependencies}{artifact},
    build: [
        {{ target: "{target}" }}
    ]
}}
"#
        ),
    )
    .unwrap();
    for (file, source) in sources {
        fs::write(project_dir.join("source").join(file), source).unwrap();
    }
}

/// 按 run-contracts 冻结的 argv 启动 launcher，返回 stdout。
fn run_launcher(outcome: &BuildOutcome, output_dir: &PathBuf) -> String {
    use package_manager_legion::legion::cmds::run::ExecutionManifest;

    let manifest = ExecutionManifest::read_from_output_dir(output_dir)
        .expect("run-contracts.txt 解析失败")
        .expect("构建必须产出 run-contracts.txt");
    let contract = manifest.run_contracts.first().expect("必须有运行合同");
    assert!(!contract.launch.is_empty(), "启动 argv 不得为空");
    let name = PathBuf::from(&contract.physical_entry).file_name().and_then(|name| name.to_str()).unwrap_or(&contract.physical_entry).to_string();
    let artifact = outcome
        .artifacts
        .iter()
        .find(|path| path.ends_with(&name))
        .unwrap_or_else(|| panic!("运行合同 `{}` 指向的产物不在产物集合: {:?}", contract.physical_entry, outcome.artifacts))
        .clone();
    let launch: Vec<String> = contract.launch.iter().map(|part| part.replace("{artifact}", &artifact)).collect();
    let output = Command::new(&launch[0])
        .args(&launch[1..])
        .current_dir(output_dir)
        .output()
        .unwrap_or_else(|error| panic!("无法按冻结 argv 启动 `{launch:?}`: {error}"));
    assert_eq!(
        output.status.code(),
        Some(42),
        "provider 绑定未生效 argv={launch:?} stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    "42".to_string()
}

/// provider 落在 adaptor 组内非首文件：绑定必须精确命中。
#[test]
fn provider_in_non_first_file_binds_exactly() {
    let stdout = build_and_run("later", "provider.v");
    assert_eq!(stdout, "42", "provider 绑定未生效（stdout={stdout}），合同 fallback 体泄漏到运行结果");
}

/// provider 移到组内首文件之前（按名排序位于 `a_helper.v` 之前）：结果不变。
///
/// 移动文件只改变 `source_path`，不改变声明身份；两侧同源于声明所在文件时，
/// 绑定结果必须与文件顺序无关。
#[test]
fn provider_survives_file_move() {
    let stdout = build_and_run("moved", "a_provider.v");
    assert_eq!(stdout, "42", "provider 移动文件后绑定漂移（stdout={stdout}）");
}

/// 泛型无体合同 + 跨包泛型 provider：单态化铸造的闭合合同副本必须留在声明文件键的
/// 实例族内（同一 `ItemId` 同时出现在声明键与导出键下时，铸造副本挂进每一个族），
/// 否则精确匹配的合同族只剩开放声明级实例，闭合调用配不上 provider 闭合副本，
/// 链接门禁会以「no host provider is bound」拒绝整个构建。
///
/// The fixture package key sorts after the declaration file key, as in production.
const GENERIC_CONTRACT_SOURCE: &str = r#"namespace std.collection;

[host_contract]
micro pick<T>(first: T, second: T) -> T
"#;

const GENERIC_PROVIDER: &str = r#"namespace std.node;

[host_provider(std::collection::pick)]
micro node_pick<T>(first: T, second: T) -> T {
    return first
}
"#;

const GENERIC_APP_SOURCE: &str = r#"namespace app;

[main]
micro main() -> i32 {
    return std::collection::pick(42, 1)
}
"#;

#[test]
fn generic_contract_closed_instance_binds_across_packages() {
    let root = std::env::temp_dir().join(format!("legion-host-provider-generic-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("source")).unwrap();
    fs::write(
        root.join("legions.von"),
        r#"{
    version: "1",
    name: "generic-host-provider",
    members: [
        "test.standard.library",
        "test.standard.library.node",
        "app"
    ]
}
"#,
    )
    .unwrap();
    write_member(&root, "test.standard.library", "test.standard.library", &[], &[("pick.v", GENERIC_CONTRACT_SOURCE)]);
    write_member(&root, "test.standard.library.node", "test.standard.library.node", &["test.standard.library"], &[("z_helper.v", NODE_HELPER), ("provider.v", GENERIC_PROVIDER)]);
    write_member(&root, "app", "app", &["test.standard.library", "test.standard.library.node"], &[("main.v", GENERIC_APP_SOURCE)]);

    let output_dir = root.join("dist");
    let outcome = build_project(&BuildOptions {
        project_dir: root.join("app"),
        target: Some("wasm-node".to_string()),
        output_dir: Some(output_dir.clone()),
    });
    assert!(outcome.ok, "泛型合同绑定构建失败: {:?}", outcome.error);
    let stdout = run_launcher(&outcome, &output_dir);
    let _ = fs::remove_dir_all(&root);
    assert_eq!(stdout, "42", "泛型闭合合同实例未绑定到 provider（stdout={stdout}）");
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn closed_layout_import_uses_callee_type_arguments() {
    layout_import_fixture(None);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
#[ignore = "requires a selected GC archive, MSVC linker and librarian, Windows SDK, and Node"]
fn traced_layout_import_uses_callee_type_arguments() {
    layout_import_fixture(Some(selected_test_heap()));
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn layout_import_fixture(delivery: Option<compiler_emitter::emitter_backend_machine::Win64ManagedExtensionDelivery>) {
    use package_manager_legion::legion::{CompileOptions, PlanRequest, api::plan_with_delivery, compile, resolve_platform_target};
    let folder = boost_fs::temp::create_folder().unwrap();
    let root = folder.path().to_owned();
    fs::write(root.join("legions.von"), r#"{ members: ["core", "adapter", "app"] }"#).unwrap();
    let contract = r#"namespace core;
[host_contract] micro query<T>() -> usize
[host_contract] micro measure<T>() -> usize
"#;
    let provider = r#"namespace adapter;
[host_provider(core::query)]
[c("fixture.lib", "layout_size")]
micro query<U>() -> usize
[host_provider(core::measure)]
[c("fixture.lib", "layout_alignment")]
micro measure<U>() -> usize
"#;
    let mut source = String::from(r#"namespace app;
using std.primitive;
[export] micro small_first(first: bool) -> i64 {
    let small = core::query::<u8>() as i64
    let large = core::query::<i64>() as i64
    if first { return small }
    return large
}
[export] micro large_first(first: bool) -> i64 {
    let large = core::measure::<i64>() as i64
    let small = core::measure::<u8>() as i64
    if first { return large }
    return small
}
"#);
    if delivery.is_some() {
        source.push_str(r#"
class Cell { number: i64 }
structure Pair { cell: Cell, marker: i64 }
unite Choice {
    [constructor]
    Reference { value: Cell }
    [constructor]
    Number { value: i64 }
}
class Slots<T> {}
[runtime("typed-storage/v0", "reserve")]
private micro reserve<T>(capacity: usize) -> Slots<T>
[runtime("typed-storage/v0", "append")]
private micro append<T>(mut holder: Slots<T>, index: usize, value: T) -> unit
[runtime("typed-storage/v0", "load")]
private micro load<T>(holder: Slots<T>, index: usize) -> T
private micro fill<T>(mut holder: Slots<T>, first: T, second: T) {
    append(holder, 0_usize, first)
    append(holder, 1_usize, second)
}
private micro read<T>(holder: Slots<T>, index: usize) -> T { return load(holder, index) }
private micro number(choice: Choice) -> i64 {
    match choice {
        case Reference(cell): return cell.number
        case Number(number): return number
    }
}
[export] micro record_extent(size: bool) -> i64 {
    if size { return core::query::<Pair>() as i64 }
    return core::measure::<Pair>() as i64
}
[export] micro choice_extent(size: bool) -> i64 {
    if size { return core::query::<Choice>() as i64 }
    return core::measure::<Choice>() as i64
}
[export] micro reference_extent(size: bool) -> i64 {
    if size { return core::query::<Cell>() as i64 }
    return core::measure::<Cell>() as i64
}
structure PlainFixup { location: u32, length: u32, section: u32 }
class FixedSlots<T> {}
[runtime("fixed-plain-storage/v0", "allocate_filled")]
private micro filled_fixups(capacity: usize, initial: PlainFixup) -> FixedSlots<PlainFixup>
[runtime("fixed-plain-storage/v0", "load")]
private micro load_fixup(holder: FixedSlots<PlainFixup>, index: usize) -> PlainFixup
[runtime("fixed-plain-storage/v0", "store")]
private micro store_fixup(mut holder: FixedSlots<PlainFixup>, index: usize, value: PlainFixup) -> unit
private micro replace_second_fixup(mut holder: FixedSlots<PlainFixup>, value: PlainFixup) {
    store_fixup(holder, 1_usize, value)
}
private micro load_index(holder: FixedSlots<PlainFixup>, index: usize) -> PlainFixup { return load_fixup(holder, index) }
[export] micro fixup_extent(size: bool) -> i64 {
    if size { return core::query::<PlainFixup>() as i64 }
    return core::measure::<PlainFixup>() as i64
}
[export] micro adjacent_fixups(seed: i64, first_slot: bool) -> i64 {
    let first: PlainFixup = PlainFixup { location: seed as u32, length: 19_u32, section: 4_u32 }
    let second: PlainFixup = PlainFixup { location: 29_u32, length: 41_u32, section: 11_u32 }
    let mut fixups: FixedSlots<PlainFixup> = filled_fixups(2_usize, first)
    replace_second_fixup(fixups, second)
    if first_slot { return load_index(fixups, 0_usize).location as i64 }
    return load_index(fixups, 1_usize).section as i64
}
[export] micro adjacent_slots(seed: i64, record: bool, first_slot: bool) -> i64 {
    let first: Cell = Cell { number: seed }
    let second: Cell = Cell { number: 7_i64 }
    let mut records: Slots<Pair> = reserve::<Pair>(2_usize)
    fill(records, Pair { cell: first, marker: 19_i64 }, Pair { cell: second, marker: 29_i64 })
    let mut choices: Slots<Choice> = reserve::<Choice>(2_usize)
    fill(choices, Choice::Reference { value: read(records, 0_usize).cell }, Choice::Number { value: 83_i64 })
    let mut index: usize = 1_usize
    if first_slot { index = 0_usize }
    if record { return read(records, index).marker }
    return number(read(choices, index))
}
"#);
    }
    let assembly = r#"# target x86_64-pc-windows-msvc
# library fixture.lib
# prototype uint64_t
# relocate layout_size 0
.globl layout_size
layout_size:
    mov rax, 0
    ret

# prototype uint64_t
# relocate layout_alignment 0
.globl layout_alignment
layout_alignment:
    mov rax, 0
    ret
"#;
    let target = "x86_64-pc-windows-msvc";
    write_member_for_target(&root, "core", "core", &[], &[("core.v", contract)], target, Some("library"));
    write_member_for_target(&root, "adapter", "adapter", &["core"], &[("provider.v", provider), ("layout.s", assembly)], target, Some("library"));
    write_member_for_target(&root, "app", "app", &["core", "adapter"], &[("main.v", &source)], target, Some("library"));
    let request = plan_with_delivery(PlanRequest {
        project_dir: root.join("app"),
        output_dir: Some(root.join("dist")),
        resolved: resolve_platform_target("node").unwrap(),
    }, delivery.clone()).unwrap();
    let outcome = compile(&request, CompileOptions::default()).unwrap();
    assert!(outcome.success, "{:?}", outcome.diagnostics);
    let artifact = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
    let runtime = Command::new("node").args(["-e", r#"
        const assert = require('node:assert/strict');
        const addon = require(process.argv[1]);
        assert.equal(addon.smallFirst(true), 1n);
        assert.equal(addon.smallFirst(false), 8n);
        assert.equal(addon.largeFirst(true), 8n);
        assert.equal(addon.largeFirst(false), 1n);
        if (process.argv[2] === 'tracing') {
            for (const [extent, bytes] of [[addon.recordExtent, 16n], [addon.choiceExtent, 16n], [addon.referenceExtent, 8n]]) {
                assert.equal(extent(true), bytes);
                assert.equal(extent(false), 8n);
            }
            assert.equal(addon.fixupExtent(true), 12n);
            assert.equal(addon.fixupExtent(false), 4n);
            for (const seed of [42n, -70000n]) {
                assert.equal(addon.adjacentFixups(seed, true), BigInt.asUintN(32, seed));
                assert.equal(addon.adjacentFixups(seed, false), 11n);
                assert.equal(addon.adjacentSlots(seed, true, true), 19n);
                assert.equal(addon.adjacentSlots(seed, true, false), 29n);
                assert.equal(addon.adjacentSlots(seed, false, true), seed);
                assert.equal(addon.adjacentSlots(seed, false, false), 83n);
            }
        }
    "#, artifact.as_str(), if delivery.is_some() { "tracing" } else { "unselected" }]).output().unwrap();
    assert!(runtime.status.success(), "{}", String::from_utf8_lossy(&runtime.stderr));

    fs::write(root.join("adapter/source/layout.s"), assembly.replace("mov rax, 0", "mov rax, [rcx]")).unwrap();
    let request = plan_with_delivery(PlanRequest {
        project_dir: root.join("app"),
        output_dir: Some(root.join("wrong-relocation-body")),
        resolved: resolve_platform_target("node").unwrap(),
    }, delivery).unwrap();
    let rejected = compile(&request, CompileOptions::default()).unwrap();
    assert!(!rejected.success && rejected.artifacts.is_empty(), "invalid relocation published an artifact");
    assert!(rejected.diagnostics.iter().any(|d| {
        d.message().contains("placeholder leaf") || d.message().contains("is not a scalar leaf")
    }), "{:?}", rejected.diagnostics);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
#[ignore = "requires a selected GC archive, MSVC linker and librarian, Windows SDK, and Node"]
fn fixed_native_array_provider_owns_construction_and_access() {
    use package_manager_legion::legion::{CompileOptions, PlanRequest, api::plan_with_delivery, compile, resolve_platform_target};
    let folder = boost_fs::temp::create_folder().unwrap();
    let root = folder.path().to_owned();
    fs::write(root.join("legions.von"), r#"{ members: ["core", "adapter", "app"] }"#).unwrap();
    let contract = r#"namespace std.collection;
[host_contract] class Array<T> { stride: u64, capacity: u64, fallback: T }
[host_contract] micro allocate(count: u64) -> [i64]
[host_contract] micro observe(mut value: [i64], index: u64, replacement: i64) -> i64
"#;
    let provider = r#"namespace adapter;
[host_provider(std::collection::Array)] class Representation<T> {}
[runtime("fixed-plain-storage/v0", "allocate_zeroed")]
private micro allocate_words(count: u64) -> Representation<i64>
[runtime("fixed-plain-storage/v0", "load")]
private micro load_word(view: Representation<i64>, index: u64) -> i64
[runtime("fixed-plain-storage/v0", "store")]
private micro store_word(mut view: Representation<i64>, index: u64, value: i64) -> unit
[host_provider(std::collection::allocate)] micro allocate(count: u64) -> Representation<i64> {
    return allocate_words(count)
}
[host_provider(std::collection::observe)] micro observe(mut view: Representation<i64>, index: u64, replacement: i64) -> i64 {
    store_word(view, index, replacement)
    return load_word(view, index)
}
"#;
    let source = r#"namespace app;
[export] micro probe(index: i64, seed: i64) -> i64 {
    let mut array: [i64] = std::collection::allocate(3_u64)
    return std::collection::observe(array, index as u64, seed)
}
"#;
    let target = "x86_64-pc-windows-msvc";
    write_member_for_target(&root, "core", "core", &[], &[("core.v", contract)], target, Some("library"));
    write_member_for_target(&root, "adapter", "adapter", &["core"], &[("provider.v", provider)], target, Some("library"));
    write_member_for_target(&root, "app", "app", &["core", "adapter"], &[("main.v", source)], target, Some("library"));
    for (name, declarations) in [("original", contract.to_owned()), ("reordered", contract.replace("stride: u64, capacity: u64", "capacity: u64, stride: u64"))] {
        fs::write(root.join("core/source/core.v"), declarations).unwrap();
        let request = plan_with_delivery(PlanRequest {
            project_dir: root.join("app"), output_dir: Some(root.join(name)), resolved: resolve_platform_target("node").unwrap(),
        }, Some(selected_test_heap())).unwrap();
        let outcome = compile(&request, CompileOptions::default()).unwrap();
        assert!(outcome.success, "{name}: {:?}", outcome.diagnostics);
        let artifact = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
        let run = Command::new("node").args(["-e", r#"
            const assert = require('node:assert/strict');
            const addon = require(process.argv[1]);
            assert.throws(() => addon.probe(3n, 0n), /native runtime .* failed/);
            assert.equal(addon.probe(2n, -98765432101n), -98765432101n);
            assert.equal(addon.probe(0n, 12345678901n), 12345678901n);
        "#, artifact.as_str()]).output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
#[ignore = "requires a selected GC archive, MSVC linker and librarian, Windows SDK, and Node"]
fn selected_array_provider_carries_values_without_the_default_storage() {
    use package_manager_legion::legion::{CompileOptions, PlanRequest, api::plan_with_delivery, compile, resolve_platform_target};
    let folder = boost_fs::temp::create_folder().unwrap();
    let root = folder.path().to_owned();
    fs::write(root.join("legions.von"), r#"{ members: ["core", "adapter", "app"] }"#).unwrap();
    let contract = r#"namespace std.collection;
[host_contract] class Array<T> { fallback: T }
[host_contract] micro create(value: i64) -> [i64]
[host_contract] micro read<T>(value: [T]) -> T { return read_fallback(value) }
micro read_fallback<T>(value: [T]) -> T { return read_private_field(value) }
private micro read_private_field<T>(value: [T]) -> T { return value.fallback }
"#;
    let provider = r#"namespace adapter;
[host_provider(std::collection::Array)] class Representation<U> { tag: u8, value: U }
[host_provider(std::collection::create)] micro create(value: i64) -> Representation<i64> {
    return Representation::<i64> { tag: 7_u8, value: value }
}
[host_provider(std::collection::read)] micro read<U>(value: Representation<U>) -> U { return value.value }
"#;
    let mut source = String::from(r#"namespace app;
class Envelope { array: [i64] }
private micro wrap(seed: i64) -> Envelope {
    return Envelope { array: std::collection::create(seed) }
}
private micro churn_0(seed: i64) { let temporary = wrap(seed) }
[export] micro probe(seed: i64, stress: bool) -> i64 {
    let retained = wrap(seed)
    if stress { churn_15(971_i64) }
    return std::collection::read(retained.array)
}
"#);
    // Retain the selected array only through its field during collection.
    for level in 1..=15 {
        let lower = level - 1;
        source.push_str(&format!("private micro churn_{level}(seed: i64) {{ churn_{lower}(seed); churn_{lower}(seed) }}\n"));
    }
    let target = "x86_64-pc-windows-msvc";
    write_member_for_target(&root, "core", "core", &[], &[("core.v", contract)], target, Some("library"));
    write_member_for_target(&root, "adapter", "adapter", &["core"], &[("provider.v", provider)], target, Some("library"));
    write_member_for_target(&root, "app", "app", &["core", "adapter"], &[("main.v", &source)], target, Some("library"));
    let delivery = selected_test_heap();
    for (output, heap) in [("ordinary", None), ("traced", Some(delivery))] {
        let request = plan_with_delivery(PlanRequest {
            project_dir: root.join("app"), output_dir: Some(root.join(output)), resolved: resolve_platform_target("node").unwrap(),
        }, heap).unwrap();
        let outcome = compile(&request, CompileOptions::default()).unwrap();
        assert!(outcome.success, "{output}: {:?}", outcome.diagnostics);
        let artifact = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
        let run = Command::new("node").args(["-e", r#"
            const assert = require('node:assert/strict');
            const addon = require(process.argv[1]);
            for (const seed of [-45n, 14n]) {
                assert.equal(addon.probe(seed, false), seed);
                assert.equal(addon.probe(seed, true), seed);
            }
        "#, artifact.as_str()]).output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    }

    // A carrier alone does not supply the array literal constructor. The
    // fallback field must not be used to materialize a selected array.
    fs::write(root.join("app/source/main.v"), source.replace("std::collection::create(seed)", "[seed]")).unwrap();
    let request = package_manager_legion::legion::plan(PlanRequest {
        project_dir: root.join("app"), output_dir: Some(root.join("missing-constructor")),
        resolved: resolve_platform_target("node").unwrap(),
    }).unwrap();
    let rejected = compile(&request, CompileOptions::default()).unwrap();
    assert!(!rejected.success && rejected.artifacts.is_empty());
    assert!(rejected.diagnostics.iter().any(|d| d.message().contains("no selected array construction binding")), "{:?}", rejected.diagnostics);

    fs::write(root.join("app/source/main.v"), source.replace("std::collection::read(retained.array)", "std::collection::read_fallback(retained.array)")).unwrap();
    let request = package_manager_legion::legion::plan(PlanRequest {
        project_dir: root.join("app"), output_dir: Some(root.join("fallback-access")),
        resolved: resolve_platform_target("node").unwrap(),
    }).unwrap();
    let rejected = compile(&request, CompileOptions::default()).unwrap();
    assert!(!rejected.success && rejected.artifacts.is_empty());
    assert!(rejected.diagnostics.iter().any(|d| {
        let detail = d.message();
        detail.contains("FieldOwnerMismatch") && detail.contains("read_private_field")
            && detail.contains("receiver=") && detail.contains("selected=Some")
    }), "{:?}", rejected.diagnostics);
}

/// A provider can introduce demand for another contract through an ordinary helper.
#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn provider_helper_reaches_another_host_contract() {
    let root = std::env::temp_dir().join(format!("legion-host-provider-helper-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("legions.von"), r#"{ members: ["core", "core.node", "app"] }"#).unwrap();
    let contracts = r#"
namespace core;
[host_contract] micro first() -> i64 { return 1 }
[host_contract] micro second() -> i64 { return 2 }
"#;
    let providers = r#"
namespace core.node;
[host_provider(core::first)] micro node_first() -> i64 { return helper() }
micro helper() -> i64 { return core::second() }
[host_provider(core::second)] micro node_second() -> i64 { return 42 }
"#;
    let entry = r#"namespace app;
[export(name: "observe")] micro observe() -> i64 { return core::first() }"#;
    for (name, dependencies, source) in [
        ("core", "{}", contracts),
        ("core.node", r#"{ "core": "workspace" }"#, providers),
        ("app", r#"{ "core": "workspace", "core.node": "workspace" }"#, entry),
    ] {
        let directory = root.join(name);
        fs::create_dir_all(directory.join("source")).unwrap();
        fs::write(directory.join("source/main.v"), source).unwrap();
        fs::write(
            directory.join("legion.von"),
            format!(r#"{{ name: "{name}", version: "workspace", artifact: "library", dependencies: {dependencies}, build: [{{ target: "x86_64-pc-windows-msvc" }}] }}"#),
        ).unwrap();
    }
    let output_dir = root.join("dist");
    let outcome = build_project(&BuildOptions {
        project_dir: root.join("app"),
        target: Some("node".to_string()),
        output_dir: Some(output_dir.clone()),
    });
    assert!(outcome.ok, "build failed: {:?}", outcome.error);
    let addon = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
    let runtime = Command::new("node")
        .args(["-e", "require('node:assert/strict').equal(Number(require(process.argv[1]).observe()), 42)", addon.as_str()])
        .output()
        .expect("run Node");
    assert!(runtime.status.success(), "{}", String::from_utf8_lossy(&runtime.stderr));
}

/// A signature-only member uses its structural selector to reach a provider in another package.
#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn bodyless_member_binds_its_provider_by_selector() {
    let root = std::env::temp_dir().join(format!("legion-bodyless-host-member-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("legions.von"), r#"{ members: ["core", "core.node", "app"] }"#).unwrap();
    for (name, dependencies, source) in [
        ("core", "{}", r#"namespace core;
structure Payload { value: i64 }
imply Payload {
    [host_contract]
    micro observe(self) -> i64
}"#),
        ("core.node", r#"{ "core": "workspace" }"#, r#"namespace core.node;
using core.{Payload};
[host_provider(core::Payload::observe)]
micro observe(payload: Payload) -> i64 { return payload.value }"#),
        ("app", r#"{ "core": "workspace", "core.node": "workspace" }"#, r#"namespace app;
using core.{Payload};
[export] micro observed(value: i64) -> i64 { let payload = Payload { value: value }; return payload.observe() }"#),
    ] {
        let directory = root.join(name);
        fs::create_dir_all(directory.join("source")).unwrap();
        fs::write(directory.join("source/main.v"), source).unwrap();
        fs::write(directory.join("legion.von"), format!(
            r#"{{ name: "{name}", version: "workspace", artifact: "library", dependencies: {dependencies}, build: [{{ target: "x86_64-pc-windows-msvc" }}] }}"#,
        )).unwrap();
    }
    let build = |directory| build_project(&BuildOptions {
        project_dir: root.join("app"), target: Some("node".into()), output_dir: Some(root.join(directory)),
    });
    let outcome = build("with-provider");
    assert!(outcome.ok, "build failed: {:?}", outcome.error);
    let artifact = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
    let runtime = Command::new("node").args([
        "-e", "const assert=require('node:assert/strict'); const addon=require(process.argv[1]); for(const value of [48n,-11n]) assert.equal(addon.observed(value),value)",
        artifact.as_str(),
    ]).output().expect("run Node");
    assert!(runtime.status.success(), "{}", String::from_utf8_lossy(&runtime.stderr));

    fs::write(root.join("core.node/source/main.v"), "namespace core.node;\n").unwrap();
    let rejected = build("without-provider");
    assert!(!rejected.ok);
    assert!(rejected.error.as_deref().is_some_and(|message| message.contains("no host provider is bound")), "{:?}", rejected.error);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn type_provider_controls_native_value_representation() {
    let root = std::env::temp_dir().join(format!("legion-type-host-native-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("legions.von"), r#"{ members: ["core", "adapter", "app"] }"#).unwrap();
    let contracts = r#"namespace core;
[host_contract] structure Payload { fallback: i64 }
[host_contract] micro make(value: i64) -> Payload
[host_contract] micro observe(value: Payload) -> i64
"#;
    let providers = r#"namespace adapter;
[host_provider(core::Payload)] structure Representation { first: i64, second: i64 }
[host_provider(core::make)] micro make(value: i64) -> Representation {
    return Representation { first: 17, second: value }
}
[host_provider(core::observe)] micro observe(value: Representation) -> i64 { return value.second }
"#;
    let app = r#"namespace app;
using core.{Payload};
[export] micro run(value: i64) -> i64 {
    let original: Payload = core::make(value)
    let copy: Payload = original
    return core::observe(copy)
}
"#;
    for (name, dependencies, source) in [
        ("core", "{}", contracts),
        ("adapter", r#"{ "core": "workspace" }"#, providers),
        ("app", r#"{ "core": "workspace", "adapter": "workspace" }"#, app),
    ] {
        let directory = root.join(name);
        fs::create_dir_all(directory.join("source")).unwrap();
        fs::write(directory.join("source/main.v"), source).unwrap();
        fs::write(directory.join("legion.von"), format!(
            r#"{{ name: "{name}", version: "workspace", artifact: "library", dependencies: {dependencies}, build: [{{ target: "x86_64-pc-windows-msvc" }}] }}"#,
        )).unwrap();
    }
    let build = |directory| build_project(&BuildOptions {
        project_dir: root.join("app"), target: Some("node".into()), output_dir: Some(root.join(directory)),
    });
    let outcome = build("selected");
    assert!(outcome.ok, "build failed: {:?}", outcome.error);
    let artifact = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
    let runtime = Command::new("node").args([
        "-e", "const assert=require('node:assert/strict'); const addon=require(process.argv[1]); for(const value of [48n,-11n]) assert.equal(addon.run(value),value)",
        artifact.as_str(),
    ]).output().expect("run Node");
    assert!(runtime.status.success(), "{}", String::from_utf8_lossy(&runtime.stderr));

    fs::write(root.join("app/source/main.v"), app.replace("return core::observe(copy)", "return copy.fallback")).unwrap();
    let rejected = build("fallback-access");
    assert!(!rejected.ok && rejected.artifacts.is_empty(), "fallback access published an artifact");

    // This type is in the selected callable's signature and is therefore
    // materialized, but it is not the representation selected for Payload.
    fs::write(root.join("app/source/main.v"), app).unwrap();
    fs::write(root.join("adapter/source/main.v"), providers.replace(
        "[host_provider(core::observe)] micro observe(value: Representation) -> i64 { return value.second }",
        r#"[host_provider(core::Payload)] [gate(feature = "alternate")] structure Alternate { value: i64 }
[host_provider(core::observe)] micro observe(value: Alternate) -> i64 { return value.value }"#,
    )).unwrap();
    let rejected = build("unselected-type");
    assert!(!rejected.ok && rejected.artifacts.is_empty(), "unselected representation published an artifact");
    assert!(rejected.error.as_deref().is_some_and(|message| message.contains("no same-signature closed instance")), "{:?}", rejected.error);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn class_provider_preserves_reference_identity_on_win64() {
    class_provider_fixture(None, false);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn generic_class_provider_keeps_closed_representations_distinct() {
    let root = boost_fs::temp::create_folder().unwrap();
    let root = root.path().to_path_buf();
    fs::write(root.join("legions.von"), r#"{ members: ["core", "adapter", "app"] }"#).unwrap();
    let target = "x86_64-pc-windows-msvc";
    write_member_for_target(&root, "core", "core", &[], &[("contract.v", r#"namespace core;
[host_contract] class Cell<T> { fallback: i64 }
[host_contract] micro make_word(value: i64) -> Cell<i64>
[host_contract] micro make_byte(value: u8) -> Cell<u8>
[host_contract] micro read_word(cell: Cell<i64>) -> i64
[host_contract] micro read_byte(cell: Cell<u8>) -> u8
"#)], target, Some("library"));
    let provider = r#"namespace adapter;
[host_provider(core::Cell)] class Representation<U> { guard: u8, value: U }
[host_provider(core::make_word)] micro make_word(value: i64) -> Representation<i64> {
    return Representation::<i64> { guard: 7_u8, value: value }
}
[host_provider(core::make_byte)] micro make_byte(value: u8) -> Representation<u8> {
    return Representation::<u8> { guard: 9_u8, value: value }
}
[host_provider(core::read_word)] micro read_word(cell: Representation<i64>) -> i64 { return cell.value }
[host_provider(core::read_byte)] micro read_byte(cell: Representation<u8>) -> u8 { return cell.value }
"#;
    write_member_for_target(&root, "adapter", "adapter", &["core"], &[("provider.v", provider)], target, Some("library"));
    let app = r#"namespace app;
using core.{Cell};
[export] micro run_word(value: i64) -> i64 {
    let word: Cell<i64> = core::make_word(value)
    return core::read_word(word)
}
[export] micro run_byte(value: i64) -> i64 {
    let narrow: Cell<u8> = core::make_byte(value as u8)
    return core::read_byte(narrow) as i64
}
"#;
    write_member_for_target(&root, "app", "app", &["core", "adapter"], &[("app.v", app)], target, Some("library"));
    let build = |output| build_project(&BuildOptions {
        project_dir: root.join("app"), target: Some("node".into()), output_dir: Some(root.join(output)),
    });
    let outcome = build("dist");
    assert!(outcome.ok, "build failed: {:?}", outcome.error);
    let addon = outcome.artifacts.iter().find(|path| path.ends_with(".node")).expect("Node addon");
    let runtime = Command::new("node")
        .args(["-e", "const a=require('node:assert/strict'), m=require(process.argv[1]); a.equal(m.runWord(65537n), 65537n); a.equal(m.runByte(211n), 211n)", addon])
        .output().expect("run Node");
    assert!(runtime.status.success(), "{}", String::from_utf8_lossy(&runtime.stderr));

    fs::write(root.join("app/source/app.v"), app.replace("core::read_word(word)", "word.fallback")).unwrap();
    let rejected = build("fallback");
    assert!(!rejected.ok && rejected.artifacts.is_empty(), "fallback field access published an artifact");

    fs::write(root.join("app/source/app.v"), app).unwrap();
    fs::write(root.join("adapter/source/provider.v"), provider.replace(
        "read_byte(cell: Representation<u8>) -> u8 { return cell.value }",
        "read_byte(cell: Representation<i64>) -> u8 { return cell.value as u8 }",
    )).unwrap();
    let rejected = build("different-arguments");
    assert!(!rejected.ok && rejected.artifacts.is_empty(), "a different closed representation was bound");
    assert!(rejected.error.as_deref().is_some_and(|message| message.contains("no same-signature closed instance")), "{:?}", rejected.error);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
#[ignore = "requires a selected GC archive, MSVC linker and librarian, Windows SDK, and Node"]
fn class_provider_preserves_reference_identity_across_collection() {
    let delivery = selected_test_heap();
    class_provider_fixture(Some(delivery.clone()), false);
    class_provider_fixture(Some(delivery), true);
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn selected_test_heap() -> compiler_emitter::emitter_backend_machine::Win64ManagedExtensionDelivery {
    use compiler_emitter::emitter_backend_machine::{Win64ManagedExtensionDelivery, Win64ManagedExtensionTools, Win64ManagedRuntimeArchive};
    use data_checksum::sha2::Sha256;
    let path = |key| PathBuf::from(std::env::var_os(key).expect(key));
    let bytes = fs::read(path("NYAR_GC_STATIC_ARCHIVE")).unwrap();
    let digest = Sha256::digest(&bytes).into();
    let archive = Win64ManagedRuntimeArchive::verify(bytes, digest).unwrap();
    Win64ManagedExtensionDelivery::new(archive, Win64ManagedExtensionTools {
        linker: &path("NYAR_WIN64_LINK"), librarian: &path("NYAR_WIN64_LIB"), kernel32: &path("NYAR_WIN64_KERNEL32"),
    }).unwrap()
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn class_provider_fixture(delivery: Option<compiler_emitter::emitter_backend_machine::Win64ManagedExtensionDelivery>, generic: bool) {
    use package_manager_legion::legion::{CompileOptions, PlanRequest, api::plan_with_delivery, compile, resolve_platform_target};
    let root = boost_fs::temp::create_folder().unwrap();
    let root = root.path();
    fs::write(root.join("legions.von"), r#"{ members: ["core", "adapter", "app"] }"#).unwrap();
    let contracts = r#"namespace core;
[host_contract] class Cell { fallback: i64 }
[host_contract] micro make(value: i64) -> Cell
[host_contract] micro update(mut cell: Cell, value: i64) -> unit
[host_contract] micro observe(cell: Cell) -> i64
"#;
    let providers = r#"namespace adapter;
class Entry { value: i64 }
[host_provider(core::Cell)] class Representation { padding: i64, entry: Entry }
[host_provider(core::make)] micro make(value: i64) -> Representation {
    let entry = Entry { value: value }
    return Representation { padding: 17, entry: entry }
}
[host_provider(core::update)] micro update(mut cell: Representation, value: i64) -> unit {
    cell.entry = Entry { value: value }
}
[host_provider(core::observe)] micro observe(cell: Representation) -> i64 { return cell.entry.value }
"#;
    let mut app = String::from(r#"namespace app;
using core.{Cell};
[export] micro run(value: i64, changed: i64) -> i64 {
    let original: Cell = core::make(value)
    let mut alias: Cell = original
    core::update(alias, changed)
    churn_batch_15(value)
    return core::observe(original)
}
private micro churn_batch_0(value: i64) { let temporary = core::make(value) }
"#);
    // 32,768 calls allocate a representation and its entry: enough to force collection
    // before the last use of the original reference on the traced delivery.
    for depth in 1..=15 {
        let child = depth - 1;
        app.push_str(&format!("private micro churn_batch_{depth}(value: i64) {{ churn_batch_{child}(value); churn_batch_{child}(value) }}\n"));
    }
    let generic_contracts;
    let generic_providers;
    let (contracts, providers) = if generic {
        generic_contracts = contracts.replace("class Cell {", "class Cell<T> {")
            .replace("-> Cell", "-> Cell<i64>").replace("cell: Cell", "cell: Cell<i64>");
        generic_providers = providers.replace("class Entry { value: i64 }", "class Entry<T> { value: T }")
            .replace("class Representation { padding: i64, entry: Entry }", "class Representation<U> { padding: i64, entry: Entry<U> }")
            .replace("-> Representation", "-> Representation<i64>").replace("cell: Representation", "cell: Representation<i64>")
            .replace("Entry { value: value }", "Entry::<i64> { value: value }")
            .replace("return Representation {", "return Representation::<i64> {");
        app = app.replace(": Cell =", ": Cell<i64> =");
        (generic_contracts.as_str(), generic_providers.as_str())
    } else {
        (contracts, providers)
    };
    for (name, dependencies, source) in [
        ("core", "{}", contracts),
        ("adapter", r#"{ "core": "workspace" }"#, providers),
        ("app", r#"{ "core": "workspace", "adapter": "workspace" }"#, &app),
    ] {
        let directory = root.join(name);
        fs::create_dir_all(directory.join("source")).unwrap();
        fs::write(directory.join("source/main.v"), source).unwrap();
        fs::write(directory.join("legion.von"), format!(
            r#"{{ name: "{name}", version: "workspace", artifact: "library", dependencies: {dependencies}, build: [{{ target: "x86_64-pc-windows-msvc" }}] }}"#,
        )).unwrap();
    }
    let build = |directory| {
        let build = plan_with_delivery(PlanRequest { project_dir: root.join("app"), output_dir: Some(root.join(directory)),
            resolved: resolve_platform_target("node").unwrap() }, delivery.clone()).unwrap();
        compile(&build, CompileOptions::default()).unwrap()
    };
    let outcome = build("selected-class");
    assert!(outcome.success, "build failed: {:?}", outcome.diagnostics);
    let artifact = outcome.artifacts.iter().find(|artifact| artifact.ends_with(".node")).expect("Node addon");
    let runtime = Command::new("node").args([
        "-e", "const assert=require('node:assert/strict'); const addon=require(process.argv[1]); for(const [start,changed] of [[48n,73n],[-11n,-92n]]) assert.equal(addon.run(start,changed),changed)",
        artifact.as_str(),
    ]).output().expect("run Node");
    assert!(runtime.status.success(), "{}", String::from_utf8_lossy(&runtime.stderr));

    fs::write(root.join("app/source/main.v"), app.replace("return core::observe(original)", "return original.fallback")).unwrap();
    let rejected = build("class-fallback-access");
    assert!(!rejected.success && rejected.artifacts.is_empty(), "fallback field access published an artifact");

    fs::write(root.join("app/source/main.v"), &app).unwrap();
    fs::write(root.join("core/source/main.v"), contracts.replace("mut cell: Cell", "cell: Cell")).unwrap();
    let rejected = build("class-permission-upgrade");
    assert!(!rejected.success && rejected.artifacts.is_empty(), "read-only contract selected a mutating provider");
    assert!(rejected.diagnostics.iter().any(|diagnostic| diagnostic.message().contains("grants less write access")), "{:?}", rejected.diagnostics);
}
