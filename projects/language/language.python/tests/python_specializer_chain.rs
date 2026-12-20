use language_python::compiler::residual::{
    ResidualConst, ResidualExpr, ResidualProgram, ResidualStmt, run_residual_function,
};
use language_python::compiler::runtime::{PythonValue, run_function};
use language_python::compiler::specialize::{SpecializeFailure, specialize_source};

fn contains_load(program: &ResidualProgram, name: &str) -> bool {
    fn expr(expression: &ResidualExpr, name: &str) -> bool {
        match expression {
            ResidualExpr::Const(_) => false,
            ResidualExpr::Load(load) => load == name,
            ResidualExpr::Binary { left, right, .. } => expr(left, name) || expr(right, name),
            ResidualExpr::Unary { operand, .. } => expr(operand, name),
            ResidualExpr::BoolOp { values, .. } => values.iter().any(|value| expr(value, name)),
            ResidualExpr::Compare { left, comparators, .. } => {
                expr(left, name) || comparators.iter().any(|value| expr(value, name))
            }
            ResidualExpr::List(elements) => elements.iter().any(|element| expr(element, name)),
            ResidualExpr::Subscript { value, index } => expr(value, name) || expr(index, name),
            ResidualExpr::SliceSubscript { value, lower, upper, step } => {
                expr(value, name)
                    || lower.as_deref().is_some_and(|bound| expr(bound, name))
                    || upper.as_deref().is_some_and(|bound| expr(bound, name))
                    || step.as_deref().is_some_and(|bound| expr(bound, name))
            }
            ResidualExpr::Builtin { args, .. } => args.iter().any(|arg| expr(arg, name)),
            ResidualExpr::MethodCall { receiver, args, .. } => expr(receiver, name) || args.iter().any(|arg| expr(arg, name)),
            ResidualExpr::Attribute { value, .. } => expr(value, name),
            ResidualExpr::Construct { args, .. } => args.iter().any(|arg| expr(arg, name)),
            ResidualExpr::Exception { args, .. } => args.iter().any(|arg| expr(arg, name)),
            ResidualExpr::Call { args, .. } => args.iter().any(|arg| expr(arg, name)),
            ResidualExpr::ExceptionType(_) => false,
        }
    }
    fn stmt(statement: &ResidualStmt, name: &str) -> bool {
        match statement {
            ResidualStmt::Assign { value, .. } => expr(value, name),
            ResidualStmt::Expr(value) => expr(value, name),
            ResidualStmt::Print(args) => args.iter().any(|arg| expr(arg, name)),
            ResidualStmt::If { test, body, orelse } => {
                expr(test, name) || body.iter().any(|s| stmt(s, name)) || orelse.iter().any(|s| stmt(s, name))
            }
            ResidualStmt::While { test, body } => expr(test, name) || body.iter().any(|s| stmt(s, name)),
            ResidualStmt::SubscriptAssign { value, container, index } => {
                expr(value, name) || expr(container, name) || expr(index, name)
            }
            ResidualStmt::AttributeAssign { value, object, .. } => expr(value, name) || expr(object, name),
            ResidualStmt::For { iter, body, .. } => expr(iter, name) || body.iter().any(|s| stmt(s, name)),
            ResidualStmt::Break | ResidualStmt::Continue => false,
            ResidualStmt::Try { body, handlers, orelse, finalbody } => {
                body.iter().any(|s| stmt(s, name))
                    || handlers.iter().any(|handler| handler.body.iter().any(|s| stmt(s, name)))
                    || orelse.iter().any(|s| stmt(s, name))
                    || finalbody.iter().any(|s| stmt(s, name))
            }
            ResidualStmt::Raise(Some(value)) => expr(value, name),
            ResidualStmt::Raise(None) => false,
            ResidualStmt::Return(Some(value)) => expr(value, name),
            ResidualStmt::Return(None) => false,
        }
    }
    program.functions.iter().any(|function| function.body.iter().any(|statement| stmt(statement, name)))
}

