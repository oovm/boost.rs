#![cfg(all(windows, feature = "native-lane"))]

use language_lua::compiler::{LuaAbiSignature, LuaType};
use language_lua::native::compile_to_native;
use libloading::{Library, Symbol};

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
"#;

#[test]
fn lua_native_scalar_functions_load_and_execute() {
    let signatures = vec![
        signature("add", vec![LuaType::Number, LuaType::Number], LuaType::Number),
        signature("distance", vec![LuaType::Number, LuaType::Number], LuaType::Number),
        signature("sum_to", vec![LuaType::Number], LuaType::Number),
        signature("twice", vec![LuaType::Number], LuaType::Number),
        signature("either", vec![LuaType::Boolean, LuaType::Boolean], LuaType::Boolean),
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
