//! Word-aligned storage for a non-moving native AOT heap domain.
//! Layouts and published roots come from the native ABI, never from interpreter values.

use crate::mark;
use std::{cell::Cell, collections::BTreeMap, mem::size_of, sync::Arc};

const WORD: usize = size_of::<usize>();

/// A rejected native heap operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeHeapError {
    /// An offset does not identify an aligned reference word inside its region.
    InvalidReferenceOffset,
    /// The requested object alignment is not a nonzero power of two.
    InvalidAlignment,
    /// The requested object size or allocation cannot be represented.
    AllocationTooLarge,
    /// A nonzero pointer did not identify a live object in this heap domain.
    UnknownReference(usize),
}

/// The physical extent and pointer positions of a fixed region.
#[derive(Debug, Clone)]
pub struct TraceRegion {
    bytes: usize,
    reference_offsets: Arc<[usize]>,
}

impl TraceRegion {
    /// Validates byte offsets relative to the start of the region.
    pub fn new(bytes: usize, reference_offsets: impl Into<Arc<[usize]>>) -> Result<Self, NativeHeapError> {
        let reference_offsets = reference_offsets.into();
        if reference_offsets.iter().any(|offset| {
            offset % WORD != 0 || offset.checked_add(WORD).is_none_or(|end| end > bytes)
        }) {
            return Err(NativeHeapError::InvalidReferenceOffset);
        }
        Ok(Self { bytes, reference_offsets })
    }
}

struct Allocation {
    storage: Vec<Cell<usize>>,
    start: usize,
    prefix: TraceRegion,
    elements: Option<(TraceRegion, usize)>,
}

impl Allocation {
    fn visit_references(&self, mut visit: impl FnMut(usize)) {
        let mut region = |shape: &TraceRegion, base: usize| {
            for offset in shape.reference_offsets.iter() {
                visit(self.storage[self.start + (base + *offset) / WORD].get());
            }
        };
        region(&self.prefix, 0);
        if let Some((element, count)) = &self.elements
            && !element.reference_offsets.is_empty()
        {
            for index in 0..*count {
                region(element, self.prefix.bytes + index * element.bytes);
            }
        }
    }
}

/// Native storage owned by one mutator. Separate domains cannot share object pointers.
#[derive(Default)]
pub struct NativeHeap {
    objects: Vec<Option<Allocation>>,
    by_address: BTreeMap<usize, usize>,
    free: Vec<usize>,
    marked: Vec<bool>,
    pending: Vec<usize>,
}

impl NativeHeap {
    /// Allocates an aligned, zeroed region followed by an optional repeated element region.
    ///
    /// The element count is frozen at allocation. Every traced word starts as null.
    /// The returned pointer becomes invalid when the allocation is swept or the heap
    /// is dropped. Access is confined to the described bytes on the owning mutator.
    /// Traced words may only contain zero or same-domain object base addresses.
    /// Callers must publish live base pointers before a collection and must not
    /// access object bodies concurrently with the collector.
    pub fn allocate(
        &mut self,
        alignment: usize,
        prefix: TraceRegion,
        elements: Option<(TraceRegion, usize)>,
    ) -> Result<*mut u8, NativeHeapError> {
        if !alignment.is_power_of_two() {
            return Err(NativeHeapError::InvalidAlignment);
        }
        let mut bytes = prefix.bytes;
        if let Some((element, count)) = &elements {
            if !element.reference_offsets.is_empty() && (prefix.bytes % WORD != 0 || element.bytes % WORD != 0) {
                return Err(NativeHeapError::InvalidReferenceOffset);
            }
            bytes = element.bytes.checked_mul(*count).and_then(|extra| bytes.checked_add(extra))
                .ok_or(NativeHeapError::AllocationTooLarge)?;
        }
        let words = bytes.div_ceil(WORD).max(1);
        let padding = (alignment / WORD).saturating_sub(1);
        let capacity = words.checked_add(padding).ok_or(NativeHeapError::AllocationTooLarge)?;
        // Reserve once. The mutator can edit the cells through the returned address.
        let mut storage = Vec::<Cell<usize>>::new();
        storage.try_reserve_exact(capacity).map_err(|_| NativeHeapError::AllocationTooLarge)?;
        storage.resize_with(capacity, Cell::default);
        let start = storage.as_ptr().align_offset(alignment);
        if start > padding {
            return Err(NativeHeapError::InvalidAlignment);
        }
        let pointer = storage.as_mut_ptr().wrapping_add(start).cast::<u8>();
        let object = Allocation { storage, start, prefix, elements };
        let slot = if let Some(slot) = self.free.pop() {
            self.objects[slot] = Some(object);
            slot
        } else {
            self.objects.push(Some(object));
            self.objects.len() - 1
        };
        self.by_address.insert(pointer.addr(), slot);
        Ok(pointer)
    }

