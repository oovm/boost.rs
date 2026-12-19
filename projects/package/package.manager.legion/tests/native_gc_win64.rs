//! Win64 generated code and the collector agree on managed object addresses and trace offsets.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::{ffi::c_void, fs, os::windows::ffi::OsStrExt};

use compiler_emitter::emitter_backend_machine::{
    X64CallConv, X64Platform, X64ProgramFunction, X64TextInstruction as Lir, compile_shared_container, encode_x64_program,
};
use interpreter_gc::native::{NativeHeap, TraceRegion};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

struct LoadedModule(*mut c_void);

impl Drop for LoadedModule {
    fn drop(&mut self) {
        // The non-null module handle is owned by this guard.
        unsafe { FreeLibrary(self.0) };
    }
}

#[test]
fn emitted_win64_store_changes_the_precise_object_graph() {
    let word = size_of::<usize>();
    let program = X64ProgramFunction {
        name: "set_child".into(),
        slot_count: 2,
        instructions: vec![
            Lir::LoadParam { index: 0, slot: 0 },
            Lir::LoadParam { index: 1, slot: 1 },
            Lir::LoadSlotToRdx(1),
            Lir::LoadSlot(0),
            Lir::AddRaxImmediate(word as i32),
            Lir::StoreRdxToRax,
            Lir::Return,
        ],
    };
    let image = encode_x64_program(&[program], X64CallConv::Win64).expect("encode Win64 program");
    let bytes = compile_shared_container(X64Platform::windows_x64(), &image).expect("assemble Win64 DLL");
    let folder = boost_fs::temp::create_folder().expect("allocate probe directory");
    let path = folder.path().join("native_gc_witness.dll");
    fs::write(&path, bytes).expect("write emitted DLL");
    let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // Use an absolute path and resolve dependencies only from the DLL directory or System32.
    let module = unsafe { LoadLibraryExW(wide_path.as_ptr(), std::ptr::null_mut(), 0x900) };
    assert!(!module.is_null(), "load emitted DLL: {}", std::io::Error::last_os_error());
    let module = LoadedModule(module);
    // The encoder above defines this symbol with exactly two Win64 pointer arguments.
    let symbol = unsafe { GetProcAddress(module.0, c"set_child".as_ptr().cast()) };
    assert!(!symbol.is_null(), "resolve emitted setter");
    let set_child: unsafe extern "system" fn(*mut u8, *mut u8) = unsafe { std::mem::transmute(symbol) };

    let mut heap = NativeHeap::default();
    let frame = heap.enter_root_frame(1).unwrap();
    let parent = heap.allocate(64, TraceRegion::new(2 * word, vec![word]).unwrap(), None).unwrap();
    let scalar = TraceRegion::new(word, []).unwrap();
    let unrelated = heap.allocate(word, scalar.clone(), None).unwrap();
    let child = heap.allocate(word, scalar, None).unwrap();
    heap.publish_root(frame, 0, parent.addr()).unwrap();
    // Both objects are live allocations in this domain, and no GC can run inside this setter.
    unsafe { set_child(parent, child) };
    assert_eq!(heap.collect(), Ok(1));
    assert!(heap.hold_host_root(unrelated.addr()).is_err());
    let proof = heap.hold_host_root(child.addr()).expect("generated write must retain the child");
    assert!(heap.release_host_root(proof));

    // Clear the same field through generated code; the root still keeps the parent alive.
    unsafe { set_child(parent, std::ptr::null_mut()) };
    assert_eq!(heap.collect(), Ok(1));
    assert!(heap.hold_host_root(child.addr()).is_err());
    heap.leave_root_frame(frame).unwrap();
    assert_eq!(heap.collect(), Ok(1));
    assert_eq!(heap.live_count(), 0);
    drop(module);
    folder.close().expect("remove probe directory after unload");
}
