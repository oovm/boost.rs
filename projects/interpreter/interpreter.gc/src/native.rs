//! Word-aligned storage for a non-moving native AOT heap domain.
//! Layouts and published roots come from the native ABI, never from interpreter values.

use crate::mark;
use alloc::{boxed::Box, collections::BTreeMap, sync::Arc, vec::Vec};
use core::{cell::Cell, mem::size_of, sync::atomic::{AtomicUsize, Ordering}};

const WORD: usize = size_of::<usize>();
const MIN_COLLECTION_DEBT_BYTES: usize = 256 * 1024;

/// A rejected native heap operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeHeapError {
    /// An offset does not identify an aligned reference word inside its region.
    InvalidReferenceOffset,
    /// The requested object alignment is not a nonzero power of two.
    InvalidAlignment,
    /// The initialized element count exceeds the allocation.
    InvalidElementExtent,
    /// The requested object size or allocation cannot be represented.
    AllocationTooLarge,
    /// A nonzero pointer did not identify a live object in this heap domain.
    UnknownReference(usize),
    /// The given frame is not the active frame of this heap.
    InactiveRootFrame,
    /// A root index falls outside the frame's reserved slots.
    InvalidRootSlot,
    /// No further root identities can be issued.
    RootIdentityExhausted,
}

/// Opaque identity for a frame on one native shadow stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeRootFrame(RootIdentity);

/// Opaque identity for a persistent native host root.
/// The native ABI stores this token as two machine words.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct NativeHostRoot(RootIdentity);

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RootIdentity {
    domain: usize,
    serial: usize,
}

struct PublishedFrame {
    id: NativeRootFrame,
    start: usize,
}

/// The physical extent and pointer positions of a fixed region.
#[derive(Debug, Clone)]
pub struct TraceRegion {
    bytes: usize,
    reference_offsets: Arc<[usize]>,
    conditional: Arc<[ConditionalReference]>,
}

/// An aligned reference word that exists only under the given discriminants.
#[derive(Debug, Clone)]
pub struct ConditionalReference {
    /// Byte offset of the managed object base pointer.
    pub offset: usize,
    /// Outer to inner tests. A failed test skips the remaining tests and slot.
    pub guards: Box<[DiscriminantTest]>,
}

/// Tests an integer tag at an offset aligned to its physical width.
#[derive(Debug, Clone, Copy)]
pub struct DiscriminantTest {
    /// Byte offset of the tag, relative to the region.
    pub offset: usize,
    /// Activity condition, as a native word or a 32-bit tag.
    pub value: Discriminant,
}

/// Supported physical widths for discriminant tests.
#[derive(Debug, Clone, Copy)]
pub enum Discriminant {
    /// A tag stored as a native word.
    Word(usize),
    /// A naturally aligned 32-bit tag, including one in the upper half of a word.
    U32(u32),
}

impl TraceRegion {
    /// Validates byte offsets relative to the start of the region.
    pub fn new(bytes: usize, reference_offsets: impl Into<Arc<[usize]>>) -> Result<Self, NativeHeapError> {
        Self::with_conditions(bytes, reference_offsets, [])
    }

    /// Validates unconditional references and ordered conditional paths.
    pub fn with_conditions(
        bytes: usize,
        reference_offsets: impl Into<Arc<[usize]>>,
        conditional: impl Into<Arc<[ConditionalReference]>>,
    ) -> Result<Self, NativeHeapError> {
        let reference_offsets = reference_offsets.into();
        let conditional = conditional.into();
        let valid = |offset: usize, width| offset % width == 0 && offset.checked_add(width).is_some_and(|end| end <= bytes);
        if reference_offsets.iter().any(|&offset| !valid(offset, WORD)) || conditional.iter().any(|reference| {
            !valid(reference.offset, WORD) || reference.guards.is_empty() || reference.guards.iter().any(|test| {
                let width = match test.value { Discriminant::Word(_) => WORD, Discriminant::U32(_) => size_of::<u32>() };
                !valid(test.offset, width) || test.offset / WORD == reference.offset / WORD
            })
        }) {
            return Err(NativeHeapError::InvalidReferenceOffset);
        }
        Ok(Self { bytes, reference_offsets, conditional })
    }

    fn has_references(&self) -> bool {
        !self.reference_offsets.is_empty() || !self.conditional.is_empty()
    }
}

