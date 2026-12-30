//! Native AOT runtime ABI v0. The owning mutator serializes access to a heap.
//! Collection occurs only at safepoints explicitly reached by the mutator.

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(any(target_os = "windows", target_os = "linux"))]
pub mod file;

use interpreter_gc::native::{ConditionalReference, Discriminant, DiscriminantTest, NativeHeap, NativeHeapError, TraceRegion};
pub use interpreter_gc::native::{NativeHeapStats as HeapStatsV0, NativeHostRoot as HostRootV0};
use std::{mem::size_of, ptr, slice};

/// Opaque heap domain. Only pass the pointer across the ABI.
pub struct Heap(NativeHeap);

/// Input descriptor for a fixed region or one element of a trailing array.
#[repr(C)]
pub struct RegionV0 {
    pub bytes: usize,
    pub reference_offsets: *const usize,
    pub reference_count: usize,
}

/// Physical tag in a conditional reference path. Width is 4 or sizeof(usize).
#[repr(C)]
pub struct TagTestV0 {
    pub offset: usize,
    pub width: usize,
    pub expected: usize,
}

/// Reference word active only if every test in the path succeeds, in order.
#[repr(C)]
pub struct ConditionalReferenceV0 {
    pub offset: usize,
    pub tests: *const TagTestV0,
    pub test_count: usize,
}

/// Trace descriptor for a region that can contain tagged values.
#[repr(C)]
pub struct GuardedRegionV0 {
    pub fixed: RegionV0,
    pub conditional: *const ConditionalReferenceV0,
    pub conditional_count: usize,
}

/// Stable status codes. Out parameters are written only on success.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok = 0,
    InvalidArgument = 1,
    InvalidLayout = 2,
    InvalidRoot = 3,
    UnknownReference = 4,
    ResourceExhausted = 5,
}

impl From<NativeHeapError> for Status {
    fn from(error: NativeHeapError) -> Self {
        match error {
            NativeHeapError::InvalidAlignment | NativeHeapError::InvalidReferenceOffset => Self::InvalidLayout,
            NativeHeapError::InvalidElementExtent => Self::InvalidArgument,
            NativeHeapError::InvalidRootSlot | NativeHeapError::InactiveRootFrame => Self::InvalidRoot,
            NativeHeapError::UnknownReference(_) => Self::UnknownReference,
            NativeHeapError::AllocationTooLarge | NativeHeapError::RootIdentityExhausted => Self::ResourceExhausted,
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn nyar_gc_v0_create() -> *mut Heap {
    Box::into_raw(Box::new(Heap(NativeHeap::default())))
}

/// Creates a heap with an admission limit on tracked object backing bytes.
/// Exceeding the limit rejects the allocation with ResourceExhausted. This
/// does not cap collector metadata, allocator retention or the process.
#[unsafe(no_mangle)]
pub extern "C" fn nyar_gc_v0_create_bounded(backing_bytes: usize) -> *mut Heap {
    Box::into_raw(Box::new(Heap(NativeHeap::with_backing_limit(backing_bytes))))
}

/// # Safety
/// A non-null heap must be the owned pointer from create. Call once after all uses.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_destroy(heap: *mut Heap) {
    if !heap.is_null() {
        drop(unsafe { Box::from_raw(heap) });
    }
}

/// # Safety
/// A non-null heap must be live and exclusively accessible for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_push_frame(heap: *mut Heap, slots: usize) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() })
    else {
        return Status::InvalidArgument;
    };
    heap.0.enter_root_frame(slots).map_or_else(Status::from, |_| Status::Ok)
}

/// Publishes a live base pointer in the current frame. Null clears the slot.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_set_root(heap: *mut Heap, slot: usize, base: *const u8) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() })
    else {
        return Status::InvalidArgument;
    };
    let Some(frame) = heap.0.current_root_frame()
    else {
        return Status::InvalidRoot;
    };
    heap.0.publish_root(frame, slot, base.addr()).map_or_else(Status::from, |()| Status::Ok)
}

/// Replaces the current frame's entire root snapshot. Each word is a live
/// object base in this heap or zero. Omitted slots are cleared on success.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible for this call.
/// For nonzero count, addresses must point to count readable, aligned words
/// disjoint from the heap. The caller must own the active frame.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_replace_roots(heap: *mut Heap, addresses: *const usize, count: usize) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() })
    else {
        return Status::InvalidArgument;
    };
    unsafe { replace_roots(&mut heap.0, addresses, count) }.map_or_else(|status| status, |()| Status::Ok)
}