fn collect_scalars(program: &ResidualProgram) -> (Vec<String>, Vec<String>) {
    fn expr(expression: &ResidualExpr, ints: &mut Vec<String>, strings: &mut Vec<String>) {
        match expression {
            ResidualExpr::Const(ResidualConst::Int(value)) => ints.push(value.to_string()),
            ResidualExpr::Const(ResidualConst::Str(value)) => strings.push(value.clone()),
            ResidualExpr::Const(_) => {}
            ResidualExpr::Load(_) => {}
            ResidualExpr::Binary { left, right, .. } => {
                expr(left, ints, strings);
                expr(right, ints, strings);
            }
            ResidualExpr::Unary { operand, .. } => expr(operand, ints, strings),
            ResidualExpr::BoolOp { values, .. } => {
                for value in values {
                    expr(value, ints, strings);
                }
            }
            ResidualExpr::Compare { left, comparators, .. } => {
                expr(left, ints, strings);
                for value in comparators {
                    expr(value, ints, strings);
                }
            }
            ResidualExpr::List(elements) => {
                for element in elements {
                    expr(element, ints, strings);
                }
            }
            ResidualExpr::Subscript { value, index } => {
                expr(value, ints, strings);
                expr(index, ints, strings);
            }
            ResidualExpr::SliceSubscript { value, lower, upper, step } => {
                expr(value, ints, strings);
                for bound in [lower, upper, step] {
                    if let Some(bound) = bound {
                        expr(bound, ints, strings);
                    }
                }
            }
            ResidualExpr::Builtin { args, .. } => {
                for arg in args {
                    expr(arg, ints, strings);
                }
            }
            ResidualExpr::MethodCall { receiver, args, .. } => {
                expr(receiver, ints, strings);
                for arg in args {
                    expr(arg, ints, strings);
                }
            }
            ResidualExpr::Attribute { value, .. } => expr(value, ints, strings),
            ResidualExpr::Construct { args, .. } => {
                for arg in args {
                    expr(arg, ints, strings);
                }
            }
            ResidualExpr::Exception { args, .. } => {
                for arg in args {
                    expr(arg, ints, strings);
                }
            }
            ResidualExpr::Call { args, .. } => {
                for arg in args {
                    expr(arg, ints, strings);
                }
            }
            ResidualExpr::ExceptionType(_) => {}
        }
    }
    fn stmt(statement: &ResidualStmt, ints: &mut Vec<String>, strings: &mut Vec<String>) {
        match statement {
            ResidualStmt::Assign { value, .. } => expr(value, ints, strings),
            ResidualStmt::Expr(value) => expr(value, ints, strings),
            ResidualStmt::Print(args) => {
                for arg in args {
                    expr(arg, ints, strings);
                }
            }
            ResidualStmt::If { test, body, orelse } => {
                expr(test, ints, strings);
                for statement in body {
                    stmt(statement, ints, strings);
                }
                for statement in orelse {
                    stmt(statement, ints, strings);
                }
            }
            ResidualStmt::While { test, body } => {
                expr(test, ints, strings);
                for statement in body {
                    stmt(statement, ints, strings);
                }
            }
            ResidualStmt::SubscriptAssign { value, container, index } => {
                expr(value, ints, strings);
                expr(container, ints, strings);
                expr(index, ints, strings);
            }
            ResidualStmt::AttributeAssign { value, object, .. } => {
                expr(value, ints, strings);
                expr(object, ints, strings);
            }
            ResidualStmt::For { iter, body, .. } => {
                expr(iter, ints, strings);
                for statement in body {
                    stmt(statement, ints, strings);
                }
            }
            ResidualStmt::Break | ResidualStmt::Continue => {}
            ResidualStmt::Try { body, handlers, orelse, finalbody } => {
                for statement in body {
                    stmt(statement, ints, strings);
                }
                for handler in handlers {
                    for statement in &handler.body {
                        stmt(statement, ints, strings);
                    }
                }
                for statement in orelse {
                    stmt(statement, ints, strings);
                }
                for statement in finalbody {
                    stmt(statement, ints, strings);
                }
            }
            ResidualStmt::Raise(Some(value)) => expr(value, ints, strings),
            ResidualStmt::Raise(None) => {}
            ResidualStmt::Return(Some(value)) => expr(value, ints, strings),
            ResidualStmt::Return(None) => {}
        }
    }
    let mut ints = Vec::new();
    let mut strings = Vec::new();
    for function in &program.functions {
        for statement in &function.body {
            stmt(statement, &mut ints, &mut strings);
        }
    }
    (ints, strings)
}

