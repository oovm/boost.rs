use crate::native::{ConditionalReference, Discriminant, DiscriminantTest, NativeHeap, NativeHeapError, TraceRegion};
pub use crate::native::{NativeCollectionStats as CollectionStatsV0, NativeHeapStats as HeapStatsV0, NativeHostRoot as HostRootV0};
use alloc::{boxed::Box, vec::Vec};
use core::{mem::size_of, ptr, slice};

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

fn create_heap(heap: NativeHeap) -> *mut Heap {
    let address = unsafe { alloc::alloc::alloc(core::alloc::Layout::new::<Heap>()) }.cast::<Heap>();
    if !address.is_null() {
        unsafe { address.write(Heap(heap)) };
    }
    address
}

/// Creates a native heap. A null result indicates exhaustion.
#[unsafe(no_mangle)]
pub extern "C" fn nyar_gc_v0_create() -> *mut Heap {
    create_heap(NativeHeap::default())
}

/// Creates a heap with an admission limit on tracked object backing bytes.
/// Exceeding the limit rejects the allocation with ResourceExhausted. This
/// does not cap collector metadata, allocator retention or the process.
#[unsafe(no_mangle)]
pub extern "C" fn nyar_gc_v0_create_bounded(backing_bytes: usize) -> *mut Heap {
    create_heap(NativeHeap::with_backing_limit(backing_bytes))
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
    unsafe { allocate_with(heap, alignment, prefix, element, count, Some(count), out, copy_region) }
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
    unsafe { allocate_with(heap, alignment, prefix, element, count, Some(0), out, copy_guarded_region) }
}

/// Allocates zeroed storage whose trailing elements are traced only through
/// ranges published by reachable holders. Fixed fields are always traced.
/// The element descriptor is required even when the capacity is zero.
///
/// # Safety
/// Same requirements as `nyar_gc_v0_allocate_guarded`. The caller must publish
/// a trace window before depending on any reference in the trailing storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_allocate_windowed(
    heap: *mut Heap,
    alignment: usize,
    prefix: *const GuardedRegionV0,
    element: *const GuardedRegionV0,
    count: usize,
    out: *mut *mut u8,
) -> Status {
    if element.is_null() {
        return Status::InvalidArgument;
    }
    unsafe { allocate_with(heap, alignment, prefix, element, count, None, out, copy_guarded_region) }
}

unsafe fn allocate_with<T>(
    heap: *mut Heap,
    alignment: usize,
    prefix: *const T,
    element: *const T,
    count: usize,
    initialized: Option<usize>,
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
    let allocation = if let Some(initialized) = initialized {
        heap.0.allocate_with_extent(alignment, prefix, elements, initialized)
    } else if let Some((element, count)) = elements {
        heap.0.allocate_windowed(alignment, prefix, element, count)
    } else {
        return Status::InvalidArgument;
    };
    match allocation {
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

/// Publishes or replaces the trailing element range held by an object. The
/// half-open range may be empty; the holder still keeps the backing object live.
/// The old edge remains in place on rejection. This does not collect.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible. The selected active
/// reference words must be initialized to null or live objects in the heap.
/// The caller must also update its guest representation before the next safepoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_set_trace_window(
    heap: *mut Heap, holder: *const u8, backing: *const u8, start: usize, end: usize,
) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.set_trace_window(holder.addr(), backing.addr(), start..end).map_or_else(Status::from, |()| Status::Ok)
}

/// Removes the trailing storage edge held by a live object. This does not collect.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible. After removal, the
/// holder must no longer rely on the edge to keep any storage or value live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_clear_trace_window(heap: *mut Heap, holder: *const u8) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.clear_trace_window(holder.addr()).map_or_else(Status::from, |()| Status::Ok)
}

/// Gives the destination a retaining edge to a subrange of the source's
/// published window. Rejected requests leave the destination unchanged.
/// This does not collect or grant a new read or write capability.
///
/// # Safety
/// The heap must be live and exclusively accessible. The caller owns the
/// representation and access proof and must keep guest state consistent
/// with the new edge before the next safepoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_retain_trace_window(
    heap: *mut Heap, holder: *const u8, source: *const u8, start: usize, end: usize,
) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.retain_trace_window(holder.addr(), source.addr(), start, end).map_or_else(Status::from, |()| Status::Ok)
}

