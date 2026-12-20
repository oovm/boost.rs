use language_python::compiler::runtime::{PythonInterpreter, PythonValue, run_function};

#[test]
fn python_regularizer_integer_truthiness_and_aliasing() {
    const SOURCE: &str = r#"
def floor_div(a, b):
    return a // b

def truthy_empty():
    items = []
    out = []
    if items:
        out.append("bad-empty")
    if not items:
        out.append("ok-empty")
    if 0:
        out.append("bad-zero")
    return out

def alias_mutate():
    a = [1, 2, 3]
    b = a
    b[-1] = 9
    b.append(4)
    return a

def big_pow():
    return 10 ** 30

def short_circuit(x):
    return x and "fallback" or "other"

def run_all():
    return [
        floor_div(-3, 2),
        len(truthy_empty()),
        alias_mutate()[0],
        big_pow() // (10 ** 29),
        short_circuit(0),
        short_circuit("ok"),
    ]
"#;

    // 通过解释器逐项验证 Python 语义；函数未导出概念，直接调用入口。
    let mut interpreter = PythonInterpreter::from_source(SOURCE).expect("Python 源码必须可编译");
    let value = interpreter.call("truthy_empty", vec![]).expect("truthy_empty 必须成功");
    let rendered = match value {
        PythonValue::List(items) => items.borrow().iter().map(PythonValue::display).collect::<Vec<_>>().join(","),
        other => panic!("期望列表，得到 {}", other.repr()),
    };
    assert_eq!(rendered, "ok-empty");

    let value = interpreter.call("alias_mutate", vec![]).expect("alias_mutate 必须成功");
    assert_eq!(value.repr(), "[1, 2, 9, 4]");

    let value = interpreter.call("floor_div", vec![PythonValue::int(-3), PythonValue::int(2)]).expect("floor_div 必须成功");
    assert_eq!(value.repr(), "-2");

    let value = interpreter.call("big_pow", vec![]).expect("big_pow 必须成功");
    assert_eq!(value.repr(), "1000000000000000000000000000000");

    let value = interpreter.call("short_circuit", vec![PythonValue::int(0)]).expect("短路由必须成功");
    assert_eq!(value.repr(), "'other'");
    let value = interpreter.call("short_circuit", vec![PythonValue::Str("ok".to_string())]).expect("短路由必须成功");
    assert_eq!(value.repr(), "'fallback'");

    let (value, output) = run_function(SOURCE, "run_all", vec![]).expect("run_all 必须成功");
    let _ = output;
    assert_eq!(value.repr(), "[-2, 1, 1, 10, 'other', 'fallback']");
}

#[test]
fn python_try_except_finally_matches_cpython() {
    const SOURCE: &str = r#"
def caught():
    try:
        raise ValueError("boom")
    except ValueError as err:
        print("caught", err)
    finally:
        print("finally")
    return 7

def unhandled():
    try:
        raise ValueError("bad")
    finally:
        print("cleanup")
"#;
    let mut interpreter = PythonInterpreter::from_source(SOURCE).expect("Python 源码必须可编译");
    let value = interpreter.call("caught", vec![]).expect("caught 必须成功");
    assert_eq!(value.repr(), "7");
    let output = interpreter.take_output();
    assert_eq!(output, vec!["caught boom".to_string(), "finally".to_string()]);

    let mut interpreter = PythonInterpreter::from_source(SOURCE).expect("Python 源码必须可编译");
    let error = interpreter.call("unhandled", vec![]).expect_err("unhandled 必须传播异常");
    assert!(matches!(error, language_python::compiler::runtime::PythonError::Raised { ref kind, ref message } if kind == "ValueError" && message == "bad"));
    assert_eq!(interpreter.take_output(), vec!["cleanup".to_string()]);

    let script = r#"
def caught():
    try:
        raise ValueError("boom")
    except ValueError as err:
        print("caught", err)
    finally:
        print("finally")
    return 7

caught()
"#;
    let path = std::env::temp_dir().join("language_python_try.py");
    std::fs::write(&path, script).expect("临时 Python 必须可写");
    let process = std::process::Command::new("python").arg(&path).output().expect("CPython 必须可用");
    assert!(process.status.success(), "CPython 执行失败: {}", String::from_utf8_lossy(&process.stderr));
    let reference: Vec<String> = String::from_utf8_lossy(&process.stdout).lines().map(str::to_string).collect();
    let _ = std::fs::remove_file(&path);
    assert_eq!(output, reference);
}

