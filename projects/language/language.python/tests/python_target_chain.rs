//! Python 私有目标派发纵切：残差程序 → 显式目标计划 → OVM `.odin` 产物。
//!
//! 覆盖：常量/算术/分支/while 循环/比较链/短路/`print` 副作用与解释器、残差
//! 执行器的逐输入差分；BigInt 计划保留与 OVM 载体失败闭合；不支持残差构造的
//! 结构化拒绝；provider 缺席装载失败；无 Valkyrie / 其它语言依赖。

use std::sync::{Arc, Mutex};

use interpreter_vm_ovm::{OdinVm, Value as VmValue};
use language_python::compiler::{
    provider::PythonOvmProvider,
    residual::run_residual_function,
    runtime::{BigInt, PythonValue, run_function},
    specialize::specialize_source,
    target::{
        PYTHON_PROVIDER_SYMBOLS, PythonOvmArtifact, PythonTarget, PythonTargetArtifact, PythonTargetConst, PythonTargetOp,
        TargetDispatchFailure, build_target_plan, dispatch_residual, dispatch_residual_to_ovm, lower_plan_to_ovm, specialize_to_ovm,
    },
};

const GATE_SOURCE: &str = r#"
def score(n, flag):
    base = 0
    if flag:
        base = n // 2
    else:
        base = n * 3
    print("base", base)
    i = 0
    total = 0
    while i < 3:
        i = i + 1
        if i == 2:
            continue
        total = total + base
        if total > 100:
            break
    print("total", total)
    return total + base

def short_circuit(flag, a, b):
    chosen = (flag and a) or b
    return chosen

def between(x, lo, hi):
    return lo <= x and x < hi

def unary(n):
    return -n + (not n) + (n % 3) + (n ** 2)

def invert(n):
    return ~n

def ratio(a, b):
    return a / b
"#;

fn run_ovm(
    artifact: &PythonOvmArtifact,
    entry: &str,
    args: Vec<VmValue>,
) -> Result<(VmValue, Vec<String>), interpreter_vm_ovm::OdinRuntimeError> {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut vm = OdinVm::with_providers(vec![Arc::new(PythonOvmProvider::new(trace.clone()))]);
    let loaded = vm.load(&artifact.bytes)?;
    let value = vm.run(&loaded, entry, args)?;
    let lines = trace.lock().expect("trace 锁不中毒").clone();
    Ok((value, lines))
}

fn vm_repr(value: &VmValue) -> String {
    match value {
        VmValue::Null => "None".to_string(),
        VmValue::Bool(flag) => if *flag { "True" } else { "False" }.to_string(),
        VmValue::I32(number) => number.to_string(),
        VmValue::I64(number) => number.to_string(),
        VmValue::F64(number) => format!("{number}"),
        VmValue::String(text) => format!("'{text}'"),
        other => panic!("目标返回了非标量载体: {other:?}"),
    }
}

fn assert_three_way(
    source: &str,
    artifact: &PythonOvmArtifact,
    entry: &str,
    python_args: Vec<PythonValue>,
    vm_args: Vec<VmValue>,
) -> (String, Vec<String>) {
    let residual = specialize_source(source).expect("源码必须可残差化");
    let (residual_value, residual_output) = run_residual_function(&residual, entry, python_args.clone()).expect("残差执行必须成功");
    let (interpreted_value, interpreted_output) = run_function(source, entry, python_args).expect("解释器执行必须成功");
    assert_eq!(residual_value.repr(), interpreted_value.repr(), "残差结果必须与解释器一致");
    assert_eq!(residual_output, interpreted_output, "残差副作用必须与解释器一致");

    let (vm_value, vm_output) = run_ovm(artifact, entry, vm_args).expect("OVM 产物执行必须成功");
    let rendered = vm_repr(&vm_value);
    assert_eq!(rendered, interpreted_value.repr(), "OVM 结果必须与解释器一致");
    assert_eq!(vm_output, interpreted_output, "OVM print 副作用序必须与解释器一致");
    (rendered, vm_output)
}