/// Publishes the active frame's root snapshot and pays allocation debt if due.
/// An invalid snapshot leaves all roots unchanged and does not collect. Once
/// published, the new snapshot remains active even if collection reports an
/// invalid reachable edge. In that case nothing is swept.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible. For nonzero count,
/// addresses must point to count readable, aligned words disjoint from the heap.
/// The caller owns the active frame and must publish every live object through
/// this snapshot, suspended frames, or persistent host roots before collecting.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_safepoint(heap: *mut Heap, addresses: *const usize, count: usize) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else {
        return Status::InvalidArgument;
    };
    if let Err(status) = unsafe { replace_roots(&mut heap.0, addresses, count) } {
        return status;
    }
    heap.0.collect_if_due().map_or_else(Status::from, |_| Status::Ok)
}

unsafe fn replace_roots(heap: &mut NativeHeap, addresses: *const usize, count: usize) -> Result<(), Status> {
    let frame = heap.current_root_frame().ok_or(Status::InvalidRoot)?;
    if count != 0 && (addresses.is_null() || !addresses.is_aligned() || count > isize::MAX as usize / size_of::<usize>()) {
        return Err(Status::InvalidArgument);
    }
    let addresses = if count == 0 { &[] } else { unsafe { slice::from_raw_parts(addresses, count) } };
    heap.replace_roots(frame, addresses).map_err(Status::from)
}

/// # Safety
/// A non-null heap must be live and exclusively accessible. The caller must own
/// the current frame and pop it exactly once, including on error paths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_pop_frame(heap: *mut Heap) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() })
    else {
        return Status::InvalidArgument;
    };
    let Some(frame) = heap.0.current_root_frame()
    else {
        return Status::InvalidRoot;
    };
    heap.0.leave_root_frame(frame).map_or_else(Status::from, |()| Status::Ok)
}

/// Acquires a persistent root for a live object base in this heap. The host
/// retains the opaque two-word token and releases it when it no longer owns
/// the root. Copying a token does not acquire another root.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible. A non-null out
/// pointer must be valid for a disjoint, aligned token write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_hold_host_root(heap: *mut Heap, base: *const u8, out: *mut HostRootV0) -> Status {
    if out.is_null() {
        return Status::InvalidArgument;
    }
    let Some(heap) = (unsafe { heap.as_mut() })
    else {
        return Status::InvalidArgument;
    };
    match heap.0.hold_host_root(base.addr()) {
        Ok(root) => {
            unsafe { ptr::write(out, root) };
            Status::Ok
        }
        Err(error) => error.into(),
    }
}

/// Looks up a live root in this heap. A released or foreign token is rejected.
/// The returned object is borrowed while the root remains held.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible. Non-null token
/// and out pointers must be valid for aligned, disjoint reads and writes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_resolve_host_root(heap: *mut Heap, root: *const HostRootV0, out: *mut *mut u8) -> Status {
    if out.is_null() {
        return Status::InvalidArgument;
    }
    let (Some(heap), Some(root)) = (unsafe { (heap.as_mut(), root.as_ref()) })
    else {
        return Status::InvalidArgument;
    };
    let Some(address) = heap.0.host_root_address(*root) else {
        return Status::InvalidRoot;
    };
    unsafe { ptr::write(out, address) };
    Status::Ok
}

/// Releases a persistent root. A released or foreign token has no effect.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible. A non-null token
/// pointer must be valid for an aligned read, disjoint from the heap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_release_host_root(heap: *mut Heap, root: *const HostRootV0) -> Status {
    let (Some(heap), Some(root)) = (unsafe { (heap.as_mut(), root.as_ref()) })
    else {
        return Status::InvalidArgument;
    };
    if heap.0.release_host_root(*root) { Status::Ok } else { Status::InvalidRoot }
}

unsafe fn copy_region(region: &RegionV0) -> Result<TraceRegion, Status> {
    let offsets = unsafe { descriptor_slice(region.reference_offsets, region.reference_count) }?;
    TraceRegion::new(region.bytes, offsets).map_err(Status::from)
}

// The caller provides valid, readable descriptor data for the duration of
// the call. Check representability before forming the slice.
unsafe fn descriptor_slice<'a, T>(data: *const T, count: usize) -> Result<&'a [T], Status> {
    if count == 0 {
        return Ok(&[]);
    }
    if data.is_null() || !data.is_aligned() || count > isize::MAX as usize / size_of::<T>() {
        return Err(Status::InvalidLayout);
    }
    Ok(unsafe { slice::from_raw_parts(data, count) })
}

