//! Win64 generated code and the collector agree on managed object addresses and trace offsets.

#![cfg(all(windows, target_arch = "x86_64"))]

use std::{ffi::c_void, fs, os::windows::ffi::OsStrExt, path::Path, ptr};

use compiler_emitter::emitter_backend_machine::{
    NativeRuntimeLink, X64CallConv, X64Platform, X64ProgramFunction, X64TextInstruction as Lir, compile_shared_container, encode_x64_program, publish_safepoint,
    Win64ConditionalReference, Win64GuardedAllocation, Win64TagTest, Win64TraceRegion, X86_64OperatorCode as Op,
    allocate_guarded_win64, allocate_untraced_bytes_win64, publish_initialized_extent_win64, replace_root_snapshot,
    allocate_typed_storage_win64, allocate_windowed_win64, clear_trace_window_win64, publish_trace_window_win64,
};
use interpreter_gc::native::{NativeCollectionStats, NativeHeap, NativeHeapStats, TraceRegion};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

struct LoadedModule(*mut c_void);

impl LoadedModule {
    fn open(path: &Path) -> Self {
        assert!(path.is_absolute(), "load Win64 DLL by absolute path");
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // Search the module directory and System32 for dependent DLLs.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), 0x900) };
        assert!(!module.is_null(), "load {}: {}", path.display(), std::io::Error::last_os_error());
        Self(module)
    }
}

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
    let module = LoadedModule::open(&path);
    // The encoder above defines this symbol with exactly two Win64 pointer arguments.
    let symbol = unsafe { GetProcAddress(module.0, c"set_child".as_ptr().cast()) };
    assert!(!symbol.is_null(), "resolve emitted setter");
    let set_child: unsafe extern "system" fn(*mut u8, *mut u8) = unsafe { std::mem::transmute(symbol) };

    let mut heap = NativeHeap::default();
    let frame = heap.enter_root_frame(1).unwrap();
    let parent = heap.allocate(64, TraceRegion::new(2 * word, vec![word]).unwrap(), None).unwrap();
    let scalar = TraceRegion::new(word, []).unwrap();
    let unrelated = heap.allocate(word, TraceRegion::new(word, []).unwrap(), None).unwrap();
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

#[repr(C)]
struct Region {
    bytes: usize,
    reference_offsets: *const usize,
    reference_count: usize,
}

#[repr(C)]
struct GuardedRegion {
    fixed: Region,
    conditional: *const c_void,
    conditional_count: usize,
}