struct Allocation {
    storage: Vec<Cell<usize>>,
    start: usize,
    requested_bytes: usize,
    prefix: TraceRegion,
    elements: Option<(TraceRegion, usize)>,
    initialized: usize,
}

impl Allocation {
    fn backing_bytes(&self) -> usize {
        self.storage.capacity() * WORD
    }

    fn visit_references(&self, mut visit: impl FnMut(usize)) {
        let mut region = |shape: &TraceRegion, base: usize| {
            let read = |offset: usize| self.storage[self.start + (base + offset) / WORD].get();
            for offset in shape.reference_offsets.iter() {
                visit(read(*offset));
            }
            for reference in shape.conditional.iter() {
                if reference.guards.iter().all(|test| {
                    let word = read(test.offset);
                    match test.value {
                        Discriminant::Word(expected) => word == expected,
                        Discriminant::U32(expected) => {
                            let bytes = word.to_ne_bytes();
                            let start = test.offset % WORD;
                            u32::from_ne_bytes(bytes[start..start + size_of::<u32>()].try_into().unwrap()) == expected
                        }
                    }
                }) {
                    visit(read(reference.offset));
                }
            }
        };
        region(&self.prefix, 0);
        if let Some((element, _)) = &self.elements
            && element.has_references()
        {
            for index in 0..self.initialized {
                region(element, self.prefix.bytes + index * element.bytes);
            }
        }
    }
}

/// Per-domain payload accounting. Backing bytes include alignment padding and
/// word rounding, but exclude collector metadata and system allocator retention.
/// Cumulative counters saturate. The live counts describe allocations awaiting
/// collection as well as reachable objects; after a successful collection they
/// describe the reachable set.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeHeapStats {
    /// Successful allocations since creation.
    pub allocations: u64,
    /// Payload bytes requested by successful allocations.
    pub requested_bytes: u64,
    /// Backing bytes acquired by successful allocations.
    pub acquired_bytes: u64,
    /// Objects swept by successful collections.
    pub reclaimed_objects: u64,
    /// Backing bytes dropped by successful collections.
    pub reclaimed_bytes: u64,
    /// Payload bytes still tracked by the heap.
    pub live_requested_bytes: usize,
    /// Backing bytes still tracked by the heap.
    pub live_backing_bytes: usize,
    /// Objects still tracked by the heap.
    pub live_objects: usize,
}

/// Native storage owned by one mutator. Separate domains cannot share object pointers.
#[derive(Default)]
pub struct NativeHeap {
    objects: Vec<Option<Allocation>>,
    by_address: BTreeMap<usize, usize>,
    free: Vec<usize>,
    marked: Vec<bool>,
    pending: Vec<usize>,
    root_domain: usize,
    root_serial: usize,
    root_frames: Vec<PublishedFrame>,
    root_slots: Vec<usize>,
    host_roots: BTreeMap<NativeHostRoot, usize>,
    stats: NativeHeapStats,
    allocation_debt_bytes: usize,
    post_collection_bytes: usize,
    backing_limit: Option<usize>,
}

impl NativeHeap {
    /// Creates a domain with a limit on tracked object backing bytes.
    /// Collector metadata and system allocator retention are accounted separately.
    pub fn with_backing_limit(bytes: usize) -> Self {
        Self { backing_limit: Some(bytes), ..Self::default() }
    }

    fn next_root_identity(&mut self) -> Result<RootIdentity, NativeHeapError> {
        static NEXT_DOMAIN: AtomicUsize = AtomicUsize::new(1);
        if self.root_domain == 0 {
            self.root_domain = NEXT_DOMAIN.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .map_err(|_| NativeHeapError::RootIdentityExhausted)?;
        }
        self.root_serial = self.root_serial.checked_add(1).ok_or(NativeHeapError::RootIdentityExhausted)?;
        Ok(RootIdentity { domain: self.root_domain, serial: self.root_serial })
    }

    /// Pushes an initially empty frame. Entering and updating frames do not run GC.
    pub fn enter_root_frame(&mut self, slots: usize) -> Result<NativeRootFrame, NativeHeapError> {
        self.root_frames.try_reserve(1).map_err(|_| NativeHeapError::AllocationTooLarge)?;
        self.root_slots.try_reserve(slots).map_err(|_| NativeHeapError::AllocationTooLarge)?;
        let id = NativeRootFrame(self.next_root_identity()?);
        let start = self.root_slots.len();
        self.root_slots.resize(start + slots, 0);
        self.root_frames.push(PublishedFrame { id, start });
        Ok(id)
    }

