use language_lua::compiler::interpreter::{LuaValue, run_lua_function};

fn rendered(values: &[LuaValue]) -> Vec<String> {
    values.iter().map(LuaValue::display).collect()
}

#[test]
fn lua_multi_return_and_varargs_adjust_values() {
    const SOURCE: &str = r#"
local function pair(a, b)
    return a, b
end

function pack(a, ...)
    local x, y = ...
    return a, x, y
end

function tail(...)
    return 7, ...
end

function forward(...)
    return tail(1, ...)
end

function merge()
    local a, b, c = forward(2, 3)
    return a, b, c
end

function first_only()
    local only = pair(9, 10)
    return only
end
"#;
    let (values, _) = run_lua_function(SOURCE, "pack", vec![LuaValue::number(1.0), LuaValue::number(2.0), LuaValue::number(3.0)])
        .expect("pack 必须成功");
    assert_eq!(rendered(&values), vec!["1", "2", "3"]);

    let (values, _) =
        run_lua_function(SOURCE, "forward", vec![LuaValue::number(2.0), LuaValue::number(3.0)]).expect("forward 必须成功");
    assert_eq!(rendered(&values), vec!["7", "1", "2", "3"], "返回/实参尾部调用与 vararg 必须展开多返回");

    let (values, _) = run_lua_function(SOURCE, "merge", vec![]).expect("merge 必须成功");
    assert_eq!(rendered(&values), vec!["7", "1", "2"], "多赋值必须截断多余返回值");

    let (values, _) = run_lua_function(SOURCE, "first_only", vec![]).expect("first_only 必须成功");
    assert_eq!(rendered(&values), vec!["9"], "非尾部调用的多返回必须调整为一个值");
}

#[test]
fn lua_truthiness_zero_and_and_or_operands() {
    const SOURCE: &str = r#"
function truthy_checks()
    local out = 0
    if 0 then out = out + 1 end
    if "" then out = out + 2 end
    if false then out = out + 4 end
    if nil then out = out + 8 end
    return out
end

function pick(a, b)
    return a and b, a or b
end
"#;
    let (values, _) = run_lua_function(SOURCE, "truthy_checks", vec![]).expect("truthy_checks 必须成功");
    assert_eq!(rendered(&values), vec!["3"], "Lua 仅 nil/false 为假，0 与空串为真");

    for (left, right, expected_and, expected_or) in [
        (LuaValue::Nil, LuaValue::number(5.0), LuaValue::Nil, LuaValue::number(5.0)),
        (LuaValue::Bool(false), LuaValue::number(5.0), LuaValue::Bool(false), LuaValue::number(5.0)),
        (LuaValue::number(0.0), LuaValue::number(5.0), LuaValue::number(5.0), LuaValue::number(0.0)),
    ] {
        let (values, _) = run_lua_function(SOURCE, "pick", vec![left, right]).expect("pick 必须成功");
        assert_eq!(values.len(), 2);
        assert_eq!(values[0], expected_and, "and 必须返回操作数本身");
        assert_eq!(values[1], expected_or, "or 必须返回操作数本身");
    }
}

#[test]
fn lua_closures_share_upvalues_and_keep_identity() {
    const SOURCE: &str = r#"
function make_counter(start)
    local count = start
    return function(step)
        count = count + step
        return count
    end
end

function use_counters()
    local inc = make_counter(10)
    local other = make_counter(100)
    local a = inc(1)
    local b = inc(2)
    local c = other(1)
    local d = inc(3)
    return a, b, c, d
end

function identity()
    local inc = make_counter(0)
    local same = inc == inc
    local diff = inc == make_counter(0)
    return same, diff
end
"#;
    let (values, _) = run_lua_function(SOURCE, "use_counters", vec![]).expect("use_counters 必须成功");
    assert_eq!(rendered(&values), vec!["11", "13", "101", "16"], "闭包必须共享 upvalue 且多实例独立");

    let (values, _) = run_lua_function(SOURCE, "identity", vec![]).expect("identity 必须成功");
    assert_eq!(values, vec![LuaValue::Bool(true), LuaValue::Bool(false)], "函数相等按引用身份");
}

#[test]
fn lua_numeric_loops_repeat_and_recursion() {
    const SOURCE: &str = r#"
local function factorial(n)
    if n <= 1 then return 1 end
    return n * factorial(n - 1)
end

function loop_sum(n)
    local total = 0
    for i = 1, n do
        total = total + i
        i = 100
    end
    local k = 3
    repeat
        total = total + k
        k = k - 1
    until k == 0
    return total, factorial(n)
end
"#;
    let (values, _) = run_lua_function(SOURCE, "loop_sum", vec![LuaValue::number(4.0)]).expect("loop_sum 必须成功");
    assert_eq!(rendered(&values), vec!["16", "24"], "循环变量赋值不得影响数值 for 控制即可重复迭代");
}

#[test]
fn lua_print_captures_operand_values_in_order() {
    const SOURCE: &str = r#"
function announce(flag)
    local value = flag and "yes" or "no"
    print("say", value)
    return value
end
"#;
    let (values, output) = run_lua_function(SOURCE, "announce", vec![LuaValue::Nil]).expect("announce(nil) 必须成功");
    assert_eq!(rendered(&values), vec!["no"]);
    assert_eq!(output, vec!["say\tno".to_string()]);

    let (values, output) = run_lua_function(SOURCE, "announce", vec![LuaValue::number(0.0)]).expect("announce(0) 必须成功");
    assert_eq!(rendered(&values), vec!["yes"]);
    assert_eq!(output, vec!["say\tyes".to_string()], "0 为真值必须走 and 右侧");
}
