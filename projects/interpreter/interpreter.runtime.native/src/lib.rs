//! Native AOT runtime ABI v0. The owning mutator serializes access to a heap.
//! Collection occurs only at safepoints explicitly reached by the mutator.

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(any(target_os = "windows", target_os = "linux"))]
pub mod file;

extern crate alloc;

use interpreter_gc::native;
mod abi;
pub use abi::*;

#[cfg(test)]
mod tests {
    use super::*;
    use core::{mem::size_of, ptr, slice};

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
        let mut cycle = CollectionStatsV0::default();
        let (mut held, mut scratch, mut swept) = (ptr::null_mut(), ptr::null_mut(), 0);
        // One mutator. Separate out slots and an active frame across collections.
        unsafe {
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 1), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate(heap.0, word, &scalar, ptr::null(), 0, &mut held), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, held), Status::Ok);
            held.write(23);
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 3), Status::Ok);
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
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
                assert_eq!(nyar_gc_v0_collection_stats(heap.0, &mut cycle), Status::Ok);
                assert_eq!((cycle.collections, cycle.last_before_objects, cycle.last_after_objects), (batch, 101, 1));
                assert_eq!((cycle.last_before_backing_bytes, cycle.last_after_backing_bytes), (101 * word, word));
                assert_eq!((cycle.peak_objects, cycle.peak_backing_bytes, cycle.peak_object_slots), (101, 101 * word, 101));
                assert_eq!((cycle.peak_root_frames, cycle.peak_root_slots), (2, 4));
                assert_eq!(held.read(), 23);
            }
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1);
            assert_eq!(nyar_gc_v0_stats(heap.0, &mut stats), Status::Ok);
            assert_eq!(stats.live_backing_bytes, 0);
            assert_eq!(stats.acquired_bytes, stats.reclaimed_bytes);
            assert_eq!(nyar_gc_v0_collection_stats(heap.0, &mut cycle), Status::Ok);
            assert_eq!((cycle.collections, cycle.last_before_objects, cycle.last_after_objects), (11, 1, 0));
            assert_eq!(cycle.last_after_backing_bytes, 0);
            assert_eq!(cycle.peak_object_slots, 101);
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
    fn byte_window_access_survives_handoff_and_checks_the_visible_range() {
        let heap = Domain(nyar_gc_v0_create());
        let other = Domain(nyar_gc_v0_create());
        let scalar = |bytes| GuardedRegionV0 {
            fixed: RegionV0 { bytes, reference_offsets: ptr::null(), reference_count: 0 },
            conditional: ptr::null(), conditional_count: 0,
        };
        unsafe {
            let (mut holder, mut backing, mut wrong_shape, mut source, mut swept) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0);
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 2), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate(heap.0, 1, &scalar(1).fixed, ptr::null(), 0, &mut holder), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate(heap.0, 1, &scalar(1).fixed, ptr::null(), 0, &mut source), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate_windowed(heap.0, 1, &scalar(3), &scalar(1), 6, &mut backing), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate_windowed(heap.0, 1, &scalar(0), &scalar(2), 5, &mut wrong_shape), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, source), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 1, holder), Status::Ok);
            for (index, value) in b"HDRx\xc3\xa9\0!z".iter().copied().enumerate() {
                backing.add(index).write(value);
            }
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, holder, wrong_shape, 1, 4), Status::Ok);
            let mut destination = ptr::null_mut();
            assert_eq!(nyar_gc_v0_allocate(heap.0, 1, &scalar(1).fixed, ptr::null(), 0, &mut destination), Status::Ok);
            assert_eq!(nyar_gc_v0_copy_byte_window_to_storage(heap.0, destination, holder, 0, 1), Status::InvalidArgument);
            let (mut length, mut byte) = (71, 87);
            assert_eq!(nyar_gc_v0_byte_window_len(heap.0, holder, &mut length), Status::InvalidArgument);
            let mut address = ptr::null();
            assert_eq!(nyar_gc_v0_borrow_byte_window(heap.0, holder, &mut address, &mut length), Status::InvalidArgument);
            assert!(address.is_null());
            assert_eq!((length, byte), (71, 87));
            assert_eq!(nyar_gc_v0_retain_trace_window(heap.0, holder, source, 0, 0), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, source, backing, 1, 5), Status::Ok);
            assert_eq!(nyar_gc_v0_byte_window_len(heap.0, source, &mut length), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_read_window_byte(heap.0, source, 0, &mut byte), Status::InvalidArgument);
            assert_eq!((length, byte), (71, 87));
            assert_eq!(nyar_gc_v0_retain_byte_window(heap.0, holder, source, 0, 3), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_clear_trace_window(heap.0, source), Status::Ok);
            assert_eq!(nyar_gc_v0_seal_byte_window(heap.0, wrong_shape, 1, 4), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_seal_byte_window(heap.0, backing, 1, 7), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_seal_byte_window(heap.0, backing, 1, 5), Status::Ok);
            assert_eq!(nyar_gc_v0_retain_trace_window(heap.0, source, backing, 0, 3), Status::Ok);
            assert_eq!(nyar_gc_v0_retain_byte_window(heap.0, holder, source, 0, 3), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_retain_byte_window(heap.0, holder, backing, 0, 3), Status::Ok);
            assert_eq!(nyar_gc_v0_retain_byte_window(heap.0, source, holder, 3, 3), Status::Ok);
            assert_eq!(nyar_gc_v0_byte_window_len(heap.0, source, &mut length), Status::Ok);
            assert_eq!(length, 0);
            assert_eq!(nyar_gc_v0_borrow_byte_window(heap.0, source, &mut address, &mut length), Status::Ok);
            assert_eq!(length, 0);
            assert_eq!(nyar_gc_v0_read_window_byte(heap.0, source, 0, &mut byte), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_retain_byte_window(heap.0, holder, backing, 0, 5), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_retain_byte_window(heap.0, holder, backing, usize::MAX, usize::MAX), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_retain_byte_window(other.0, holder, backing, 0, 3), Status::UnknownReference);
            assert_eq!(nyar_gc_v0_seal_byte_window(heap.0, backing, 0, 6), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_clear_trace_window(heap.0, holder), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, holder, wrong_shape, 1, 4), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_retain_trace_window(heap.0, holder, backing, 0, 4), Status::InvalidArgument);

            assert_eq!(nyar_gc_v0_copy_byte_window_to_storage(heap.0, destination, holder, 0, 4), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_copy_byte_window_to_storage(heap.0, holder, holder, 0, 3), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_copy_byte_window_to_storage(heap.0, destination, holder, 1, 3), Status::Ok);
            assert_eq!(nyar_gc_v0_copy_byte_window_to_storage(heap.0, destination, holder, 0, 3), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_storage_read(heap.0, destination, 0, &mut byte, 1), Status::Ok);
            assert_eq!(byte, 0xa9);
            assert_eq!(nyar_gc_v0_storage_read(heap.0, destination, 1, &mut byte, 1), Status::Ok);
            assert_eq!(byte, 0);
            assert_eq!(nyar_gc_v0_storage_read(heap.0, destination, 2, &mut byte, 1), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_storage_truncate(heap.0, destination, 1), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_storage_write(heap.0, destination, 2, &0xffu8, 1, 1), Status::InvalidArgument);
            let (mut copied, mut count) = (ptr::null_mut(), 0);
            assert_eq!(nyar_gc_v0_borrow_plain_storage_view(heap.0, destination, 1, 1, &mut copied, &mut count), Status::Ok);
            assert_eq!(slice::from_raw_parts(copied, count), b"\xa9\0");
            copied.write(0xff);
            assert_eq!(nyar_gc_v0_storage_read(heap.0, destination, 0, &mut byte, 1), Status::Ok);
            assert_eq!(byte, 0xff);

            assert_eq!(nyar_gc_v0_borrow_byte_window(heap.0, holder, &mut address, &mut length), Status::Ok);
            assert_eq!(length, 3);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, ptr::null()), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 4, "reclaim the source holder, the displaced backing and the independent copy");
            assert_eq!(slice::from_raw_parts(address, length), b"\xc3\xa9\0");
            assert_eq!(nyar_gc_v0_byte_window_len(heap.0, holder, &mut length), Status::Ok);
            assert_eq!(length, 3);
            for (offset, expected) in [0xc3, 0xa9, 0].into_iter().enumerate() {
                assert_eq!(nyar_gc_v0_read_window_byte(heap.0, holder, offset, &mut byte), Status::Ok);
                assert_eq!(byte, expected);
            }
            byte = 87;
            for offset in [3, usize::MAX] {
                assert_eq!(nyar_gc_v0_read_window_byte(heap.0, holder, offset, &mut byte), Status::InvalidArgument);
            }
            assert_eq!(nyar_gc_v0_read_window_byte(other.0, holder, 0, &mut byte), Status::UnknownReference);
            assert_eq!(byte, 87);
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 2);
        }
    }

    #[test]
    fn copies_unaligned_host_subranges_into_independent_storage() {
        let heap = Domain(nyar_gc_v0_create());
        let scalar = |bytes| GuardedRegionV0 {
            fixed: RegionV0 { bytes, reference_offsets: ptr::null(), reference_count: 0 },
            conditional: ptr::null(), conditional_count: 0,
        };
        let contents = (0..513).map(|index| (index * 43 + 3) as u8).collect::<Vec<_>>();
        unsafe {
            let (mut backing, mut source) = (ptr::null_mut(), ptr::null_mut());
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 3), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate_windowed(heap.0, 1, &scalar(3), &scalar(1), contents.len(), &mut backing), Status::Ok);
            ptr::copy_nonoverlapping(contents.as_ptr(), backing.add(3), contents.len());
            assert_eq!(nyar_gc_v0_seal_byte_window(heap.0, backing, 2, contents.len() - 1), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate(heap.0, 1, &scalar(0).fixed, ptr::null(), 0, &mut source), Status::Ok);
            assert_eq!(nyar_gc_v0_retain_byte_window(heap.0, source, backing, 1, contents.len() - 4), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, source), Status::Ok);

            let len = contents.len() - 5;
            for (root, start, end) in [(1, len, len), (2, 7, len)] {
                let (mut holder, mut copied, mut count) = (ptr::null_mut(), ptr::null_mut(), 0);
                assert_eq!(nyar_gc_v0_allocate(heap.0, 1, &scalar(0).fixed, ptr::null(), 0, &mut holder), Status::Ok);
                assert_eq!(nyar_gc_v0_set_root(heap.0, root, holder), Status::Ok);
                assert_eq!(nyar_gc_v0_copy_byte_window_to_storage(heap.0, holder, source, start, end + 1), Status::InvalidArgument);
                assert_eq!(nyar_gc_v0_copy_byte_window_to_storage(heap.0, holder, source, start, end), Status::Ok);
                assert_eq!(nyar_gc_v0_borrow_plain_storage_view(heap.0, holder, 1, 1, &mut copied, &mut count), Status::Ok);
                assert_eq!(slice::from_raw_parts(copied, count), &contents[(3 + start)..(3 + end)]);
                if count != 0 {
                    copied.write(contents[3 + start] ^ 0xff);
                    let (mut src, mut src_len) = (ptr::null(), 0);
                    assert_eq!(nyar_gc_v0_borrow_byte_window(heap.0, source, &mut src, &mut src_len), Status::Ok);
                    assert_eq!(slice::from_raw_parts(src, src_len), &contents[3..3 + len]);
                    assert_eq!(nyar_gc_v0_set_root(heap.0, 0, ptr::null()), Status::Ok);
                    let mut swept = 0;
                    assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
                    assert_eq!(swept, 2);
                    assert_eq!(copied.read(), contents[3 + start] ^ 0xff);
                    assert_eq!(slice::from_raw_parts(copied.add(1), count - 1), &contents[4 + start..3 + end]);
                }
            }
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
        }
    }

    #[test]
    fn exclusive_host_window_handoff_preserves_only_the_selected_range() {
        let heap = Domain(nyar_gc_v0_create());
        let scalar = |bytes| GuardedRegionV0 {
            fixed: RegionV0 { bytes, reference_offsets: ptr::null(), reference_count: 0 },
            conditional: ptr::null(), conditional_count: 0,
        };
        unsafe {
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 1), Status::Ok);
            for alias in [None, Some(false), Some(true)] {
                let (mut source, mut destination, mut retained) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
                assert_eq!(nyar_gc_v0_allocate_windowed(heap.0, 1, &scalar(0), &scalar(1), 7, &mut source), Status::Ok);
                ptr::copy_nonoverlapping(b"!x\xc3\xa9\0y?".as_ptr(), source, 7);
                assert_eq!(nyar_gc_v0_allocate(heap.0, 1, &scalar(0).fixed, ptr::null(), 0, &mut destination), Status::Ok);
                if alias.is_some() {
                    assert_eq!(nyar_gc_v0_allocate(heap.0, 1, &scalar(0).fixed, ptr::null(), 0, &mut retained), Status::Ok);
                }
                if alias == Some(false) {
                    // Removing a pre-seal trace edge must not restore exclusivity.
                    assert_eq!(nyar_gc_v0_set_trace_window(heap.0, retained, source, 1, 4), Status::Ok);
                    assert_eq!(nyar_gc_v0_clear_trace_window(heap.0, retained), Status::Ok);
                }
                assert_eq!(nyar_gc_v0_seal_byte_window(heap.0, source, 1, 6), Status::Ok);
                if alias == Some(true) {
                    assert_eq!(nyar_gc_v0_retain_byte_window(heap.0, retained, source, 1, 4), Status::Ok);
                }
                assert_eq!(nyar_gc_v0_transfer_byte_window_to_storage(heap.0, destination, source, 1, 6), Status::InvalidArgument);
                let (mut length, mut first) = (0, 0);
                assert_eq!(nyar_gc_v0_byte_window_len(heap.0, source, &mut length), Status::Ok);
                assert_eq!(length, 5);
                assert_eq!(nyar_gc_v0_read_window_byte(heap.0, source, 0, &mut first), Status::Ok);
                assert_eq!(first, b'x');
                let mut swept = 0;
                if alias.is_some() {
                    assert_eq!(nyar_gc_v0_transfer_byte_window_to_storage(heap.0, destination, source, 1, 4), Status::InvalidArgument);
                    assert_eq!(nyar_gc_v0_byte_window_len(heap.0, source, &mut length), Status::Ok);
                    assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
                    assert_eq!(swept, 3);
                    continue;
                }
                let (mut before, mut after) = (HeapStatsV0::default(), HeapStatsV0::default());
                assert_eq!(nyar_gc_v0_stats(heap.0, &mut before), Status::Ok);
                assert_eq!(nyar_gc_v0_transfer_byte_window_to_storage(heap.0, destination, source, 1, 4), Status::Ok);
                assert_eq!(nyar_gc_v0_stats(heap.0, &mut after), Status::Ok);
                assert_eq!(after.allocations, before.allocations);
                assert_eq!(after.live_backing_bytes, before.live_backing_bytes);
                assert_eq!(nyar_gc_v0_byte_window_len(heap.0, source, &mut length), Status::InvalidArgument);
                assert_eq!(nyar_gc_v0_transfer_byte_window_to_storage(heap.0, destination, source, 1, 4), Status::InvalidArgument);
                let mut bytes = ptr::null_mut();
                assert_eq!(nyar_gc_v0_borrow_plain_storage_view(heap.0, destination, 1, 1, &mut bytes, &mut length), Status::Ok);
                assert_eq!(bytes, source.add(2), "reuse the original backing");
                assert_eq!(slice::from_raw_parts(bytes, length), b"\xc3\xa9\0");
                assert_eq!(nyar_gc_v0_storage_truncate(heap.0, destination, 2), Status::InvalidArgument);
                assert_eq!(nyar_gc_v0_set_root(heap.0, 0, destination), Status::Ok);
                assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
                assert_eq!(swept, 0);
                assert_eq!(slice::from_raw_parts(bytes, length), b"\xc3\xa9\0");
                assert_eq!(nyar_gc_v0_set_root(heap.0, 0, ptr::null()), Status::Ok);
                assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
                assert_eq!(swept, 2);
            }
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
        }
    }

    #[test]
    fn reachable_holders_keep_only_their_visible_storage_ranges() {
        let heap = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let plain = RegionV0 { bytes: word, reference_offsets: ptr::null(), reference_count: 0 };
        let fixed = GuardedRegionV0 { fixed: RegionV0 { ..plain }, conditional: ptr::null(), conditional_count: 0 };
        let tags = [TagTestV0 { offset: 0, width: word, expected: 1 }];
        let references = [ConditionalReferenceV0 { offset: word, tests: tags.as_ptr(), test_count: tags.len() }];
        let element = GuardedRegionV0 {
            fixed: RegionV0 { bytes: 2 * word, ..plain },
            conditional: references.as_ptr(), conditional_count: references.len(),
        };
        let offsets = [0];
        let traced = RegionV0 { bytes: word, reference_offsets: offsets.as_ptr(), reference_count: offsets.len() };
        let prefix = GuardedRegionV0 { fixed: RegionV0 { ..traced }, ..fixed };
        // The storage prefix and an element both link back to a holder. Use
        // explicit safe points while constructing, rebinding and dropping views.
        unsafe {
            let (mut list, mut left, mut right, mut backing, mut replacement, mut swept) =
                (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0);
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 3), Status::Ok);
            for holder in [&mut list, &mut left, &mut right] {
                assert_eq!(nyar_gc_v0_allocate(heap.0, word, &plain, ptr::null(), 0, holder), Status::Ok);
            }
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, list), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 1, left), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 2, right), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate_windowed(heap.0, word, &prefix, &element, 6, &mut backing), Status::Ok);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, list, backing, 0, 0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 0);

            let mut payloads = [ptr::null_mut(); 4];
            for (index, payload) in payloads.iter_mut().enumerate() {
                assert_eq!(nyar_gc_v0_allocate(heap.0, word, &traced, ptr::null(), 0, payload), Status::Ok);
                let marker = backing.cast::<usize>().add(1 + (index + 1) * 2);
                marker.write(1);
                marker.add(1).write(payload.addr());
            }
            let [first, gap, last, inactive] = payloads;
            first.cast::<usize>().write(left.addr());
            backing.cast::<usize>().write(first.addr());
            let inactive_tag = backing.cast::<usize>().add(9);
            inactive_tag.write(0);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, list, backing, 1, 5), Status::Ok);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, left, backing, 1, 2), Status::Ok);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, right, backing, 3, 5), Status::Ok);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, right, backing, 3, 7), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, right, backing, 5, 3), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, right, first, 0, 0), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_set_initialized(heap.0, backing, 6), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_clear_trace_window(heap.0, list), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate_windowed(heap.0, word, &fixed, &element, 10, &mut replacement), Status::Ok);
            assert_eq!(nyar_gc_v0_set_trace_window(heap.0, list, replacement, 0, 0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 2, "the gap and inactive variant must be swept");
            for address in [gap, inactive] {
                let mut rejected = core::mem::MaybeUninit::uninit();
                assert_eq!(nyar_gc_v0_hold_host_root(heap.0, address, rejected.as_mut_ptr()), Status::UnknownReference);
            }
            let mut retained = core::mem::MaybeUninit::uninit();
            assert_eq!(nyar_gc_v0_hold_host_root(heap.0, last, retained.as_mut_ptr()), Status::Ok);
            assert_eq!(nyar_gc_v0_release_host_root(heap.0, retained.as_ptr()), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 2, ptr::null()), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 2, "dropping the right view also drops its last payload");
            assert_eq!(nyar_gc_v0_set_root(heap.0, 1, ptr::null()), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 3, "the backing, the remaining view and the payload cycle are dead");
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 2);
        }
    }

    #[test]
    fn typed_storage_access_and_tracing_follow_each_live_holder() {
        let heap = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let plain = RegionV0 { bytes: word, reference_offsets: ptr::null(), reference_count: 0 };
        let tag = [TagTestV0 { offset: 0, width: word, expected: 1 }];
        let refs = [ConditionalReferenceV0 { offset: word, tests: tag.as_ptr(), test_count: 1 }];
        let element = GuardedRegionV0 {
            fixed: RegionV0 { bytes: 2 * word, ..plain }, conditional: refs.as_ptr(), conditional_count: 1,
        };
        let bytes = GuardedRegionV0 {
            fixed: RegionV0 { bytes: 1, ..plain }, conditional: ptr::null(), conditional_count: 0,
        };
        unsafe {
            let fresh = || {
                let mut address = ptr::null_mut();
                assert_eq!(nyar_gc_v0_allocate(heap.0, word, &plain, ptr::null(), 0, &mut address), Status::Ok);
                address
            };
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 3), Status::Ok);
            let (owner, left, right, gap, saved, other, forged) = (fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh());
            for (count, holder) in [owner, left, right].into_iter().enumerate() {
                assert_eq!(nyar_gc_v0_set_root(heap.0, count, holder), Status::Ok);
            }
            let mut out = [usize::MAX; 2];
            let read = |holder, index, out: &mut [usize; 2]| nyar_gc_v0_storage_read(heap.0, holder, index, out.as_mut_ptr().cast(), 2 * word);
            let write = |holder, index, value: [usize; 2], append| nyar_gc_v0_storage_write(heap.0, holder, index, value.as_ptr().cast(), 2 * word, append);
            assert_eq!(nyar_gc_v0_storage_allocate(heap.0, owner, word, &element, 6), Status::Ok);
            assert_eq!(read(owner, 0, &mut out), Status::InvalidArgument);
            assert_eq!(out, [usize::MAX; 2]);
            assert_eq!(write(owner, 1, [0, 9], 1), Status::InvalidArgument);
            assert_eq!(write(owner, 0, [1, 1], 1), Status::UnknownReference);
            assert_eq!(read(owner, 0, &mut out), Status::InvalidArgument);
            for (i, value) in [[0, 17], [1, saved.addr()], [1, gap.addr()], [1, other.addr()]].into_iter().enumerate() {
                assert_eq!(write(owner, i, value, 1), Status::Ok);
            }
            let mut length = usize::MAX;
            assert_eq!(nyar_gc_v0_storage_capacity(heap.0, owner, &mut length), Status::Ok);
            assert_eq!(length, 6);
            assert_eq!(nyar_gc_v0_storage_length(heap.0, owner, &mut length), Status::Ok);
            assert_eq!(length, 4);
            assert_eq!(nyar_gc_v0_storage_length(heap.0, owner, (&mut length as *mut usize).cast::<u8>().wrapping_add(1).cast()),
                Status::InvalidArgument);
            assert_eq!(length, 4);
            let read_view = |holder, index, out: &mut [usize; 2]| nyar_gc_v0_storage_read_view(heap.0, holder, index, out.as_mut_ptr().cast(), 2 * word);
            let replace_view = |holder, index, value: [usize; 2]| nyar_gc_v0_storage_replace_view(heap.0, holder, index, value.as_ptr().cast(), 2 * word);
            assert_eq!(nyar_gc_v0_storage_view(heap.0, left, owner, 1, 2, 0), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_view(heap.0, right, owner, 3, 4, 1), Status::Ok);
            let (mut direct, mut count) = (ptr::null_mut(), 99);
            assert_eq!(nyar_gc_v0_borrow_plain_storage_view(heap.0, right, 2 * word, 1, &mut direct, &mut count), Status::InvalidArgument);
            assert_eq!((direct, count), (ptr::null_mut(), 99));
            assert_eq!(nyar_gc_v0_storage_view(heap.0, forged, left, 0, 1, 1), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_retain_trace_window(heap.0, forged, left, 0, 1), Status::InvalidArgument);
            assert_eq!(read_view(owner, 1, &mut out), Status::InvalidArgument);
            assert_eq!(out, [usize::MAX; 2], "owner rejected without touching output");
            assert_eq!(replace_view(owner, 1, [0, 99]), Status::InvalidArgument);
            assert_eq!(replace_view(left, 0, [0, 99]), Status::InvalidArgument);
            assert_eq!(replace_view(right, 0, [1, 1]), Status::UnknownReference);
            assert_eq!(read_view(right, 0, &mut out), Status::Ok);
            assert_eq!(out, [1, other.addr()]);
            assert_eq!(nyar_gc_v0_storage_truncate(heap.0, owner, 0), Status::Ok);
            let mut swept = 0;
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 2, "gap and failed view holder are unreachable");
            assert_eq!(read(owner, 1, &mut out), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_storage_length(heap.0, owner, &mut length), Status::Ok);
            assert_eq!(length, 0);
            assert_eq!(nyar_gc_v0_storage_length(heap.0, left, &mut length), Status::Ok);
            assert_eq!(length, 1);
            assert_eq!(read_view(left, 0, &mut out), Status::Ok);
            assert_eq!(out, [1, saved.addr()]);
            assert_eq!(read(right, 0, &mut out), Status::Ok);
            assert_eq!(out, [1, other.addr()]);
            // Replace the list's owner with fresh storage. The old windows and
            // the active conditional references survive on the old backing.
            let replacement = fresh();
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, replacement), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_allocate(heap.0, replacement, 1, &bytes, 16), Status::Ok);
            for (i, byte) in [0x61u8, 0x00, 0xfc].into_iter().enumerate() {
                assert_eq!(nyar_gc_v0_storage_write(heap.0, replacement, i, &byte, 1, 1), Status::Ok);
            }
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1, "only the previous owner dies");
            assert_eq!(read(right, 0, &mut out), Status::Ok);
            assert_eq!(out, [1, other.addr()]);
            assert_eq!(replace_view(right, 0, [0, other.addr()]), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1, "an inactive conditional word does not keep its former payload");
            assert_eq!(nyar_gc_v0_borrow_plain_storage_view(heap.0, replacement, 1, 0, &mut direct, &mut count), Status::InvalidArgument);
            let plain_view = fresh();
            assert_eq!(nyar_gc_v0_storage_view(heap.0, plain_view, replacement, 1, 3, 0), Status::Ok);
            assert_eq!(nyar_gc_v0_borrow_plain_storage_view(heap.0, plain_view, 2, 0, &mut direct, &mut count), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_borrow_plain_storage_view(heap.0, plain_view, 1, 1, &mut direct, &mut count), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, plain_view), Status::Ok);
            assert_eq!(nyar_gc_v0_borrow_plain_storage_view(heap.0, plain_view, 1, 0, &mut direct, &mut count), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_truncate(heap.0, replacement, 0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1, "the plain view, not the old owner, retains the backing");
            assert_eq!(slice::from_raw_parts(direct, count), &[0, 0xfc]);
            let mut byte = core::mem::MaybeUninit::<u8>::uninit();
            assert_eq!(nyar_gc_v0_storage_read_view(heap.0, plain_view, 1, byte.as_mut_ptr(), 1), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_storage_read(heap.0, plain_view, 1, byte.as_mut_ptr(), 1), Status::Ok);
            assert_eq!(byte.assume_init(), 0xfc);
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 6, "two windows, one active payload, two backings, and the replacement owner");
        }
    }

    #[test]
    fn insert_validates_before_mutating_live_owner_and_windows() {
        let heap = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let plain = RegionV0 { bytes: word, reference_offsets: ptr::null(), reference_count: 0 };
        let refs = [0usize];
        let element = GuardedRegionV0 {
            fixed: RegionV0 { bytes: word, reference_offsets: refs.as_ptr(), reference_count: 1 },
            conditional: ptr::null(), conditional_count: 0,
        };
        unsafe {
            let fresh = || {
                let mut address = ptr::null_mut();
                assert_eq!(nyar_gc_v0_allocate(heap.0, word, &plain, ptr::null(), 0, &mut address), Status::Ok);
                address
            };
            let (owner, view, first, second, third) = (fresh(), fresh(), fresh(), fresh(), fresh());
            assert_eq!(nyar_gc_v0_storage_allocate(heap.0, owner, word, &element, 4), Status::Ok);
            for (index, value) in [first, second].into_iter().enumerate() {
                assert_eq!(nyar_gc_v0_storage_write(heap.0, owner, index, (&raw const value).cast(), word, 1), Status::Ok);
            }
            assert_eq!(nyar_gc_v0_storage_view(heap.0, view, owner, 1, 2, 0), Status::Ok);
            let insert = |holder, index, len, value: usize| nyar_gc_v0_storage_insert(heap.0, holder, index, len, (&raw const value).cast(), word);
            let read = |holder, index| {
                let mut value = 0usize;
                assert_eq!(nyar_gc_v0_storage_read(heap.0, holder, index, (&raw mut value).cast(), word), Status::Ok);
                value
            };
            assert_eq!(insert(owner, 0, 1, third.addr()), Status::InvalidArgument);
            assert_eq!(insert(owner, 3, 2, third.addr()), Status::InvalidArgument);
            assert_eq!(insert(view, 0, 1, third.addr()), Status::InvalidArgument);
            assert_eq!(insert(owner, 0, 2, 1), Status::UnknownReference);
            let mut len = 0;
            assert_eq!(nyar_gc_v0_storage_length(heap.0, owner, &mut len), Status::Ok);
            assert_eq!(len, 2);
            assert_eq!([read(owner, 0), read(owner, 1), read(view, 0)], [first.addr(), second.addr(), second.addr()]);
            assert_eq!(insert(owner, 0, 2, third.addr()), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_write(heap.0, owner, 3, (&raw const third).cast(), word, 1), Status::Ok);
            assert_eq!(insert(owner, 0, 4, first.addr()), Status::InvalidArgument);
            assert_eq!([read(owner, 0), read(owner, 1), read(owner, 2), read(owner, 3)],
                [third.addr(), first.addr(), second.addr(), third.addr()]);
            assert_eq!(read(view, 0), first.addr());
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 1), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, view), Status::Ok);
            let mut swept = 0;
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 3, "the owner and two references outside the window are dead");
            assert_eq!(read(view, 0), first.addr());
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 3, "the window, backing and last payload die together");
        }
    }

    #[test]
    fn append_range_checks_both_ranges_and_retains_copied_edges() {
        let heap = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let plain = RegionV0 { bytes: word, reference_offsets: ptr::null(), reference_count: 0 };
        let refs = [0usize];
        let element = GuardedRegionV0 {
            fixed: RegionV0 { bytes: word, reference_offsets: refs.as_ptr(), reference_count: 1 },
            conditional: ptr::null(), conditional_count: 0,
        };
        let no_references = GuardedRegionV0 { fixed: RegionV0 { bytes: word, reference_offsets: ptr::null(), reference_count: 0 }, ..element };
        unsafe {
            let fresh = || {
                let mut address = ptr::null_mut();
                assert_eq!(nyar_gc_v0_allocate(heap.0, word, &plain, ptr::null(), 0, &mut address), Status::Ok);
                address
            };
            let (owner, range, destination, wrong_layout, first, second, third) =
                (fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh());
            for h in [owner, destination] {
                assert_eq!(nyar_gc_v0_storage_allocate(heap.0, h, word, &element, 4), Status::Ok);
            }
            assert_eq!(nyar_gc_v0_storage_allocate(heap.0, wrong_layout, word, &no_references, 1), Status::Ok);
            for (i, value) in [first, second, third].into_iter().enumerate() {
                assert_eq!(nyar_gc_v0_storage_write(heap.0, owner, i, (&raw const value).cast(), word, 1), Status::Ok);
            }
            assert_eq!(nyar_gc_v0_storage_view(heap.0, range, owner, 1, 3, 0), Status::Ok);
            for (dst, offset, start, count) in [
                (destination, 1, 0, 1), (destination, 0, 0, 3),
                (destination, 0, usize::MAX, 2), (range, 2, 0, 0),
                (wrong_layout, 0, 0, 1),
            ] {
                assert_eq!(nyar_gc_v0_storage_append_range(heap.0, dst, offset, range, start, count), Status::InvalidArgument);
            }
            let mut length = 99;
            assert_eq!(nyar_gc_v0_storage_length(heap.0, destination, &mut length), Status::Ok);
            assert_eq!(length, 0);
            assert_eq!(nyar_gc_v0_storage_append_range(heap.0, destination, 0, range, 0, 2), Status::Ok);

            // Reopening a truncated owner may overlap an older live view.
            assert_eq!(nyar_gc_v0_storage_truncate(heap.0, owner, 0), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_append_range(heap.0, owner, 0, range, 0, 2), Status::Ok);
            let read = |holder, i| {
                let mut output = 0usize;
                assert_eq!(nyar_gc_v0_storage_read(heap.0, holder, i, (&raw mut output).cast(), word), Status::Ok);
                output
            };
            assert_eq!([read(owner, 0), read(owner, 1)], [second.addr(), third.addr()]);
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 1), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, destination), Status::Ok);
            let mut swept = 0;
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert!(swept >= 1);
            assert_eq!([read(destination, 0), read(destination, 1)], [second.addr(), third.addr()]);
            assert_eq!(nyar_gc_v0_storage_write(heap.0, destination, 1, (&raw const third).cast(), word, 0), Status::Ok,
                "the copied active edge survived even after the source died");
            assert_eq!(nyar_gc_v0_storage_write(heap.0, destination, 1, (&raw const first).cast(), word, 0), Status::UnknownReference);
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);

            // A non-word-aligned overlapping byte copy must run backwards
            // when the retained slice starts before the append destination.
            let (bytes_owner, bytes_view) = (fresh(), fresh());
            let bytes = GuardedRegionV0 {
                fixed: RegionV0 { bytes: 1, reference_offsets: ptr::null(), reference_count: 0 }, ..no_references
            };
            assert_eq!(nyar_gc_v0_storage_allocate(heap.0, bytes_owner, 1, &bytes, 32), Status::Ok);
            for i in 0..19 {
                let byte = 7 + i as u8;
                assert_eq!(nyar_gc_v0_storage_write(heap.0, bytes_owner, i, &byte, 1, 1), Status::Ok);
            }
            assert_eq!(nyar_gc_v0_storage_view(heap.0, bytes_view, bytes_owner, 1, 18, 0), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_truncate(heap.0, bytes_owner, 3), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_append_range(heap.0, bytes_owner, 3, bytes_view, 0, 17), Status::Ok);
            for i in 0..20 {
                let mut byte = 0;
                assert_eq!(nyar_gc_v0_storage_read(heap.0, bytes_owner, i, &mut byte, 1), Status::Ok);
                assert_eq!(byte, if i < 3 { 7 + i as u8 } else { 8 + (i - 3) as u8 });
            }
        }
    }

    #[test]
    fn retained_subview_survives_truncate_refill_and_growth() {
        let heap = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let plain = RegionV0 { bytes: word, reference_offsets: ptr::null(), reference_count: 0 };
        let offsets = [0];
        let reference = GuardedRegionV0 {
            fixed: RegionV0 { reference_offsets: offsets.as_ptr(), reference_count: offsets.len(), ..plain },
            conditional: ptr::null(), conditional_count: 0,
        };
        unsafe {
            let fresh = || {
                let mut address = ptr::null_mut();
                assert_eq!(nyar_gc_v0_allocate(heap.0, word, &plain, ptr::null(), 0, &mut address), Status::Ok);
                address
            };
            let append = |owner, index, value: usize| {
                nyar_gc_v0_storage_write(heap.0, owner, index, (&raw const value).cast(), word, 1)
            };
            let read = |holder, index| {
                let mut out = 0usize;
                let status = nyar_gc_v0_storage_read(heap.0, holder, index, (&raw mut out).cast(), word);
                (status, out)
            };
            let sweep = |count| {
                let mut swept = usize::MAX;
                assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
                assert_eq!(swept, count);
            };

            assert_eq!(nyar_gc_v0_push_frame(heap.0, 2), Status::Ok);
            let (owner, parent, view) = (fresh(), fresh(), fresh());
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, owner), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_allocate(heap.0, owner, word, &reference, 3), Status::Ok);
            let old = [fresh(), fresh(), fresh()];
            for (i, value) in old.into_iter().enumerate() {
                assert_eq!(append(owner, i, value.addr()), Status::Ok);
            }
            assert_eq!(nyar_gc_v0_storage_view(heap.0, parent, owner, 1, 3, 0), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_view(heap.0, view, parent, 1, 2, 1), Status::InvalidArgument);
            assert_eq!(nyar_gc_v0_storage_view(heap.0, view, parent, 1, 2, 0), Status::Ok);
            assert_eq!(nyar_gc_v0_set_root(heap.0, 1, view), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_truncate(heap.0, owner, 0), Status::Ok);
            sweep(3); // Parent holder and the two slots invisible to the child.
            assert_eq!(read(view, 0), (Status::Ok, old[2].addr()));
            assert_eq!(read(view, 1).0, Status::InvalidArgument);

            let new = [fresh(), fresh(), fresh()];
            assert_eq!(append(owner, 1, new[1].addr()), Status::InvalidArgument);
            assert_eq!(append(owner, 0, 1), Status::UnknownReference);
            assert_eq!(read(owner, 0).0, Status::InvalidArgument);
            for (i, value) in new[..2].iter().enumerate() {
                assert_eq!(append(owner, i, value.addr()), Status::Ok);
                assert_eq!(read(view, 0), (Status::Ok, old[2].addr()));
            }
            assert_eq!(append(owner, 2, new[2].addr()), Status::Ok);
            assert_eq!(read(view, 0), (Status::Ok, new[2].addr()));
            sweep(1); // Replacement removed the last visible edge to old[2].

            let grown = fresh();
            assert_eq!(nyar_gc_v0_storage_allocate(heap.0, grown, word, &reference, 8), Status::Ok);
            for (i, value) in new.into_iter().enumerate() {
                assert_eq!(append(grown, i, value.addr()), Status::Ok);
            }
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, grown), Status::Ok);
            assert_eq!(nyar_gc_v0_storage_truncate(heap.0, grown, 0), Status::Ok);
            sweep(3); // The old owner and the two invisible payloads die.
            assert_eq!(read(view, 0), (Status::Ok, new[2].addr()));
            assert_eq!(nyar_gc_v0_set_root(heap.0, 1, ptr::null()), Status::Ok);
            sweep(3); // Child, its backing, and the last visible payload.
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
            sweep(2); // Grown holder and its backing.
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn packed_tags_keep_only_the_active_payload() {
        let heap = Domain(nyar_gc_v0_create());
        let word = size_of::<usize>();
        let plain = RegionV0 { bytes: word, reference_offsets: ptr::null(), reference_count: 0 };
        let tags = [TagTestV0 { offset: 4, width: 4, expected: 3 }];
        let references = [ConditionalReferenceV0 { offset: word, tests: tags.as_ptr(), test_count: tags.len() }];
        let shape = GuardedRegionV0 {
            fixed: RegionV0 { bytes: 2 * word, ..plain },
            conditional: references.as_ptr(), conditional_count: references.len(),
        };
        // One rooted record keeps its child alive while the upper tag is active.
        // Hold the other half at 3 after flipping the real tag to catch word-based tracing.
        unsafe {
            let (mut record, mut payload, mut swept) = (ptr::null_mut(), ptr::null_mut(), usize::MAX);
            assert_eq!(nyar_gc_v0_push_frame(heap.0, 1), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate_guarded(heap.0, word, &shape, ptr::null(), 0, &mut record), Status::Ok);
            assert_eq!(nyar_gc_v0_allocate(heap.0, word, &plain, ptr::null(), 0, &mut payload), Status::Ok);
            record.cast::<u32>().write(7);
            record.add(4).cast::<u32>().write(3);
            record.add(word).cast::<usize>().write(payload.addr());
            assert_eq!(nyar_gc_v0_set_root(heap.0, 0, record), Status::Ok);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 0);
            record.cast::<u32>().write(3);
            record.add(4).cast::<u32>().write(7);
            assert_eq!(nyar_gc_v0_collect(heap.0, &mut swept), Status::Ok);
            assert_eq!(swept, 1);

            let overlap = [ConditionalReferenceV0 { offset: 0, ..references[0] }];
            let invalid = GuardedRegionV0 { conditional: overlap.as_ptr(), ..shape };
            let mut rejected = ptr::null_mut();
            assert_eq!(nyar_gc_v0_allocate_guarded(heap.0, word, &invalid, ptr::null(), 0, &mut rejected), Status::InvalidLayout);
            assert!(rejected.is_null());
            assert_eq!(nyar_gc_v0_pop_frame(heap.0), Status::Ok);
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
