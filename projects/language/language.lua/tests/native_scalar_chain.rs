#![cfg(all(windows, feature = "native-lane"))]

use language_lua::{
    compiler::{LuaAbiSignature, LuaType},
    native::compile_to_native,
};
use boost_dynamic::{Library, Symbol};

fn signature(name: &str, parameters: Vec<LuaType>, returns: LuaType) -> LuaAbiSignature {
    LuaAbiSignature { name: name.to_string(), parameters, return_type: returns, exported: true }
}

const SOURCE: &str = r#"
function add(a, b)
    return a + b
end

function distance(a, b)
    local delta = a - b
    if delta < 0 then
        delta = -delta
    end
    return delta * 2
end

function sum_to(n)
    local total = 0
    for i = 0, n - 1, 1 do
        total = total + i
    end
    return total
end

function twice(a)
    return add(a, a) + 1
end

function either(a, b)
    if a then
        return true
    end
    return b
end

function same(a, b)
    return a == b
end

function different(a, b)
    return a ~= b
end

function choose(a, b)
    return either(a, b)
end

function descending(n)
    local total = 0
    for i = n, 1, -1 do
        total = total + i
    end
    return total
end

function scoped(x)
    local y = x
    do
        local y = 100
        x = x + y
    end
    return x + y
end

function loop_scope(n)
    local i = 7
    local total = 0
    for i = 1, n do
        total = total + i
    end
    return total + i
end

function break_sum(n)
    local total = 0
    for i = 1, n do
        if i > 3 then
            break
        end
        total = total + i
    end
    return total
end

function classify(n)
    if n < 0 then
        return 1
    elseif n == 0 then
        return 2
    elseif n < 10 then
        return 3
    else
        return 4
    end
end

function countdown(n)
    local total = 0
    repeat
        total = total + n
        n = n - 1
    until n == 0
    return total
end

function until_local(n)
    repeat
        local doubled = n * 2
        n = n - 1
    until doubled == 8
    return n
end

function both(a, b)
    return a and b
end

function either_value(a, b)
    return a or b
end

function not_number(a)
    return not a
end

function sum8(a, b, c, d, e, f, g, h)
    return a + b + c + d + e + f + g + h
end

function call5(a, b, c, d, e)
    return sum8(a, b, c, d, e, 0, 0, 0)
end

function mutated_loop_variable(n)
    local total = 0
    for i = 1, n do
        total = total + i
        i = 100
    end
    return total
end

local function twice_local(a)
    return add(a, a)
end

function use_local(a)
    return twice_local(a) + 1
end

local function factorial(n)
    if n <= 1 then
        return 1
    end
    return n * factorial(n - 1)
end

function fact(n)
    return factorial(n)
end

function zero_is_true(n)
    if 0 then
        return n + 1
    end
    return n
end
"#;