#[test]
fn python_target_dispatch_plan_and_ovm_match_interpreter() {
    let residual = specialize_source(GATE_SOURCE).expect("门程序必须可特化");
    let plan = build_target_plan(&residual).expect("常量/算术/分支/循环/print 必须可降为显式计划");
    assert_eq!(plan.effects, residual.effects, "计划副作用账本必须与残差账本同序");
    assert_eq!(plan.functions.len(), residual.functions.len());
    let score_plan = plan.functions.iter().find(|function| function.name == "score").expect("score 计划必须存在");
    assert!(
        score_plan.body.iter().any(|op| matches!(op, PythonTargetOp::Print { arity: 2 })),
        "print 副作用必须显式进入计划: {:?}",
        score_plan.body
    );
    assert!(
        score_plan.body.iter().any(|op| matches!(op, PythonTargetOp::JumpIfFalse(_))),
        "分支/循环必须显式留下条件跳转: {:?}",
        score_plan.body
    );
    assert!(score_plan.body.iter().any(|op| matches!(op, PythonTargetOp::Truthy)), "Python 动态真值必须显式进入计划: {:?}", score_plan.body);

    let artifact = match dispatch_residual(&residual, PythonTarget::Ovm, "py.gate").expect("目标派发必须成功") {
        PythonTargetArtifact::Ovm(artifact) => artifact,
    };
    let imported: Vec<&str> = artifact.module.imports.iter().map(|import| import.symbol_name.as_str()).collect();
    for required in ["py.print", "py.truthy", "py.floor_div", "py.lt", "py.eq", "py.gt"] {
        assert!(imported.contains(&required), "OVM 导入必须声明 `{required}`: {imported:?}");
    }
    for symbol in &artifact.module.imports {
        assert_eq!(symbol.module_name, "odin.host", "Python 目标只经 `odin.host` 声明宿主能力");
    }

    let cases: [(i64, bool, &str, Vec<&str>); 3] = [
        (9, true, "12", vec!["base 4", "total 8"]),
        (-9, true, "-15", vec!["base -5", "total -10"]),
        (20, false, "180", vec!["base 60", "total 120"]),
    ];
    for (n, flag, expected, expected_lines) in cases {
        let (rendered, lines) = assert_three_way(
            GATE_SOURCE,
            &artifact,
            "score",
            vec![PythonValue::int(n), PythonValue::Bool(flag)],
            vec![VmValue::I64(n), VmValue::Bool(flag)],
        );
        assert_eq!(rendered, expected);
        assert_eq!(lines, expected_lines);
    }
}