    /// Counts tracked live allocations.
    pub fn live_count(&self) -> usize {
        self.by_address.len()
    }

    /// Collects from published base addresses; zero denotes null.
    ///
    /// An unknown root or a reachable invalid edge aborts before sweeping. A pointer
    /// into an object body cannot serve as a root: callers must publish the base.
    pub fn collect(&mut self, roots: impl IntoIterator<Item = usize>) -> Result<usize, NativeHeapError> {
        self.marked.resize(self.objects.len(), false);
        self.marked.fill(false);
        self.pending.clear();

        for address in roots.into_iter().filter(|address| *address != 0) {
            let slot = self.by_address.get(&address).copied().ok_or(NativeHeapError::UnknownReference(address))?;
            mark::enqueue(slot, &mut self.marked, &mut self.pending);
        }

        let mut invalid = None;
        while mark::scan_next(&mut self.marked, &mut self.pending, |slot, visit| {
            let object = self.objects[slot].as_ref().expect("mapped native slot must be live");
            object.visit_references(|address| {
                if address != 0 {
                    match self.by_address.get(&address) {
                        Some(&child) => visit(child),
                        None => { invalid.get_or_insert(address); }
                    }
                }
            });
        }) {
            if let Some(address) = invalid {
                return Err(NativeHeapError::UnknownReference(address));
            }
        }

        let before = self.live_count();
        self.by_address.retain(|_, slot| {
            if self.marked[*slot] {
                true
            } else {
                self.objects[*slot] = None;
                self.free.push(*slot);
                false
            }
        });
        Ok(before - self.live_count())
    }

    #[cfg(test)]
    fn word(&self, pointer: *mut u8, index: usize) -> &Cell<usize> {
        let slot = self.by_address[&pointer.addr()];
        let object = self.objects[slot].as_ref().unwrap();
        &object.storage[object.start + index]
    }
}

#[cfg(test)]
mod tests {
    use crate::native::{NativeHeap, NativeHeapError, TraceRegion, WORD};

    fn region(words: usize, refs: &[usize]) -> TraceRegion {
        TraceRegion::new(words * WORD, refs.iter().map(|index| index * WORD).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn fixed_and_repeated_edges_keep_stable_objects_and_collect_an_unrooted_cycle() {
        let mut heap = NativeHeap::default();
        let header = heap.allocate(64, region(2, &[0]), Some((region(2, &[1]), 2))).unwrap();
        let left = heap.allocate(WORD, region(1, &[0]), None).unwrap();
        let right = heap.allocate(WORD, region(1, &[0]), None).unwrap();
        let scalar_only = heap.allocate(WORD, region(1, &[]), None).unwrap();
        assert_eq!(header.addr() % 64, 0);
        for slot in 0..6 {
            assert_eq!(heap.word(header, slot).get(), 0);
        }
        heap.word(header, 0).set(left.addr());
        heap.word(header, 1).set(scalar_only.addr());
        heap.word(header, 5).set(right.addr());
        heap.word(left, 0).set(right.addr());
        heap.word(right, 0).set(left.addr());

        assert_eq!(heap.collect([header.addr(), 0]), Ok(1));
        assert_eq!(heap.word(left, 0).get(), right.addr());
        assert_eq!(heap.word(header, 0).as_ptr().addr(), header.addr());
        assert_eq!(heap.collect([]), Ok(3));
        assert_eq!(heap.live_count(), 0);
    }

    #[test]
    fn invalid_roots_and_edges_leave_the_heap_unswept() {
        let mut heap = NativeHeap::default();
        let object = heap.allocate(WORD, region(2, &[0]), None).unwrap();
        let orphan = heap.allocate(WORD, region(1, &[]), None).unwrap();
        let interior = object.addr() + WORD;
        assert_eq!(heap.collect([interior]), Err(NativeHeapError::UnknownReference(interior)));
        heap.word(object, 0).set(interior);
        assert_eq!(heap.collect([object.addr()]), Err(NativeHeapError::UnknownReference(interior)));
        assert_eq!(heap.live_count(), 2);
        assert_eq!(heap.word(orphan, 0).get(), 0);
        heap.word(object, 0).set(0);
        assert_eq!(heap.collect([object.addr()]), Ok(1));
    }
}