#[test]
fn lua_native_scalar_functions_load_and_execute() {
    let signatures = vec![
        signature("add", vec![LuaType::Number, LuaType::Number], LuaType::Number),
        signature("distance", vec![LuaType::Number, LuaType::Number], LuaType::Number),
        signature("sum_to", vec![LuaType::Number], LuaType::Number),
        signature("twice", vec![LuaType::Number], LuaType::Number),
        signature("either", vec![LuaType::Boolean, LuaType::Boolean], LuaType::Boolean),
        signature("same", vec![LuaType::Boolean, LuaType::Boolean], LuaType::Boolean),
        signature("different", vec![LuaType::Boolean, LuaType::Boolean], LuaType::Boolean),
        signature("choose", vec![LuaType::Boolean, LuaType::Boolean], LuaType::Boolean),
        signature("descending", vec![LuaType::Number], LuaType::Number),
        signature("scoped", vec![LuaType::Number], LuaType::Number),
        signature("loop_scope", vec![LuaType::Number], LuaType::Number),
        signature("break_sum", vec![LuaType::Number], LuaType::Number),
        signature("classify", vec![LuaType::Number], LuaType::Number),
        signature("countdown", vec![LuaType::Number], LuaType::Number),
        signature("until_local", vec![LuaType::Number], LuaType::Number),
        signature("both", vec![LuaType::Boolean, LuaType::Boolean], LuaType::Boolean),
        signature("either_value", vec![LuaType::Number, LuaType::Number], LuaType::Number),
        signature("not_number", vec![LuaType::Number], LuaType::Boolean),
        signature("sum8", vec![LuaType::Number; 8], LuaType::Number),
        signature("call5", vec![LuaType::Number; 5], LuaType::Number),
        signature("mutated_loop_variable", vec![LuaType::Number], LuaType::Number),
        LuaAbiSignature { name: "twice_local".to_string(), parameters: vec![LuaType::Number], return_type: LuaType::Number, exported: false },
        signature("use_local", vec![LuaType::Number], LuaType::Number),
        LuaAbiSignature { name: "factorial".to_string(), parameters: vec![LuaType::Number], return_type: LuaType::Number, exported: false },
        signature("fact", vec![LuaType::Number], LuaType::Number),
        signature("zero_is_true", vec![LuaType::Number], LuaType::Number),
    ];
    let target = compiler_target::abstractions::CanonicalTarget::parse("x86_64-pc-windows-msvc").unwrap();
    let artifact = compile_to_native(SOURCE, &signatures, target).expect("Lua native compilation");
    let path = std::env::temp_dir().join(format!("lua-native-{}.dll", std::process::id()));
    std::fs::write(&path, &artifact.bytes).unwrap();
    let library = unsafe { Library::new(&path) }.expect("generated Lua DLL must load");

    unsafe {
        let add: Symbol<unsafe extern "C" fn(f64, f64) -> f64> = library.get(b"add\0").unwrap();
        assert_eq!(add(20.5, 21.5), 42.0);
        let distance: Symbol<unsafe extern "C" fn(f64, f64) -> f64> = library.get(b"distance\0").unwrap();
        assert_eq!(distance(7.0, 3.0), 8.0);
        assert_eq!(distance(3.0, 7.0), 8.0);
        let sum_to: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"sum_to\0").unwrap();
        assert_eq!(sum_to(10.0), 45.0);
        let twice: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"twice\0").unwrap();
        assert_eq!(twice(20.5), 42.0);
        let either: Symbol<unsafe extern "C" fn(bool, bool) -> bool> = library.get(b"either\0").unwrap();
        assert!(either(true, false));
        assert!(!either(false, false));
        assert!(either(false, true));
        let same: Symbol<unsafe extern "C" fn(bool, bool) -> bool> = library.get(b"same\0").unwrap();
        assert!(same(true, true));
        assert!(same(false, false));
        assert!(!same(true, false));
        let different: Symbol<unsafe extern "C" fn(bool, bool) -> bool> = library.get(b"different\0").unwrap();
        assert!(!different(true, true));
        assert!(!different(false, false));
        assert!(different(true, false));
        let choose: Symbol<unsafe extern "C" fn(bool, bool) -> bool> = library.get(b"choose\0").unwrap();
        assert!(choose(true, false));
        assert!(!choose(false, false));
        assert!(choose(false, true));
        let descending: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"descending\0").unwrap();
        assert_eq!(descending(5.0), 15.0);
        assert_eq!(descending(0.0), 0.0);
        let scoped: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"scoped\0").unwrap();
        assert_eq!(scoped(1.0), 102.0);
        let loop_scope: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"loop_scope\0").unwrap();
        assert_eq!(loop_scope(3.0), 13.0);
        let break_sum: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"break_sum\0").unwrap();
        assert_eq!(break_sum(10.0), 6.0);
        assert_eq!(break_sum(2.0), 3.0);
        let classify: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"classify\0").unwrap();
        assert_eq!(classify(-1.0), 1.0);
        assert_eq!(classify(0.0), 2.0);
        assert_eq!(classify(5.0), 3.0);
        assert_eq!(classify(10.0), 4.0);
        let countdown: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"countdown\0").unwrap();
        assert_eq!(countdown(3.0), 6.0);
        let until_local: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"until_local\0").unwrap();
        assert_eq!(until_local(5.0), 3.0);
        let both: Symbol<unsafe extern "C" fn(bool, bool) -> bool> = library.get(b"both\0").unwrap();
        assert!(both(true, true));
        assert!(!both(true, false));
        assert!(!both(false, true));
        let either_value: Symbol<unsafe extern "C" fn(f64, f64) -> f64> = library.get(b"either_value\0").unwrap();
        assert_eq!(either_value(0.0, 9.0), 0.0);
        assert_eq!(either_value(7.0, 9.0), 7.0);
        let not_number: Symbol<unsafe extern "C" fn(f64) -> bool> = library.get(b"not_number\0").unwrap();
        assert!(!not_number(0.0));
        assert!(!not_number(-1.0));
        let sum8: Symbol<unsafe extern "C" fn(f64, f64, f64, f64, f64, f64, f64, f64) -> f64> = library.get(b"sum8\0").unwrap();
        assert_eq!(sum8(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0), 36.0);
        let call5: Symbol<unsafe extern "C" fn(f64, f64, f64, f64, f64) -> f64> = library.get(b"call5\0").unwrap();
        assert_eq!(call5(1.0, 2.0, 3.0, 4.0, 5.0), 15.0);
        let mutated: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"mutated_loop_variable\0").unwrap();
        assert_eq!(mutated(4.0), 10.0);
        let use_local: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"use_local\0").unwrap();
        assert_eq!(use_local(20.5), 42.0);
        let fact: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"fact\0").unwrap();
        assert_eq!(fact(5.0), 120.0);
        let zero_is_true: Symbol<unsafe extern "C" fn(f64) -> f64> = library.get(b"zero_is_true\0").unwrap();
        assert_eq!(zero_is_true(41.0), 42.0);
        assert!(library.get::<Symbol<unsafe extern "C" fn(f64) -> f64>>(b"twice_local\0").is_err());
    }
    drop(library);
    let _ = std::fs::remove_file(path);
}

