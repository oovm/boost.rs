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
    runtime::{BigInt, PythonError, PythonValue, run_function},
    specialize::specialize_source,
    target::{
        PYTHON_PROVIDER_SYMBOLS, PythonOvmArtifact, PythonTarget, PythonTargetArtifact, PythonTargetBuiltin, PythonTargetConst, PythonTargetOp,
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

const RANGE_SOURCE: &str = r#"
def sum_to(n):
    total = 0
    for i in range(n):
        total = total + i
    return total

def custom_bounds(start, stop, step):
    total = 0
    count = 0
    for i in range(start, stop, step):
        total = total + i
        count = count + 1
    return total * 100 + count

def control(n):
    total = 0
    for i in range(n):
        if i == 2:
            continue
        if i == 5:
            break
        total = total + i * 10
    return total

def empty_keeps(n):
    last = 99
    for i in range(n):
        last = i
    return last

def nested(n):
    total = 0
    for i in range(n):
        for j in range(i):
            total = total + i * 10 + j
    return total

def with_print(n):
    total = 0
    for i in range(n):
        total = total + i
        print("i", i, "total", total)
    print("done", total)
    return total

def mutated_bounds(n):
    total = 0
    for i in range(n):
        total = total + i
        n = 0
    return total

def expr_bounds(n):
    total = 0
    for i in range(n - 2, n * 2, 2):
        total = total + i
    return total

def bool_range(flag):
    total = 0
    for i in range(flag):
        total = total + i + 1
    return total
"#;

#[test]
fn python_target_dispatch_for_range_matches_interpreter() {
    let residual = specialize_source(RANGE_SOURCE).expect("range 门程序必须可特化");
    let plan = build_target_plan(&residual).expect("for ... in range(...) 必须可降为显式计划");
    assert_eq!(plan.effects, residual.effects, "range 计划副作用账本必须与残差账本同序");
    let with_print = plan.functions.iter().find(|function| function.name == "with_print").expect("with_print 计划必须存在");
    assert!(with_print.body.iter().any(|op| matches!(op, PythonTargetOp::RangeHasNext)), "range 条件必须显式进入计划: {:?}", with_print.body);
    assert!(with_print.body.iter().any(|op| matches!(op, PythonTargetOp::RangeNext)), "range 步进必须显式进入计划: {:?}", with_print.body);

    let artifact = dispatch_residual_to_ovm(&residual, "py.range").expect("range 目标派发必须成功");
    let imported: Vec<&str> = artifact.module.imports.iter().map(|import| import.symbol_name.as_str()).collect();
    for required in ["py.range_arg", "py.range_step_arg", "py.range_has_next", "py.range_next"] {
        assert!(imported.contains(&required), "range OVM 导入必须声明 `{required}`: {imported:?}");
    }

    for (n, expected) in [(6, "15"), (0, "0"), (-3, "0"), (1, "0")] {
        let (rendered, _) = assert_three_way(RANGE_SOURCE, &artifact, "sum_to", vec![PythonValue::int(n)], vec![VmValue::I64(n)]);
        assert_eq!(rendered, expected, "range(n) 未知输入必须保持空区间与求和语义: n={n}");
    }

    let bound_cases: [(i64, i64, i64, &str); 6] =
        [(1, 10, 2, "2505"), (10, 1, -3, "2103"), (5, 5, 1, "0"), (0, 5, -1, "0"), (-5, 5, 3, "-196"), (5, -5, -4, "303")];
    for (start, stop, step, expected) in bound_cases {
        let (rendered, _) = assert_three_way(
            RANGE_SOURCE,
            &artifact,
            "custom_bounds",
            vec![PythonValue::int(start), PythonValue::int(stop), PythonValue::int(step)],
            vec![VmValue::I64(start), VmValue::I64(stop), VmValue::I64(step)],
        );
        assert_eq!(rendered, expected, "range({start}, {stop}, {step}) 必须保持三参/负步长/空区间语义");
    }

    for (n, expected) in [(8, "80"), (3, "10"), (0, "0")] {
        let (rendered, _) = assert_three_way(RANGE_SOURCE, &artifact, "control", vec![PythonValue::int(n)], vec![VmValue::I64(n)]);
        assert_eq!(rendered, expected, "range 体内 continue/break 必须跳到正确位置: n={n}");
    }

    for (n, expected) in [(0, "99"), (-2, "99"), (3, "2")] {
        let (rendered, _) = assert_three_way(RANGE_SOURCE, &artifact, "empty_keeps", vec![PythonValue::int(n)], vec![VmValue::I64(n)]);
        assert_eq!(rendered, expected, "空 range 不得覆盖既有循环变量: n={n}");
    }

    let (rendered, _) = assert_three_way(RANGE_SOURCE, &artifact, "nested", vec![PythonValue::int(4)], vec![VmValue::I64(4)]);
    assert_eq!(rendered, "144", "嵌套 range 循环必须保持内层独立迭代状态");

    let (rendered, lines) = assert_three_way(RANGE_SOURCE, &artifact, "with_print", vec![PythonValue::int(3)], vec![VmValue::I64(3)]);
    assert_eq!(rendered, "3");
    assert_eq!(lines, vec!["i 0 total 0", "i 1 total 1", "i 2 total 3", "done 3"], "range 内 print 副作用序必须一致");

    for (n, expected) in [(4, "6"), (0, "0")] {
        let (rendered, _) = assert_three_way(RANGE_SOURCE, &artifact, "mutated_bounds", vec![PythonValue::int(n)], vec![VmValue::I64(n)]);
        assert_eq!(rendered, expected, "range 上界必须在进入循环前求值一次: n={n}");
    }

    for (n, expected) in [(3, "9"), (2, "2"), (0, "-2")] {
        let (rendered, _) = assert_three_way(RANGE_SOURCE, &artifact, "expr_bounds", vec![PythonValue::int(n)], vec![VmValue::I64(n)]);
        assert_eq!(rendered, expected, "range 表达式实参必须按源码序求值一次: n={n}");
    }

    for (flag, expected) in [(true, "1"), (false, "0")] {
        let (rendered, _) = assert_three_way(RANGE_SOURCE, &artifact, "bool_range", vec![PythonValue::Bool(flag)], vec![VmValue::Bool(flag)]);
        assert_eq!(rendered, expected, "range(bool) 必须按 Python 整数语义规范化: flag={flag}");
    }
}

#[test]
fn python_target_dispatch_for_range_fails_closed_on_bad_range_and_carrier() {
    const SOURCE: &str = r#"
def step_zero(step):
    total = 0
    for i in range(0, 5, step):
        total = total + i
    return total

def bad_arg(value):
    total = 0
    for i in range(value):
        total = total + i
    return total
"#;
    let residual = specialize_source(SOURCE).expect("range 失败门程序必须可特化");
    let artifact = dispatch_residual_to_ovm(&residual, "py.range.bad").expect("range 失败门程序必须可派发");
    let residual_error = run_residual_function(&residual, "step_zero", vec![PythonValue::int(0)]).expect_err("残差 range 步长为零必须失败");
    assert!(
        matches!(residual_error, PythonError::Raised { ref kind, .. } if kind == "ValueError"),
        "残差 range 步长为零必须保留 ValueError: {residual_error:?}"
    );
    let interpreted_error = run_function(SOURCE, "step_zero", vec![PythonValue::int(0)]).expect_err("解释器 range 步长为零必须失败");
    assert!(
        matches!(interpreted_error, PythonError::Raised { ref kind, .. } if kind == "ValueError"),
        "解释器 range 步长为零必须保留 ValueError: {interpreted_error:?}"
    );
    let error = run_ovm(&artifact, "step_zero", vec![VmValue::I64(0)]).expect_err("range 步长为零必须结构化失败");
    let message = error.to_string();
    assert!(message.contains("range() arg 3 must not be zero"), "步长为零错误必须保留 Python 诊断: {message}");
    assert!(message.contains("py.range_step_arg"), "错误必须点名 provider 符号: {message}");

    let residual_error = run_residual_function(&residual, "bad_arg", vec![PythonValue::Float(2.0)]).expect_err("残差非整数 range 实参必须失败");
    assert!(
        matches!(residual_error, PythonError::Raised { ref kind, .. } if kind == "TypeError"),
        "残差非整数 range 实参必须保留 TypeError: {residual_error:?}"
    );
    let interpreted_error = run_function(SOURCE, "bad_arg", vec![PythonValue::Float(2.0)]).expect_err("解释器非整数 range 实参必须失败");
    assert!(
        matches!(interpreted_error, PythonError::Raised { ref kind, .. } if kind == "TypeError"),
        "解释器非整数 range 实参必须保留 TypeError: {interpreted_error:?}"
    );
    let error = run_ovm(&artifact, "bad_arg", vec![VmValue::F64(2.0)]).expect_err("非整数 range 实参必须结构化失败");
    let message = error.to_string();
    assert!(message.contains("py.range_arg"), "错误必须点名 provider 符号: {message}");
    assert!(message.contains("f64"), "错误必须点名非法载体类型: {message}");

    let huge = specialize_to_ovm(
        "def huge_range():\n    total = 0\n    for i in range(10 ** 30):\n        total = total + i\n    return total\n",
        "py.range.huge",
    )
    .expect_err("超出 i64 的 range 上界必须结构化失败闭合");
    match &huge {
        TargetDispatchFailure::Carrier { detail, .. } => {
            assert!(detail.contains("1000000000000000000000000000000"), "错误必须保留原 BigInt 上界: {detail}");
            assert!(detail.contains("i64"), "错误必须点名 OVM 载体限制: {detail}");
        }
        other => panic!("期望结构化 Carrier 失败，得到 {other:?}"),
    }

    let overflow = specialize_to_ovm(
        "def overflow_range():\n    total = 0\n    for i in range(9223372036854775806, 9223372036854775807, 2):\n        total = total + i\n    return total\n",
        "py.range.overflow",
    )
    .expect("静态范围在 i64 常量域内必须可派发");
    let error = run_ovm(&overflow, "overflow_range", vec![]).expect_err("range 步进越过 i64 载体必须结构化失败");
    let message = error.to_string();
    assert!(message.contains("py.range_next"), "错误必须点名 range 步进 provider: {message}");
    assert!(message.contains("i64"), "错误必须点名 i64 载体限制: {message}");
}

const BUILTIN_SOURCE: &str = r#"
def length(text):
    return len(text)

def truth(value):
    return bool(value)

def as_int(value):
    return int(value)

def as_str(value):
    return str(value)

def absolute(value):
    return abs(value)

def smallest(a, b, c):
    return min(a, b, c)

def largest(a, b, c):
    return max(a, b, c)

def combined(n, text):
    total = abs(n) + int(text)
    return total

def constants():
    return min(3, 1, 2) + abs(-4) + int("7") + len("héllo") + bool("")

def zero_bool():
    return bool()

def zero_int():
    return int()

def zero_str():
    return str()

def zero_len():
    return len(str())
"#;

#[test]
fn python_target_dispatch_builtins_match_interpreter() {
    let residual = specialize_source(BUILTIN_SOURCE).expect("内建门程序必须可特化");
    let plan = build_target_plan(&residual).expect("标量内建必须可降为显式计划");
    assert_eq!(plan.effects, residual.effects);
    for (function_name, expected) in [
        ("length", PythonTargetBuiltin::Len),
        ("truth", PythonTargetBuiltin::Bool),
        ("as_int", PythonTargetBuiltin::Int),
        ("as_str", PythonTargetBuiltin::Str),
        ("absolute", PythonTargetBuiltin::Abs),
        ("smallest", PythonTargetBuiltin::Min),
        ("largest", PythonTargetBuiltin::Max),
    ] {
        let function = plan.functions.iter().find(|function| function.name == function_name).expect("内建计划函数必须存在");
        assert!(
            function.body.iter().any(|op| matches!(op, PythonTargetOp::Builtin { builtin, .. } if *builtin == expected)),
            "`{function_name}` 计划必须包含 {expected:?}: {:?}",
            function.body
        );
    }
    let artifact = dispatch_residual_to_ovm(&residual, "py.builtins").expect("标量内建目标派发必须成功");
    let imported: Vec<&str> = artifact.module.imports.iter().map(|import| import.symbol_name.as_str()).collect();
    for required in ["py.len", "py.bool", "py.int", "py.str", "py.abs", "py.min", "py.max"] {
        assert!(imported.contains(&required), "OVM 导入必须声明 `{required}`: {imported:?}");
    }

    for (text, expected) in [("héllo", "5"), ("abc", "3"), ("", "0")] {
        let (rendered, _) = assert_three_way(
            BUILTIN_SOURCE,
            &artifact,
            "length",
            vec![PythonValue::Str(text.to_string())],
            vec![VmValue::String(text.to_string())],
        );
        assert_eq!(rendered, expected, "len(str) 必须按 Python 码点计数: {text:?}");
    }

    let truth_cases: Vec<(PythonValue, VmValue, &str)> = vec![
        (PythonValue::int(0), VmValue::I64(0), "False"),
        (PythonValue::int(-3), VmValue::I64(-3), "True"),
        (PythonValue::Bool(false), VmValue::Bool(false), "False"),
        (PythonValue::Bool(true), VmValue::Bool(true), "True"),
        (PythonValue::Str(String::new()), VmValue::String(String::new()), "False"),
        (PythonValue::Str("x".to_string()), VmValue::String("x".to_string()), "True"),
        (PythonValue::None, VmValue::Null, "False"),
        (PythonValue::Float(0.0), VmValue::F64(0.0), "False"),
        (PythonValue::Float(-0.5), VmValue::F64(-0.5), "True"),
    ];
    for (python_arg, vm_arg, expected) in truth_cases {
        let (rendered, _) = assert_three_way(BUILTIN_SOURCE, &artifact, "truth", vec![python_arg], vec![vm_arg]);
        assert_eq!(rendered, expected, "bool() 必须保持 Python 真值语义");
    }

    let int_cases: Vec<(PythonValue, VmValue, &str)> = vec![
        (PythonValue::int(42), VmValue::I64(42), "42"),
        (PythonValue::Bool(true), VmValue::Bool(true), "1"),
        (PythonValue::Bool(false), VmValue::Bool(false), "0"),
        (PythonValue::Float(3.9), VmValue::F64(3.9), "3"),
        (PythonValue::Float(-3.9), VmValue::F64(-3.9), "-3"),
        (PythonValue::Str("  -42 ".to_string()), VmValue::String("  -42 ".to_string()), "-42"),
        (PythonValue::Str("+7".to_string()), VmValue::String("+7".to_string()), "7"),
        (PythonValue::Str("00012".to_string()), VmValue::String("00012".to_string()), "12"),
    ];
    for (python_arg, vm_arg, expected) in int_cases {
        let (rendered, _) = assert_three_way(BUILTIN_SOURCE, &artifact, "as_int", vec![python_arg], vec![vm_arg]);
        assert_eq!(rendered, expected, "int() 必须保持 bool/float/str 转换边界");
    }

    let str_cases: Vec<(PythonValue, VmValue, &str)> = vec![
        (PythonValue::int(-7), VmValue::I64(-7), "'-7'"),
        (PythonValue::Bool(true), VmValue::Bool(true), "'True'"),
        (PythonValue::None, VmValue::Null, "'None'"),
        (PythonValue::Str("hi".to_string()), VmValue::String("hi".to_string()), "'hi'"),
        (PythonValue::Float(-0.5), VmValue::F64(-0.5), "'-0.5'"),
    ];
    for (python_arg, vm_arg, expected) in str_cases {
        let (rendered, _) = assert_three_way(BUILTIN_SOURCE, &artifact, "as_str", vec![python_arg], vec![vm_arg]);
        assert_eq!(rendered, expected, "str() 必须保持 Python display 语义");
    }

    let abs_cases: Vec<(PythonValue, VmValue, &str)> = vec![
        (PythonValue::int(-5), VmValue::I64(-5), "5"),
        (PythonValue::int(0), VmValue::I64(0), "0"),
        (PythonValue::Bool(true), VmValue::Bool(true), "1"),
        (PythonValue::Float(-2.5), VmValue::F64(-2.5), "2.5"),
    ];
    for (python_arg, vm_arg, expected) in abs_cases {
        let (rendered, _) = assert_three_way(BUILTIN_SOURCE, &artifact, "absolute", vec![python_arg], vec![vm_arg]);
        assert_eq!(rendered, expected, "abs() 必须保持 int/bool/float 语义");
    }

    let order_cases: Vec<[(&str, PythonValue, VmValue); 3]> = vec![
        [
            ("int", PythonValue::int(5), VmValue::I64(5)),
            ("int", PythonValue::int(2), VmValue::I64(2)),
            ("int", PythonValue::int(8), VmValue::I64(8)),
        ],
        [
            ("int", PythonValue::int(-5), VmValue::I64(-5)),
            ("int", PythonValue::int(-2), VmValue::I64(-2)),
            ("int", PythonValue::int(-8), VmValue::I64(-8)),
        ],
        [
            ("bool_int", PythonValue::Bool(true), VmValue::Bool(true)),
            ("int", PythonValue::int(5), VmValue::I64(5)),
            ("int", PythonValue::int(2), VmValue::I64(2)),
        ],
        [
            ("bool_int", PythonValue::Bool(false), VmValue::Bool(false)),
            ("int", PythonValue::int(-1), VmValue::I64(-1)),
            ("int", PythonValue::int(-2), VmValue::I64(-2)),
        ],
        [
            ("str", PythonValue::Str("pear".to_string()), VmValue::String("pear".to_string())),
            ("str", PythonValue::Str("apple".to_string()), VmValue::String("apple".to_string())),
            ("str", PythonValue::Str("banana".to_string()), VmValue::String("banana".to_string())),
        ],
    ];
    let expected_min = ["2", "-8", "True", "-2", "'apple'"];
    let expected_max = ["8", "-2", "5", "False", "'pear'"];
    for (index, triple) in order_cases.into_iter().enumerate() {
        let [a, b, c] = triple;
        let python_args = vec![a.1, b.1, c.1];
        let vm_args = vec![a.2, b.2, c.2];
        let (min_rendered, _) = assert_three_way(BUILTIN_SOURCE, &artifact, "smallest", python_args.clone(), vm_args.clone());
        assert_eq!(min_rendered, expected_min[index], "min() 必须保持 Python 比较与返回原值语义");
        let (max_rendered, _) = assert_three_way(BUILTIN_SOURCE, &artifact, "largest", python_args, vm_args);
        assert_eq!(max_rendered, expected_max[index], "max() 必须保持 Python 比较与返回原值语义");
    }

    for (n, text, expected) in [(-7, " 12 ", "19"), (3, "-4", "-1")] {
        let (rendered, _) = assert_three_way(
            BUILTIN_SOURCE,
            &artifact,
            "combined",
            vec![PythonValue::int(n), PythonValue::Str(text.to_string())],
            vec![VmValue::I64(n), VmValue::String(text.to_string())],
        );
        assert_eq!(rendered, expected, "内建嵌套组合必须保持求值与语义");
    }

    for (entry, expected) in [("constants", "17"), ("zero_bool", "False"), ("zero_int", "0"), ("zero_str", "''"), ("zero_len", "0")] {
        let (rendered, _) = assert_three_way(BUILTIN_SOURCE, &artifact, entry, vec![], vec![]);
        assert_eq!(rendered, expected, "已知常量与零参内建必须折叠/求值一致: {entry}");
    }
}

#[test]
fn python_target_dispatch_builtins_fail_closed() {
    const SOURCE: &str = r#"
def length(value):
    return len(value)

def as_int(value):
    return int(value)

def absolute(value):
    return abs(value)

def smallest(a, b):
    return min(a, b)
"#;
    let residual = specialize_source(SOURCE).expect("内建失败门程序必须可特化");
    let artifact = dispatch_residual_to_ovm(&residual, "py.builtins.bad").expect("内建失败门程序必须可派发");

    let residual_error = run_residual_function(&residual, "length", vec![PythonValue::int(7)]).expect_err("残差 len 不支持 int 必须失败");
    let interpreted_error = run_function(SOURCE, "length", vec![PythonValue::int(7)]).expect_err("解释器 len 不支持 int 必须失败");
    assert!(residual_error.to_string().contains("len 不支持"), "{residual_error}");
    assert!(interpreted_error.to_string().contains("len 不支持"), "{interpreted_error}");
    let error = run_ovm(&artifact, "length", vec![VmValue::I64(7)]).expect_err("OVM len 不支持 int 必须失败闭合");
    assert!(error.to_string().contains("len 不支持"), "{error}");

    let residual_error =
        run_residual_function(&residual, "as_int", vec![PythonValue::Str("12x".to_string())]).expect_err("残差 int 非法字面量必须失败");
    assert!(matches!(residual_error, PythonError::Raised { ref kind, .. } if kind == "ValueError"), "{residual_error:?}");
    let interpreted_error =
        run_function(SOURCE, "as_int", vec![PythonValue::Str("12x".to_string())]).expect_err("解释器 int 非法字面量必须失败");
    assert!(matches!(interpreted_error, PythonError::Raised { ref kind, .. } if kind == "ValueError"), "{interpreted_error:?}");
    let error = run_ovm(&artifact, "as_int", vec![VmValue::String("12x".to_string())]).expect_err("OVM int 非法字面量必须失败闭合");
    let message = error.to_string();
    assert!(message.contains("ValueError"), "错误必须保留 ValueError 语义: {message}");
    assert!(message.contains("invalid literal for int()"), "错误必须保留转换诊断: {message}");

    let residual_error = run_residual_function(&residual, "as_int", vec![PythonValue::None]).expect_err("残差 int(None) 必须失败");
    assert!(matches!(residual_error, PythonError::Raised { ref kind, .. } if kind == "TypeError"), "{residual_error:?}");
    let error = run_ovm(&artifact, "as_int", vec![VmValue::Null]).expect_err("OVM int(None) 必须失败闭合");
    let message = error.to_string();
    assert!(message.contains("TypeError"), "错误必须保留 TypeError 语义: {message}");
    assert!(message.contains("int() argument"), "错误必须点名 int 参数类型诊断: {message}");

    let huge_text = "999999999999999999999999999999999999";
    let exact = run_function(SOURCE, "as_int", vec![PythonValue::Str(huge_text.to_string())]).expect("解释器 int 必须保持 BigInt");
    assert_eq!(exact.0.repr(), huge_text);
    let error = run_ovm(&artifact, "as_int", vec![VmValue::String(huge_text.to_string())]).expect_err("OVM int 超出 i64 载体必须结构化失败");
    let message = error.to_string();
    assert!(message.contains("BigInt"), "错误必须点名 BigInt 结果: {message}");
    assert!(message.contains(huge_text), "错误必须保留原 BigInt 值: {message}");
    assert!(message.contains("i64"), "错误必须点名 i64 载体限制: {message}");

    let min_input = PythonValue::Int(BigInt::from(i64::MIN));
    let exact = run_residual_function(&residual, "absolute", vec![min_input]).expect("残差 abs 必须保持 BigInt");
    assert_eq!(exact.0.repr(), "9223372036854775808");
    let error = run_ovm(&artifact, "absolute", vec![VmValue::I64(i64::MIN)]).expect_err("OVM abs 超出 i64 载体必须结构化失败");
    let message = error.to_string();
    assert!(message.contains("BigInt"), "错误必须点名 BigInt 结果: {message}");
    assert!(message.contains("9223372036854775808"), "错误必须保留实际结果: {message}");
    assert!(message.contains("i64"), "错误必须点名 i64 载体限制: {message}");

    let residual_error =
        run_residual_function(&residual, "absolute", vec![PythonValue::Str("x".to_string())]).expect_err("残差 abs(str) 必须失败");
    assert!(matches!(residual_error, PythonError::Raised { ref kind, .. } if kind == "TypeError"), "{residual_error:?}");
    let error = run_ovm(&artifact, "absolute", vec![VmValue::String("x".to_string())]).expect_err("OVM abs(str) 必须失败闭合");
    let message = error.to_string();
    assert!(message.contains("TypeError"), "错误必须保留 TypeError 语义: {message}");
    assert!(message.contains("abs()"), "错误必须保留 abs 诊断: {message}");

    let error =
        run_ovm(&artifact, "smallest", vec![VmValue::I64(1), VmValue::String("a".to_string())]).expect_err("min 不可比较标量必须结构化失败");
    let message = error.to_string();
    assert!(message.contains("py.min"), "错误必须点名 min provider: {message}");

    let error = specialize_to_ovm("def size():\n    return len([1, 2])\n", "py.list.len")
        .expect_err("len(list) 在尚无列表目标载体时必须结构化失败闭合");
    match error {
        TargetDispatchFailure::Unsupported { construct, .. } => {
            assert!(construct.contains("list"), "错误必须点名 list 载体缺项: {construct}");
        }
        other => panic!("期望结构化 Unsupported，得到 {other:?}"),
    }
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

    expect_unsupported(
        "def over_list(items):\n    total = 0\n    for value in items:\n        total = total + value\n    return total\n",
        "for",
    );
    expect_unsupported("def bad_arity():\n    for i in range():\n        pass\n    return 0\n", "range");
    expect_unsupported("def items(seed):\n    return [seed, seed + 1]\n", "list");
    expect_unsupported(
        "class Counter:\n    def __init__(self, start):\n        self.value = start\n\ndef use(seed):\n    return Counter(seed).value\n",
        "class",
    );
    expect_unsupported(
        "def guarded(mode):\n    try:\n        if mode == 0:\n            raise ValueError(\"zero\")\n        return 1\n    except ValueError:\n        return 2\n",
        "try",
    );
    expect_unsupported("def r(n):\n    return range(n)\n", "builtin call");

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