unsafe fn copy_guarded_region(region: &GuardedRegionV0) -> Result<TraceRegion, Status> {
    let offsets = unsafe { descriptor_slice(region.fixed.reference_offsets, region.fixed.reference_count) }?;
    let conditional = unsafe { descriptor_slice(region.conditional, region.conditional_count) }?;
    let mut references = Vec::new();
    references.try_reserve_exact(conditional.len()).map_err(|_| Status::ResourceExhausted)?;
    for reference in conditional {
        let tests = unsafe { descriptor_slice(reference.tests, reference.test_count) }?;
        let mut guards = Vec::new();
        guards.try_reserve_exact(tests.len()).map_err(|_| Status::ResourceExhausted)?;
        for test in tests {
            let value = match test.width {
                4 => Discriminant::U32(u32::try_from(test.expected).map_err(|_| Status::InvalidLayout)?),
                n if n == size_of::<usize>() => Discriminant::Word(test.expected),
                _ => return Err(Status::InvalidLayout),
            };
            guards.push(DiscriminantTest { offset: test.offset, value });
        }
        references.push(ConditionalReference { offset: reference.offset, guards: guards.into_boxed_slice() });
    }
    TraceRegion::with_conditions(region.fixed.bytes, offsets, references).map_err(Status::from)
}

/// Allocates a zeroed object. A null element descriptor selects a fixed-size object.
/// The runtime copies the pointer offsets; the caller may release descriptors after return.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible. Non-null descriptors
/// and their offset slices must be valid for reads. The out pointer must be valid
/// for a disjoint pointer write. The caller must obey NativeHeap's object access rules.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_allocate(
    heap: *mut Heap,
    alignment: usize,
    prefix: *const RegionV0,
    element: *const RegionV0,
    count: usize,
    out: *mut *mut u8,
) -> Status {
    unsafe { allocate_with(heap, alignment, prefix, element, count, count, out, copy_region) }
}

/// Allocates a zeroed object with conditionally traced reference words.
/// Descriptors are copied. Trailing capacity is initially outside the traced
/// extent. Publish initialized elements with `nyar_gc_v0_set_initialized`.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible. Descriptors (and
/// nested slices) must be valid, aligned and readable. A non-null out pointer
/// must be disjoint from the heap and valid for an aligned pointer write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_allocate_guarded(
    heap: *mut Heap,
    alignment: usize,
    prefix: *const GuardedRegionV0,
    element: *const GuardedRegionV0,
    count: usize,
    out: *mut *mut u8,
) -> Status {
    unsafe { allocate_with(heap, alignment, prefix, element, count, 0, out, copy_guarded_region) }
}

unsafe fn allocate_with<T>(
    heap: *mut Heap,
    alignment: usize,
    prefix: *const T,
    element: *const T,
    count: usize,
    initialized: usize,
    out: *mut *mut u8,
    copy: unsafe fn(&T) -> Result<TraceRegion, Status>,
) -> Status {
    if out.is_null() || (element.is_null() && count != 0) {
        return Status::InvalidArgument;
    }
    let Some(heap) = (unsafe { heap.as_mut() })
    else {
        return Status::InvalidArgument;
    };
    let Some(prefix) = (unsafe { prefix.as_ref() })
    else {
        return Status::InvalidArgument;
    };
    let prefix = match unsafe { copy(prefix) } {
        Ok(region) => region,
        Err(status) => return status,
    };
    let elements = match unsafe { element.as_ref().map(|region| copy(region)).transpose() } {
        Ok(region) => region.map(|region| (region, count)),
        Err(status) => return status,
    };
    match heap.0.allocate_with_extent(alignment, prefix, elements, initialized) {
        Ok(base) => {
            unsafe { ptr::write(out, base) };
            Status::Ok
        }
        Err(error) => error.into(),
    }
}

/// Publishes a contiguous initialized extent in a trailing array. Reducing
/// it removes edges beyond that extent. Fixed objects have no such extent.
///
/// # Safety
/// The heap must be live and exclusively accessible. Any newly visible active
/// reference slot must contain null or a live base in this heap, and any view
/// still able to read removed elements must keep the required objects live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_set_initialized(heap: *mut Heap, base: *const u8, count: usize) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() })
    else {
        return Status::InvalidArgument;
    };
    heap.0.set_initialized(base.addr(), count).map_or_else(Status::from, |()| Status::Ok)
}