#[test]
fn python_specializer_folds_bigint_and_eliminates_known_branches() {
    const SOURCE: &str = r#"
def answer():
    return 10 ** 30 // (10 ** 29) + (-3 // 2)

def pick():
    x = -3 // 2
    if x == -2:
        return "floor"
    else:
        return "bad"

def guarded():
    if 10 ** 30 // (10 ** 29) == 10:
        return "yes"
    else:
        print("dead")
        return "no"
"#;
    let residual = specialize_source(SOURCE).expect("常量折叠与已知分支必须可特化");

    // answer 的整个表达式在特化期按 Python 任意精度整数与地板除语义折叠为 8。
    let answer = residual.function("answer").expect("answer 必须存在");
    assert_eq!(answer.body.len(), 1, "常量函数应只剩单条返回: {:?}", answer.body);
    match &answer.body[0] {
        ResidualStmt::Return(Some(ResidualExpr::Const(ResidualConst::Int(value)))) => assert_eq!(value.to_string(), "8"),
        other => panic!("answer 必须折叠为常量返回，得到 {other:?}"),
    }

    let (value, output) = run_residual_function(&residual, "answer", vec![]).expect("残差执行必须成功");
    assert_eq!(value.repr(), "8");
    assert!(output.is_empty());
    let (interpreted, _) = run_function(SOURCE, "answer", vec![]).expect("解释器必须成功");
    assert_eq!(value.repr(), interpreted.repr());

    let (value, _) = run_residual_function(&residual, "pick", vec![]).expect("pick 残差执行必须成功");
    assert_eq!(value.repr(), "'floor'");
    let (interpreted, _) = run_function(SOURCE, "pick", vec![]).expect("解释器 pick 必须成功");
    assert_eq!(value.repr(), interpreted.repr());

    let (_, strings) = collect_scalars(&residual);
    assert!(!strings.contains(&"bad".to_string()), "已知条件应消去 else 分支的返回字符串: {strings:?}");
    assert!(!strings.contains(&"dead".to_string()), "已知条件应消去 else 分支的副作用: {strings:?}");

    let (value, _) = run_residual_function(&residual, "guarded", vec![]).expect("guarded 残差执行必须成功");
    assert_eq!(value.repr(), "'yes'");
    assert!(residual.effects.is_empty(), "被消去分支内的 print 不得登记副作用: {:?}", residual.effects);
}

#[test]
fn python_specializer_residualizes_unknown_inputs_without_sample_runs() {
    const SOURCE: &str = r#"
def scale(x, flag):
    y = x * 2 + 1
    if flag:
        print("hi", y)
    return y
"#;
    let residual = specialize_source(SOURCE).expect("未知输入必须可残差化");
    assert_eq!(residual.effects, vec!["print:2".to_string()], "print 必须按源码序登记副作用账本");
    assert!(contains_load(&residual, "x"), "未知形参必须以 Load 保留: {:?}", residual.functions);
    assert!(contains_load(&residual, "flag"), "未知分支条件必须以 Load 保留: {:?}", residual.functions);
    let scale = residual.function("scale").expect("scale 必须存在");
    assert!(
        scale.body.iter().any(|statement| matches!(statement, ResidualStmt::If { .. })),
        "未知条件分支必须完整残差: {:?}",
        scale.body
    );
    let (ints, _) = collect_scalars(&residual);
    for sample in ["20", "41", "100", "201"] {
        assert!(!ints.contains(&sample.to_string()), "样例输入或预执行结果不得进入残差常量: {ints:?}");
    }

    for flag in [true, false] {
        let args = vec![PythonValue::int(20), PythonValue::Bool(flag)];
        let (value, output) = run_residual_function(&residual, "scale", args.clone()).expect("残差执行必须成功");
        assert_eq!(value.repr(), "41");
        let expected_output = if flag { vec!["hi 41".to_string()] } else { Vec::new() };
        assert_eq!(output, expected_output);
        let (interpreted, interpreted_output) = run_function(SOURCE, "scale", args).expect("解释器必须成功");
        assert_eq!(value.repr(), interpreted.repr(), "残差结果必须与解释器一致");
        assert_eq!(output, interpreted_output, "残差副作用必须与解释器一致");
    }
}

