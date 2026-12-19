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

#[test]
fn lua_tables_support_constructors_indexing_identity_and_length() {
    const SOURCE: &str = r#"
function table_basics()
    local t = {10, 20, x = 5, ["y"] = 7}
    t[3] = 30
    t.x = t.x + 1
    local alias = t
    local same = alias == t
    local different = {10, 20, 30} == t
    local missing = t[4]
    t.y = nil
    local removed = t.y
    return t[1], t[2], t[3], t.x, same, different, missing, removed, #t
end
"#;
    let (values, _) = run_lua_function(SOURCE, "table_basics", vec![]).expect("table_basics 必须成功");
    assert_eq!(rendered(&values), vec!["10", "20", "30", "6", "true", "false", "nil", "nil", "3"]);
}

#[test]
fn lua_pairs_and_ipairs_drive_generic_for() {
    const SOURCE: &str = r#"
function table_iteration()
    local named = {a = 1, b = 2, c = 3}
    local count = 0
    local total = 0
    for k, v in pairs(named) do
        count = count + 1
        total = total + v
    end
    local seq = {10, 20, 30}
    local seq_count = 0
    local seq_sum = 0
    for i, v in ipairs(seq) do
        seq_count = seq_count + 1
        seq_sum = seq_sum + i * 100 + v
    end
    local gapped = {10, nil, 30}
    local gap_count = 0
    for i, v in ipairs(gapped) do
        gap_count = gap_count + 1
    end
    return count, total, seq_count, seq_sum, gap_count
end
"#;
    let (values, _) = run_lua_function(SOURCE, "table_iteration", vec![]).expect("table_iteration 必须成功");
    assert_eq!(rendered(&values), vec!["3", "6", "3", "660", "1"]);
}

#[test]
fn lua_method_declaration_binds_receiver() {
    const SOURCE: &str = r#"
function method_decl()
    local obj = {value = 2}
    function obj:bump(step)
        self.value = self.value + step
        return self.value
    end
    local a = obj:bump(5)
    return a, obj.value
end
"#;
    let (values, _) = run_lua_function(SOURCE, "method_decl", vec![]).expect("method_decl 必须成功");
    assert_eq!(rendered(&values), vec!["7", "7"]);
}

#[test]
fn lua_table_methods_and_nested_fields_share_identity() {
    const SOURCE: &str = r#"
function method_calls()
    local obj = {value = 10}
    obj.add = function(self, delta)
        self.value = self.value + delta
        return self.value
    end
    obj.mul = function(self, factor)
        self.value = self.value * factor
        return self.value
    end
    local a = obj:add(5)
    local b = obj:mul(2)
    local nested = {inner = {x = 1}}
    nested.inner.x = nested.inner.x + 4
    return a, b, nested.inner.x, obj.value
end
"#;
    let (values, _) = run_lua_function(SOURCE, "method_calls", vec![]).expect("method_calls 必须成功");
    assert_eq!(rendered(&values), vec!["15", "30", "5", "30"]);
}
