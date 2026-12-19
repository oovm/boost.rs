//! TS → 第一投影 → OVM 纵切链：解释器基线、产物装载执行、产物验证、
//! provider 失败闭合、Node 差分与依赖证明。
//!
//! 运行：`cargo test -p language-typescript --features ovm-lane`

#![cfg(feature = "ovm-lane")]
#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

use data_binary_odin::{OdinConstant, OdinHeadCode, OdinInstructionForm, decode_module};
use interpreter_vm_ovm::{OdinVm, Value as VmValue};
use language_typescript::runtime::provider::TsStdProvider;
use language_typescript::runtime::{Interpreter, Value};
use language_typescript::specialize::SpecializeFailure;
use language_typescript::ovm::OvmArtifact;
use language_typescript::{parse, specialize_to_odin};

/// 门程序：真实 TS 子集（静态分支 + 动态 truthiness + 动态 `+` + 对象身份）。
const GATE_TS: &str = r#"
const MODE = "fast";

export function score(input: { n: number, flag: boolean, tag: string, delta: number | string }): string {
    let base = 0;
    if (MODE === "fast") {
        base = input.n + 1;
    } else {
        base = input.n * 10;
        console.log("slow path");
    }
    let label = "score:" + base;
    console.log(label);
    if (input.flag) {
        label = label + "!";
    }
    label = label + input.delta;
    return label;
}

export function pick(a: { id: number }, b: { id: number }): boolean {
    return a === b;
}
"#;

/// 未知输入（guest 侧三组，覆盖 number / string / 负小数 delta）。
struct Input {
    n: f64,
    flag: bool,
    tag: &'static str,
    delta: Value,
}

fn inputs() -> Vec<Input> {
    vec![
        Input { n: 41.0, flag: true, tag: "t", delta: Value::Number(100.0) },
        Input { n: 7.0, flag: false, tag: "u", delta: Value::string("x") },
        Input { n: 0.0, flag: true, tag: "v", delta: Value::Number(-2.5) },
        Input { n: 5.0, flag: true, tag: "w", delta: Value::Bool(true) },
    ]
}

fn interpreter_baseline() -> (Vec<String>, Vec<String>) {
    let program = parse(GATE_TS).expect("门程序必须解析");
    let mut interpreter = Interpreter::new(&program).expect("门程序必须装载");
    let mut results = Vec::new();
    let mut logs = Vec::new();
    for input in inputs() {
        let object = Value::object_with([
            ("n".to_string(), Value::Number(input.n)),
            ("flag".to_string(), Value::Bool(input.flag)),
            ("tag".to_string(), Value::string(input.tag)),
            ("delta".to_string(), input.delta.clone()),
        ]);
        let value = interpreter.call_exported("score", &[object]).expect("解释器基线必须成功");
        results.push(language_typescript::runtime::semantics::to_string(&value));
        logs.extend(interpreter.trace().into_iter().skip(logs.len()));
    }
    // 对象身份：同引用真，异引用假。
    let a = Value::object_with([("id".to_string(), Value::Number(1.0))]);
    let b = Value::object_with([("id".to_string(), Value::Number(1.0))]);
    let same = interpreter.call_exported("pick", &[a.clone(), a.clone()]).expect("pick 必须成功");
    let diff = interpreter.call_exported("pick", &[a, b]).expect("pick 必须成功");
    assert!(language_typescript::runtime::semantics::strict_eq(&same, &Value::Bool(true)), "同引用必须为真");
    assert!(language_typescript::runtime::semantics::strict_eq(&diff, &Value::Bool(false)), "异引用必须为假");
    (results, logs)
}

/// 产物装载 + provider 执行：返回值与 log 顺序逐输入一致。
fn run_artifact(artifact: &OvmArtifact) -> (Vec<String>, Vec<String>) {
    let trace = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace.clone()))]);
    let loaded = vm.load(&artifact.bytes).expect("注册 provider 后装载必须成功");
    // 输入对象布局：字段按名字排序冻结。
    let input_layout = artifact
        .layout_fields
        .iter()
        .position(|names| names == &["delta".to_string(), "flag".to_string(), "n".to_string(), "tag".to_string()])
        .expect("输入对象布局必须登记");
    let id_layout = artifact.layout_fields.iter().position(|names| names == &["id".to_string()]).expect("pick 参数布局必须登记");
    let mut results = Vec::new();
    for input in inputs() {
        let object = {
            let heap = vm.heap_mut();
            let object = heap.alloc_layout_object(input_layout as u32, 4);
            let slot = |name: &str| artifact.layout_fields[input_layout].iter().position(|n| n == name).expect("字段槽");
            heap.set_field(object, slot("n"), VmValue::F64(input.n)).expect("写入 n 槽");
            heap.set_field(object, slot("flag"), VmValue::Bool(input.flag)).expect("写入 flag 槽");
            heap.set_field(object, slot("tag"), VmValue::String(input.tag.to_string())).expect("写入 tag 槽");
            heap.set_field(object, slot("delta"), match input.delta {
                Value::Number(number) => VmValue::F64(number),
                Value::String(text) => VmValue::String(text.to_string()),
                Value::Bool(flag) => VmValue::Bool(flag),
                other => panic!("delta 形态异常: {other:?}"),
            })
            .expect("写入 delta 槽");
            object
        };
        let value = vm.run(&loaded, "score", vec![VmValue::Object(object)]).expect("产物执行必须成功");
        results.push(match &value {
            VmValue::String(text) => text.clone(),
            other => panic!("score 必须返回字符串，得到 {other:?}"),
        });
    }
    // pick 身份：同一 ObjectId 真，不同 ObjectId 假。
    let (first, second) = {
        let heap = vm.heap_mut();
        (heap.alloc_layout_object(id_layout as u32, 1), heap.alloc_layout_object(id_layout as u32, 1))
    };
    let same = vm.run(&loaded, "pick", vec![VmValue::Object(first), VmValue::Object(first)]).expect("pick 必须成功");
    let diff = vm.run(&loaded, "pick", vec![VmValue::Object(first), VmValue::Object(second)]).expect("pick 必须成功");
    assert_eq!(same, VmValue::Bool(true));
    assert_eq!(diff, VmValue::Bool(false));
    let logs = trace.lock().expect("trace 锁不中毒").clone();
    (results, logs)
}

#[test]
fn gate_a_interpreter_baseline() {
    let (results, logs) = interpreter_baseline();
    assert_eq!(results, vec!["score:42!100", "score:8x", "score:1!-2.5", "score:6!true"]);
    assert_eq!(logs, vec!["score:42", "score:8", "score:1", "score:6"]);
}

#[test]
fn gate_b_artifact_matches_interpreter_line_by_line() {
    let artifact = specialize_to_odin(GATE_TS, "ts.gate").expect("第一投影必须成功");
    let (vm_results, vm_logs) = run_artifact(&artifact);
    let (ts_results, ts_logs) = interpreter_baseline();
    assert_eq!(vm_results, ts_results, "产物返回值必须逐输入与解释器基线一致");
    assert_eq!(vm_logs, ts_logs, "产物 log 顺序必须逐输入与解释器基线一致");
}

#[test]
fn gate_c_artifact_forensics() {
    let artifact = specialize_to_odin(GATE_TS, "ts.gate").expect("第一投影必须成功");
    let decoded = decode_module(&artifact.bytes).expect("产物必须可解码");
    let strings: Vec<String> = decoded
        .constants
        .iter()
        .filter_map(|constant| match constant {
            OdinConstant::String(text) => Some(text.clone()),
            _ => None,
        })
        .collect();
    // 静态分支消去：`slow` 路径的字符串常量不存在。
    assert!(strings.iter().all(|text| !text.contains("slow")), "静态消去的 else 分支不得留下常量: {strings:?}");
    // 静态分支消去：`input.n * 10` 的宿主乘法不得进入导入表。
    let symbols: Vec<&str> = decoded.imports.iter().map(|import| import.symbol_name.as_str()).collect();
    assert!(!symbols.contains(&"f64_mul"), "静态消去的分支不得留下 f64_mul: {symbols:?}");
    // 已知条件折叠：`MODE === "fast"` 的字符串相等也不应残差。
    assert!(!symbols.contains(&"utf8.eq"), "已知条件必须消去，不残差 utf8.eq: {symbols:?}");
    // 动态 flag 分支保留：`"!"` 常量与条件跳转存在。
    assert!(strings.iter().any(|text| text == "!"), "动态 truthiness 分支必须残差: {strings:?}");
    let head_codes = decode_head_codes(&decoded);
    assert!(head_codes.contains(&OdinHeadCode::JumpIfFalse), "残差分支必须留下 JumpIfFalse 头码: {head_codes:?}");
    // 解释器分派消失：动态语义全部走 provider 符号。
    for required in ["ts.log", "ts.num_to_string", "ts.add", "ts.strictEqual"] {
        assert!(symbols.contains(&required), "provider 符号 `{required}` 必须残差进导入表: {symbols:?}");
    }
    // 静态 number 相加走内核 f64_add，不绕 provider。
    assert!(symbols.contains(&"f64_add"), "静态 number `+` 必须走内核 f64_add: {symbols:?}");
}