    /// Publishes a live base address, or clears the current frame slot with zero.
    pub fn publish_root(&mut self, frame: NativeRootFrame, index: usize, address: usize) -> Result<(), NativeHeapError> {
        let start = self.active_frame_start(frame)?;
        if index >= self.root_slots.len() - start {
            return Err(NativeHeapError::InvalidRootSlot);
        }
        if address != 0 && !self.by_address.contains_key(&address) {
            return Err(NativeHeapError::UnknownReference(address));
        }
        self.root_slots[start + index] = address;
        Ok(())
    }

    /// Replaces the current frame's roots at a safepoint. Unused slots are
    /// cleared. Rejected input leaves the previous snapshot intact.
    pub fn replace_roots(&mut self, frame: NativeRootFrame, addresses: &[usize]) -> Result<(), NativeHeapError> {
        let start = self.active_frame_start(frame)?;
        if addresses.len() > self.root_slots.len() - start {
            return Err(NativeHeapError::InvalidRootSlot);
        }
        for &address in addresses {
            if address != 0 && !self.by_address.contains_key(&address) {
                return Err(NativeHeapError::UnknownReference(address));
            }
        }
        let (roots, unused) = self.root_slots[start..].split_at_mut(addresses.len());
        roots.copy_from_slice(addresses);
        unused.fill(0);
        Ok(())
    }

    /// Pops the current frame. Emitters must call this on every exit path.
    pub fn leave_root_frame(&mut self, frame: NativeRootFrame) -> Result<(), NativeHeapError> {
        let start = self.active_frame_start(frame)?;
        self.root_slots.truncate(start);
        self.root_frames.pop();
        Ok(())
    }

    fn active_frame_start(&self, frame: NativeRootFrame) -> Result<usize, NativeHeapError> {
        self.root_frames.last().filter(|active| active.id == frame).map(|active| active.start).ok_or(NativeHeapError::InactiveRootFrame)
    }

    /// Identifies the current frame for a native caller using a stack-based ABI.
    pub fn current_root_frame(&self) -> Option<NativeRootFrame> {
        self.root_frames.last().map(|frame| frame.id)
    }

    /// Keeps an object live across calls. Null and foreign addresses are rejected.
    pub fn hold_host_root(&mut self, address: usize) -> Result<NativeHostRoot, NativeHeapError> {
        if !self.by_address.contains_key(&address) {
            return Err(NativeHeapError::UnknownReference(address));
        }
        let root = NativeHostRoot(self.next_root_identity()?);
        self.host_roots.insert(root, address);
        Ok(root)
    }

    /// Borrows the object address while the host root remains live.
    pub fn host_root_address(&self, root: NativeHostRoot) -> Option<*mut u8> {
        let slot = self.by_address.get(self.host_roots.get(&root)?)?;
        let object = self.objects[*slot].as_ref()?;
        Some(object.storage.as_ptr().wrapping_add(object.start).cast_mut().cast())
    }