/// Attaches fresh typed storage to an unpublished holder. No element is visible yet.
///
/// # Safety
/// The caller owns the fresh holder and keeps it live, has exclusive access to
/// the heap, and supplies a validated closed element descriptor as in allocate_windowed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_allocate(
    heap: *mut Heap, holder: *const u8, alignment: usize, element: *const GuardedRegionV0, capacity: usize,
) -> Status {
    if !element.is_aligned() { return Status::InvalidArgument; }
    let (Some(heap), Some(element)) = (unsafe { heap.as_mut() }, unsafe { element.as_ref() }) else { return Status::InvalidArgument };
    let element = match unsafe { copy_guarded_region(element) } { Ok(element) => element, Err(status) => return status };
    heap.0.allocate_storage(holder.addr(), alignment, element, capacity).map_or_else(Status::from, |()| Status::Ok)
}

/// Attaches fixed writable storage initialized with zero bytes. Does not collect.
///
/// # Safety
/// Supply a fresh unpublished holder in the live exclusive heap, and prove
/// the exact element layout has no references and accepts all-zero bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_allocate_plain_zeroed(
    heap: *mut Heap, holder: *const u8, element_bytes: usize, alignment: usize, count: usize,
) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.allocate_zeroed_plain_storage(holder.addr(), element_bytes, alignment, count)
        .map_or_else(Status::from, |()| Status::Ok)
}

/// Grants the fresh holder access to part of the source's visible range.
///
/// # Safety
/// Both holders must remain live, the destination must be unpublished, and the
/// caller must prove the same closed element type and granted access mode.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_view(
    heap: *mut Heap, holder: *const u8, source: *const u8, start: usize, end: usize, writable: u32,
) -> Status {
    if writable > 1 { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.storage_view(holder.addr(), source.addr(), start..end, writable != 0).map_or_else(Status::from, |()| Status::Ok)
}

/// Copies an initialized source range and advances the destination owner
/// only after the complete range has been copied. This cannot collect.
///
/// # Safety
/// Both holders must remain live in the same exclusive heap. The caller
/// must prove their exact closed element type and a mutable owner grant,
/// and synchronize the guest-visible length before the next safepoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_append_range(
    heap: *mut Heap, holder: *const u8, offset: usize, source: *const u8, start: usize, count: usize,
) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.append_storage_range(holder.addr(), offset, source.addr(), start, count).map_or_else(Status::from, |()| Status::Ok)
}

/// Returns reserved capacity through an owner, without publishing any slots.
///
/// # Safety
/// The holder must remain live in the heap. The output must be writable,
/// aligned and disjoint from the heap for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_capacity(heap: *const Heap, holder: *const u8, out: *mut usize) -> Status {
    if out.is_null() || !out.is_aligned() { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_ref() }) else { return Status::InvalidArgument; };
    match heap.0.storage_capacity(holder.addr()) {
        Ok(capacity) => { unsafe { out.write(capacity) }; Status::Ok }
        Err(error) => Status::from(error),
    }
}

/// Reads only the initialized range visible through this holder.
///
/// # Safety
/// The holder must remain live in the heap. The output must be writable,
/// aligned and disjoint from the heap for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_length(heap: *const Heap, holder: *const u8, out: *mut usize) -> Status {
    if out.is_null() || !out.is_aligned() { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_ref() }) else { return Status::InvalidArgument; };
    match heap.0.storage_length(holder.addr()) {
        Ok(length) => { unsafe { out.write(length) }; Status::Ok }
        Err(error) => Status::from(error),
    }
}

/// Shrinks the owner's visible range. Other holders retain their ranges.
///
/// # Safety
/// The caller must keep the holder live and update guest length before any safepoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_truncate(heap: *mut Heap, holder: *const u8, len: usize) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.truncate_storage(holder.addr(), len).map_or_else(Status::from, |()| Status::Ok)
}

/// Acquires direct access to a fixed view that contains no traced references.
/// The length is in elements; the owner, trace-only holders, and reference
/// layouts do not grant this access. No copy or collection occurs.
///
/// # Safety
/// Supply the verified closed element type, grant and physical stride. Both
/// outputs are aligned and disjoint from each other and the heap. Keep the
/// view rooted until the borrow ends. Only access complete slots below the
/// returned count, and only write with a writable grant. The native mutator
/// must serialize access; the pointer must not outlive or escape the view.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_borrow_plain_storage_view(
    heap: *mut Heap, holder: *const u8, element_bytes: usize, writable: u32, base: *mut *mut u8, len: *mut usize,
) -> Status {
    if writable > 1 || base.is_null() || len.is_null() || !base.is_aligned() || !len.is_aligned() {
        return Status::InvalidArgument;
    }
    let Some(heap) = (unsafe { heap.as_ref() }) else { return Status::InvalidArgument };
    match heap.0.borrow_plain_storage_view(holder.addr(), element_bytes, writable != 0) {
        Ok((data, count)) => {
            unsafe { base.write(data); len.write(count); }
            Status::Ok
        }
        Err(error) => error.into(),
    }
}