#[test]
fn gate_d_missing_provider_fails_closed() {
    let artifact = specialize_to_odin(GATE_TS, "ts.gate").expect("第一投影必须成功");
    let vm = OdinVm::new();
    let error = vm.load(&artifact.bytes).expect_err("不注册 provider 装载必须失败");
    let message = error.to_string();
    assert!(message.contains("unknown host import"), "失败必须结构化指向缺项: {message}");
    assert!(message.contains("ts."), "失败必须指向确切的 `ts.*` 缺项: {message}");
}

#[test]
fn gate_e_node_differential() {
    // Node 差分：等价 JS 与解释器 / 产物的返回值和 console.log 行序一致。
    let script = r#"
const MODE = "fast";
function score(input) {
    let base = 0;
    if (MODE === "fast") { base = input.n + 1; } else { base = input.n * 10; console.log("slow path"); }
    let label = "score:" + base;
    console.log(label);
    if (input.flag) { label = label + "!"; }
    label = label + input.delta;
    return label;
}
function pick(a, b) { return a === b; }
const logs = [];
console.log = (...args) => logs.push(args.join(" "));
const inputs = [
    { n: 41, flag: true, tag: "t", delta: 100 },
    { n: 7, flag: false, tag: "u", delta: "x" },
    { n: 0, flag: true, tag: "v", delta: -2.5 },
    { n: 5, flag: true, tag: "w", delta: true },
];
const results = inputs.map((input) => score(input));
const a = { id: 1 };
process.stdout.write(JSON.stringify({ results, logs, pick_same: pick(a, a), pick_diff: pick(a, { id: 1 }) }));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_diff.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node v24 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("node 输出必须是 JSON");
    let node_results: Vec<String> = parsed["results"].as_array().expect("results 数组").iter().map(|v| v.as_str().expect("字符串").to_string()).collect();
    let node_logs: Vec<String> = parsed["logs"].as_array().expect("logs 数组").iter().map(|v| v.as_str().expect("字符串").to_string()).collect();
    assert_eq!(parsed["pick_same"], true);
    assert_eq!(parsed["pick_diff"], false);

    let (ts_results, ts_logs) = interpreter_baseline();
    assert_eq!(ts_results, node_results, "解释器基线必须与 Node 一致");
    assert_eq!(ts_logs, node_logs, "解释器 log 行序必须与 Node 一致");

    let artifact = specialize_to_odin(GATE_TS, "ts.gate").expect("第一投影必须成功");
    let (vm_results, vm_logs) = run_artifact(&artifact);
    assert_eq!(vm_results, node_results, "产物返回值必须与 Node 一致");
    assert_eq!(vm_logs, node_logs, "产物 log 行序必须与 Node 一致");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_f_dependency_proof() {
    // TS 不吃 Valkyrie 类型/std，也不引用旧 God IR 形状名。
    let crate_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest = std::fs::read_to_string(crate_root.join("Cargo.toml")).expect("Cargo.toml 必须可读");
    let mut sources = vec![manifest.clone()];
    sources.push(std::fs::read_to_string(crate_root.join("src/lib.rs")).expect("lib.rs 必须可读"));
    for directory in ["syntax", "runtime", "specialize", "ovm", "formatter"] {
        let path = crate_root.join("src").join(directory);
        for entry in walkdir(&path) {
            sources.push(std::fs::read_to_string(entry).expect("源码必须可读"));
        }
    }
    let haystack = sources.join("\n");
    for forbidden in [
        "language.valkyrie",
        "language-valkyrie",
        "compiler-types",
        "compiler_types",
        "TargetExecutionPlan",
        "ExecutableFunction",
        "FragmentSubmission",
        "InstructionKind",
    ] {
        assert!(!haystack.contains(forbidden), "依赖证明失败：发现禁止引用 `{forbidden}`");
    }
}

/// 按编码形逐条解码全部函数体的头码序列。
fn decode_head_codes(module: &data_binary_odin::OdinModuleData) -> Vec<OdinHeadCode> {
    let mut codes = Vec::new();
    for function in &module.functions {
        let body = &module.code_bytes[function.code_offset as usize..(function.code_offset + function.code_length) as usize];
        let mut pc = 0usize;
        while pc < body.len() {
            let code = OdinHeadCode::from_u8(body[pc]).expect("产物头码必须合法");
            codes.push(code);
            pc += match code.form() {
                OdinInstructionForm::Plain => 1,
                OdinInstructionForm::Imm1 => 5,
                OdinInstructionForm::Imm2 => 9,
                OdinInstructionForm::Imm3 => 13,
                _ => panic!("产物含 Invalid 编码形"),
            };
        }
    }
    codes
}

fn walkdir(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("目录必须可读") {
            let path = entry.expect("目录项").path();
            if path.is_dir() {
                stack.push(path);
            }
            else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
    files
}

#[test]
fn gate_g_short_circuit_three_way_differential() {
    // 短路语义三方差分：`||`/`&&` 返回操作数值本身，且右侧副作用只在未短路时发生。
    const SOURCE: &str = r#"
function note(tag: string): boolean {
    console.log(tag);
    return true;
}

export function either(flag: boolean, name: string): string {
    let chosen = flag || note("via-note");
    let other = chosen && note("via-and");
    return name;
}
"#;
    let program = parse(SOURCE).expect("短路门程序必须解析");
    // 解释器基线：flag=true 时 `||` 短路，note("via-note") 不得执行。
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let first = interpreter.call_exported("either", &[Value::Bool(true), Value::string("a")]).expect("either(true) 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&first), "a");
    let second = interpreter.call_exported("either", &[Value::Bool(false), Value::string("b")]).expect("either(false) 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&second), "b");
    assert_eq!(interpreter.trace(), vec!["via-and", "via-note", "via-and"], "短路必须消除未达侧的副作用");

    // 产物执行：同一 trace 合同（含未达侧不出现）。
    let artifact = specialize_to_odin(SOURCE, "ts.shortcircuit").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace.clone()))]);
    let loaded = vm.load(&artifact.bytes).expect("装载必须成功");
    let vm_first = vm.run(&loaded, "either", vec![VmValue::Bool(true), VmValue::String("a".to_string())]).expect("产物执行必须成功");
    assert_eq!(vm_first, VmValue::String("a".to_string()));
    let vm_second = vm.run(&loaded, "either", vec![VmValue::Bool(false), VmValue::String("b".to_string())]).expect("产物执行必须成功");
    assert_eq!(vm_second, VmValue::String("b".to_string()));
    assert_eq!(*trace.lock().expect("trace 锁不中毒"), vec!["via-and", "via-note", "via-and"], "产物短路序必须与解释器一致");

    // Node 差分。
    let script = r#"
function note(tag) { console.log(tag); return true; }
function either(flag, name) {
    let chosen = flag || note("via-note");
    let other = chosen && note("via-and");
    return name;
}
const logs = [];
console.log = (...args) => logs.push(args.join(" "));
const results = [either(true, "a"), either(false, "b")];
process.stdout.write(JSON.stringify({ results, logs }));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_shortcircuit.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("node 输出必须是 JSON");
    assert_eq!(parsed["results"].as_array().expect("results")[0], "a");
    assert_eq!(parsed["results"].as_array().expect("results")[1], "b");
    let node_logs: Vec<String> = parsed["logs"].as_array().expect("logs 数组").iter().map(|v| v.as_str().expect("字符串").to_string()).collect();
    assert_eq!(node_logs, vec!["via-and", "via-note", "via-and"], "Node 短路序必须与解释器/产物一致");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_h_sample_inputs_are_not_preexecuted_into_artifact() {
    // 未知输入残差验证：产物常量表里不得出现任何样例输入值或其预执行结果。
    let artifact = specialize_to_odin(GATE_TS, "ts.gate").expect("第一投影必须成功");
    let decoded = decode_module(&artifact.bytes).expect("产物必须可解码");
    let forbidden_strings = ["score:42", "score:42!100", "score:8", "score:8x", "score:1", "score:1!-2.5", "score:6", "score:6!true", "100", "-2.5", "x", "t", "u", "v", "w"];
    for constant in &decoded.constants {
        match constant {
            OdinConstant::String(text) => {
                assert!(!forbidden_strings.contains(&text.as_str()), "样例输入或预执行答案泄漏进产物常量: {text:?}");
            }
            OdinConstant::Float64(number) => {
                // 0.0（`let base = 0`）与 1.0（`+ 1`）是程序自身的合法常量。
                assert!(![41.0, 7.0, 5.0, 42.0, 8.0, 6.0, 100.0, -2.5].contains(number), "样例输入数值或预执行结果泄漏进产物常量: {number}");
            }
            OdinConstant::Integer64(number) => assert!(![41, 7, 5, 42, 8, 6, 100].contains(number), "样例输入整数泄漏进产物常量: {number}"),
            _ => {}
        }
    }
}

#[test]
fn gate_i_unknown_external_call_fails_closed() {
    // 未知外部调用：解释器运行期 ReferenceError；投影不得凭空发明 provider，必须结构化失败。
    const SOURCE: &str = "export function f(x: number): number { return mysteryFn(x); }";
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let error = interpreter.call_exported("f", &[Value::Number(1.0)]).expect_err("未绑定调用必须运行期失败");
    assert!(format!("{error:?}").to_lowercase().contains("mysteryfn") || format!("{error}").contains("mysteryFn"), "错误必须点名未知 callee: {error:?}");
    let projection = language_typescript::ovm::specialize_to_odin(&program, "bad.call").err().unwrap_or_else(|| panic!("未绑定调用必须失败闭合，不得静默特化"));
    match projection {
        SpecializeFailure::Unsupported { construct, detail } => {
            assert!(construct.contains("调用") || detail.contains("mysteryFn") || construct.contains("mysteryFn"), "缺项必须点名未绑定 callee: {construct} / {detail}");
        }
        other => panic!("期望结构化 Unsupported，得到 {other:?}"),
    }
}

#[test]
fn gate_j_throw_outside_subset_fails_at_syntax_boundary() {
    // 异常不在 TS 投影子集：语法边界必须拒绝，禁止静默丢弃 throw 语句。
    let error = parse("export function f(): number { throw new Error(\"boom\"); }").expect_err("`throw` 不在子集内，解析必须失败");
    assert!(!error.to_string().is_empty(), "语法拒绝必须给出原因");
}

#[test]
fn gate_k_undefined_and_null_are_distinct() {
    // `undefined` 与 `null` 在解释器、OVM 产物与 Node 三端必须保持区分。
    const SOURCE: &str = r#"
export function classify(value: any): string {
    if (value === undefined) { return "u"; }
    if (value === null) { return "n"; }
    if (value) { return "t"; }
    return "f";
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let cases = [
        (Value::Undefined, "u"),
        (Value::Null, "n"),
        (Value::Number(0.0), "f"),
        (Value::string(""), "f"),
        (Value::Number(42.0), "t"),
        (Value::string("x"), "t"),
    ];
    let mut expected = Vec::new();
    for (value, want) in &cases {
        let got = interpreter.call_exported("classify", &[value.clone()]).expect("解释器基线必须成功");
        let text = language_typescript::runtime::semantics::to_string(&got);
        assert_eq!(&text, want, "解释器必须区分 undefined/null/truthiness");
        expected.push(text);
    }

    let artifact = specialize_to_odin(SOURCE, "ts.nullish").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    for (index, (_, want)) in cases.iter().enumerate() {
        let argument = match index {
            0 => {
                // TS 语言私有 undefined 标记布局 0；宿主边界必须显式构造该标记。
                let heap = vm.heap_mut();
                VmValue::Object(heap.alloc_layout_object(0, 1))
            }
            1 => VmValue::Null,
            2 => VmValue::F64(0.0),
            3 => VmValue::String(String::new()),
            4 => VmValue::F64(42.0),
            _ => VmValue::String("x".to_string()),
        };
        let got = vm.run(&loaded, "classify", vec![argument]).expect("产物执行必须成功");
        assert_eq!(got, VmValue::String(want.to_string()), "OVM 产物必须保持 undefined/null 语义");
    }

    let script = r#"
function classify(value) {
    if (value === undefined) return "u";
    if (value === null) return "n";
    if (value) return "t";
    return "f";
}
const cases = [undefined, null, 0, "", 42, "x"];
process.stdout.write(JSON.stringify(cases.map((value) => classify(value))));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_nullish.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let node: Vec<String> = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON 数组");
    assert_eq!(node, expected, "Node 差分必须与解释器/产物一致");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_l_typeof_observes_undefined_null_and_objects() {
    // `typeof` 必须在解释器、OVM 产物与 Node 三端一致，且识别 TS undefined 标记。
    const SOURCE: &str = r#"
export function kind(value: any): string {
    return typeof value;
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let cases = [
        (Value::Undefined, "undefined"),
        (Value::Null, "object"),
        (Value::Number(1.0), "number"),
        (Value::string("x"), "string"),
        (Value::Bool(true), "boolean"),
        (Value::object(), "object"),
        (Value::array(Vec::new()), "object"),
    ];
    let mut expected = Vec::new();
    for (value, want) in &cases {
        let got = interpreter.call_exported("kind", &[value.clone()]).expect("解释器基线必须成功");
        let text = language_typescript::runtime::semantics::to_string(&got);
        assert_eq!(&text, want, "解释器 typeof 必须符合 JS 语义");
        expected.push(text);
    }

    let artifact = specialize_to_odin(SOURCE, "ts.typeof").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    for (index, (_, want)) in cases.iter().enumerate() {
        let argument = match index {
            0 => {
                let heap = vm.heap_mut();
                VmValue::Object(heap.alloc_layout_object(0, 1))
            }
            1 => VmValue::Null,
            2 => VmValue::F64(1.0),
            3 => VmValue::String("x".to_string()),
            4 => VmValue::Bool(true),
            5 => {
                let heap = vm.heap_mut();
                VmValue::Object(heap.alloc_layout_object(1, 0))
            }
            _ => {
                let heap = vm.heap_mut();
                VmValue::Object(heap.alloc_layout_object(2, 0))
            }
        };
        let got = vm.run(&loaded, "kind", vec![argument]).expect("产物执行必须成功");
        assert_eq!(got, VmValue::String(want.to_string()), "OVM typeof 必须与解释器一致");
    }

    let script = r#"
function kind(value) { return typeof value; }
const cases = [undefined, null, 1, "x", true, {}, []];
process.stdout.write(JSON.stringify(cases.map((value) => kind(value))));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_typeof.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let node: Vec<String> = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON 数组");
    assert_eq!(node, expected, "Node 差分必须与解释器/产物一致");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_m_static_computed_property_scalarizes_to_member() {
    // 字符串字面量下标 `obj["key"]` 在语言层降为静态成员访问，读写与解释器/Node 一致。
    const SOURCE: &str = r#"
export function readWrite(obj: { a: number, b: string }): string {
    let first = obj["a"];
    obj["b"] = "changed";
    return obj.b + ":" + first;
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let input = Value::object_with([("a".to_string(), Value::Number(7.0)), ("b".to_string(), Value::string("x"))]);
    let got = interpreter.call_exported("readWrite", &[input]).expect("解释器基线必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&got), "changed:7");

    let artifact = specialize_to_odin(SOURCE, "ts.member").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    let layout = artifact
        .layout_fields
        .iter()
        .position(|names| names == &["a".to_string(), "b".to_string()])
        .expect("对象布局必须登记");
    let object = {
        let heap = vm.heap_mut();
        let object = heap.alloc_layout_object(layout as u32, 2);
        heap.set_field(object, 0, VmValue::F64(7.0)).expect("写入 a");
        heap.set_field(object, 1, VmValue::String("x".to_string())).expect("写入 b");
        object
    };
    let got = vm.run(&loaded, "readWrite", vec![VmValue::Object(object)]).expect("产物执行必须成功");
    assert_eq!(got, VmValue::String("changed:7".to_string()));

    let script = r#"
function readWrite(obj) {
    let first = obj["a"];
    obj["b"] = "changed";
    return obj.b + ":" + first;
}
process.stdout.write(readWrite({ a: 7, b: "x" }));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_member.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "changed:7");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_n_void_discards_value_but_keeps_side_effect() {
    // `void expr` 必须保留操作数副作用，并产出 undefined（三端一致）。
    const SOURCE: &str = r#"
export function probe(): string {
    let x = void console.log("side");
    return typeof x;
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let got = interpreter.call_exported("probe", &[]).expect("解释器基线必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&got), "undefined");
    assert_eq!(interpreter.trace(), vec!["side"]);

    let artifact = specialize_to_odin(SOURCE, "ts.void").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace.clone()))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    let got = vm.run(&loaded, "probe", Vec::new()).expect("产物执行必须成功");
    assert_eq!(got, VmValue::String("undefined".to_string()));
    assert_eq!(*trace.lock().expect("trace 锁不中毒"), vec!["side"]);

    let script = r#"
const logs = [];
console.log = (...args) => logs.push(args.join(" "));
function probe() {
    let x = void console.log("side");
    return typeof x;
}
process.stdout.write(JSON.stringify({ result: probe(), logs }));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_void.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    assert_eq!(parsed["result"], "undefined");
    assert_eq!(parsed["logs"], serde_json::json!(["side"]));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_o_dynamic_property_access_and_write() {
    // 动态键读写：解释器、OVM provider（语言布局表）与 Node 三端一致。
    const SOURCE: &str = r#"
export function update(target: { a: number, b: number }, key: string): number {
    let before = target[key];
    target[key] = before + 10;
    return target[key];
}

export function lookup(target: { a: number }, key: string): string {
    return typeof target[key];
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let target = Value::object_with([("a".to_string(), Value::Number(2.0)), ("b".to_string(), Value::Number(3.0))]);
    let got = interpreter.call_exported("update", &[target.clone(), Value::string("b")]).expect("解释器 update 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&got), "13");
    if let Value::Object(fields) = &target {
        assert_eq!(language_typescript::runtime::semantics::to_string(&fields.borrow()["b"]), "13");
    }
    let lookup_target = Value::object_with([("a".to_string(), Value::Number(7.0))]);
    let missing = interpreter.call_exported("lookup", &[lookup_target.clone(), Value::string("missing")]).expect("解释器 lookup 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&missing), "undefined");
    let present = interpreter.call_exported("lookup", &[lookup_target, Value::string("a")]).expect("解释器 lookup 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&present), "number");

    let artifact = specialize_to_odin(SOURCE, "ts.dynamic").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::with_layouts(trace, artifact.layout_fields.clone()))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    let update_layout = artifact
        .layout_fields
        .iter()
        .position(|names| names == &["a".to_string(), "b".to_string()])
        .expect("update 对象布局必须登记");
    let update_object = {
        let heap = vm.heap_mut();
        let object = heap.alloc_layout_object(update_layout as u32, 2);
        heap.set_field(object, 0, VmValue::F64(2.0)).expect("写入 a");
        heap.set_field(object, 1, VmValue::F64(3.0)).expect("写入 b");
        object
    };
    let got = vm
        .run(&loaded, "update", vec![VmValue::Object(update_object), VmValue::String("b".to_string())])
        .expect("产物 update 必须成功");
    assert_eq!(got, VmValue::F64(13.0));
    let lookup_layout = artifact
        .layout_fields
        .iter()
        .position(|names| names == &["a".to_string()])
        .expect("lookup 对象布局必须登记");
    let lookup_object = {
        let heap = vm.heap_mut();
        let object = heap.alloc_layout_object(lookup_layout as u32, 1);
        heap.set_field(object, 0, VmValue::F64(7.0)).expect("写入 a");
        object
    };
    let missing = vm
        .run(&loaded, "lookup", vec![VmValue::Object(lookup_object), VmValue::String("missing".to_string())])
        .expect("产物 lookup 必须成功");
    assert_eq!(missing, VmValue::String("undefined".to_string()));
    let present = vm
        .run(&loaded, "lookup", vec![VmValue::Object(lookup_object), VmValue::String("a".to_string())])
        .expect("产物 lookup 必须成功");
    assert_eq!(present, VmValue::String("number".to_string()));

    let script = r#"
function update(target, key) {
    let before = target[key];
    target[key] = before + 10;
    return target[key];
}
function lookup(target, key) { return typeof target[key]; }
const target = { a: 2, b: 3 };
const lookupTarget = { a: 7 };
const out = {
    updated: update(target, "b"),
    stored: target.b,
    missing: lookup(lookupTarget, "missing"),
    present: lookup(lookupTarget, "a"),
};
process.stdout.write(JSON.stringify(out));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_dynamic.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    assert_eq!(parsed["updated"], 13.0);
    assert_eq!(parsed["stored"], 13.0);
    assert_eq!(parsed["missing"], "undefined");
    assert_eq!(parsed["present"], "number");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_p_loose_equality_nullish_and_coercion() {
    // JS `==`：`null == undefined` 为真，且与数字/字符串的强制转换三端一致。
    const SOURCE: &str = r#"
export function loose(value: any): string {
    if (value == null) { return "nullish"; }
    if (value == 0) { return "zero"; }
    if (value == "1") { return "one"; }
    return "other";
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let cases = [
        (Value::Undefined, "nullish"),
        (Value::Null, "nullish"),
        (Value::Number(0.0), "zero"),
        (Value::Number(1.0), "one"),
        (Value::string("1"), "one"),
        (Value::Number(2.0), "other"),
    ];
    let mut expected = Vec::new();
    for (value, want) in &cases {
        let got = interpreter.call_exported("loose", &[value.clone()]).expect("解释器基线必须成功");
        let text = language_typescript::runtime::semantics::to_string(&got);
        assert_eq!(&text, want, "解释器宽松相等必须符合 JS 语义");
        expected.push(text);
    }

    let artifact = specialize_to_odin(SOURCE, "ts.loose").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    for (index, (_, want)) in cases.iter().enumerate() {
        let argument = match index {
            0 => {
                let heap = vm.heap_mut();
                VmValue::Object(heap.alloc_layout_object(0, 1))
            }
            1 => VmValue::Null,
            2 => VmValue::F64(0.0),
            3 => VmValue::F64(1.0),
            4 => VmValue::String("1".to_string()),
            _ => VmValue::F64(2.0),
        };
        let got = vm.run(&loaded, "loose", vec![argument]).expect("产物执行必须成功");
        assert_eq!(got, VmValue::String(want.to_string()), "OVM 宽松相等必须与解释器一致");
    }

    let script = r#"
function loose(value) {
    if (value == null) return "nullish";
    if (value == 0) return "zero";
    if (value == "1") return "one";
    return "other";
}
const cases = [undefined, null, 0, 1, "1", 2];
process.stdout.write(JSON.stringify(cases.map((value) => loose(value))));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_loose.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let node: Vec<String> = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON 数组");
    assert_eq!(node, expected, "Node 差分必须与解释器/产物一致");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_q_dynamic_function_values_and_indirect_calls() {
    // 函数值可作为实参/局部变量并通过 CallIndirect 动态调用，三端一致。
    const SOURCE: &str = r#"
function add(a: number, b: number): number { return a + b; }
function mul(a: number, b: number): number { return a * b; }

export function apply(f: any, a: number, b: number): number {
    return f(a, b);
}

export function localApply(useMul: boolean, a: number, b: number): number {
    let f = add;
    if (useMul) { f = mul; }
    return f(a, b);
}

export function direct(a: number, b: number): number {
    return apply(add, a, b);
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let call = |interpreter: &mut Interpreter, name: &str, args: &[Value]| -> String {
        let value = interpreter.call_exported(name, args).expect("解释器调用必须成功");
        language_typescript::runtime::semantics::to_string(&value)
    };
    assert_eq!(call(&mut interpreter, "direct", &[Value::Number(2.0), Value::Number(3.0)]), "5");
    assert_eq!(call(&mut interpreter, "localApply", &[Value::Bool(false), Value::Number(2.0), Value::Number(3.0)]), "5");
    assert_eq!(call(&mut interpreter, "localApply", &[Value::Bool(true), Value::Number(2.0), Value::Number(3.0)]), "6");

    let artifact = specialize_to_odin(SOURCE, "ts.indirect").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    let direct = vm
        .run(&loaded, "direct", vec![VmValue::F64(2.0), VmValue::F64(3.0)])
        .expect("direct 动态调用必须成功");
    assert_eq!(direct, VmValue::F64(5.0));
    let add_path = vm
        .run(&loaded, "localApply", vec![VmValue::Bool(false), VmValue::F64(2.0), VmValue::F64(3.0)])
        .expect("localApply(add) 必须成功");
    assert_eq!(add_path, VmValue::F64(5.0));
    let mul_path = vm
        .run(&loaded, "localApply", vec![VmValue::Bool(true), VmValue::F64(2.0), VmValue::F64(3.0)])
        .expect("localApply(mul) 必须成功");
    assert_eq!(mul_path, VmValue::F64(6.0));

    let script = r#"
function add(a, b) { return a + b; }
function mul(a, b) { return a * b; }
function apply(f, a, b) { return f(a, b); }
function localApply(useMul, a, b) {
    let f = add;
    if (useMul) { f = mul; }
    return f(a, b);
}
function direct(a, b) { return apply(add, a, b); }
process.stdout.write(JSON.stringify({
    direct: direct(2, 3),
    add: localApply(false, 2, 3),
    mul: localApply(true, 2, 3),
}));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_indirect.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    assert_eq!(parsed["direct"], 5.0);
    assert_eq!(parsed["add"], 5.0);
    assert_eq!(parsed["mul"], 6.0);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_r_function_values_keep_typeof_and_identity() {
    // 语言函数值对象必须区别于数字：`typeof` 为 function，身份比较按函数表下标。
    const SOURCE: &str = r#"
function add(a: number, b: number): number { return a + b; }
function mul(a: number, b: number): number { return a * b; }

export function inspect(): string {
    let a = add;
    let b = mul;
    let same = add === a;
    let diff = add === b;
    return typeof add + ":" + same + ":" + diff;
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let got = interpreter.call_exported("inspect", &[]).expect("解释器基线必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&got), "function:true:false");

    let artifact = specialize_to_odin(SOURCE, "ts.fnidentity").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    let got = vm.run(&loaded, "inspect", Vec::new()).expect("产物执行必须成功");
    assert_eq!(got, VmValue::String("function:true:false".to_string()));

    let script = r#"
function add(a, b) { return a + b; }
function mul(a, b) { return a * b; }
function inspect() {
    let a = add;
    let b = mul;
    let same = add === a;
    let diff = add === b;
    return typeof add + ":" + same + ":" + diff;
}
process.stdout.write(inspect());
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_fnidentity.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "function:true:false");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_s_unspecified_values_are_undefined_and_arity_adjusted() {
    // JS 未初始化、bare return、隐式返回与缺省实参都是 undefined；多余实参仍求值但不传入。
    const SOURCE: &str = r#"
function pair(a: number, b: any): string { return typeof b; }
function add(a: number, b: number): number { return a + b; }
function bare(): any { return; }

export function noInit(seed: number): string {
    let x;
    if (seed > 0) { return typeof x; }
    return typeof x;
}

export function bareReturn(): string {
    return typeof bare();
}

export function missingArg(seed: number): string {
    return pair(seed);
}

export function extraArg(seed: number): number {
    return add(seed, 2, 99);
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let call = |interpreter: &mut Interpreter, name: &str, args: &[Value]| -> String {
        let value = interpreter.call_exported(name, args).expect("解释器调用必须成功");
        language_typescript::runtime::semantics::to_string(&value)
    };
    assert_eq!(call(&mut interpreter, "noInit", &[Value::Number(1.0)]), "undefined");
    assert_eq!(call(&mut interpreter, "bareReturn", &[]), "undefined");
    assert_eq!(call(&mut interpreter, "missingArg", &[Value::Number(4.0)]), "undefined");
    assert_eq!(call(&mut interpreter, "extraArg", &[Value::Number(4.0)]), "6");

    let artifact = specialize_to_odin(SOURCE, "ts.undefineds").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    let no_init = vm.run(&loaded, "noInit", vec![VmValue::F64(1.0)]).expect("noInit 必须成功");
    assert_eq!(no_init, VmValue::String("undefined".to_string()));
    let bare = vm.run(&loaded, "bareReturn", Vec::new()).expect("bareReturn 必须成功");
    assert_eq!(bare, VmValue::String("undefined".to_string()));
    let missing = vm.run(&loaded, "missingArg", vec![VmValue::F64(4.0)]).expect("missingArg 必须成功");
    assert_eq!(missing, VmValue::String("undefined".to_string()));
    let extra = vm.run(&loaded, "extraArg", vec![VmValue::F64(4.0)]).expect("extraArg 必须成功");
    assert_eq!(extra, VmValue::F64(6.0));

    let script = r#"
function pair(a, b) { return typeof b; }
function add(a, b) { return a + b; }
function bare() { return; }
function noInit(seed) { let x; if (seed > 0) { return typeof x; } return typeof x; }
function bareReturn() { return typeof bare(); }
function missingArg(seed) { return pair(seed); }
function extraArg(seed) { return add(seed, 2, 99); }
process.stdout.write(JSON.stringify({
    noInit: noInit(1),
    bare: bareReturn(),
    missing: missingArg(4),
    extra: extraArg(4),
}));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_undefineds.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    assert_eq!(parsed["noInit"], "undefined");
    assert_eq!(parsed["bare"], "undefined");
    assert_eq!(parsed["missing"], "undefined");
    assert_eq!(parsed["extra"], 6.0);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_t_throw_propagates_to_host() {
    // 未捕获 `throw` 在解释器与 OVM 都必须传播为结构化错误，而不是被吞掉或返回 0。
    const SOURCE: &str = r#"
function fail(flag: boolean): number {
    if (flag) { throw "boom"; }
    return 7;
}

export function run(flag: boolean): number {
    return fail(flag);
}
"#;
    let program = parse(SOURCE).expect("解析必须成功");
    let mut interpreter = Interpreter::new(&program).expect("装载必须成功");
    let ok = interpreter.call_exported("run", &[Value::Bool(false)]).expect("false 分支必须正常返回");
    assert_eq!(language_typescript::runtime::semantics::to_string(&ok), "7");
    let error = interpreter.call_exported("run", &[Value::Bool(true)]).expect_err("true 分支必须抛出");
    assert!(error.to_string().contains("boom"), "解释器错误必须保留 throw 值: {error}");

    let artifact = specialize_to_odin(SOURCE, "ts.throw").expect("第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace))]);
    let loaded = vm.load(&artifact.bytes).expect("产物装载必须成功");
    let ok = vm.run(&loaded, "run", vec![VmValue::Bool(false)]).expect("false 分支必须正常返回");
    assert_eq!(ok, VmValue::F64(7.0));
    let error = vm.run(&loaded, "run", vec![VmValue::Bool(true)]).expect_err("true 分支必须抛出");
    assert!(error.to_string().contains("boom"), "OVM 错误必须保留 throw 值: {error}");

    let script = r#"
function fail(flag) { if (flag) { throw "boom"; } return 7; }
function run(flag) { return fail(flag); }
const ok = run(false);
try {
    run(true);
    process.stdout.write("no-throw");
} catch (error) {
    process.stdout.write(JSON.stringify({ ok, error }));
}
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_throw.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    assert_eq!(parsed["ok"], 7.0);
    assert_eq!(parsed["error"], "boom");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn gate_u_try_catch_finally_and_fail_closed_projection() {
    // try/catch/finally：catch 绑定 throw 原值、finally 在所有路径执行、未捕获 throw 继续传播并与 Node 对拍。
    const SOURCE: &str = r#"
function risk(mode: number): string {
    try {
        if (mode === 0) {
            return "ok";
        }
        if (mode === 1) {
            throw "boom";
        }
        console.log("before-throw");
        throw "late";
    } catch (error) {
        console.log("caught:" + error);
        return "recovered:" + error;
    } finally {
        console.log("finally:" + mode);
    }
}

export function recover(mode: number): string {
    try {
        return risk(mode);
    } catch (error) {
        return "outer:" + error;
    }
}

export function nested(): string {
    try {
        try {
            throw "inner";
        } catch (first) {
            throw first + "!";
        } finally {
            console.log("inner-finally");
        }
    } catch (second) {
        return second;
    }
}

export function optional(): string {
    let hit = false;
    try {
        throw "x";
    } catch {
        hit = true;
    } finally {
        console.log("optional-finally");
    }
    return hit ? "hit" : "miss";
}

export function propagate(): string {
    try {
        throw "unhandled";
    } finally {
        console.log("propagate-finally");
    }
    return "never";
}

function boom(): number {
    throw "e";
    return 1;
}

export function partial(): string {
    try {
        let x = 1 + boom();
        return "never:" + x;
    } catch (error) {
        return "partial:" + error;
    }
}

export function loopFinally(): string {
    let out = "";
    for (let i = 0; i < 3; i = i + 1) {
        try {
            if (i === 1) {
                continue;
            }
            out = out + i;
            if (i === 2) {
                break;
            }
        } finally {
            out = out + "f";
        }
    }
    return out;
}

export function overrideReturn(): string {
    try {
        return "try";
    } finally {
        return "finally";
    }
}

export function overrideThrow(): string {
    try {
        return "try";
    } finally {
        throw "final-throw";
    }
}

export function normal(): string {
    let out = "";
    try {
        out = out + "a";
    } finally {
        out = out + "b";
    }
    return out;
}

export function closureThrow(flag: boolean): string {
    let inner = () => {
        try {
            if (flag) {
                throw "cboom";
            }
            return "cok";
        } catch (error) {
            return "c:" + error;
        } finally {
            console.log("cfinally");
        }
    };
    return inner();
}
"#;
    let program = parse(SOURCE).expect("try/catch 门程序必须解析");
    let mut interpreter = Interpreter::new(&program).expect("try/catch 门程序必须装载");
    let call = |interpreter: &mut Interpreter, name: &str, args: &[Value]| -> String {
        let value = interpreter.call_exported(name, args).expect("解释器调用必须成功");
        language_typescript::runtime::semantics::to_string(&value)
    };
    assert_eq!(call(&mut interpreter, "recover", &[Value::Number(0.0)]), "ok");
    assert_eq!(call(&mut interpreter, "recover", &[Value::Number(1.0)]), "recovered:boom");
    assert_eq!(call(&mut interpreter, "recover", &[Value::Number(2.0)]), "recovered:late");
    assert_eq!(call(&mut interpreter, "nested", &[]), "inner!");
    assert_eq!(call(&mut interpreter, "optional", &[]), "hit");
    assert_eq!(call(&mut interpreter, "partial", &[]), "partial:e");
    assert_eq!(call(&mut interpreter, "loopFinally", &[]), "0ff2f");
    assert_eq!(call(&mut interpreter, "overrideReturn", &[]), "finally");
    assert_eq!(call(&mut interpreter, "normal", &[]), "ab");
    assert_eq!(call(&mut interpreter, "closureThrow", &[Value::Bool(true)]), "c:cboom");
    assert_eq!(call(&mut interpreter, "closureThrow", &[Value::Bool(false)]), "cok");
    let error = interpreter.call_exported("overrideThrow", &[]).expect_err("finally 的 throw 必须覆盖 return");
    assert!(error.to_string().contains("final-throw"), "finally throw 覆盖后必须保留新异常: {error}");
    let expected_trace = vec![
        "finally:0",
        "caught:boom",
        "finally:1",
        "before-throw",
        "caught:late",
        "finally:2",
        "inner-finally",
        "optional-finally",
        "cfinally",
        "cfinally",
    ];
    assert_eq!(interpreter.trace(), expected_trace, "catch/finally 副作用顺序必须符合源码序");
    let error = interpreter.call_exported("propagate", &[]).expect_err("未捕获 throw 必须继续传播");
    assert!(error.to_string().contains("unhandled"), "未捕获 throw 必须保留原值: {error}");
    let mut full_trace = expected_trace.clone();
    full_trace.push("propagate-finally");
    assert_eq!(interpreter.trace(), full_trace, "未捕获路径 finally 仍必须执行");

    // Node 差分：等价 JS 与解释器返回值、log 行序和未捕获 throw 值一致。
    let script = r#"
function risk(mode) {
    try {
        if (mode === 0) { return "ok"; }
        if (mode === 1) { throw "boom"; }
        console.log("before-throw");
        throw "late";
    } catch (error) {
        console.log("caught:" + error);
        return "recovered:" + error;
    } finally {
        console.log("finally:" + mode);
    }
}
function recover(mode) {
    try { return risk(mode); } catch (error) { return "outer:" + error; }
}
function nested() {
    try {
        try { throw "inner"; }
        catch (first) { throw first + "!"; }
        finally { console.log("inner-finally"); }
    } catch (second) { return second; }
}
function optional() {
    let hit = false;
    try { throw "x"; } catch { hit = true; } finally { console.log("optional-finally"); }
    return hit ? "hit" : "miss";
}
function propagate() {
    try { throw "unhandled"; } finally { console.log("propagate-finally"); }
    return "never";
}
function boom() { throw "e"; return 1; }
function partial() {
    try { let x = 1 + boom(); return "never:" + x; }
    catch (error) { return "partial:" + error; }
}
function loopFinally() {
    let out = "";
    for (let i = 0; i < 3; i = i + 1) {
        try {
            if (i === 1) { continue; }
            out = out + i;
            if (i === 2) { break; }
        } finally {
            out = out + "f";
        }
    }
    return out;
}
function overrideReturn() {
    try { return "try"; } finally { return "finally"; }
}
function overrideThrow() {
    try { return "try"; } finally { throw "final-throw"; }
}
function normal() {
    let out = "";
    try { out = out + "a"; } finally { out = out + "b"; }
    return out;
}
function closureThrow(flag) {
    let inner = () => {
        try {
            if (flag) { throw "cboom"; }
            return "cok";
        } catch (error) {
            return "c:" + error;
        } finally {
            console.log("cfinally");
        }
    };
    return inner();
}
const logs = [];
console.log = (...args) => logs.push(args.join(" "));
const results = [
    recover(0), recover(1), recover(2), nested(), optional(),
    partial(), loopFinally(), overrideReturn(), normal(),
    closureThrow(true), closureThrow(false),
];
let error = "";
try { propagate(); } catch (caught) { error = String(caught); }
let overrideError = "";
try { overrideThrow(); } catch (caught) { overrideError = String(caught); }
process.stdout.write(JSON.stringify({ results, logs, error, overrideError }));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_try.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    let expected_results = serde_json::json!([
        "ok",
        "recovered:boom",
        "recovered:late",
        "inner!",
        "hit",
        "partial:e",
        "0ff2f",
        "finally",
        "ab",
        "c:cboom",
        "cok"
    ]);
    assert_eq!(parsed["results"], expected_results, "解释器 try/catch 返回值必须与 Node 一致");
    assert_eq!(parsed["logs"], serde_json::json!(full_trace), "解释器 catch/finally 副作用序必须与 Node 一致");
    assert_eq!(parsed["error"], "unhandled", "未捕获 throw 值必须与 Node 一致");
    assert_eq!(parsed["overrideError"], "final-throw", "finally throw 覆盖值必须与 Node 一致");
    let _ = std::fs::remove_file(&path);

    // 第一投影：残差/OVM 与解释器 / Node 逐项一致；未捕获异常在宿主边界转为结构化错误。
    let artifact = specialize_to_odin(SOURCE, "ts.try").expect("try/catch/finally 第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace.clone()))]);
    let loaded = vm.load(&artifact.bytes).expect("try/catch/finally 产物装载必须成功");
    let vm_string = |vm: &mut OdinVm, name: &str, args: Vec<VmValue>| -> String {
        match vm.run(&loaded, name, args).expect("产物调用必须成功") {
            VmValue::String(text) => text,
            other => panic!("{name} 必须返回字符串，得到 {other:?}"),
        }
    };
    assert_eq!(vm_string(&mut vm, "recover", vec![VmValue::F64(0.0)]), "ok");
    assert_eq!(vm_string(&mut vm, "recover", vec![VmValue::F64(1.0)]), "recovered:boom");
    assert_eq!(vm_string(&mut vm, "recover", vec![VmValue::F64(2.0)]), "recovered:late");
    assert_eq!(vm_string(&mut vm, "nested", Vec::new()), "inner!");
    assert_eq!(vm_string(&mut vm, "optional", Vec::new()), "hit");
    assert_eq!(vm_string(&mut vm, "partial", Vec::new()), "partial:e");
    assert_eq!(vm_string(&mut vm, "loopFinally", Vec::new()), "0ff2f");
    assert_eq!(vm_string(&mut vm, "overrideReturn", Vec::new()), "finally");
    assert_eq!(vm_string(&mut vm, "normal", Vec::new()), "ab");
    assert_eq!(vm_string(&mut vm, "closureThrow", vec![VmValue::Bool(true)]), "c:cboom");
    assert_eq!(vm_string(&mut vm, "closureThrow", vec![VmValue::Bool(false)]), "cok");
    let vm_error = vm.run(&loaded, "propagate", Vec::new()).expect_err("产物未捕获 throw 必须传播");
    assert!(vm_error.to_string().contains("unhandled"), "产物未捕获 throw 必须保留原值: {vm_error}");
    let vm_override = vm.run(&loaded, "overrideThrow", Vec::new()).expect_err("产物 finally throw 必须覆盖 return");
    assert!(vm_override.to_string().contains("final-throw"), "产物 finally throw 必须保留新异常: {vm_override}");
    assert_eq!(*trace.lock().expect("trace 锁不中毒"), full_trace, "产物 catch/finally 副作用序必须与解释器/Node 一致");
}

#[test]
fn gate_v_closures_capture_mutate_and_nest() {
    // 闭包捕获：函数表达式 / 箭头函数捕获词法外层变量，共享可变单元并支持多层嵌套。
    const SOURCE: &str = r#"
export function makeCounter(start: number): any {
    let count = start;
    return function () {
        count = count + 1;
        return count;
    };
}

export function makeAdder(base: number): any {
    return (x: number) => x + base;
}

export function nested(x: number): any {
    let outer = x;
    return function (y: number) {
        let middle = outer + y;
        return (z: number) => middle + outer + z;
    };
}

export function blockArrow(n: number): number {
    let bump = (x: number) => {
        let next = x + 2;
        return next;
    };
    return bump(n);
}

export function identity(): string {
    let a = makeCounter(0);
    let b = makeCounter(0);
    return (a === a) + ":" + (a === b);
}

export function viaDeclaration(n: number): string {
    function bump(x: number): number {
        n = n + x;
        return n;
    }
    let a = bump(2);
    let b = bump(3);
    return a + ":" + b;
}

export function shared(start: number): string {
    let count = start;
    let inc = () => {
        count = count + 1;
        return count;
    };
    let read = () => count;
    let total = 0;
    total = total + inc();
    total = total + inc();
    return read() + ":" + inc() + ":" + total;
}

export function stale(): string {
    let x = 1;
    let bump = () => {
        x = x + 1;
        return x;
    };
    bump();
    return "" + x;
}

export function run(): string {
    let inc = makeCounter(10);
    let a = inc();
    let b = inc();
    let inc2 = makeCounter(100);
    let other = inc2();
    let c = inc();
    let adder = makeAdder(3);
    let sum = adder(4) + adder(5);
    let factory = nested(2);
    let inner = factory(3);
    let n1 = inner(4);
    let inner2 = factory(10);
    let n2 = inner2(4);
    let block = blockArrow(5);
    return a + ":" + b + ":" + other + ":" + c + ":" + sum + ":" + n1 + ":" + n2 + ":" + block;
}
"#;
    let program = parse(SOURCE).expect("闭包门程序必须解析");
    let mut interpreter = Interpreter::new(&program).expect("闭包门程序必须装载");
    let value = interpreter.call_exported("identity", &[]).expect("identity 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&value), "true:false");
    let value = interpreter.call_exported("run", &[]).expect("run 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&value), "11:12:101:13:15:11:18:7");
    let value = interpreter.call_exported("viaDeclaration", &[Value::Number(10.0)]).expect("viaDeclaration 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&value), "12:15");
    let value = interpreter.call_exported("shared", &[Value::Number(5.0)]).expect("shared 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&value), "7:8:13");
    let value = interpreter.call_exported("stale", &[]).expect("stale 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&value), "2");

    // Node 差分：等价 JS 的闭包捕获/共享/嵌套结果必须一致。
    let script = r#"
function makeCounter(start) {
    let count = start;
    return function () {
        count = count + 1;
        return count;
    };
}
function makeAdder(base) { return (x) => x + base; }
function nested(x) {
    let outer = x;
    return function (y) {
        let middle = outer + y;
        return (z) => middle + outer + z;
    };
}
function blockArrow(n) {
    let bump = (x) => { let next = x + 2; return next; };
    return bump(n);
}
function identity() {
    let a = makeCounter(0);
    let b = makeCounter(0);
    return (a === a) + ":" + (a === b);
}
function viaDeclaration(n) {
    function bump(x) {
        n = n + x;
        return n;
    }
    let a = bump(2);
    let b = bump(3);
    return a + ":" + b;
}
function shared(start) {
    let count = start;
    let inc = () => { count = count + 1; return count; };
    let read = () => count;
    let total = 0;
    total = total + inc();
    total = total + inc();
    return read() + ":" + inc() + ":" + total;
}
function stale() {
    let x = 1;
    let bump = () => { x = x + 1; return x; };
    bump();
    return "" + x;
}
function run() {
    let inc = makeCounter(10);
    let a = inc();
    let b = inc();
    let inc2 = makeCounter(100);
    let other = inc2();
    let c = inc();
    let adder = makeAdder(3);
    let sum = adder(4) + adder(5);
    let factory = nested(2);
    let inner = factory(3);
    let n1 = inner(4);
    let inner2 = factory(10);
    let n2 = inner2(4);
    let block = blockArrow(5);
    return a + ":" + b + ":" + other + ":" + c + ":" + sum + ":" + n1 + ":" + n2 + ":" + block;
}
process.stdout.write(JSON.stringify({
    identity: identity(),
    run: run(),
    viaDeclaration: viaDeclaration(10),
    shared: shared(5),
    stale: stale(),
}));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_closures.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    assert_eq!(parsed["identity"], "true:false", "闭包身份必须与 Node 一致");
    assert_eq!(parsed["run"], "11:12:101:13:15:11:18:7", "闭包捕获与嵌套结果必须与 Node 一致");
    assert_eq!(parsed["viaDeclaration"], "12:15", "嵌套函数声明捕获必须与 Node 一致");
    assert_eq!(parsed["shared"], "7:8:13", "同帧多闭包共享可变槽必须与 Node 一致");
    assert_eq!(parsed["stale"], "2", "闭包写入后外层不得使用过期已知值");
    let _ = std::fs::remove_file(&path);

    // 第一投影：闭包环境进闭包载体，OVM 产物与解释器 / Node 逐项一致。
    let artifact = specialize_to_odin(SOURCE, "ts.closure").expect("闭包第一投影必须成功");
    let decoded = decode_module(&artifact.bytes).expect("闭包产物必须可解码");
    let symbols: Vec<&str> = decoded.imports.iter().map(|import| import.symbol_name.as_str()).collect();
    for required in ["ts.closure", "ts.closure_env", "ts.function_index"] {
        assert!(symbols.contains(&required), "闭包产物必须使用 `{required}` 载体合同: {symbols:?}");
    }
    let function_layout = artifact.layout_fields.iter().position(|fields| fields.iter().any(|field| field == "<ts.function.code>")).expect("函数闭包布局必须登记");
    assert_eq!(artifact.layout_fields[function_layout].len(), 2, "函数闭包载体内含 code 与 env 两槽");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::with_layouts(trace, artifact.layout_fields.clone()))]);
    let loaded = vm.load(&artifact.bytes).expect("闭包产物装载必须成功");
    let vm_identity = vm.run(&loaded, "identity", Vec::new()).expect("产物 identity 必须成功");
    assert_eq!(vm_identity, VmValue::String("true:false".to_string()), "产物闭包身份必须与解释器/Node 一致");
    let vm_run = vm.run(&loaded, "run", Vec::new()).expect("产物 run 必须成功");
    assert_eq!(vm_run, VmValue::String("11:12:101:13:15:11:18:7".to_string()), "产物闭包捕获与嵌套必须与解释器/Node 一致");
    let vm_decl = vm.run(&loaded, "viaDeclaration", vec![VmValue::F64(10.0)]).expect("产物 viaDeclaration 必须成功");
    assert_eq!(vm_decl, VmValue::String("12:15".to_string()), "产物嵌套函数声明捕获必须与解释器/Node 一致");
    let vm_shared = vm.run(&loaded, "shared", vec![VmValue::F64(5.0)]).expect("产物 shared 必须成功");
    assert_eq!(vm_shared, VmValue::String("7:8:13".to_string()), "产物同帧多闭包共享可变槽必须与解释器/Node 一致");
    let vm_stale = vm.run(&loaded, "stale", Vec::new()).expect("产物 stale 必须成功");
    assert_eq!(vm_stale, VmValue::String("2".to_string()), "产物闭包写入后外层不得使用过期已知值");
}

#[test]
fn gate_w_module_try_projection_runs_once_before_exports() {
    // 顶层 try/catch/finally 投影为模块初始化入口：解释器 / OVM / Node 三端日志与结果一致。
    const SOURCE: &str = r#"
const MODE = "top";

function describe(x: number): string {
    return "d" + x;
}

try {
    let seed = 1 + 2;
    console.log(MODE + ":" + describe(seed));
    if (seed === 3) {
        throw "top-boom";
    }
    console.log("never");
} catch (error) {
    console.log("caught:" + error);
} finally {
    console.log("finally:top");
}

try {
    console.log("normal-start");
} finally {
    console.log("normal-finally");
}

export function result(value: number): string {
    console.log("call:" + value);
    return "result:" + value;
}
"#;
    let program = parse(SOURCE).expect("顶层 try 门程序必须解析");
    let mut interpreter = Interpreter::new(&program).expect("顶层 try 门程序必须装载");
    let first = interpreter.call_exported("result", &[Value::Number(4.0)]).expect("result(4) 必须成功");
    let second = interpreter.call_exported("result", &[Value::Number(9.0)]).expect("result(9) 必须成功");
    assert_eq!(language_typescript::runtime::semantics::to_string(&first), "result:4");
    assert_eq!(language_typescript::runtime::semantics::to_string(&second), "result:9");
    let expected_trace = vec![
        "top:d3",
        "caught:top-boom",
        "finally:top",
        "normal-start",
        "normal-finally",
        "call:4",
        "call:9",
    ];
    assert_eq!(interpreter.trace(), expected_trace, "解释器顶层 try/finally 副作用序必须符合源码序");

    let artifact = specialize_to_odin(SOURCE, "ts.module.try").expect("顶层 try 第一投影必须成功");
    assert_eq!(artifact.module.init_function_indices.len(), 1, "顶层 try 必须生成模块初始化入口");
    let symbols: Vec<&str> = artifact.module.imports.iter().map(|import| import.symbol_name.as_str()).collect();
    assert!(symbols.contains(&"ts.module_begin"), "模块初始化边界必须登记 `ts.module_begin`: {symbols:?}");
    let missing = OdinVm::new().load(&artifact.bytes).expect_err("不注册 provider 装载必须失败闭合");
    assert!(missing.to_string().contains("ts."), "缺 provider 必须点名 ts 符号: {missing}");

    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace.clone()))]);
    let loaded = vm.load(&artifact.bytes).expect("顶层 try 产物装载必须成功");
    let vm_first = vm.run(&loaded, "result", vec![VmValue::F64(4.0)]).expect("产物 result(4) 必须成功");
    let vm_second = vm.run(&loaded, "result", vec![VmValue::F64(9.0)]).expect("产物 result(9) 必须成功");
    assert_eq!(vm_first, VmValue::String("result:4".to_string()));
    assert_eq!(vm_second, VmValue::String("result:9".to_string()));
    assert_eq!(*trace.lock().expect("trace 锁不中毒"), expected_trace, "产物顶层初始化必须只执行一次且顺序与解释器一致");

    let script = r#"
const logs = [];
console.log = (...args) => logs.push(args.join(" "));
const MODE = "top";
function describe(x) { return "d" + x; }
try {
    let seed = 1 + 2;
    console.log(MODE + ":" + describe(seed));
    if (seed === 3) { throw "top-boom"; }
    console.log("never");
} catch (error) {
    console.log("caught:" + error);
} finally {
    console.log("finally:top");
}
try {
    console.log("normal-start");
} finally {
    console.log("normal-finally");
}
function result(value) { console.log("call:" + value); return "result:" + value; }
const results = [result(4), result(9)];
process.stdout.write(JSON.stringify({ results, logs }));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_module_try.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    assert_eq!(parsed["results"], serde_json::json!(["result:4", "result:9"]), "顶层初始化后导出调用必须与 Node 一致");
    assert_eq!(parsed["logs"], serde_json::json!(expected_trace), "顶层初始化副作用序必须与 Node 一致");
    let _ = std::fs::remove_file(&path);

    // 顶层未捕获 throw：finally 仍执行，初始化边界向宿主传播结构化错误。
    const UNCAUGHT: &str = r#"
try {
    console.log("u-before");
    throw "top-unhandled";
} finally {
    console.log("u-finally");
}

export function touch(): string {
    return "ok";
}
"#;
    let program = parse(UNCAUGHT).expect("顶层未捕获 try 必须解析");
    let error = match Interpreter::new(&program) {
        Ok(_) => panic!("顶层未捕获 throw 必须失败"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("top-unhandled"), "解释器顶层未捕获 throw 必须保留原值: {error}");

    let artifact = specialize_to_odin(UNCAUGHT, "ts.module.uncaught").expect("顶层未捕获 try 第一投影必须成功");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace.clone()))]);
    let loaded = vm.load(&artifact.bytes).expect("未捕获初始化产物装载必须成功");
    let error = vm.run(&loaded, "touch", Vec::new()).expect_err("顶层未捕获 throw 必须在初始化阶段传播");
    assert!(error.to_string().contains("top-unhandled"), "OVM 顶层未捕获 throw 必须保留原值: {error}");
    assert_eq!(*trace.lock().expect("trace 锁不中毒"), vec!["u-before", "u-finally"], "顶层未捕获路径 finally 必须先执行");

    let script = r#"
const logs = [];
console.log = (...args) => logs.push(args.join(" "));
process.on("uncaughtException", (error) => {
    process.stdout.write(JSON.stringify({ logs, error: String(error) }));
});
try {
    console.log("u-before");
    throw "top-unhandled";
} finally {
    console.log("u-finally");
}
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_module_uncaught.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    assert_eq!(parsed["logs"], serde_json::json!(["u-before", "u-finally"]), "顶层未捕获路径副作用序必须与 Node 一致");
    assert_eq!(parsed["error"], "top-unhandled", "顶层未捕获 throw 值必须与 Node 一致");
    let _ = std::fs::remove_file(&path);

    // 负门：顶层 try 内的子集外构造必须结构化失败闭合，不得静默忽略。
    let top_array = parse("try { let items = [1, 2]; } catch { } export function f(): number { return 1; }").expect("顶层数组 try 必须解析");
    match language_typescript::ovm::specialize_to_odin(&top_array, "bad.top.array").expect_err("顶层 try 内数组字面量必须失败闭合") {
        SpecializeFailure::Unsupported { construct, detail } => {
            assert!(construct.contains("数组") || detail.contains("数组"), "必须点名数组字面量缺项: {construct} / {detail}");
        }
        other => panic!("期望结构化 Unsupported，得到 {other:?}"),
    }
}

#[test]
fn gate_x_module_globals_and_top_level_statements_persist() {
    // 顶层 let/var/非字面量 const 与表达式/赋值/函数调用/控制流进入同一初始化入口；模块绑定跨多次导出调用持久。
    const SOURCE: &str = r#"
let counter = 0;
let label = "m";
const BASE = 2 + 3;
var enabled = false;
let box = { value: 1 };

function step(delta: number): number {
    counter = counter + delta;
    return counter;
}

console.log(label + ":" + BASE);
counter = counter + 1;
enabled = true;

try {
    let next = step(2);
    console.log("step:" + next + ":" + enabled);
    if (next === 3) {
        throw "top-boom";
    }
    console.log("never");
} catch (error) {
    console.log("caught:" + error);
} finally {
    console.log("finally:top");
}

if (counter === 3) {
    counter = counter * 2;
}

export function read(): string {
    return label + ":" + counter + ":" + BASE + ":" + enabled;
}

export function bump(delta: number): string {
    counter = counter + delta;
    return "" + counter;
}

export function resetLabel(): string {
    label = label + "!";
    return label;
}

export function tick(): string {
    box.value = box.value + 1;
    return "tick:" + box.value;
}
"#;
    let program = parse(SOURCE).expect("顶层可变绑定门程序必须解析");
    let mut interpreter = Interpreter::new(&program).expect("顶层可变绑定门程序必须装载");
    let call = |interpreter: &mut Interpreter, name: &str, args: &[Value]| -> String {
        let value = interpreter.call_exported(name, args).expect("解释器调用必须成功");
        language_typescript::runtime::semantics::to_string(&value)
    };
    let expected_results = vec!["m:6:5:true", "10", "m!", "m!:10:5:true", "tick:2", "tick:3"];
    let expected_trace = vec!["m:5", "step:3:true", "caught:top-boom", "finally:top"];
    assert_eq!(interpreter.trace(), expected_trace, "解释器顶层执行副作用序必须符合源码序");
    let mut results = Vec::new();
    results.push(call(&mut interpreter, "read", &[]));
    results.push(call(&mut interpreter, "bump", &[Value::Number(4.0)]));
    results.push(call(&mut interpreter, "resetLabel", &[]));
    results.push(call(&mut interpreter, "read", &[]));
    results.push(call(&mut interpreter, "tick", &[]));
    results.push(call(&mut interpreter, "tick", &[]));
    assert_eq!(results, expected_results, "解释器模块绑定与导出调用结果必须一致");
    assert_eq!(interpreter.trace(), expected_trace, "解释器导出调用不得重复执行顶层初始化");

    let script = r#"
const logs = [];
console.log = (...args) => logs.push(args.join(" "));
let counter = 0;
let label = "m";
const BASE = 2 + 3;
var enabled = false;
let box = { value: 1 };
function step(delta) { counter = counter + delta; return counter; }
console.log(label + ":" + BASE);
counter = counter + 1;
enabled = true;
try {
    let next = step(2);
    console.log("step:" + next + ":" + enabled);
    if (next === 3) { throw "top-boom"; }
    console.log("never");
} catch (error) {
    console.log("caught:" + error);
} finally {
    console.log("finally:top");
}
if (counter === 3) { counter = counter * 2; }
function read() { return label + ":" + counter + ":" + BASE + ":" + enabled; }
function bump(delta) { counter = counter + delta; return "" + counter; }
function resetLabel() { label = label + "!"; return label; }
function tick() { box.value = box.value + 1; return "tick:" + box.value; }
const results = [read(), bump(4), resetLabel(), read(), tick(), tick()];
process.stdout.write(JSON.stringify({ results, logs }));
"#;
    let path = std::env::temp_dir().join("ts_ovm_node_module_globals.js");
    std::fs::write(&path, script).expect("临时 JS 必须可写");
    let output = std::process::Command::new("node").arg(&path).output().expect("Node 必须可用");
    assert!(output.status.success(), "node 执行失败: {}", String::from_utf8_lossy(&output.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("Node 输出必须是 JSON");
    assert_eq!(parsed["results"], serde_json::json!(expected_results), "解释器结果必须与 Node 一致");
    assert_eq!(parsed["logs"], serde_json::json!(expected_trace), "解释器顶层副作用序必须与 Node 一致");
    let _ = std::fs::remove_file(&path);

    let artifact = specialize_to_odin(SOURCE, "ts.module.globals").expect("顶层可变绑定第一投影必须成功");
    assert_eq!(artifact.module.init_function_indices.len(), 1, "顶层语句必须生成模块初始化入口");
    // 异常通道 2 槽 + counter/label/BASE/enabled/box 五个运行时模块绑定。
    assert_eq!(artifact.module.globals.len(), 7, "运行时模块全局槽必须完整登记");
    let symbols: Vec<&str> = artifact.module.imports.iter().map(|import| import.symbol_name.as_str()).collect();
    for required in ["ts.module_begin", "ts.module_get", "ts.module_set"] {
        assert!(symbols.contains(&required), "模块绑定同步必须使用 `{required}`: {symbols:?}");
    }
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(TsStdProvider::new(trace.clone()))]);
    let loaded = vm.load(&artifact.bytes).expect("顶层可变绑定产物装载必须成功");
    let vm_string = |vm: &mut OdinVm, name: &str, args: Vec<VmValue>| -> String {
        match vm.run(&loaded, name, args).expect("产物调用必须成功") {
            VmValue::String(text) => text,
            other => panic!("{name} 必须返回字符串，得到 {other:?}"),
        }
    };
    let mut vm_results = Vec::new();
    vm_results.push(vm_string(&mut vm, "read", Vec::new()));
    vm_results.push(vm_string(&mut vm, "bump", vec![VmValue::F64(4.0)]));
    vm_results.push(vm_string(&mut vm, "resetLabel", Vec::new()));
    vm_results.push(vm_string(&mut vm, "read", Vec::new()));
    vm_results.push(vm_string(&mut vm, "tick", Vec::new()));
    vm_results.push(vm_string(&mut vm, "tick", Vec::new()));
    assert_eq!(vm_results, expected_results, "产物模块绑定跨多次 run 必须持久且与解释器/Node 一致");
    assert_eq!(*trace.lock().expect("trace 锁不中毒"), expected_trace, "产物顶层初始化必须只执行一次且副作用序一致");

    // 负门：const 赋值、顶层 return/break、顶层初始化内子集外表达式都必须结构化失败闭合。
    let const_assign = parse("const BASE = 2 + 3; export function f(): number { BASE = 1; return BASE; }").expect("const 赋值必须解析");
    match language_typescript::ovm::specialize_to_odin(&const_assign, "bad.const.assign").expect_err("const 赋值必须失败闭合") {
        SpecializeFailure::Unsupported { construct, .. } => assert!(construct.contains("赋值"), "必须点名赋值缺项: {construct}"),
        other => panic!("期望结构化 Unsupported，得到 {other:?}"),
    }
    let top_return = parse("return 1; export function f(): number { return 1; }").expect("顶层 return 必须解析");
    match language_typescript::ovm::specialize_to_odin(&top_return, "bad.top.return").expect_err("顶层 return 必须失败闭合") {
        SpecializeFailure::UnsupportedTopLevel { construct } => assert!(construct.contains("return"), "必须点名顶层 return: {construct}"),
        other => panic!("期望结构化 UnsupportedTopLevel，得到 {other:?}"),
    }
    let top_break = parse("break; export function f(): number { return 1; }").expect("顶层 break 必须解析");
    match language_typescript::ovm::specialize_to_odin(&top_break, "bad.top.break").expect_err("顶层 break 必须失败闭合") {
        SpecializeFailure::UnsupportedTopLevel { construct } => assert!(construct.contains("break"), "必须点名顶层 break: {construct}"),
        other => panic!("期望结构化 UnsupportedTopLevel，得到 {other:?}"),
    }
    let top_array_init = parse("let items = [1, 2]; export function f(): number { return 1; }").expect("顶层数组声明必须解析");
    match language_typescript::ovm::specialize_to_odin(&top_array_init, "bad.top.array.init").expect_err("顶层数组初始化必须失败闭合") {
        SpecializeFailure::Unsupported { construct, detail } => {
            assert!(construct.contains("数组") || detail.contains("数组"), "必须点名数组字面量缺项: {construct} / {detail}");
        }
        other => panic!("期望结构化 Unsupported，得到 {other:?}"),
    }
}

#[test]
fn unsupported_construct_fails_structured() {
    // 失败闭合：动态非 number 的 `-` 无 provider 符号可走，必须结构化失败。
    let source = "export function f(a: number | string): number { return a - 1; }";
    let program = parse(source).expect("解析必须成功");
    let error = language_typescript::ovm::specialize_to_odin(&program, "bad").expect_err("必须失败闭合");
    match error {
        SpecializeFailure::Unsupported { construct, detail } => {
            assert!(construct.contains("二元"), "错误必须指出确切缺项: {construct}");
            assert!(detail.contains("number"), "错误必须说明静态类型要求: {detail}");
        }
        other => panic!("期望结构化 Unsupported，得到 {other:?}"),
    }
}