#[test]
fn python_specializer_residualizes_unknown_while_and_short_circuit() {
    const SOURCE: &str = r#"
def countdown(n):
    total = 0
    while n > 0:
        total = total + n
        n = n - 1
    return total

def choose(flag, a):
    return (flag and 10) or a

def known_short():
    return 0 and (10 ** 30 // (10 ** 29)) or 7
"#;
    let residual = specialize_source(SOURCE).expect("未知循环与短路必须可特化");
    let countdown = residual.function("countdown").expect("countdown 必须存在");
    assert!(
        countdown.body.iter().any(|statement| matches!(statement, ResidualStmt::While { .. })),
        "未知条件 while 必须残差为循环: {:?}",
        countdown.body
    );
    let (value, _) = run_residual_function(&residual, "countdown", vec![PythonValue::int(4)]).expect("残差 countdown 必须成功");
    assert_eq!(value.repr(), "10");
    let (interpreted, _) = run_function(SOURCE, "countdown", vec![PythonValue::int(4)]).expect("解释器 countdown 必须成功");
    assert_eq!(value.repr(), interpreted.repr());

    for flag in [true, false] {
        let args = vec![PythonValue::Bool(flag), PythonValue::int(3)];
        let (value, _) = run_residual_function(&residual, "choose", args.clone()).expect("残差 choose 必须成功");
        let (interpreted, _) = run_function(SOURCE, "choose", args).expect("解释器 choose 必须成功");
        assert_eq!(value.repr(), interpreted.repr());
        assert_eq!(value.repr(), if flag { "10" } else { "3" });
    }

    let (value, _) = run_residual_function(&residual, "known_short", vec![]).expect("残差 known_short 必须成功");
    assert_eq!(value.repr(), "7");
    let (_, strings) = collect_scalars(&residual);
    assert!(!strings.contains(&"dead".to_string()));
}

#[test]
fn python_specializer_preserves_print_effect_order() {
    const SOURCE: &str = r#"
def emit(a, b):
    print("start", a)
    print("mid", a + b)
    print("end")
    return a + b
"#;
    let residual = specialize_source(SOURCE).expect("print 必须可残差化");
    assert_eq!(
        residual.effects,
        vec!["print:2".to_string(), "print:2".to_string(), "print:1".to_string()],
        "副作用账本必须保持源码序"
    );
    let args = vec![PythonValue::int(1), PythonValue::int(2)];
    let (value, output) = run_residual_function(&residual, "emit", args.clone()).expect("残差 emit 必须成功");
    assert_eq!(value.repr(), "3");
    assert_eq!(output, vec!["start 1".to_string(), "mid 3".to_string(), "end".to_string()]);
    let (interpreted, interpreted_output) = run_function(SOURCE, "emit", args).expect("解释器 emit 必须成功");
    assert_eq!(value.repr(), interpreted.repr());
    assert_eq!(output, interpreted_output);
}

#[test]
fn python_specializer_supports_lists_loops_and_list_methods() {
    const SOURCE: &str = r#"
def build(seed):
    items = [seed, seed + 1]
    items.append(seed + 2)
    return items

def alias(seed):
    a = [seed]
    b = a
    b.append(seed + 1)
    return a

def sum_items(items):
    total = 0
    for value in items:
        total = total + value
    return total

def range_control(n):
    out = []
    for i in range(n):
        if i == 2:
            continue
        if i == 4:
            break
        out.append(i * 2)
    return out

def mutate(seed):
    data = [seed, seed + 1]
    data[-1] = seed + 10
    removed = data.pop()
    return removed + data[0]
"#;
    let residual = specialize_source(SOURCE).expect("列表/循环/列表方法必须可特化");
    assert_eq!(residual.effects, Vec::<String>::new());

    let (value, _) = run_residual_function(&residual, "build", vec![PythonValue::int(5)]).expect("残差 build 必须成功");
    assert_eq!(value.repr(), "[5, 6, 7]");
    let (interpreted, _) = run_function(SOURCE, "build", vec![PythonValue::int(5)]).expect("解释器 build 必须成功");
    assert_eq!(value.repr(), interpreted.repr());

    let (value, _) = run_residual_function(&residual, "alias", vec![PythonValue::int(5)]).expect("残差 alias 必须成功");
    assert_eq!(value.repr(), "[5, 6]", "残差列表必须保持引用别名语义");
    let (interpreted, _) = run_function(SOURCE, "alias", vec![PythonValue::int(5)]).expect("解释器 alias 必须成功");
    assert_eq!(value.repr(), interpreted.repr());

    let items = PythonValue::List(std::rc::Rc::new(std::cell::RefCell::new(vec![
        PythonValue::int(1),
        PythonValue::int(2),
        PythonValue::int(3),
        PythonValue::int(4),
    ])));
    let (value, _) =
        run_residual_function(&residual, "sum_items", vec![items.clone()]).expect("残差 sum_items 必须成功");
    assert_eq!(value.repr(), "10");
    let (interpreted, _) = run_function(SOURCE, "sum_items", vec![items]).expect("解释器 sum_items 必须成功");
    assert_eq!(value.repr(), interpreted.repr());

    let (value, _) = run_residual_function(&residual, "range_control", vec![PythonValue::int(6)]).expect("残差 range_control 必须成功");
    assert_eq!(value.repr(), "[0, 2, 6]");
    let (interpreted, _) = run_function(SOURCE, "range_control", vec![PythonValue::int(6)]).expect("解释器 range_control 必须成功");
    assert_eq!(value.repr(), interpreted.repr());

    let (value, _) = run_residual_function(&residual, "mutate", vec![PythonValue::int(5)]).expect("残差 mutate 必须成功");
    assert_eq!(value.repr(), "20");
    let (interpreted, _) = run_function(SOURCE, "mutate", vec![PythonValue::int(5)]).expect("解释器 mutate 必须成功");
    assert_eq!(value.repr(), interpreted.repr());
}

#[test]
fn python_specializer_supports_classes_methods_and_attributes() {
    const SOURCE: &str = r#"
class Counter:
    def __init__(self, start):
        self.value = start

    def add(self, delta):
        self.value = self.value + delta
        return self.value

def use(seed):
    a = Counter(seed)
    b = a
    b.extra = "tag"
    first = a.add(5)
    b.add(7)
    return a.value + first

def nested(seed):
    factory = Counter(seed)
    return factory.add(3) + factory.add(4)
"#;
    let residual = specialize_source(SOURCE).expect("类/方法/属性必须可特化");
    assert_eq!(residual.classes.len(), 1);
    assert_eq!(residual.classes[0].name, "Counter");
    assert_eq!(residual.classes[0].methods.len(), 2);

    for (name, seed, expected) in [("use", 10, "37"), ("nested", 1, "12")] {
        let (value, _) = run_residual_function(&residual, name, vec![PythonValue::int(seed)]).expect("残差类执行必须成功");
        assert_eq!(value.repr(), expected);
        let (interpreted, _) = run_function(SOURCE, name, vec![PythonValue::int(seed)]).expect("解释器类执行必须成功");
        assert_eq!(value.repr(), interpreted.repr(), "残差类语义必须与解释器一致");
    }
}

#[test]
fn python_specializer_fails_closed_on_unsupported_constructs() {
    let failure = specialize_source("print(1)\ndef f():\n    return 1\n").expect_err("顶层语句必须失败闭合");
    match failure {
        SpecializeFailure::Unsupported { construct, .. } => assert!(construct.contains("top-level"), "必须点名顶层语句: {construct}"),
        other => panic!("期望结构化 Unsupported，得到 {other:?}"),
    }

    let failure = specialize_source("def f(x):\n    return mystery(x)\n").expect_err("未知调用必须失败闭合");
    match failure {
        SpecializeFailure::Unsupported { construct, .. } => assert!(construct.contains("call"), "必须点名调用: {construct}"),
        other => panic!("期望结构化 Unsupported，得到 {other:?}"),
    }
}

#[test]
fn python_specializer_supports_try_except_finally_and_raise() {
    const SOURCE: &str = r#"
def guarded(mode):
    out = []
    try:
        if mode == 0:
            raise ValueError("zero")
        out.append("ok")
    except ValueError as err:
        out.append("caught")
        print(err)
    else:
        out.append("else")
    finally:
        out.append("finally")
    return len(out)

def rethrow(mode):
    try:
        try:
            if mode == 0:
                raise ValueError("boom")
        except ValueError:
            raise
    except ValueError as err:
        print("outer", err)
    return 7
"#;
    let residual = specialize_source(SOURCE).expect("try/except/finally/raise 必须可特化");
    let (value, output) = run_residual_function(&residual, "guarded", vec![PythonValue::int(0)]).expect("残差 guarded(0) 必须成功");
    assert_eq!(value.repr(), "2");
    assert_eq!(output, vec!["zero".to_string()]);
    let (interpreted, interpreted_output) = run_function(SOURCE, "guarded", vec![PythonValue::int(0)]).expect("解释器 guarded(0) 必须成功");
    assert_eq!(value.repr(), interpreted.repr());
    assert_eq!(output, interpreted_output);

    let (value, output) = run_residual_function(&residual, "guarded", vec![PythonValue::int(1)]).expect("残差 guarded(1) 必须成功");
    assert_eq!(value.repr(), "3");
    assert!(output.is_empty());
    let (interpreted, interpreted_output) = run_function(SOURCE, "guarded", vec![PythonValue::int(1)]).expect("解释器 guarded(1) 必须成功");
    assert_eq!(value.repr(), interpreted.repr());
    assert_eq!(output, interpreted_output);

    let (value, output) = run_residual_function(&residual, "rethrow", vec![PythonValue::int(0)]).expect("残差 rethrow(0) 必须成功");
    assert_eq!(value.repr(), "7");
    assert_eq!(output, vec!["outer boom".to_string()]);
    let (interpreted, interpreted_output) = run_function(SOURCE, "rethrow", vec![PythonValue::int(0)]).expect("解释器 rethrow(0) 必须成功");
    assert_eq!(value.repr(), interpreted.repr());
    assert_eq!(output, interpreted_output);

    let (value, output) = run_residual_function(&residual, "rethrow", vec![PythonValue::int(1)]).expect("残差 rethrow(1) 必须成功");
    assert_eq!(value.repr(), "7");
    assert!(output.is_empty());
}

#[test]
fn python_specializer_residualizes_slicing_and_rejects_slice_assignment() {
    const SOURCE: &str = r#"
def cut(items, lo):
    part = items[lo:]
    return len(part)

def text_cut(text, hi):
    return text[:hi]
"#;
    let residual = specialize_source(SOURCE).expect("切片残差必须可特化");
    assert!(contains_load(&residual, "items"), "未知容器与边界必须保留为残差读取");
    assert!(contains_load(&residual, "lo"));
    assert!(contains_load(&residual, "text"));
    assert!(contains_load(&residual, "hi"));
    for (name, args) in [
        ("cut", vec![PythonValue::List(std::rc::Rc::new(std::cell::RefCell::new(vec![PythonValue::int(1), PythonValue::int(2), PythonValue::int(3)]))), PythonValue::int(1)]),
        ("text_cut", vec![PythonValue::Str("abcdef".to_string()), PythonValue::int(3)]),
    ] {
        let (value, _) = run_residual_function(&residual, name, args.clone()).expect("残差切片必须成功");
        let (interpreted, _) = run_function(SOURCE, name, args).expect("解释器切片必须成功");
        assert_eq!(value.repr(), interpreted.repr(), "残差切片语义必须与解释器一致");
    }

    let failure = specialize_source("def bad(a):\n    a[0:1] = [9]\n").expect_err("切片赋值必须失败闭合");
    match failure {
        SpecializeFailure::Evaluation(_) | SpecializeFailure::Unsupported { .. } => {}
        other => panic!("期望结构化失败，得到 {other:?}"),
    }
}

#[test]
fn python_specializer_residualizes_user_function_calls() {
    const SOURCE: &str = r#"
def double(x):
    return x * 2

def combine(a, b):
    return double(a) + b
"#;
    let residual = specialize_source(SOURCE).expect("用户函数调用必须可特化");
    assert!(contains_load(&residual, "a"), "未知实参必须保留为残差读取");
    let (value, _) = run_residual_function(&residual, "combine", vec![PythonValue::int(3), PythonValue::int(4)]).expect("残差用户调用必须成功");
    assert_eq!(value.repr(), "10");
    let (interpreted, _) = run_function(SOURCE, "combine", vec![PythonValue::int(3), PythonValue::int(4)]).expect("解释器用户调用必须成功");
    assert_eq!(value.repr(), interpreted.repr(), "残差用户调用必须与解释器一致");

    let failure = specialize_source("def f(x):\n    return x\ndef g():\n    return f()\n").expect_err("实参个数不符必须失败闭合");
    match failure {
        SpecializeFailure::Unsupported { construct, .. } => assert!(construct.contains("call"), "必须点名调用: {construct}"),
        other => panic!("期望结构化 Unsupported，得到 {other:?}"),
    }
}