/// Materializes an element into a disjoint, caller-owned slot. Does not collect.
///
/// # Safety
/// The holder is live and has the exact element type of the supplied out slot.
/// The slot is valid for a disjoint write of len initialized bytes on success.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_read(
    heap: *mut Heap, holder: *const u8, index: usize, out: *mut u8, len: usize,
) -> Status {
    unsafe { read_storage_element(heap, holder, index, out, len, false) }
}

/// Materializes a traced element from a fixed read or write view. Does not collect.
///
/// # Safety
/// Same as `nyar_gc_v0_storage_read`; the caller must use the verified view element type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_read_view(
    heap: *mut Heap, holder: *const u8, index: usize, out: *mut u8, len: usize,
) -> Status {
    unsafe { read_storage_element(heap, holder, index, out, len, true) }
}

unsafe fn read_storage_element(heap: *mut Heap, holder: *const u8, index: usize, out: *mut u8, len: usize, fixed: bool) -> Status {
    if out.is_null() || len == 0 || len > isize::MAX as usize { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_ref() }) else { return Status::InvalidArgument };
    // The out slot may be uninitialized. Do not create an initialized slice of it.
    let out = unsafe { slice::from_raw_parts_mut(out.cast::<core::mem::MaybeUninit<u8>>(), len) };
    let result = if fixed { heap.0.read_reference_storage_view(holder.addr(), index, out) }
        else { heap.0.read_storage(holder.addr(), index, out) };
    result.map_or_else(Status::from, |()| Status::Ok)
}

/// Copies an element into a writable slot, or publishes the next owner slot.
///
/// # Safety
/// The holder is live and the caller has the verified closed element type and
/// permission. The input must point to a disjoint, initialized physical slot
/// (including padding); heap-domain references must remain live during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_write(
    heap: *mut Heap, holder: *const u8, index: usize, data: *const u8, len: usize, append: u32,
) -> Status {
    if append > 1 || len == 0 { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    let data = match unsafe { descriptor_slice(data, len) } { Ok(data) => data, Err(status) => return status };
    heap.0.write_storage(holder.addr(), index, data, append != 0).map_or_else(Status::from, |()| Status::Ok)
}

/// Inserts an element and publishes the extended owner range without collecting.
///
/// # Safety
/// The caller must have the reservation's write grant and the verified closed
/// element type. Input bytes (including padding) must be initialized and
/// disjoint from the heap. The holder and active references must remain live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_insert(
    heap: *mut Heap, holder: *const u8, index: usize, expected_len: usize, data: *const u8, len: usize,
) -> Status {
    if len == 0 { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    let data = match unsafe { descriptor_slice(data, len) } { Ok(data) => data, Err(status) => return status };
    heap.0.insert_storage(holder.addr(), index, expected_len, data).map_or_else(Status::from, |()| Status::Ok)
}

/// Replaces a traced element of a fixed writable view. Does not collect.
///
/// # Safety
/// Same as `nyar_gc_v0_storage_write`; the caller must use the verified view element type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_storage_replace_view(
    heap: *mut Heap, holder: *const u8, index: usize, data: *const u8, len: usize,
) -> Status {
    if len == 0 { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    let data = match unsafe { descriptor_slice(data, len) } { Ok(data) => data, Err(status) => return status };
    heap.0.replace_reference_storage_view(holder.addr(), index, data).map_or_else(Status::from, |()| Status::Ok)
}

/// Seals fresh backing bytes and grants the backing holder read-only access
/// to exactly the specified half-open range. Does not collect.
///
/// # Safety
/// The heap must be live and exclusively accessible. The caller must own the
/// backing exclusively, have initialized the visible range, and stop all
/// writes to the backing bytes after successful publication.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_seal_byte_window(heap: *mut Heap, backing: *const u8, start: usize, end: usize) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.seal_byte_window(backing.addr(), start..end).map_or_else(Status::from, |()| Status::Ok)
}