/// Collects after all live roots have been published; reports the number of swept objects.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible, and all live references
/// must be reachable from published roots. The out pointer must be valid for a disjoint write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_collect(heap: *mut Heap, swept: *mut usize) -> Status {
    if swept.is_null() {
        return Status::InvalidArgument;
    }
    let Some(heap) = (unsafe { heap.as_mut() })
    else {
        return Status::InvalidArgument;
    };
    match heap.0.collect() {
        Ok(count) => {
            unsafe { ptr::write(swept, count) };
            Status::Ok
        }
        Err(error) => error.into(),
    }
}

/// Reads payload allocation and reclamation counters without collecting.
/// These counters exclude collector metadata and process allocator retention.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible. The non-null out
/// pointer must be valid for an aligned stats write and disjoint from the heap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_stats(heap: *mut Heap, out: *mut HeapStatsV0) -> Status {
    if out.is_null() {
        return Status::InvalidArgument;
    }
    let Some(heap) = (unsafe { heap.as_ref() })
    else {
        return Status::InvalidArgument;
    };
    unsafe { ptr::write(out, heap.0.stats()) };
    Status::Ok
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Domain(*mut Heap);

    impl Drop for Domain {
        fn drop(&mut self) {
            // This guard owns the heap, and all native accesses have ended.
            unsafe { nyar_gc_v0_destroy(self.0) };
        }
    }

    #[test]
    fn nested_frames_and_array_edges_keep_only_reachable_objects() {
        let heap = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let empty = RegionV0 { bytes: 0, reference_offsets: ptr::null(), reference_count: 0 };
        let scalar = RegionV0 { bytes: word, ..empty };
        let offsets = [0];
        let reference = RegionV0 { bytes: word, reference_offsets: offsets.as_ptr(), reference_count: offsets.len() };
        let (mut parent, mut child, mut swept) = (ptr::null_mut(), ptr::null_mut(), 0);
        // One mutator owns the heap. All descriptors and out slots are valid for each call.
        unsafe {
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 1), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate(heap.0, word, &empty, &reference, 2, &mut parent), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, parent), Status::Ok);
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 1), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate(heap.0, word, &scalar, ptr::null(), 0, &mut child), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, child), Status::Ok);
            parent.cast::<usize>().add(1).write(child.addr());
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 0);
            parent.cast::<usize>().add(1).write(0);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1);
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1);
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::InvalidRoot);
        }
    }

    #[test]
    fn rejected_layout_does_not_write_the_result() {
        let heap = Domain(nyar_gc_v0_create());
        let invalid = RegionV0 { bytes: 0, reference_offsets: ptr::null(), reference_count: 1 };
        let mut output = ptr::dangling_mut();
        // The descriptor is readable; its null offset pointer must be rejected before dereference.
        let status = unsafe { nyar_gc_v0_allocate(heap.0, 1, &invalid, ptr::null(), 0, &mut output) };
        assert_eq!(status, Status::InvalidLayout);
        assert_eq!(output, ptr::dangling_mut());
    }

    #[test]
    fn accounting_distinguishes_retained_objects_and_repeated_temporary_allocations() {
        let heap = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let scalar = RegionV0 { bytes: 1, reference_offsets: ptr::null(), reference_count: 0 };
        let mut stats = HeapStatsV0::default();
        let (mut held, mut scratch, mut swept) = (ptr::null_mut(), ptr::null_mut(), 0);
        // One mutator. Separate out slots and an active frame across collections.
        unsafe {
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 1), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate(heap.0, word, &scalar, ptr::null(), 0, &mut held), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, held), Status::Ok);
            held.write(23);
            for batch in 1..=10 {
                for _ in 0..100 {
                    assert_eq!(nyar_gc_v0_allocate(heap.0, word, &scalar, ptr::null(), 0, &mut scratch), Status::Ok);
                }
                assert_eq!(nyar_gc_v0_stats(heap.0, &mut stats), Status::Ok);
                assert_eq!(stats.live_objects, 101);
                assert_eq!(stats.live_requested_bytes, 101);
                assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
                assert_eq!(swept, 100);
                assert_eq!(nyar_gc_v0_stats(heap.0, &mut stats), Status::Ok);
                assert_eq!(stats.allocations, batch * 100 + 1);
                assert_eq!(stats.requested_bytes, stats.allocations);
                assert_eq!(stats.reclaimed_objects, batch * 100);
                assert_eq!(stats.acquired_bytes - stats.reclaimed_bytes, stats.live_backing_bytes as u64);
                assert_eq!(stats.live_objects, 1);
                assert_eq!(stats.live_requested_bytes, 1);
                assert_eq!(held.read(), 23);
            }
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1);
            assert_eq!(nyar_gc_v0_stats(heap.0, &mut stats), Status::Ok);
            assert_eq!(stats.live_backing_bytes, 0);
            assert_eq!(stats.acquired_bytes, stats.reclaimed_bytes);
        }
    }

    #[test]
    fn repeated_tagged_regions_trace_only_active_nested_references() {
        let heap = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let empty = RegionV0 { bytes: 0, reference_offsets: ptr::null(), reference_count: 0 };
        let prefix = GuardedRegionV0 { fixed: empty, conditional: ptr::null(), conditional_count: 0 };
        let (mut array, mut child, mut swept) = (ptr::null_mut(), ptr::null_mut(), 0);
        // The array and its child are reachable before collection, and the mutator
        // finishes each tag transition before reaching a safepoint.
        unsafe {
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 1), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate(heap.0, word, &prefix.fixed, ptr::null(), 0, &mut child), Status::Ok);
            {
                let tests = [TagTestV0 { offset: 0, width: 4, expected: 1 },
                    TagTestV0 { offset: word, width: word, expected: 2 }];
                let references = [ConditionalReferenceV0 { offset: 2 * word, tests: tests.as_ptr(), test_count: tests.len() }];
                let element = GuardedRegionV0 {
                    fixed: RegionV0 { bytes: 3 * word, reference_offsets: ptr::null(), reference_count: 0 },
                    conditional: references.as_ptr(), conditional_count: references.len(),
                };
                assert_eq!(nyar_gc_v0_allocate_guarded(heap.0, word, &prefix, &element, 4, &mut array), Status::Ok);
                assert_eq!(nyar_gc_v0_set_root(heap.0, 0, array), Status::Ok);
            }
            let slot = array.cast::<usize>();
            // Element zero has a false outer tag, element one a false inner
            // tag. Their payload bits are deliberately not heap addresses.
            slot.add(1).write(2);
            slot.add(2).write(123);
            slot.add(3).cast::<u32>().write(1);
            slot.add(4).write(123);
            slot.add(5).write(456);
            // The final element owns the only live edge to the child.
            slot.add(6).write(usize::MAX);
            slot.add(6).cast::<u32>().write(1);
            slot.add(7).write(2);
            slot.add(8).write(child.addr());
            // This slot is outside the initialized extent. Its active tags
            // must not cause the collector to read the invalid payload.
            slot.add(9).cast::<u32>().write(1);
            slot.add(10).write(2);
            slot.add(11).write(456);
            assert_eq!(nyar_gc_v0_set_initialized(heap.0, array, 3), Status::Ok);
            assert_eq!(nyar_gc_v0_set_initialized(heap.0, array, 5), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 0);
            slot.add(7).write(0);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1);
            assert_eq!(slot.add(8).read(), child.addr());
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1);
        }
    }

    #[test]
    fn persistent_host_root_survives_collection_and_rejects_foreign_and_stale_tokens() {
        let owner = Domain(nyar_gc_v0_create());
        let foreign = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let layout = RegionV0 { bytes: word, reference_offsets: ptr::null(), reference_count: 0 };
        let (mut base, mut borrowed) = (ptr::null_mut(), ptr::null_mut());
        let mut root = std::mem::MaybeUninit::<HostRootV0>::uninit();
        let mut swept = usize::MAX;
        // Both heaps remain live and exclusively accessible throughout these calls.
        unsafe {
            assert_eq!(nyar_gc_v0_allocate(owner.0, word, &layout, ptr::null(), 0, &mut base), Status::Ok);
            assert_eq!(nyar_gc_v0_hold_host_root(owner.0, base, root.as_mut_ptr()), Status::Ok);
            let root = root.assume_init();
            assert_eq!(nyar_gc_v0_resolve_host_root(foreign.0, &root, &mut borrowed), Status::InvalidRoot);
            assert!(borrowed.is_null());
            assert_eq!(nyar_gc_v0_release_host_root(foreign.0, &root), Status::InvalidRoot);
            assert_eq!(nyar_gc_v0_collect(owner.0, &mut swept), Status::Ok);
            assert_eq!(swept, 0);
            assert_eq!(nyar_gc_v0_resolve_host_root(owner.0, &root, &mut borrowed), Status::Ok);
            assert_eq!(borrowed, base);
            assert_eq!(nyar_gc_v0_release_host_root(owner.0, &root), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(owner.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1);
            borrowed = ptr::null_mut();
            assert_eq!(nyar_gc_v0_resolve_host_root(owner.0, &root, &mut borrowed), Status::InvalidRoot);
            assert!(borrowed.is_null());
            assert_eq!(nyar_gc_v0_release_host_root(owner.0, &root), Status::InvalidRoot);
        }
    }
}