#[test]
fn python_target_dispatch_semantics_for_short_circuit_compare_and_unary() {
    let residual = specialize_source(GATE_SOURCE).expect("门程序必须可特化");
    let artifact = dispatch_residual_to_ovm(&residual, "py.semantics").expect("目标派发必须成功");

    let choose_cases: [(VmValue, VmValue, VmValue, &str); 5] = [
        (VmValue::Bool(true), VmValue::I64(7), VmValue::I64(9), "7"),
        (VmValue::Bool(false), VmValue::I64(7), VmValue::I64(9), "9"),
        (VmValue::I64(0), VmValue::I64(7), VmValue::I64(9), "9"),
        (VmValue::I64(2), VmValue::I64(0), VmValue::I64(9), "9"),
        (VmValue::I64(2), VmValue::I64(5), VmValue::I64(9), "5"),
    ];
    for (flag, a, b, expected) in choose_cases {
        let flag_py = match &flag {
            VmValue::Bool(value) => PythonValue::Bool(*value),
            VmValue::I64(value) => PythonValue::int(*value),
            other => panic!("意外 flag: {other:?}"),
        };
        let a_py = match &a {
            VmValue::I64(value) => PythonValue::int(*value),
            other => panic!("意外 a: {other:?}"),
        };
        let b_py = match &b {
            VmValue::I64(value) => PythonValue::int(*value),
            other => panic!("意外 b: {other:?}"),
        };
        let (rendered, _) = assert_three_way(GATE_SOURCE, &artifact, "short_circuit", vec![flag_py, a_py, b_py], vec![flag, a, b]);
        assert_eq!(rendered, expected, "`and`/`or` 必须返回操作数本身并保持 Python 真值");
    }

    let between_cases: [(i64, i64, i64, bool); 4] = [(3, 3, 5, true), (5, 3, 5, false), (2, 3, 5, false), (-1, -2, 0, true)];
    for (x, lo, hi, expected) in between_cases {
        let (rendered, _) = assert_three_way(
            GATE_SOURCE,
            &artifact,
            "between",
            vec![PythonValue::int(x), PythonValue::int(lo), PythonValue::int(hi)],
            vec![VmValue::I64(x), VmValue::I64(lo), VmValue::I64(hi)],
        );
        assert_eq!(rendered, if expected { "True" } else { "False" }, "比较与 `and` 必须按 Python 真值语义求值: between({x}, {lo}, {hi})");
    }

    for (n, expected) in [(4, "13"), (-1, "4"), (0, "1")] {
        let (rendered, _) = assert_three_way(GATE_SOURCE, &artifact, "unary", vec![PythonValue::int(n)], vec![VmValue::I64(n)]);
        assert_eq!(rendered, expected, "一元运算/地板模/幂必须保持 Python 语义");
    }

    for (n, expected) in [(4, "-5"), (-1, "0")] {
        let (rendered, _) = assert_three_way(GATE_SOURCE, &artifact, "invert", vec![PythonValue::int(n)], vec![VmValue::I64(n)]);
        assert_eq!(rendered, expected, "`~` 必须保持 Python 取反语义");
    }

    for (a, b, expected) in [(4, 2, "2"), (-1, 2, "-0.5")] {
        let (rendered, _) = assert_three_way(
            GATE_SOURCE,
            &artifact,
            "ratio",
            vec![PythonValue::int(a), PythonValue::int(b)],
            vec![VmValue::I64(a), VmValue::I64(b)],
        );
        assert_eq!(rendered, expected, "`/` 必须保持浮点真除语义");
    }
}

#[test]
fn python_target_dispatch_preserves_bigint_in_plan_and_fails_closed_at_ovm_carrier() {
    const SOURCE: &str = "def huge():\n    return 10 ** 30\n";
    let residual = specialize_source(SOURCE).expect("已知大整数必须可特化");
    let plan = build_target_plan(&residual).expect("BigInt 计划必须保留常量而非伪造");
    let huge = BigInt::parse_bytes(b"1000000000000000000000000000000", 10).expect("大整数常量");
    assert!(
        plan.functions[0].body.iter().any(|op| matches!(op, PythonTargetOp::Const(PythonTargetConst::Int(value)) if value == &huge)),
        "Python 私有计划必须保留 BigInt 常量: {:?}",
        plan.functions[0].body
    );
    let failure = lower_plan_to_ovm(&plan, "py.huge").expect_err("超出 i64 的 BigInt 必须结构化失败闭合");
    match &failure {
        TargetDispatchFailure::Carrier { construct, detail } => {
            assert!(construct.contains("integer"), "缺项必须点名整数常量: {construct}");
            assert!(detail.contains("1000000000000000000000000000000"), "错误必须保留原 BigInt 值: {detail}");
            assert!(detail.contains("i64"), "错误必须点名载体限制: {detail}");
        }
        other => panic!("期望结构化 Carrier 失败，得到 {other:?}"),
    }
    let direct = dispatch_residual_to_ovm(&residual, "py.huge").expect_err("直接派发同样必须失败闭合");
    assert_eq!(failure, direct);

    const BUMP: &str = "def bump(a):\n    return a + 1\n";
    let bump_residual = specialize_source(BUMP).expect("动态加法必须可特化");
    let bump_plan = build_target_plan(&bump_residual).expect("动态加法必须可计划");
    assert!(
        bump_plan.functions[0].body.iter().any(|op| matches!(op, PythonTargetOp::Binary(_))),
        "未知输入算术必须保留为目标操作: {:?}",
        bump_plan.functions[0].body
    );
    let bump_artifact = dispatch_residual_to_ovm(&bump_residual, "py.bump").expect("i64 输入域目标派发必须成功");
    let error = run_ovm(&bump_artifact, "bump", vec![VmValue::I64(i64::MAX)]).expect_err("运行时溢出必须结构化失败闭合");
    let message = error.to_string();
    assert!(message.contains("BigInt"), "运行时溢出必须保留 BigInt 语义诊断: {message}");
    assert!(message.contains("9223372036854775808"), "错误必须点名实际结果: {message}");
    assert!(message.contains("i64"), "错误必须点名 OVM 载体限制: {message}");

    let exact =
        run_residual_function(&bump_residual, "bump", vec![PythonValue::Int(BigInt::from(i64::MAX))]).expect("残差执行器必须保持任意精度");
    assert_eq!(exact.0.repr(), "9223372036854775808", "目标失败闭合不得反向污染语言语义");
}

