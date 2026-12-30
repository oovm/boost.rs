//! Freestanding static library for the Win64 native heap ABI.
//! Build this entry directly with rustc as a staticlib; it shares the collector
//! and ABI with the hosted library and excludes the hosted file bridge.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
compile_error!("the freestanding native heap target requires Win64");

extern crate alloc;

mod abi;
#[path = "../../interpreter.gc/src/mark.rs"]
mod mark;
#[path = "../../interpreter.gc/src/native.rs"]
mod native;
pub use abi::*;

use core::{
    alloc::{GlobalAlloc, Layout},
    ffi::c_void,
    ptr,
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessHeap() -> *mut c_void;
    fn HeapAlloc(heap: *mut c_void, flags: u32, bytes: usize) -> *mut u8;
    fn HeapFree(heap: *mut c_void, flags: u32, base: *mut u8) -> i32;
}

const WIN64_HEAP_ALIGNMENT: usize = 16;

struct WindowsHeap;

#[global_allocator]
static ALLOCATOR: WindowsHeap = WindowsHeap;

// Win64 HeapAlloc guarantees 16-byte alignment. Higher alignment uses
// padding and records the actual allocation base immediately before the
// aligned address. The runtime allocation ledger is independent of this
// platform allocator and still owns all language-visible objects.
unsafe impl GlobalAlloc for WindowsHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let heap = unsafe { GetProcessHeap() };
        if heap.is_null() {
            return ptr::null_mut();
        }
        if layout.align() <= WIN64_HEAP_ALIGNMENT {
            return unsafe { HeapAlloc(heap, 0, layout.size()) };
        }
        let Some(bytes) = layout.size().checked_add(layout.align() - 1 + size_of::<*mut u8>()) else {
            return ptr::null_mut();
        };
        let base = unsafe { HeapAlloc(heap, 0, bytes) };
        if base.is_null() {
            return base;
        }
        let start = unsafe { base.add(size_of::<*mut u8>()) };
        let aligned = unsafe { start.add(start.align_offset(layout.align())) };
        unsafe { aligned.cast::<*mut u8>().sub(1).write(base) };
        aligned
    }

    unsafe fn dealloc(&self, address: *mut u8, layout: Layout) {
        let base = if layout.align() <= WIN64_HEAP_ALIGNMENT {
            address
        } else {
            unsafe { address.cast::<*mut u8>().sub(1).read() }
        };
        unsafe { HeapFree(GetProcessHeap(), 0, base) };
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    // A failure reported through the ABI is recoverable. Panicking here is
    // a broken invariant or an infallible allocator path; never unwind to Node.
    unsafe { core::arch::asm!("ud2", options(noreturn, nostack)) }
}

// LLVM can lower moves and initialization to these symbols. Supply only
// their Win64 leaf implementations so linking needs no C runtime.
core::arch::global_asm!(include_str!("win64_memory.s"));
