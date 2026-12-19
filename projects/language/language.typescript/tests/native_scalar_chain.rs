//! Real Windows load-and-call evidence for the TypeScript scalar native lane.

#![cfg(all(windows, feature = "native-lane"))]

use std::path::PathBuf;

use compiler_target::abstractions::CanonicalTarget;
use language_typescript::native::specialize_to_native;
use boost_dynamic::{Library, Symbol};

const SOURCE: &str = r#"
export function add(a: number, b: number): number {
    return a + b;
}

export function distance(a: number, b: number): number {
    let delta = a - b;
    if (delta < 0) {
        delta = -delta;
    }
    return delta * 2;
}

export function either(a: boolean, b: boolean): boolean {
    if (a) {
        return true;
    }
    return b;
}

export function twice(a: number): number {
    return add(a, a) + 1;
}

export function sum_to(n: number): number {
    let total = 0;
    for (let i = 0; i < n; i = i + 1) {
        total = total + i;
    }
    return total;
}

export function sum5(a: number, b: number, c: number, d: number, e: number): number {
    return a + b + c + d + e;
}

export function sum8(a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number): number {
    return a + b + c + d + e + f + g + h;
}

export function truthy(n: number): boolean {
    if (n) {
        return true;
    }
    return false;
}

export function same_bool(a: boolean, b: boolean): boolean {
    return a === b;
}
"#;

struct LibraryGuard {
    path: PathBuf,
    library: Option<Library>,
}

impl LibraryGuard {
    fn load(bytes: &[u8], extension: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ts-native-{}-{extension}", std::process::id()));
        std::fs::write(&path, bytes).expect("write native library");
        let library = unsafe { Library::new(&path) }.expect("generated PE must load");
        Self { path, library: Some(library) }
    }

    fn get<T>(&self, name: &[u8]) -> Symbol<'_, T> {
        unsafe { self.library.as_ref().expect("library loaded").get(name) }.expect("export must exist")
    }
}

impl Drop for LibraryGuard {
    fn drop(&mut self) {
        self.library.take();
        let _ = std::fs::remove_file(&self.path);
    }
}

#[test]
fn scalar_exports_execute_through_c_abi() {
    let target = CanonicalTarget::parse("x86_64-pc-windows-msvc").expect("windows target");
    let artifact = specialize_to_native(SOURCE, target).expect("scalar native compilation");
    assert_eq!(artifact.extension, ".dll");
    assert_eq!(artifact.exports.len(), 9);
    assert!(artifact.exports.iter().all(|export| !export.parameters.is_empty()));

    let library = LibraryGuard::load(&artifact.bytes, &artifact.extension);
    let add: Symbol<'_, unsafe extern "C" fn(f64, f64) -> f64> = library.get(b"add\0");
    assert_eq!(unsafe { add(20.5, 21.5) }, 42.0);

    let distance: Symbol<'_, unsafe extern "C" fn(f64, f64) -> f64> = library.get(b"distance\0");
    assert_eq!(unsafe { distance(7.0, 3.0) }, 8.0);
    assert_eq!(unsafe { distance(3.0, 7.0) }, 8.0);

    let either: Symbol<'_, unsafe extern "C" fn(bool, bool) -> bool> = library.get(b"either\0");
    assert!(unsafe { either(true, false) });
    assert!(!unsafe { either(false, false) });
    assert!(unsafe { either(false, true) });

    let twice: Symbol<'_, unsafe extern "C" fn(f64) -> f64> = library.get(b"twice\0");
    assert_eq!(unsafe { twice(20.5) }, 42.0);

    let sum_to: Symbol<'_, unsafe extern "C" fn(f64) -> f64> = library.get(b"sum_to\0");
    assert_eq!(unsafe { sum_to(10.0) }, 45.0);

    let sum5: Symbol<'_, unsafe extern "C" fn(f64, f64, f64, f64, f64) -> f64> = library.get(b"sum5\0");
    assert_eq!(unsafe { sum5(1.0, 2.0, 3.0, 4.0, 5.0) }, 15.0);
    let sum8: Symbol<'_, unsafe extern "C" fn(f64, f64, f64, f64, f64, f64, f64, f64) -> f64> = library.get(b"sum8\0");
    assert_eq!(unsafe { sum8(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0) }, 36.0);

    let truthy: Symbol<'_, unsafe extern "C" fn(f64) -> bool> = library.get(b"truthy\0");
    assert!(!unsafe { truthy(0.0) });
    assert!(!unsafe { truthy(-0.0) });
    assert!(unsafe { truthy(2.5) });
    assert!(!unsafe { truthy(f64::NAN) });

    let same_bool: Symbol<'_, unsafe extern "C" fn(bool, bool) -> bool> = library.get(b"same_bool\0");
    assert!(unsafe { same_bool(true, true) });
    assert!(!unsafe { same_bool(true, false) });
    assert!(unsafe { same_bool(false, false) });
}

#[test]
fn unsupported_dynamic_values_fail_before_assembly() {
    let target = CanonicalTarget::parse("x86_64-pc-windows-msvc").expect("windows target");
    let error = specialize_to_native(r#"export function label(a: string): string { return a; }"#, target)
        .expect_err("strings must not acquire an undocumented C ABI carrier");
    assert!(error.to_string().contains("native scalar ABI"), "{error}");
}