#[test]
fn python_target_dispatch_rejects_unsupported_residual_constructs_structurally() {
    fn expect_unsupported(source: &str, expected: &str) {
        let residual = specialize_source(source).expect("构造必须能先通过语言残差化");
        let error = dispatch_residual_to_ovm(&residual, "py.bad").expect_err("目标派发必须失败闭合");
        match &error {
            TargetDispatchFailure::Unsupported { construct, detail } => {
                assert!(construct.contains(expected), "失败必须点名 `{expected}`: construct={construct:?} detail={detail:?}");
            }
            other => panic!("期望结构化 Unsupported，得到 {other:?}"),
        }
    }

    expect_unsupported("def total(n):\n    out = 0\n    for i in range(n):\n        out = out + i\n    return out\n", "for");
    expect_unsupported("def items(seed):\n    return [seed, seed + 1]\n", "list");
    expect_unsupported(
        "class Counter:\n    def __init__(self, start):\n        self.value = start\n\ndef use(seed):\n    return Counter(seed).value\n",
        "class",
    );
    expect_unsupported(
        "def guarded(mode):\n    try:\n        if mode == 0:\n            raise ValueError(\"zero\")\n        return 1\n    except ValueError:\n        return 2\n",
        "try",
    );
    expect_unsupported("def size(items):\n    return len(items)\n", "builtin call");

    let error = specialize_to_ovm("print(1)\ndef f():\n    return 1\n", "py.bad").expect_err("顶层语句必须在特化边界失败");
    assert!(matches!(error, TargetDispatchFailure::Specialize(_)), "前端特化失败必须保留为结构化 Specialize 失败: {error:?}");
}

#[test]
fn python_target_dispatch_requires_registered_provider_and_stays_language_private() {
    const SOURCE: &str = "def add(a, b):\n    return a + b\n";
    let artifact = specialize_to_ovm(SOURCE, "py.add").expect("标量加法目标派发必须成功");
    let error = OdinVm::new().load(&artifact.bytes).expect_err("未注册 Python provider 必须装载失败闭合");
    let message = error.to_string();
    assert!(message.contains("unknown host import"), "缺失 provider 必须点名未知宿主导入: {message}");
    assert!(message.contains("py."), "失败必须指向确切 `py.*` 缺项: {message}");

    let provider = PythonOvmProvider::new(Arc::new(Mutex::new(Vec::new())));
    use interpreter_vm_ovm::host::HostProvider;
    for symbol in PYTHON_PROVIDER_SYMBOLS {
        assert!(provider.resolve("odin.host", symbol).is_some(), "Python provider 必须实现声明的符号 `{symbol}`");
    }
    assert!(provider.resolve("odin.host", "missing.symbol").is_none());
    assert!(provider.resolve("other.module", "py.add").is_none());

    let crate_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut haystack = String::new();
    for relative in ["Cargo.toml", "src/lib.rs", "src/compiler/mod.rs", "src/compiler/target.rs", "src/compiler/provider.rs"] {
        let path = crate_root.join(relative);
        haystack.push_str(&std::fs::read_to_string(&path).expect("源码必须可读"));
        haystack.push('\n');
    }
    for forbidden in [
        "language.valkyrie",
        "language-valkyrie",
        "language.lua",
        "language-lua",
        "language.typescript",
        "language-typescript",
        "TargetExecutionPlan",
        "ExecutableFunction",
        "FragmentSubmission",
    ] {
        assert!(!haystack.contains(forbidden), "Python 目标派发不得依赖 `{forbidden}`");
    }
}