#[test]
fn python_matches_cpython_reference() {
    const SOURCE: &str = r#"
def floor_div(a, b):
    return a // b

def payload():
    a = [1, 2, 3]
    b = a
    b[-1] = 9
    b.append(4)
    return a

print(floor_div(-3, 2))
print(payload())
print(10 ** 30)
print(not [])
"#;
    let mut interpreter = PythonInterpreter::from_source(SOURCE).expect("Python 源码必须可编译");
    let _ = interpreter.call("payload", vec![]).expect("顶层 print 执行必须成功");
    let output = interpreter.take_output();

    let script = r#"
def floor_div(a, b):
    return a // b

def payload():
    a = [1, 2, 3]
    b = a
    b[-1] = 9
    b.append(4)
    return a

print(floor_div(-3, 2))
print(payload())
print(10 ** 30)
print(not [])
"#;
    let path = std::env::temp_dir().join("language_python_regularizer.py");
    std::fs::write(&path, script).expect("临时 Python 必须可写");
    let process = std::process::Command::new("python").arg(&path).output().expect("CPython 必须可用");
    assert!(process.status.success(), "CPython 执行失败: {}", String::from_utf8_lossy(&process.stderr));
    let reference: Vec<String> = String::from_utf8_lossy(&process.stdout).lines().map(str::to_string).collect();
    let _ = std::fs::remove_file(&path);
    assert_eq!(output, reference);
}

#[test]
fn python_classes_dynamic_attributes_match_cpython() {
    const SOURCE: &str = r#"
class Counter:
    def __init__(self, start):
        self.value = start

    def add(self, delta):
        self.value = self.value + delta
        return self.value

def class_and_attributes():
    a = Counter(10)
    b = a
    b.extra = "shared"
    first = a.add(5)
    b.add(7)
    a.tag = "own"
    return [a.value, b.value, b.extra, a.tag, first]

def missing_method():
    a = Counter(1)
    try:
        a.nope()
    except AttributeError:
        return 1
    return 0

print(class_and_attributes())
"#;
    let mut interpreter = PythonInterpreter::from_source(SOURCE).expect("Python 源码必须可编译");
    let value = interpreter.call("class_and_attributes", vec![]).expect("class_and_attributes 必须成功");
    assert_eq!(value.repr(), "[22, 22, 'shared', 'own', 15]");
    let value = interpreter.call("missing_method", vec![]).expect("missing_method 必须捕获 AttributeError");
    assert_eq!(value.repr(), "1");
    let output = interpreter.take_output();
    assert_eq!(output, vec!["[22, 22, 'shared', 'own', 15]".to_string()]);

    let path = std::env::temp_dir().join("language_python_classes.py");
    std::fs::write(&path, SOURCE).expect("临时 Python 必须可写");
    let process = std::process::Command::new("python").arg(&path).output().expect("CPython 必须可用");
    assert!(process.status.success(), "CPython 执行失败: {}", String::from_utf8_lossy(&process.stderr));
    let reference: Vec<String> = String::from_utf8_lossy(&process.stdout).lines().map(str::to_string).collect();
    let _ = std::fs::remove_file(&path);
    assert_eq!(output, reference);
}