    /// Releases a host root once. A stale or foreign handle has no effect.
    pub fn release_host_root(&mut self, root: NativeHostRoot) -> bool {
        self.host_roots.remove(&root).is_some()
    }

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
        let initialized = elements.as_ref().map_or(0, |(_, count)| *count);
        self.allocate_with_extent(alignment, prefix, elements, initialized)
    }

    /// Allocates capacity while tracing only the initialized prefix of trailing
    /// elements. Fixed fields are always covered by their own descriptor.
    /// The same ownership and safepoint rules as allocate apply.
    pub fn allocate_with_extent(
        &mut self,
        alignment: usize,
        prefix: TraceRegion,
        elements: Option<(TraceRegion, usize)>,
        initialized: usize,
    ) -> Result<*mut u8, NativeHeapError> {
        if !alignment.is_power_of_two() {
            return Err(NativeHeapError::InvalidAlignment);
        }
        if initialized > elements.as_ref().map_or(0, |(_, count)| *count) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        let mut bytes = prefix.bytes;
        if let Some((element, count)) = &elements {
            if element.has_references() && (prefix.bytes % WORD != 0 || element.bytes % WORD != 0) {
                return Err(NativeHeapError::InvalidReferenceOffset);
            }
            bytes = element.bytes.checked_mul(*count).and_then(|extra| bytes.checked_add(extra))
                .ok_or(NativeHeapError::AllocationTooLarge)?;
        }
        let words = bytes.div_ceil(WORD).max(1);
        let padding = (alignment / WORD).saturating_sub(1);
        let capacity = words.checked_add(padding).ok_or(NativeHeapError::AllocationTooLarge)?;
        let live = capacity.checked_mul(WORD).and_then(|bytes| self.stats.live_backing_bytes.checked_add(bytes))
            .ok_or(NativeHeapError::AllocationTooLarge)?;
        if self.backing_limit.is_some_and(|limit| live > limit) {
            return Err(NativeHeapError::AllocationTooLarge);
        }
        // Reserve once. The mutator can edit the cells through the returned address.
        let mut storage = Vec::<Cell<usize>>::new();
        storage.try_reserve_exact(capacity).map_err(|_| NativeHeapError::AllocationTooLarge)?;
        storage.resize_with(capacity, Cell::default);
        let start = storage.as_ptr().align_offset(alignment);
        if start > padding {
            return Err(NativeHeapError::InvalidAlignment);
        }
        let pointer = storage.as_mut_ptr().wrapping_add(start).cast::<u8>();
        let object = Allocation { storage, start, requested_bytes: bytes, prefix, elements, initialized };
        let backing_bytes = object.backing_bytes();
        let slot = if let Some(slot) = self.free.pop() {
            self.objects[slot] = Some(object);
            slot
        } else {
            self.objects.push(Some(object));
            self.objects.len() - 1
        };
        self.by_address.insert(pointer.addr(), slot);
        self.stats.allocations = self.stats.allocations.saturating_add(1);
        self.stats.requested_bytes = self.stats.requested_bytes.saturating_add(bytes as u64);
        self.stats.acquired_bytes = self.stats.acquired_bytes.saturating_add(backing_bytes as u64);
        self.stats.live_requested_bytes += bytes;
        self.stats.live_backing_bytes += backing_bytes;
        self.allocation_debt_bytes = self.allocation_debt_bytes.saturating_add(backing_bytes);
        Ok(pointer)
    }

    /// Counts tracked live allocations.
    pub fn live_count(&self) -> usize {
        self.by_address.len()
    }

    /// Publishes the initialized prefix of this allocation. The caller has
    /// finished initializing all newly visible reference words before the call.
    /// Logical container lengths and borrowed views are managed by the caller.
    pub fn set_initialized(&mut self, base: usize, initialized: usize) -> Result<(), NativeHeapError> {
        let slot = *self.by_address.get(&base).ok_or(NativeHeapError::UnknownReference(base))?;
        let object = self.objects[slot].as_mut().expect("mapped native slot must be live");
        if !object.elements.as_ref().is_some_and(|(_, count)| initialized <= *count) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        object.initialized = initialized;
        Ok(())
    }

    /// Reads the current counters without collecting or walking the object graph.
    pub fn stats(&self) -> NativeHeapStats {
        NativeHeapStats { live_objects: self.live_count(), ..self.stats }
    }

    /// At a safepoint, collects after allocating at least as many backing
    /// bytes as survived the last collection, subject to a minimum interval.
    /// All live objects must be reachable from the published roots.
    /// Allocation itself never triggers collection.
    pub fn collect_if_due(&mut self) -> Result<Option<usize>, NativeHeapError> {
        if self.allocation_debt_bytes < self.post_collection_bytes.max(MIN_COLLECTION_DEBT_BYTES) {
            return Ok(None);
        }
        self.collect().map(Some)
    }

    /// Collects from every shadow frame and persistent host root in this heap.
    ///
    /// An unknown root or a reachable invalid edge aborts before sweeping. A pointer
    /// into an object body cannot serve as a root: callers must publish the base.
    pub fn collect(&mut self) -> Result<usize, NativeHeapError> {
        self.marked.resize(self.objects.len(), false);
        self.marked.fill(false);
        self.pending.clear();

        for address in self.root_slots.iter().chain(self.host_roots.values()).copied().filter(|address| *address != 0) {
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
                let object = self.objects[*slot].take().expect("mapped native slot must be live");
                let backing_bytes = object.backing_bytes();
                self.stats.live_requested_bytes -= object.requested_bytes;
                self.stats.live_backing_bytes -= backing_bytes;
                self.stats.reclaimed_bytes = self.stats.reclaimed_bytes.saturating_add(backing_bytes as u64);
                self.free.push(*slot);
                false
            }
        });
        let swept = before - self.live_count();
        self.stats.reclaimed_objects = self.stats.reclaimed_objects.saturating_add(swept as u64);
        self.allocation_debt_bytes = 0;
        self.post_collection_bytes = self.stats.live_backing_bytes;
        Ok(swept)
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

        let frame = heap.enter_root_frame(2).unwrap();
        heap.publish_root(frame, 0, header.addr()).unwrap();
        assert_eq!(heap.collect(), Ok(1));
        assert_eq!(heap.word(left, 0).get(), right.addr());
        assert_eq!(heap.word(header, 0).as_ptr().addr(), header.addr());
        heap.leave_root_frame(frame).unwrap();
        assert_eq!(heap.collect(), Ok(3));
        assert_eq!(heap.live_count(), 0);
    }

    #[test]
    fn invalid_roots_and_edges_leave_the_heap_unswept() {
        let mut heap = NativeHeap::default();
        let object = heap.allocate(WORD, region(2, &[0]), None).unwrap();
        let orphan = heap.allocate(WORD, region(1, &[]), None).unwrap();
        let interior = object.addr() + WORD;
        let frame = heap.enter_root_frame(1).unwrap();
        assert_eq!(heap.publish_root(frame, 0, interior), Err(NativeHeapError::UnknownReference(interior)));
        heap.publish_root(frame, 0, object.addr()).unwrap();
        heap.word(object, 0).set(interior);
        assert_eq!(heap.collect(), Err(NativeHeapError::UnknownReference(interior)));
        assert_eq!(heap.live_count(), 2);
        assert_eq!(heap.word(orphan, 0).get(), 0);
        heap.word(object, 0).set(0);
        assert_eq!(heap.collect(), Ok(1));
    }

    #[test]
    fn nested_calls_and_host_handles_preserve_only_their_own_roots() {
        let mut heap = NativeHeap::default();
        let mut other = NativeHeap::default();
        let outer = heap.enter_root_frame(1).unwrap();
        let foreign_frame = other.enter_root_frame(1).unwrap();
        let temporary = heap.allocate(WORD, region(1, &[]), None).unwrap();
        let retained = heap.allocate(WORD, region(1, &[]), None).unwrap();
        let foreign = other.allocate(WORD, region(1, &[]), None).unwrap();
        let foreign_root = other.hold_host_root(foreign.addr()).unwrap();
        assert_eq!(heap.publish_root(outer, 0, foreign.addr()), Err(NativeHeapError::UnknownReference(foreign.addr())));
        assert_eq!(heap.publish_root(outer, 1, temporary.addr()), Err(NativeHeapError::InvalidRootSlot));
        heap.publish_root(outer, 0, temporary.addr()).unwrap();
        let root = heap.hold_host_root(retained.addr()).unwrap();
        let inner = heap.enter_root_frame(0).unwrap();
        assert_eq!(heap.leave_root_frame(outer), Err(NativeHeapError::InactiveRootFrame));
        assert_eq!(other.leave_root_frame(inner), Err(NativeHeapError::InactiveRootFrame));
        assert_eq!(heap.host_root_address(foreign_root), None);
        assert_eq!(heap.collect(), Ok(0));
        heap.leave_root_frame(inner).unwrap();
        heap.leave_root_frame(outer).unwrap();
        assert_eq!(heap.collect(), Ok(1));
        assert_eq!(heap.host_root_address(root), Some(retained));
        assert!(heap.release_host_root(root));
        let replacement = heap.hold_host_root(retained.addr()).unwrap();
        assert!(!heap.release_host_root(root));
        assert_eq!(heap.collect(), Ok(0));
        assert!(heap.release_host_root(replacement));
        assert_eq!(heap.collect(), Ok(1));
        other.leave_root_frame(foreign_frame).unwrap();
        assert_eq!(other.collect(), Ok(0));
    }
}
