#[cfg(windows)]
fn compile_shaders() {
    use std::{ffi::{c_char, c_void}, path::PathBuf, ptr, slice};

    #[repr(C)]
    struct Blob {
        vtable: *const BlobVtable,
    }
    #[repr(C)]
    struct BlobVtable {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut Blob) -> u32,
        pointer: unsafe extern "system" fn(*mut Blob) -> *const u8,
        size: unsafe extern "system" fn(*mut Blob) -> usize,
    }
    #[repr(C)]
    struct Define { name: *const c_char, definition: *const c_char }
    #[link(name = "d3dcompiler")]
    unsafe extern "system" {
        fn D3DCompile(
            source: *const u8, length: usize, name: *const c_char, defines: *const c_void,
            include: *const c_void, entry: *const c_char, target: *const c_char,
            flags: u32, flags2: u32, code: *mut *mut Blob, diagnostics: *mut *mut Blob,
        ) -> i32;
    }
    let source = include_bytes!("src/preview.hlsl");
    let scene_source = include_bytes!("src/scene.hlsl");
    let sky_source = include_bytes!("src/sky.hlsl");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let msaa = [Define { name: c"MSAA".as_ptr(), definition: c"1".as_ptr() }, Define { name: ptr::null(), definition: ptr::null() }];
    for (source, name, entry, target, artifact, multi) in [
        (source.as_slice(), c"preview.hlsl", c"vs_shadow", c"vs_5_1", "preview.shadowvs", false),
        (source.as_slice(), c"preview.hlsl", c"ps_shadow", c"ps_5_1", "preview.shadowps", false),
        (source.as_slice(), c"preview.hlsl", c"vs_main", c"vs_5_1", "preview.vs", false),
        (source.as_slice(), c"preview.hlsl", c"vs_triangle", c"vs_5_1", "preview.fullscreen", false),
        (source.as_slice(), c"preview.hlsl", c"ps_main", c"ps_5_1", "preview.ps", false),
        (source.as_slice(), c"preview.hlsl", c"ps_main", c"ps_5_1", "preview.msps", true),
        (source.as_slice(), c"preview.hlsl", c"ps_composite", c"ps_5_1", "preview.mix", false),
        (source.as_slice(), c"preview.hlsl", c"ps_composite", c"ps_5_1", "preview.msmix", true),
        (source.as_slice(), c"preview.hlsl", c"ps_background", c"ps_5_1", "preview.background", false),
        (source.as_slice(), c"preview.hlsl", c"ps_post", c"ps_5_1", "preview.post", false),
        (scene_source.as_slice(), c"scene.hlsl", c"vs_main", c"vs_5_0", "scene.vs", false),
        (scene_source.as_slice(), c"scene.hlsl", c"ps_main", c"ps_5_0", "scene.ps", false),
        (sky_source.as_slice(), c"sky.hlsl", c"vs_sky", c"vs_5_0", "sky.vs", false),
        (sky_source.as_slice(), c"sky.hlsl", c"ps_sky", c"ps_5_0", "sky.ps", false),
    ] {
        let (mut code, mut log) = (ptr::null_mut(), ptr::null_mut());
        let defines = if multi { msaa.as_ptr().cast() } else { ptr::null() };
        unsafe {
            let hr = D3DCompile(source.as_ptr(), source.len(), name.as_ptr(), defines, ptr::null(), entry.as_ptr(), target.as_ptr(), 1 << 11, 0, &mut code, &mut log);
            let diagnostic = if log.is_null() { String::new() } else {
                let v = &*(*log).vtable;
                let diagnostic = String::from_utf8_lossy(slice::from_raw_parts((v.pointer)(log), (v.size)(log))).into_owned();
                (v.release)(log);
                diagnostic
            };
            assert!(hr >= 0 && !code.is_null(), "D3DCompile {name:?} {entry:?}: {hr:#x} {diagnostic}");
            let v = &*(*code).vtable;
            let bytes = slice::from_raw_parts((v.pointer)(code), (v.size)(code));
            assert!(bytes.starts_with(b"DXBC"));
            let result = std::fs::write(out.join(artifact), bytes);
            (v.release)(code);
            result.expect("write shader");
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=src/preview.hlsl");
    println!("cargo:rerun-if-changed=src/scene.hlsl");
    println!("cargo:rerun-if-changed=src/sky.hlsl");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        compile_shaders();
    }
}