#[test]
fn python_for_loops_and_range_match_cpython() {
    const SOURCE: &str = r#"
def sum_list():
    total = 0
    for x in [1, 2, 3, 4]:
        total = total + x
    return total

def range_control(n):
    out = []
    for i in range(n):
        if i == 2:
            continue
        if i == 5:
            break
        out.append(i * 2)
    return out

def nested():
    total = 0
    for i in range(1, 4):
        for j in range(i):
            total += i * 10 + j
    return total

def descending():
    out = []
    for i in range(5, 0, -2):
        out.append(i)
    return out

def over_text():
    out = []
    for ch in "ab":
        out.append(ch)
    return out

def range_truth():
    out = []
    if range(0):
        out.append("bad")
    if range(3):
        out.append("ok")
    return out

print(sum_list())
print(range_control(6))
print(nested())
print(descending())
print(over_text())
print(range_truth())
print(len(range(10)))
"#;
    let mut interpreter = PythonInterpreter::from_source(SOURCE).expect("for 门程序必须可编译");
    let _ = interpreter.call("sum_list", vec![]).expect("顶层执行必须成功");
    let output = interpreter.take_output();
    assert_eq!(
        output,
        vec![
            "10".to_string(),
            "[0, 2, 6, 8]".to_string(),
            "144".to_string(),
            "[5, 3, 1]".to_string(),
            "['a', 'b']".to_string(),
            "['ok']".to_string(),
            "10".to_string(),
        ]
    );

    let path = std::env::temp_dir().join("language_python_for.py");
    std::fs::write(&path, SOURCE).expect("临时 Python 必须可写");
    let process = std::process::Command::new("python").arg(&path).output().expect("CPython 必须可用");
    assert!(process.status.success(), "CPython 执行失败: {}", String::from_utf8_lossy(&process.stderr));
    let reference: Vec<String> = String::from_utf8_lossy(&process.stdout).lines().map(str::to_string).collect();
    let _ = std::fs::remove_file(&path);
    assert_eq!(output, reference);
}

#[test]
fn python_slicing_matches_cpython() {
    const SOURCE: &str = r#"
def list_slices():
    a = [0, 1, 2, 3, 4]
    return [a[1:3], a[:2], a[3:], a[::2], a[::-1], a[-2:], a[:-1], a[1:4:2], a[5:9], a[-9:2]]

def text_slices():
    s = "abcdef"
    return [s[1:4], s[::-1], s[::2], s[-2:], s[:0], s[10:20]]

def slice_is_copy():
    a = [1, 2, 3]
    b = a[:]
    b.append(4)
    b[0] = 9
    return [a, b, a is b]

def slice_errors():
    out = []
    try:
        x = [1, 2, 3][::0]
    except ValueError:
        out.append("zero-step")
    try:
        y = [1, 2, 3]["a":1]
    except TypeError:
        out.append("bad-bound")
    try:
        z = 7[0:1]
    except TypeError:
        out.append("not-subscriptable")
    return out

print(list_slices())
print(text_slices())
print(slice_is_copy())
print(slice_errors())
"#;
    let mut interpreter = PythonInterpreter::from_source(SOURCE).expect("切片程序必须可编译");
    let _ = interpreter.call("list_slices", vec![]).expect("顶层执行必须成功");
    let output = interpreter.take_output();
    assert_eq!(
        output,
        vec![
            "[[1, 2], [0, 1], [3, 4], [0, 2, 4], [4, 3, 2, 1, 0], [3, 4], [0, 1, 2, 3], [1, 3], [], [0, 1]]"
                .to_string(),
            "['bcd', 'fedcba', 'ace', 'ef', '', '']".to_string(),
            "[[1, 2, 3], [9, 2, 3, 4], False]".to_string(),
            "['zero-step', 'bad-bound', 'not-subscriptable']".to_string(),
        ]
    );

    let path = std::env::temp_dir().join("language_python_slicing.py");
    std::fs::write(&path, SOURCE).expect("临时 Python 必须可写");
    let process = std::process::Command::new("python").arg(&path).output().expect("CPython 必须可用");
    assert!(process.status.success(), "CPython 执行失败: {}", String::from_utf8_lossy(&process.stderr));
    let reference: Vec<String> = String::from_utf8_lossy(&process.stdout).lines().map(str::to_string).collect();
    let _ = std::fs::remove_file(&path);
    assert_eq!(output, reference);
}