#[test]
fn missing_abi_signature_fails_closed() {
    let target = compiler_target::abstractions::CanonicalTarget::parse("x86_64-pc-windows-msvc").unwrap();
    let error = compile_to_native("function add(a, b) return a + b end", &[], target).unwrap_err();
    assert!(error.contains("explicit frozen"), "{error}");
}

#[test]
fn mixed_equality_uses_lua_type_inequality() {
    let signatures = vec![
        signature("equal_number", vec![LuaType::Number], LuaType::Boolean),
        signature("different_type", vec![LuaType::Number], LuaType::Boolean),
    ];
    let target = compiler_target::abstractions::CanonicalTarget::parse("x86_64-pc-windows-msvc").unwrap();
    let artifact = compile_to_native(
        "function equal_number(a) return a == true end\nfunction different_type(a) return a ~= true end",
        &signatures,
        target,
    )
    .expect("cross-type equality is defined as false");
    let path = std::env::temp_dir().join(format!("lua-native-eq-{}.dll", std::process::id()));
    std::fs::write(&path, &artifact.bytes).unwrap();
    let library = unsafe { Library::new(&path) }.unwrap();
    unsafe {
        let bad: Symbol<unsafe extern "C" fn(f64) -> bool> = library.get(b"equal_number\0").unwrap();
        assert!(!bad(1.0));
        let different_type: Symbol<unsafe extern "C" fn(f64) -> bool> = library.get(b"different_type\0").unwrap();
        assert!(different_type(1.0));
    }
    drop(library);
    let _ = std::fs::remove_file(path);
}

#[test]
fn call_arity_is_checked_against_the_callee_signature() {
    let signatures = vec![
        signature("twice", vec![LuaType::Number], LuaType::Number),
        LuaAbiSignature { name: "bad".to_string(), parameters: vec![LuaType::Number], return_type: LuaType::Number, exported: true },
    ];
    let target = compiler_target::abstractions::CanonicalTarget::parse("x86_64-pc-windows-msvc").unwrap();
    let error =
        compile_to_native("function twice(a) return a + a end\nfunction bad(a) return twice(a, 1) end", &signatures, target).unwrap_err();
    assert!(error.contains("expects 1 arguments"), "{error}");
}