/// Grants an unpublished holder read-only access to a subrange of a sealed
/// byte window. An ordinary trace edge cannot grant byte access. Does not collect.
///
/// # Safety
/// The heap must be live and exclusively accessible. The caller must own the
/// destination representation and keep both operands live during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_retain_byte_window(
    heap: *mut Heap, holder: *const u8, source: *const u8, start: usize, end: usize,
) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.retain_byte_window(holder.addr(), source.addr(), start, end).map_or_else(Status::from, |()| Status::Ok)
}

/// Returns the receiver's published byte length without collecting or borrowing a pointer.
///
/// # Safety
/// The heap must be live and exclusively accessible. The output must be valid
/// for a disjoint, aligned write. The caller must keep the receiver alive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_byte_window_len(heap: *mut Heap, holder: *const u8, out: *mut usize) -> Status {
    if out.is_null() { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_ref() }) else { return Status::InvalidArgument };
    match heap.0.byte_window_len(holder.addr()) {
        Ok(length) => { unsafe { out.write(length) }; Status::Ok }
        Err(error) => error.into(),
    }
}

/// Borrows the receiver's sealed bytes once without collecting or allocating.
///
/// # Safety
/// The heap must be live and exclusively accessible. The distinct outputs
/// must be aligned and valid for a write, disjoint from the heap. The caller
/// must keep the holder rooted for the entire borrow and must neither publish
/// an address into the window nor write to its backing. A zero-length borrow
/// does not permit any access, including to the end pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_borrow_byte_window(
    heap: *mut Heap, holder: *const u8, base: *mut *const u8, len: *mut usize,
) -> Status {
    if base.is_null() || len.is_null() || !base.is_aligned() || !len.is_aligned() { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_ref() }) else { return Status::InvalidArgument };
    match heap.0.borrow_byte_window(holder.addr()) {
        Ok((bytes, count)) => {
            unsafe { base.write(bytes); len.write(count); }
            Status::Ok
        }
        Err(error) => error.into(),
    }
}

/// Copies the authorized subrange to fresh, writable byte storage of fixed extent.
/// This does not allocate a temporary sequence or expose a writable alias to
/// the source. Only the selected storage implementation should bind this ABI.
///
/// # Safety
/// The destination must be a fresh, unpublished holder for one-byte unsigned
/// elements. Keep both holders live and access the heap exclusively. The
/// caller must use the result only on success. This operation cannot collect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_copy_byte_window_to_storage(
    heap: *mut Heap, holder: *const u8, source: *const u8, start: usize, end: usize,
) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.copy_byte_window_to_storage(holder.addr(), source.addr(), start..end).map_or_else(Status::from, |()| Status::Ok)
}

/// Transfers the selected bytes of an exclusive sealed input to a fresh holder.
///
/// # Safety
/// The caller must prove this is the last use of the input grant on every
/// continuation and that no borrow of its address survives. Both holders
/// must be live, the destination must be unpublished, and the heap must be
/// accessed exclusively. Success invalidates the source grant.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_transfer_byte_window_to_storage(
    heap: *mut Heap, holder: *const u8, source: *const u8, start: usize, end: usize,
) -> Status {
    let Some(heap) = (unsafe { heap.as_mut() }) else { return Status::InvalidArgument };
    heap.0.transfer_byte_window_to_storage(holder.addr(), source.addr(), start..end).map_or_else(Status::from, |()| Status::Ok)
}

/// Reads one scalar byte relative to the receiver's published byte window.
///
/// # Safety
/// The heap must be live and exclusively accessible. The output must be valid
/// for a disjoint byte write. The caller must keep the receiver alive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_read_window_byte(heap: *mut Heap, holder: *const u8, index: usize, out: *mut u8) -> Status {
    if out.is_null() { return Status::InvalidArgument; }
    let Some(heap) = (unsafe { heap.as_ref() }) else { return Status::InvalidArgument };
    match heap.0.read_window_byte(holder.addr(), index) {
        Ok(byte) => { unsafe { out.write(byte) }; Status::Ok }
        Err(error) => error.into(),
    }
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

/// Reads successful collection counts and last-cycle and high-water data.
/// This query does not collect, allocate or write the payload stats structure.
///
/// # Safety
/// A non-null heap must be live and exclusively accessible for this call.
/// The non-null output must be valid for an aligned disjoint write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nyar_gc_v0_collection_stats(heap: *mut Heap, out: *mut CollectionStatsV0) -> Status {
    if out.is_null() {
        return Status::InvalidArgument;
    }
    let Some(heap) = (unsafe { heap.as_ref() }) else { return Status::InvalidArgument };
    unsafe { ptr::write(out, heap.0.collection_stats()) };
    Status::Ok
}