#[test]
#[ignore = "requires the separately built GC runtime DLL in NYAR_GC_RUNTIME_DLL"]
fn emitted_win64_code_calls_the_runtime_through_pe_imports() {
    let runtime = std::env::var_os("NYAR_GC_RUNTIME_DLL").expect("path to the freshly built runtime DLL");
    let runtime = Path::new(&runtime);
    let name = runtime.file_name().unwrap().to_str().unwrap();
    let folder = boost_fs::temp::create_folder().expect("allocate probe directory");
    let runtime_copy = folder.path().join(name);
    fs::copy(runtime, &runtime_copy).expect("stage runtime beside the emitted DLL");

    let make_thunk = |function: &str, symbol: &str, arity: u8| {
        let mut instructions = (0..arity)
            .map(|index| {
                let slot = u16::from(index);
                if index < 4 {
                    Lir::LoadParam { index, slot }
                } else {
                    Lir::LoadStackParam { index: (index - 4).into(), slot }
                }
            })
            .collect::<Vec<_>>();
        instructions.extend((0..arity).map(|index| {
            let slot = u16::from(index);
            if index < 4 {
                Lir::LoadSlotToArg { slot, index }
            } else {
                Lir::StoreSlotToStackArg { slot, index: (index - 4).into() }
            }
        }));
        instructions.push(Lir::CallImport { module: name.into(), field: symbol.into() });
        instructions.push(Lir::Return);
        X64ProgramFunction { name: function.into(), slot_count: arity.into(), instructions }
    };
    let publish = |symbol: &str, roots: &[u16], may_collect: bool| {
        let scratch = (roots.len() + 1) as u16;
        let mut instructions = (0..scratch).map(|slot| Lir::LoadParam { index: slot as u8, slot }).collect::<Vec<_>>();
        let publication = if may_collect { publish_safepoint } else { replace_root_snapshot };
        instructions.extend(publication(NativeRuntimeLink::Import(name), 0, roots, scratch).expect("lower root snapshot"));
        instructions.push(Lir::Return);
        X64ProgramFunction { name: symbol.into(), slot_count: scratch + roots.len() as u16 + 2, instructions }
    };
    let mut allocate_bytes = vec![Lir::LoadParam { index: 0, slot: 0 }, Lir::LoadParam { index: 1, slot: 1 }];
    allocate_bytes.extend(allocate_untraced_bytes_win64(NativeRuntimeLink::Import(name), 0, 1, 32, 2, 1, 0).unwrap());
    allocate_bytes.extend([Lir::Return, Lir::Label(0), Lir::LoadI64(0), Lir::Return]);
    let runtime_link = NativeRuntimeLink::Import(name);
    let mut allocate_elements = vec![Lir::LoadParam { index: 0, slot: 0 }, Lir::LoadParam { index: 1, slot: 1 }];
    let layout = Win64GuardedAllocation {
        alignment: 16,
        prefix: Win64TraceRegion { bytes: 8, references: &[0], conditional: &[] },
        tail: Some((Win64TraceRegion {
            bytes: 24, references: &[], conditional: &[Win64ConditionalReference {
                offset: 16, tests: &[Win64TagTest::U32 { offset: 4, expected: 7 }, Win64TagTest::U64 { offset: 8, expected: 91 }],
            }],
        }, 1)),
    };
    assert!(allocate_guarded_win64(runtime_link, 0, layout, 1, 1, 0).is_err());
    let (allocation, scratch_end) = allocate_guarded_win64(runtime_link, 0, layout, 2, 1, 0).unwrap();
    allocate_elements.extend(allocation);
    allocate_elements.extend([Lir::Return, Lir::Label(0), Lir::LoadI64(0), Lir::Return]);
    let mut allocate_windowed = vec![Lir::LoadParam { index: 0, slot: 0 }, Lir::LoadParam { index: 1, slot: 1 }];
    let (allocation, window_scratch_end) = allocate_windowed_win64(runtime_link, 0, layout, 2, 1, 0).unwrap();
    allocate_windowed.extend(allocation);
    allocate_windowed.extend([Lir::Return, Lir::Label(0), Lir::LoadI64(0), Lir::Return]);
    let mut window: Vec<_> = (0u8..4).map(|index| Lir::LoadParam { index, slot: u16::from(index) }).collect();
    window.push(Lir::LoadStackParam { index: 0, slot: 4 });
    window.extend(publish_trace_window_win64(runtime_link, 0, 1, 2, 3, 4));
    window.push(Lir::Return);
    let mut clear = vec![Lir::LoadParam { index: 0, slot: 0 }, Lir::LoadParam { index: 1, slot: 1 }];
    clear.extend(clear_trace_window_win64(runtime_link, 0, 1));
    clear.push(Lir::Return);
    let mut extent: Vec<_> = (0..3).map(|index| Lir::LoadParam { index, slot: u16::from(index) }).collect();
    extent.extend(publish_initialized_extent_win64(runtime_link, 0, 1, 2));
    extent.push(Lir::Return);
    let mut typed: Vec<_> = (0..3).map(|index| Lir::LoadParam { index, slot: u16::from(index) }).collect();
    let element = Win64TraceRegion { bytes: 1, references: &[], conditional: &[] };
    assert!(allocate_typed_storage_win64(runtime_link, 0, 1, 1, element, 2, 2, 1, 0).is_err());
    let (allocate_typed, typed_end) = allocate_typed_storage_win64(runtime_link, 0, 1, 1, element, 2, 3, 1, 0).unwrap();
    typed.extend(allocate_typed);
    typed.extend([Lir::LoadI64(1), Lir::Return, Lir::Label(0), Lir::LoadI64(0), Lir::Return]);
    let direct_sum = |width: u8, writable: bool| {
        let address = [
            Lir::LoadSlot(6), Lir::LoadSlotToRcx(2), Lir::Operator(Op::I64Multiply),
            Lir::LoadSlotToRcx(4), Lir::Operator(Op::I64Add),
        ];
        let instructions = vec![
            Lir::LoadParam { index: 0, slot: 0 }, Lir::LoadParam { index: 1, slot: 1 },
            Lir::LoadI64(i64::from(width)), Lir::StoreSlot(2), Lir::LoadI64(i64::from(writable)), Lir::StoreSlot(3),
            Lir::LoadSlotToArg { slot: 0, index: 0 }, Lir::LoadSlotToArg { slot: 1, index: 1 },
            Lir::LoadSlotToArg { slot: 2, index: 2 }, Lir::LoadSlotToArg { slot: 3, index: 3 },
            Lir::StoreSlotAddressToStackArg { slot: 4, index: 0 }, Lir::StoreSlotAddressToStackArg { slot: 5, index: 1 },
            runtime_link.call("nyar_gc_v0_borrow_plain_storage_view"), Lir::ZeroExtend32, Lir::JumpIfZero(1),
            Lir::LoadI64(-1), Lir::Return, Lir::Label(1),
            Lir::LoadI64(0), Lir::StoreSlot(6), Lir::StoreSlot(7),
            Lir::Label(2), Lir::LoadSlot(6), Lir::LoadSlotToRcx(5), Lir::Operator(Op::I64CompareLessThanUnsigned), Lir::JumpIfZero(3),
        ];
        let mut instructions = instructions;
        instructions.extend(address.iter().cloned());
        instructions.push(Lir::LoadMemoryAtRax { width, signed: false });
        if writable {
            instructions.extend([Lir::AddRaxImmediate(-1), Lir::StoreSlot(8)]);
            instructions.extend(address);
            instructions.extend([Lir::LoadSlotToRdx(8), Lir::StoreMemoryAtRaxFromRdx { width }, Lir::LoadSlot(8)]);
        }
        instructions.extend([
            Lir::LoadSlotToRcx(7), Lir::Operator(Op::I64Add), Lir::StoreSlot(7),
            Lir::LoadSlot(6), Lir::AddRaxImmediate(1), Lir::StoreSlot(6), Lir::Jump(2),
            Lir::Label(3), Lir::LoadSlot(7), Lir::Return,
        ]);
        let loop_start = instructions.iter().position(|op| *op == Lir::Label(2)).unwrap();
        assert!(!instructions[loop_start..].iter().any(|op| matches!(op, Lir::CallImport { .. } | Lir::Call(_) | Lir::CallSlot { .. })));
        let operation = if writable { "decrement" } else { "sum" };
        X64ProgramFunction { name: format!("{operation}_width_{width}"), slot_count: 9, instructions }
    };
    let functions = [
        make_thunk("allocate", "nyar_gc_v0_allocate", 6),
        X64ProgramFunction { name: "allocate_bytes".into(), slot_count: 9, instructions: allocate_bytes },
        X64ProgramFunction { name: "allocate_elements".into(), slot_count: scratch_end, instructions: allocate_elements },
        X64ProgramFunction { name: "allocate_windowed".into(), slot_count: window_scratch_end, instructions: allocate_windowed },
        X64ProgramFunction { name: "publish_extent".into(), slot_count: 3, instructions: extent },
        X64ProgramFunction { name: "publish_window".into(), slot_count: 5, instructions: window },
        X64ProgramFunction { name: "clear_window".into(), slot_count: 2, instructions: clear },
        X64ProgramFunction { name: "attach_storage".into(), slot_count: typed_end, instructions: typed },
        direct_sum(1, false), direct_sum(8, false), direct_sum(1, true), direct_sum(8, true),
        make_thunk("allocate_storage", "nyar_gc_v0_storage_allocate", 5),
        make_thunk("storage_view", "nyar_gc_v0_storage_view", 6),
        make_thunk("write_storage", "nyar_gc_v0_storage_write", 6),
        make_thunk("read_storage", "nyar_gc_v0_storage_read", 5),
        make_thunk("collect", "nyar_gc_v0_collect", 2),
        make_thunk("stats", "nyar_gc_v0_stats", 2),
        make_thunk("collection_stats", "nyar_gc_v0_collection_stats", 2),
        make_thunk("push_frame", "nyar_gc_v0_push_frame", 2),
        make_thunk("pop_frame", "nyar_gc_v0_pop_frame", 1),
        publish("publish_two", &[1, 2], false),
        publish("publish_one", &[1], false),
        publish("publish_none", &[], false),
        publish("safepoint", &[1], true),
        make_thunk("hold_root", "nyar_gc_v0_hold_host_root", 3),
        make_thunk("resolve_root", "nyar_gc_v0_resolve_host_root", 3),
        make_thunk("release_root", "nyar_gc_v0_release_host_root", 2),
    ];
    let image = encode_x64_program(&functions, X64CallConv::Win64).expect("encode Win64 runtime thunks");
    let bytes = compile_shared_container(X64Platform::windows_x64(), &image).expect("assemble PE imports");
    let path = folder.path().join("runtime_caller.dll");
    fs::write(&path, bytes).expect("write emitted DLL");
    // Load the caller first: its import table must resolve the runtime on disk.
    let module = LoadedModule::open(&path);
    let runtime = LoadedModule::open(&runtime_copy);
    let symbol = |module: &LoadedModule, name: &std::ffi::CStr| {
        let address = unsafe { GetProcAddress(module.0, name.as_ptr().cast()) };
        assert!(!address.is_null(), "resolve {name:?}");
        address
    };
    // Each symbol is paired with the exact Win64 ABI used by its emitted thunk or runtime export.
    unsafe {
        let create: unsafe extern "system" fn() -> *mut c_void = std::mem::transmute(symbol(&runtime, c"nyar_gc_v0_create"));
        let destroy: unsafe extern "system" fn(*mut c_void) = std::mem::transmute(symbol(&runtime, c"nyar_gc_v0_destroy"));
        let allocate: unsafe extern "system" fn(*mut c_void, usize, *const Region, *const Region, usize, *mut *mut u8) -> u32 =
            std::mem::transmute(symbol(&module, c"allocate"));
        let allocate_bytes: unsafe extern "system" fn(*mut c_void, usize) -> *mut u8 =
            std::mem::transmute(symbol(&module, c"allocate_bytes"));
        let allocate_elements: unsafe extern "system" fn(*mut c_void, usize) -> *mut u8 =
            std::mem::transmute(symbol(&module, c"allocate_elements"));
        let publish_extent: unsafe extern "system" fn(*mut c_void, *mut u8, usize) -> u32 =
            std::mem::transmute(symbol(&module, c"publish_extent"));
        let allocate_windowed: unsafe extern "system" fn(*mut c_void, usize) -> *mut u8 =
            std::mem::transmute(symbol(&module, c"allocate_windowed"));
        let publish_window: unsafe extern "system" fn(*mut c_void, *mut u8, *mut u8, usize, usize) -> u32 =
            std::mem::transmute(symbol(&module, c"publish_window"));
        let clear_window: unsafe extern "system" fn(*mut c_void, *mut u8) -> u32 =
            std::mem::transmute(symbol(&module, c"clear_window"));
        let attach_storage: unsafe extern "system" fn(*mut c_void, *const u8, usize) -> usize =
            std::mem::transmute(symbol(&module, c"attach_storage"));
        let write_storage: unsafe extern "system" fn(*mut c_void, *const u8, usize, *const u8, usize, u32) -> u32 =
            std::mem::transmute(symbol(&module, c"write_storage"));
        let read_storage: unsafe extern "system" fn(*mut c_void, *const u8, usize, *mut u8, usize) -> u32 =
            std::mem::transmute(symbol(&module, c"read_storage"));
        let allocate_storage: unsafe extern "system" fn(*mut c_void, *const u8, usize, *const GuardedRegion, usize) -> u32 =
            std::mem::transmute(symbol(&module, c"allocate_storage"));
        let storage_view: unsafe extern "system" fn(*mut c_void, *const u8, *const u8, usize, usize, u32) -> u32 =
            std::mem::transmute(symbol(&module, c"storage_view"));
        let collect: unsafe extern "system" fn(*mut c_void, *mut usize) -> u32 = std::mem::transmute(symbol(&module, c"collect"));
        let stats: unsafe extern "system" fn(*mut c_void, *mut NativeHeapStats) -> u32 = std::mem::transmute(symbol(&module, c"stats"));
        let collection_stats: unsafe extern "system" fn(*mut c_void, *mut NativeCollectionStats) -> u32 =
            std::mem::transmute(symbol(&module, c"collection_stats"));
        let push_frame: unsafe extern "system" fn(*mut c_void, usize) -> u32 = std::mem::transmute(symbol(&module, c"push_frame"));
        let pop_frame: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(symbol(&module, c"pop_frame"));
        let publish_two: unsafe extern "system" fn(*mut c_void, usize, usize) -> u32 = std::mem::transmute(symbol(&module, c"publish_two"));
        let publish_one: unsafe extern "system" fn(*mut c_void, usize) -> u32 = std::mem::transmute(symbol(&module, c"publish_one"));
        let safepoint: unsafe extern "system" fn(*mut c_void, usize) -> u32 = std::mem::transmute(symbol(&module, c"safepoint"));
        let publish_none: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(symbol(&module, c"publish_none"));
        type RootToken = [usize; 2];
        let hold_root: unsafe extern "system" fn(*mut c_void, *mut u8, *mut RootToken) -> u32 =
            std::mem::transmute(symbol(&module, c"hold_root"));
        let resolve_root: unsafe extern "system" fn(*mut c_void, *const RootToken, *mut *mut u8) -> u32 =
            std::mem::transmute(symbol(&module, c"resolve_root"));
        let release_root: unsafe extern "system" fn(*mut c_void, *const RootToken) -> u32 =
            std::mem::transmute(symbol(&module, c"release_root"));
        let heap = create();
        let foreign = create();
        let word = size_of::<usize>();
        let prefix = Region { bytes: 0, reference_offsets: ptr::null(), reference_count: 0 };
        let element = Region { bytes: word, reference_offsets: ptr::null(), reference_count: 0 };
        let (mut base, mut count) = (ptr::null_mut(), 99);
        // The element count and result pointer both cross Win64 stack argument slots.
        let invalid = allocate(heap, word, &prefix, ptr::null(), 3, &mut base);
        assert_eq!(invalid, 1);
        assert!(base.is_null());
        assert_eq!(allocate(heap, word, &prefix, &element, 3, &mut base), 0);
        assert!(!base.is_null());
        assert_eq!(base.cast::<usize>().add(2).read(), 0);
        let mut token = [0; 2];
        let mut borrowed = ptr::null_mut();
        assert_eq!(hold_root(heap, base, &mut token), 0);
        assert_eq!(resolve_root(foreign, &token, &mut borrowed), 3);
        assert!(borrowed.is_null());
        assert_eq!(release_root(foreign, &token), 3);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 0);
        let mut accounting = NativeHeapStats::default();
        assert_eq!(stats(heap, &mut accounting), 0);
        assert_eq!(accounting.live_requested_bytes, 3 * word);
        assert_eq!(accounting.live_objects, 1);
        assert_eq!(resolve_root(heap, &token, &mut borrowed), 0);
        assert_eq!(borrowed, base);
        assert_eq!(release_root(heap, &token), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 1);
        assert_eq!(stats(heap, &mut accounting), 0);
        assert_eq!(accounting.live_backing_bytes, 0);
        assert_eq!(accounting.reclaimed_objects, 1);
        borrowed = ptr::null_mut();
        assert_eq!(resolve_root(heap, &token, &mut borrowed), 3);
        assert!(borrowed.is_null());
        assert_eq!(release_root(heap, &token), 3);

        // A shorter snapshot must drop roots from the previous safepoint,
        // while leaving roots on a suspended caller's frame untouched.
        let (mut caller, mut keep, mut scratch) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let scalar = Region { bytes: word, reference_offsets: ptr::null(), reference_count: 0 };
        assert_eq!(push_frame(heap, 1), 0);
        assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut caller), 0);
        assert_eq!(publish_one(heap, caller.addr()), 0);
        assert_eq!(push_frame(heap, 2), 0);
        assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut keep), 0);
        keep.cast::<usize>().write(23);
        for round in 1..=32 {
            assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut scratch), 0);
            assert_eq!(publish_two(heap, keep.addr(), scratch.addr()), 0);
            assert_eq!(publish_two(heap, 0, scratch.addr() + 1), 4);
            assert_eq!(collect(heap, &mut count), 0);
            assert_eq!(count, 0, "failed publication must preserve the previous snapshot");
            assert_eq!(publish_one(heap, keep.addr()), 0);
            assert_eq!(collect(heap, &mut count), 0);
            assert_eq!(count, 1);
            assert_eq!(stats(heap, &mut accounting), 0);
            assert_eq!(accounting.live_objects, 2);
            assert_eq!(accounting.live_requested_bytes, 2 * word);
            assert_eq!(accounting.reclaimed_objects, round + 1);
            assert_eq!(keep.cast::<usize>().read(), 23);
        }
        assert_eq!(pop_frame(heap), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 1);
        assert_eq!(publish_none(heap), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 1);
        assert_eq!(pop_frame(heap), 0);
        assert_eq!(publish_none(heap), 3);
        assert_eq!(stats(heap, &mut accounting), 0);
        assert_eq!(accounting.live_objects, 0);
        assert_eq!(accounting.acquired_bytes, accounting.reclaimed_bytes);
        // Neither the outer frame nor the current value may be swept in a
        // long-running call. The caller drives allocation but never asks for
        // an explicit collection inside this loop.
        assert_eq!(push_frame(heap, 1), 0);
        assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut caller), 0);
        caller.cast::<usize>().write(19);
        assert_eq!(publish_one(heap, caller.addr()), 0);
        assert_eq!(push_frame(heap, 1), 0);
        assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut keep), 0);
        keep.cast::<usize>().write(29);
        assert_eq!(safepoint(heap, keep.addr()), 0);
        let large = Region { bytes: 128 * 1024, ..scalar };
        let mut cycles = NativeCollectionStats::default();
        assert_eq!(collection_stats(heap, &mut cycles), 0);
        let before = cycles.collections;
        assert_eq!(cycles.debt_collections, 0);
        for _ in 0..32 {
            assert_eq!(allocate(heap, word, &large, ptr::null(), 0, &mut scratch), 0);
            assert_eq!(safepoint(heap, keep.addr()), 0);
            assert_eq!(stats(heap, &mut accounting), 0);
            assert!(accounting.live_requested_bytes <= large.bytes + 2 * word);
            assert_eq!(caller.cast::<usize>().read(), 19);
            assert_eq!(keep.cast::<usize>().read(), 29);
        }
        assert_eq!(collection_stats(heap, &mut cycles), 0);
        assert_eq!(cycles.collections - before, 16, "two allocations trigger one collection");
        assert_eq!(cycles.debt_collections, 16);
        assert_eq!((cycles.last_before_objects, cycles.last_after_objects), (4, 2));
        assert_eq!((cycles.last_before_backing_bytes, cycles.last_after_backing_bytes), (2 * large.bytes + 2 * word, 2 * word));
        assert_eq!((cycles.peak_backing_bytes, cycles.peak_root_frames, cycles.peak_root_slots, cycles.peak_host_roots),
            (2 * large.bytes + 2 * word, 2, 3, 1));
        assert_eq!(accounting.live_objects, 2);
        assert_eq!(pop_frame(heap), 0);
        assert_eq!(pop_frame(heap), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 2);
        assert_eq!(collection_stats(heap, &mut cycles), 0);
        assert_eq!(cycles.last_after_objects, 0);
        assert_eq!(cycles.debt_collections, 16);
        assert_eq!((cycles.peak_surviving_objects, cycles.peak_surviving_backing_bytes), (3, 3 * word));
        assert_eq!(push_frame(foreign, 1), 0);
        // A real runtime size crosses the generated call, including zero and
        // sizes unrelated to the native word. Scalar bytes are never roots.
        for bytes in [0, 1, 19, 8193] {
            let buffer = allocate_bytes(foreign, bytes);
            assert!(!buffer.is_null());
            assert_eq!(buffer.addr() % 32, 0);
            assert!(std::slice::from_raw_parts(buffer, bytes).iter().all(|byte| *byte == 0));
            if bytes >= word {
                buffer.cast::<usize>().write(usize::MAX);
            }
            assert_eq!(publish_one(foreign, buffer.addr()), 0);
            assert_eq!(collect(foreign, &mut count), 0);
            assert_eq!(count, 0);
            assert_eq!(stats(foreign, &mut accounting), 0);
            assert_eq!(accounting.live_requested_bytes, bytes);
            assert_eq!(publish_none(foreign), 0);
            assert_eq!(collect(foreign, &mut count), 0);
            assert_eq!(count, 1);
        }
        assert!(allocate_bytes(foreign, usize::MAX).is_null());
        assert_eq!(stats(foreign, &mut accounting), 0);
        assert_eq!(accounting.live_backing_bytes, 0);
        assert_eq!(accounting.allocations, 4);
        assert_eq!(pop_frame(foreign), 0);

        let array = allocate_elements(heap, 3);
        assert!(!array.is_null());
        assert_eq!(array.addr() % 16, 0);
        assert!(allocate_elements(heap, usize::MAX).is_null());
        let (mut metadata, mut element_value) = (ptr::null_mut(), ptr::null_mut());
        assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut metadata), 0);
        assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut element_value), 0);
        element_value.cast::<usize>().write(741);
        array.cast::<*mut u8>().write(metadata);
        let span = array.add(8);
        let write = |element: usize, tag: u32, inner: usize, payload: usize| {
            let base = span.add(element * 24);
            base.add(4).cast::<u32>().write(tag);
            base.add(8).cast::<usize>().write(inner);
            base.add(16).cast::<usize>().write(payload);
        };
        write(0, 7, 91, element_value.addr());
        write(1, 7, 92, usize::MAX);
        write(2, 7, 91, usize::MAX);
        assert_eq!(push_frame(heap, 2), 0);
        // Before publication the array does not trace any element. A temporary
        // root protects the known live value while initialization is in progress.
        assert_eq!(publish_two(heap, array.addr(), element_value.addr()), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 0);
        assert_eq!(publish_extent(heap, array, 4), 1);
        assert_eq!(publish_extent(heap, array, 2), 0);
        assert_eq!(publish_one(heap, array.addr()), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 0);
        assert_eq!(element_value.cast::<usize>().read(), 741);
        // Change the outer tag; the stale payload must not retain the child.
        span.add(4).cast::<u32>().write(8);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 1);
        assert_eq!(stats(heap, &mut accounting), 0);
        assert_eq!(accounting.live_objects, 2);
        assert_eq!(pop_frame(heap), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 2);

        let backing = allocate_windowed(heap, 3);
        assert!(!backing.is_null());
        assert!(allocate_windowed(heap, usize::MAX).is_null());
        let (mut view, mut value) = (ptr::null_mut(), ptr::null_mut());
        assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut view), 0);
        assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut value), 0);
        value.cast::<usize>().write(829);
        let inside = backing.add(8 + 2 * 24);
        inside.add(4).cast::<u32>().write(7);
        inside.add(8).cast::<usize>().write(91);
        inside.add(16).cast::<usize>().write(value.addr());
        assert_eq!(push_frame(heap, 1), 0);
        assert_eq!(publish_one(heap, view.addr()), 0);
        assert_eq!(publish_window(heap, view, backing, 2, 3), 0);
        assert_eq!(publish_window(heap, view, backing, 2, 4), 1);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 0);
        assert_eq!(value.cast::<usize>().read(), 829);
        assert_eq!(clear_window(heap, view), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 2);
        assert_eq!(pop_frame(heap), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 1);
        let mut holder = ptr::null_mut();
        assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, &mut holder), 0);
        assert_eq!(push_frame(heap, 1), 0);
        assert_eq!(publish_one(heap, holder.addr()), 0);
        assert_eq!(attach_storage(heap, holder, usize::MAX), 0);
        assert_eq!(attach_storage(heap, holder, 19), 1);
        assert_eq!(attach_storage(heap, holder, 19), 0);
        let mut output = 0x9au8;
        assert_eq!(read_storage(heap, holder, 0, &mut output, 1), 1);
        assert_eq!(output, 0x9a);
        for (index, byte) in [0x63u8, 0, 0xff].iter().enumerate() {
            assert_eq!(write_storage(heap, holder, index, byte, 1, 1), 0);
        }
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 0);
        for (index, byte) in [0x63u8, 0, 0xff].iter().enumerate() {
            assert_eq!(read_storage(heap, holder, index, &mut output, 1), 0);
            assert_eq!(output, *byte);
        }
        assert_eq!(pop_frame(heap), 0);
        assert_eq!(collect(heap, &mut count), 0);
        assert_eq!(count, 2);
        assert_eq!(stats(heap, &mut accounting), 0);
        assert_eq!(accounting.live_backing_bytes, 0);
        for (width, name, write_name, values) in [
            (1, c"sum_width_1", c"decrement_width_1", [13usize, 211, 255]),
            (8, c"sum_width_8", c"decrement_width_8", [76_013usize, 241_211, 567_255]),
        ] {
            let sum: unsafe extern "system" fn(*mut c_void, *const u8) -> usize = std::mem::transmute(symbol(&module, name));
            let decrement: unsafe extern "system" fn(*mut c_void, *const u8) -> usize = std::mem::transmute(symbol(&module, write_name));
            let mut owner = ptr::null_mut();
            let mut view = ptr::null_mut();
            let mut mutable_view = ptr::null_mut();
            for holder in [&mut owner, &mut view, &mut mutable_view] { assert_eq!(allocate(heap, word, &scalar, ptr::null(), 0, holder), 0); }
            let layout = GuardedRegion {
                fixed: Region { bytes: width, reference_offsets: ptr::null(), reference_count: 0 },
                conditional: ptr::null(), conditional_count: 0,
            };
            assert_eq!(allocate_storage(heap, owner, width, &layout, values.len()), 0);
            for (index, value) in values.iter().enumerate() {
                assert_eq!(write_storage(heap, owner, index, value.to_le_bytes().as_ptr(), width, 1), 0);
            }
            assert_eq!(sum(heap, owner), usize::MAX);
            assert_eq!(storage_view(heap, view, owner, 1, 3, 0), 0);
            assert_eq!(storage_view(heap, mutable_view, owner, 1, 3, 1), 0);
            assert_eq!(push_frame(heap, 2), 0);
            assert_eq!(publish_two(heap, view.addr(), mutable_view.addr()), 0);
            assert_eq!(collect(heap, &mut count), 0);
            assert_eq!(count, 1, "only the old owner is gone");
            assert_eq!(sum(heap, view), values[1] + values[2]);
            assert_eq!(decrement(heap, view), usize::MAX);
            assert_eq!(decrement(heap, mutable_view), values[1] + values[2] - 2);
            assert_eq!(sum(heap, view), values[1] + values[2] - 2);
            assert_eq!(pop_frame(heap), 0);
            assert_eq!(collect(heap, &mut count), 0);
            assert_eq!(count, 3);
        }
        eprintln!("Win64 fixed views: one acquisition per loop, direct 1- and 8-byte loads/stores, and no GC calls in the loop");
        destroy(foreign);
        destroy(heap);
    }
    drop(module);
    drop(runtime);
    folder.close().expect("remove probe directory after unload");
}
