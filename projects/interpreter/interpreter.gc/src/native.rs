//! Word-aligned storage for a non-moving native AOT heap domain.
//! Layouts and published roots come from the native ABI, never from interpreter values.

use crate::mark;
use alloc::{boxed::Box, collections::BTreeMap, vec::Vec};
use core::{cell::Cell, mem::{MaybeUninit, size_of}, ops::Range, sync::atomic::{AtomicUsize, Ordering}};

const WORD: usize = size_of::<usize>();
const MIN_COLLECTION_DEBT_BYTES: usize = 256 * 1024;
// Keep modest scratch space for repeated small collections. A large burst
// must not permanently size the slot ledger for an otherwise empty domain.
const MAX_IDLE_SLOT_CAPACITY: usize = 4096;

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
#[derive(Debug, PartialEq, Eq)]
pub struct TraceRegion {
    bytes: usize,
    reference_offsets: Box<[usize]>,
    conditional: Box<[ConditionalReference]>,
}

/// An aligned reference word that exists only under the given discriminants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionalReference {
    /// Byte offset of the managed object base pointer.
    pub offset: usize,
    /// Outer to inner tests. A failed test skips the remaining tests and slot.
    pub guards: Box<[DiscriminantTest]>,
}

/// Tests an integer tag at an offset aligned to its physical width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscriminantTest {
    /// Byte offset of the tag, relative to the region.
    pub offset: usize,
    /// Activity condition, as a native word or a 32-bit tag.
    pub value: Discriminant,
}

/// Supported physical widths for discriminant tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discriminant {
    /// A tag stored as a native word.
    Word(usize),
    /// A naturally aligned 32-bit tag, including one in the upper half of a word.
    U32(u32),
}

impl TraceRegion {
    /// Validates byte offsets relative to the start of the region.
    pub fn new(bytes: usize, reference_offsets: impl AsRef<[usize]>) -> Result<Self, NativeHeapError> {
        Self::with_conditions(bytes, reference_offsets, Vec::new())
    }

    /// Validates unconditional references and ordered conditional paths.
    pub fn with_conditions(
        bytes: usize,
        reference_offsets: impl AsRef<[usize]>,
        conditional: Vec<ConditionalReference>,
    ) -> Result<Self, NativeHeapError> {
        let reference_offsets = reference_offsets.as_ref();
        let valid = |offset: usize, width| offset % width == 0 && offset.checked_add(width).is_some_and(|end| end <= bytes);
        if reference_offsets.iter().any(|&offset| !valid(offset, WORD)) || conditional.iter().any(|reference| {
            !valid(reference.offset, WORD) || reference.guards.is_empty() || reference.guards.iter().any(|test| {
                let width = match test.value { Discriminant::Word(_) => WORD, Discriminant::U32(_) => size_of::<u32>() };
                !valid(test.offset, width) || test.offset / WORD == reference.offset / WORD
            })
        }) {
            return Err(NativeHeapError::InvalidReferenceOffset);
        }
        // Descriptors are owned by one allocation. Zero-length boxes need
        // no backing, and the validated conditional paths already have storage.
        let mut owned_offsets = Vec::new();
        owned_offsets.try_reserve_exact(reference_offsets.len()).map_err(|_| NativeHeapError::AllocationTooLarge)?;
        owned_offsets.extend_from_slice(reference_offsets);
        Ok(Self { bytes, reference_offsets: owned_offsets.into_boxed_slice(), conditional: conditional.into_boxed_slice() })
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
    element_trace: ElementTrace,
}

#[derive(Clone, Copy)]
enum ElementTrace {
    Prefix(usize),
    Windows { shared: bool },
    TypedStorage,
    ReadOnlyBytes { shared: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowAccess {
    TraceOnly,
    ReadOnlyBytes,
    StorageOwner,
    StorageRead,
    StorageWrite,
}

struct TraceWindow {
    storage: usize,
    elements: Range<usize>,
    access: WindowAccess,
}

impl Allocation {
    fn backing_bytes(&self) -> usize {
        self.storage.capacity() * WORD
    }

    fn visit_region(&self, shape: &TraceRegion, base: usize, mut visit: impl FnMut(usize)) {
        let read = |offset: usize| self.storage[self.start + (base + offset) / WORD].get();
        visit_references(shape, read, &mut visit);
    }

    fn visit_elements(&self, elements: Range<usize>, mut visit: impl FnMut(usize)) {
        if let Some((element, _)) = &self.elements
            && element.has_references()
        {
            for index in elements {
                self.visit_region(element, self.prefix.bytes + index * element.bytes, &mut visit);
            }
        }
    }
}

fn visit_references(shape: &TraceRegion, read: impl Fn(usize) -> usize, mut visit: impl FnMut(usize)) {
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
}

fn move_storage_bytes(src: &[Cell<usize>], dst: &[Cell<usize>], src_offset: usize, dst_offset: usize, bytes: usize, same_backing: bool) {
    let copy_chunk = |from: usize, to: usize, len: usize| {
        debug_assert!(len > 0 && len <= WORD - to % WORD);
        if from % WORD == 0 && len == WORD {
            dst[to / WORD].set(src[from / WORD].get());
            return;
        }
        let first = src[from / WORD].get().to_ne_bytes();
        let first_len = len.min(WORD - from % WORD);
        let cell = &dst[to / WORD];
        let target = to % WORD;
        let mut out = if len == WORD { [0; WORD] } else { cell.get().to_ne_bytes() };
        out[target..target + first_len].copy_from_slice(&first[from % WORD..from % WORD + first_len]);
        if first_len < len {
            let second = src[from / WORD + 1].get().to_ne_bytes();
            out[target + first_len..target + len].copy_from_slice(&second[..len - first_len]);
        }
        cell.set(usize::from_ne_bytes(out));
    };
    if same_backing && dst_offset > src_offset && dst_offset - src_offset < bytes {
        let mut end = bytes;
        while end != 0 {
            let len = ((dst_offset + end - 1) % WORD + 1).min(end);
            end -= len;
            copy_chunk(src_offset + end, dst_offset + end, len);
        }
    } else {
        let mut copied = 0;
        while copied < bytes {
            let len = (WORD - (dst_offset + copied) % WORD).min(bytes - copied);
            copy_chunk(src_offset + copied, dst_offset + copied, len);
            copied += len;
        }
    }
}

fn write_storage_bytes(storage: &[Cell<usize>], offset: usize, value: &[u8]) {
    let mut written = 0;
    while written < value.len() {
        let byte = offset + written;
        let cell = &storage[byte / WORD];
        let start = byte % WORD;
        let count = (WORD - start).min(value.len() - written);
        let mut word = if count == WORD { [0; WORD] } else { cell.get().to_ne_bytes() };
        word[start..start + count].copy_from_slice(&value[written..written + count]);
        cell.set(usize::from_ne_bytes(word));
        written += count;
    }
}

/// Scan each element at most once across all discovered windows on a storage
/// slot. Keep only the disjoint scanned intervals, independent of capacity.
fn visit_new_elements(
    scanned: &mut BTreeMap<(usize, usize), usize>, storage: usize, elements: Range<usize>, mut visit: impl FnMut(Range<usize>),
) {
    if elements.is_empty() { return; }
    let mut start = elements.start;
    let mut cursor = start;
    let end = elements.end;
    if let Some((&key, &previous_end)) = scanned.range((storage, 0)..=(storage, start)).next_back()
        && previous_end >= start
    {
        if previous_end >= end { return; }
        scanned.remove(&key);
        start = key.1;
        cursor = previous_end;
    }
    while let Some((&key, &next_end)) = scanned.range((storage, cursor)..=(storage, end)).next() {
        if cursor < key.1 { visit(cursor..key.1); }
        scanned.remove(&key);
        cursor = next_end;
        if cursor >= end { break; }
    }
    if cursor < end { visit(cursor..end); }
    scanned.insert((storage, start), cursor.max(end));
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

/// Native collector measurements. These count tracked buffers and slots;
/// process commit, allocator retention and tree node storage are separate.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeCollectionStats {
    /// Successful explicit and debt-triggered collections, including empty cycles.
    pub collections: u64,
    /// Successful debt-triggered collections, included in collections.
    pub debt_collections: u64,
    /// Backing bytes tracked immediately before the last successful collection.
    pub last_before_backing_bytes: usize,
    /// Reachable backing bytes after the last successful collection.
    pub last_after_backing_bytes: usize,
    /// Tracked objects immediately before the last successful collection.
    pub last_before_objects: usize,
    /// Reachable objects after the last successful collection.
    pub last_after_objects: usize,
    /// Highest tracked backing bytes, including garbage awaiting collection.
    pub peak_backing_bytes: usize,
    /// Highest simultaneous tracked objects, including garbage awaiting collection.
    pub peak_objects: usize,
    /// Highest reachable backing bytes observed after a successful collection.
    pub peak_surviving_backing_bytes: usize,
    /// Highest reachable object count observed after a successful collection.
    pub peak_surviving_objects: usize,
    /// Peak simultaneously active shadow frames.
    pub peak_root_frames: usize,
    /// Peak reserved root slots across active shadow frames, including null slots.
    pub peak_root_slots: usize,
    /// Peak live host root handles.
    pub peak_host_roots: usize,
    /// Peak number of collector object slots, including reusable slots.
    pub peak_object_slots: usize,
}

/// Native storage owned by one mutator. Separate domains cannot share object pointers.
#[derive(Default)]
pub struct NativeHeap {
    objects: Vec<Option<Allocation>>,
    by_address: BTreeMap<usize, usize>,
    windows: BTreeMap<usize, TraceWindow>,
    free: Vec<usize>,
    marked: Vec<bool>,
    pending: Vec<usize>,
    root_domain: usize,
    root_serial: usize,
    root_frames: Vec<PublishedFrame>,
    root_slots: Vec<usize>,
    host_roots: BTreeMap<NativeHostRoot, usize>,
    stats: NativeHeapStats,
    collections: NativeCollectionStats,
    allocation_debt: usize,
    survivor_weight: usize,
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
        self.collections.peak_root_frames = self.collections.peak_root_frames.max(self.root_frames.len());
        self.collections.peak_root_slots = self.collections.peak_root_slots.max(self.root_slots.len());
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
        self.collections.peak_host_roots = self.collections.peak_host_roots.max(self.host_roots.len());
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
        if initialized > elements.as_ref().map_or(0, |(_, count)| *count) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        self.allocate_object(alignment, prefix, elements, ElementTrace::Prefix(initialized))
    }

    /// Allocates trailing storage whose initialized elements are traced only
    /// through reachable holders. Rooting the backing object alone keeps its
    /// bytes and fixed prefix alive, but does not expose trailing elements.
    pub fn allocate_windowed(
        &mut self,
        alignment: usize,
        prefix: TraceRegion,
        element: TraceRegion,
        count: usize,
    ) -> Result<*mut u8, NativeHeapError> {
        self.allocate_object(alignment, prefix, Some((element, count)), ElementTrace::Windows { shared: false })
    }

    /// Attaches an empty, writable typed storage range to an unpublished holder.
    /// The backing has a separate lifetime. Allocation itself never exposes
    /// its address; only a proven reference-free fixed view can borrow it.
    pub fn allocate_storage(
        &mut self, holder: usize, alignment: usize, element: TraceRegion, capacity: usize,
    ) -> Result<(), NativeHeapError> {
        let holder = *self.by_address.get(&holder).ok_or(NativeHeapError::UnknownReference(holder))?;
        if self.windows.contains_key(&holder) || element.bytes == 0 {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        if !alignment.is_power_of_two() || element.bytes % alignment != 0 || (element.has_references() && alignment < WORD) {
            return Err(NativeHeapError::InvalidAlignment);
        }
        let backing = self.allocate_object(alignment, TraceRegion::new(0, [])?, Some((element, capacity)), ElementTrace::TypedStorage)?;
        let storage = self.by_address[&backing.addr()];
        self.windows.insert(holder, TraceWindow { storage, elements: 0..0, access: WindowAccess::StorageOwner });
        Ok(())
    }

    /// Attaches a fixed writable region of initialized zero bytes to a fresh
    /// holder. The caller must prove zero is a valid value of the exact closed
    /// element type. This operation cannot collect or publish the holder.
    pub fn allocate_zeroed_plain_storage(
        &mut self, holder: usize, element_bytes: usize, alignment: usize, count: usize,
    ) -> Result<(), NativeHeapError> {
        self.allocate_storage(holder, alignment, TraceRegion::new(element_bytes, [])?, count)?;
        let slot = self.by_address[&holder];
        let window = self.windows.get_mut(&slot).expect("new fixed storage edge");
        window.elements.end = count;
        window.access = WindowAccess::StorageWrite;
        Ok(())
    }

    fn allocate_object(
        &mut self,
        alignment: usize,
        prefix: TraceRegion,
        elements: Option<(TraceRegion, usize)>,
        element_trace: ElementTrace,
    ) -> Result<*mut u8, NativeHeapError> {
        if !alignment.is_power_of_two() {
            return Err(NativeHeapError::InvalidAlignment);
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
        let object = Allocation { storage, start, requested_bytes: bytes, prefix, elements, element_trace };
        let backing_bytes = object.backing_bytes();
        let slot = if let Some(slot) = self.free.pop() {
            self.objects[slot] = Some(object);
            slot
        } else {
            self.objects.try_reserve(1).map_err(|_| NativeHeapError::AllocationTooLarge)?;
            self.objects.push(Some(object));
            self.objects.len() - 1
        };
        self.by_address.insert(pointer.addr(), slot);
        self.stats.allocations = self.stats.allocations.saturating_add(1);
        self.stats.requested_bytes = self.stats.requested_bytes.saturating_add(bytes as u64);
        self.stats.acquired_bytes = self.stats.acquired_bytes.saturating_add(backing_bytes as u64);
        self.stats.live_requested_bytes += bytes;
        self.stats.live_backing_bytes += backing_bytes;
        self.collections.peak_backing_bytes = self.collections.peak_backing_bytes.max(self.stats.live_backing_bytes);
        self.collections.peak_objects = self.collections.peak_objects.max(self.by_address.len());
        self.collections.peak_object_slots = self.collections.peak_object_slots.max(self.objects.len());
        self.allocation_debt = self.allocation_debt.saturating_add(Self::collection_weight(backing_bytes, 1));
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
        if !matches!(object.element_trace, ElementTrace::Prefix(_))
            || !object.elements.as_ref().is_some_and(|(_, count)| initialized <= *count)
        {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        object.element_trace = ElementTrace::Prefix(initialized);
        Ok(())
    }

    /// Replaces the holder's single visible range of windowed storage. An empty
    /// range still keeps the backing object live. The caller must finish writing
    /// all active reference words before exposing them at a safepoint. Bytes
    /// outside a live window can contain stale references and must not be
    /// republished without establishing their liveness again.
    /// Rejected bounds, foreign objects and prefix-traced allocations leave the
    /// old edge intact. Multiple holders may refer to the same storage.
    pub fn set_trace_window(&mut self, holder: usize, base: usize, elements: Range<usize>) -> Result<(), NativeHeapError> {
        let holder = *self.by_address.get(&holder).ok_or(NativeHeapError::UnknownReference(holder))?;
        let storage = *self.by_address.get(&base).ok_or(NativeHeapError::UnknownReference(base))?;
        let object = self.objects[storage].as_ref().expect("mapped native slot must be live");
        if !matches!(object.element_trace, ElementTrace::Windows { .. }) || elements.start > elements.end
            || !object.elements.as_ref().is_some_and(|(_, count)| elements.end <= *count)
        {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        self.replace_window(holder, TraceWindow { storage, elements, access: WindowAccess::TraceOnly })?;
        Ok(())
    }

    fn replace_window(&mut self, holder: usize, window: TraceWindow) -> Result<(), NativeHeapError> {
        if self.windows.get(&holder).is_some_and(|edge| edge.access != WindowAccess::TraceOnly) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        // Do not attempt to recover exclusive access when an alias drops.
        // A successful publication permanently rules out transferring this
        // allocation, including aliases made before sealing.
        if holder != window.storage {
            let backing = self.objects[window.storage].as_mut().expect("live window backing");
            match &mut backing.element_trace {
                ElementTrace::Windows { shared } | ElementTrace::ReadOnlyBytes { shared } => *shared = true,
                _ => {}
            }
        }
        self.windows.insert(holder, window);
        Ok(())
    }

    /// Removes a holder's edge once it no longer exposes the backing object.
    /// A caller with other live holders must leave their edges unchanged.
    pub fn clear_trace_window(&mut self, holder: usize) -> Result<(), NativeHeapError> {
        let slot = *self.by_address.get(&holder).ok_or(NativeHeapError::UnknownReference(holder))?;
        if self.windows.get(&slot).is_some_and(|edge| edge.access != WindowAccess::TraceOnly) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        self.windows.remove(&slot);
        Ok(())
    }

    /// Retains a subrange of the source's published range, relative to its start.
    /// No access beyond that range is inferred from the backing capacity.
    /// This changes tracing only; the caller still owns the access permissions.
    pub fn retain_trace_window(&mut self, holder: usize, source: usize, start: usize, end: usize) -> Result<(), NativeHeapError> {
        self.retain_window(holder, source, start..end, false)
    }

    /// Installs a subrange in a fresh holder. Neither a trace-only edge nor
    /// a read-only view can issue a writable view.
    pub fn storage_view(&mut self, holder: usize, source: usize, range: Range<usize>, writable: bool) -> Result<(), NativeHeapError> {
        let holder = *self.by_address.get(&holder).ok_or(NativeHeapError::UnknownReference(holder))?;
        if self.windows.contains_key(&holder) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        let source = self.storage_window(source)?;
        if range.start > range.end || range.end > source.elements.len() || (writable && source.access == WindowAccess::StorageRead) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        let window = TraceWindow {
            storage: source.storage,
            elements: (source.elements.start + range.start)..(source.elements.start + range.end),
            access: if writable { WindowAccess::StorageWrite } else { WindowAccess::StorageRead },
        };
        self.windows.insert(holder, window);
        Ok(())
    }

    /// Returns the bound for future appends. A view cannot use this operation
    /// to discover or authorize capacity outside its own visible range.
    pub fn storage_capacity(&self, holder: usize) -> Result<usize, NativeHeapError> {
        let owner = self.storage_window(holder)?;
        if owner.access != WindowAccess::StorageOwner { return Err(NativeHeapError::InvalidElementExtent); }
        let backing = self.objects[owner.storage].as_ref().expect("live storage edge");
        let (_, capacity) = backing.elements.as_ref().expect("typed storage layout");
        Ok(*capacity)
    }

    /// Reports the visible extent of this holder, including a retained view.
    /// Reserved but unpublished elements never contribute to this length.
    pub fn storage_length(&self, holder: usize) -> Result<usize, NativeHeapError> {
        self.storage_window(holder).map(|window| window.elements.len())
    }

    /// Shrinks the owner's visible range without changing its other holders.
    pub fn truncate_storage(&mut self, holder: usize, len: usize) -> Result<(), NativeHeapError> {
        let holder = *self.by_address.get(&holder).ok_or(NativeHeapError::UnknownReference(holder))?;
        let window = self.windows.get_mut(&holder).ok_or(NativeHeapError::InvalidElementExtent)?;
        if window.access != WindowAccess::StorageOwner || len > window.elements.end {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        window.elements.end = len;
        Ok(())
    }

    fn storage_window(&self, holder: usize) -> Result<&TraceWindow, NativeHeapError> {
        let slot = *self.by_address.get(&holder).ok_or(NativeHeapError::UnknownReference(holder))?;
        self.windows.get(&slot).filter(|edge| {
            matches!(edge.access, WindowAccess::StorageOwner | WindowAccess::StorageRead | WindowAccess::StorageWrite)
        }).ok_or(NativeHeapError::InvalidElementExtent)
    }

    /// Resolves a fixed view of a reference-free element region. An owner
    /// can shrink its range; direct access is granted only through a view.
    /// The caller must keep that view rooted and use the exact closed type.
    pub fn borrow_plain_storage_view(
        &self, holder: usize, element_bytes: usize, writable: bool,
    ) -> Result<(*mut u8, usize), NativeHeapError> {
        let view = self.storage_window(holder)?;
        if view.access == WindowAccess::StorageOwner || (writable && view.access != WindowAccess::StorageWrite) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        let backing = self.objects[view.storage].as_ref().expect("live storage edge");
        let (element, _) = backing.elements.as_ref().expect("typed storage layout");
        if element.bytes != element_bytes || element.has_references() {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        let base = backing.storage.as_ptr().wrapping_add(backing.start).cast::<u8>();
        Ok((base.wrapping_add(view.elements.start * element.bytes).cast_mut(), view.elements.len()))
    }

    /// Appends an initialized source range as one operation. Validates both
    /// holders, the physical descriptors and all bounds before modifying any
    /// bytes. An overlapping retained source uses memmove semantics.
    pub fn append_storage_range(
        &mut self, holder: usize, offset: usize, source: usize, start: usize, count: usize,
    ) -> Result<(), NativeHeapError> {
        let destination = self.storage_window(holder)?;
        let source = self.storage_window(source)?;
        let destination_backing = self.objects[destination.storage].as_ref().expect("live storage edge");
        let source_backing = self.objects[source.storage].as_ref().expect("live storage edge");
        let (element, capacity) = destination_backing.elements.as_ref().expect("typed storage layout");
        let (source_element, _) = source_backing.elements.as_ref().expect("typed storage layout");
        let end = offset.checked_add(count).ok_or(NativeHeapError::InvalidElementExtent)?;
        let source_end = start.checked_add(count).ok_or(NativeHeapError::InvalidElementExtent)?;
        if destination.access != WindowAccess::StorageOwner || offset != destination.elements.len()
            || end > *capacity || source_end > source.elements.len() || element != source_element
        {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        if count == 0 { return Ok(()); }

        let src_offset = (source.elements.start + start) * element.bytes;
        let dst_offset = (destination.elements.start + offset) * element.bytes;
        let bytes = count * element.bytes;
        let src = &source_backing.storage[source_backing.start..];
        let dst = &destination_backing.storage[destination_backing.start..];
        move_storage_bytes(src, dst, src_offset, dst_offset, bytes, destination.storage == source.storage);
        let slot = self.by_address[&holder];
        self.windows.get_mut(&slot).expect("active storage owner").elements.end = end;
        Ok(())
    }

    /// Copies one visible element, never an address into the backing store.
    pub fn read_storage(&self, holder: usize, index: usize, out: &mut [MaybeUninit<u8>]) -> Result<(), NativeHeapError> {
        self.copy_storage_element(holder, index, out, false)
    }

    /// Copies from a fixed view whose elements need tracing. An owner with a
    /// changing range is not a fixed view, even if it has the same guest type.
    pub fn read_reference_storage_view(&self, holder: usize, index: usize, out: &mut [MaybeUninit<u8>]) -> Result<(), NativeHeapError> {
        self.copy_storage_element(holder, index, out, true)
    }

    fn copy_storage_element(&self, holder: usize, index: usize, out: &mut [MaybeUninit<u8>], fixed: bool) -> Result<(), NativeHeapError> {
        let window = self.storage_window(holder)?;
        let backing = self.objects[window.storage].as_ref().expect("live storage edge");
        let (element, _) = backing.elements.as_ref().expect("typed storage layout");
        if (fixed && (window.access == WindowAccess::StorageOwner || !element.has_references()))
            || index >= window.elements.len() || out.len() != element.bytes
        {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        let offset = (window.elements.start + index) * element.bytes;
        for (index, dest) in out.iter_mut().enumerate() {
            let byte = offset + index;
            dest.write(backing.storage[backing.start + byte / WORD].get().to_ne_bytes()[byte % WORD]);
        }
        Ok(())
    }

    /// Replaces an already visible element or appends to the owner. Active
    /// references are validated before any bytes or the visible range change.
    pub fn write_storage(&mut self, holder: usize, index: usize, value: &[u8], append: bool) -> Result<(), NativeHeapError> {
        self.update_storage_element(holder, index, value, append, false)
    }

    /// Replaces a slot of a writable fixed view with traced elements.
    pub fn replace_reference_storage_view(&mut self, holder: usize, index: usize, value: &[u8]) -> Result<(), NativeHeapError> {
        self.update_storage_element(holder, index, value, false, true)
    }

    fn update_storage_element(&mut self, holder: usize, index: usize, value: &[u8], append: bool, fixed: bool) -> Result<(), NativeHeapError> {
        let window = self.storage_window(holder)?;
        let backing = self.objects[window.storage].as_ref().expect("live storage edge");
        let (element, capacity) = backing.elements.as_ref().expect("typed storage layout");
        let len = window.elements.len();
        if (fixed && (window.access != WindowAccess::StorageWrite || !element.has_references()))
            || value.len() != element.bytes || if append {
            window.access != WindowAccess::StorageOwner || index != len || index >= *capacity
        } else {
            window.access == WindowAccess::StorageRead || index >= len
        } {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        self.validate_storage_references(element, value)?;
        let offset = (window.elements.start + index) * element.bytes;
        write_storage_bytes(&backing.storage[backing.start..], offset, value);
        if append {
            let slot = self.by_address[&holder];
            self.windows.get_mut(&slot).expect("active storage owner").elements.end += 1;
        }
        Ok(())
    }

    /// Inserts into the current owner range without changing any retained
    /// window bounds. All checks precede the first write; no step collects.
    pub fn insert_storage(&mut self, holder: usize, index: usize, expected_len: usize, value: &[u8]) -> Result<(), NativeHeapError> {
        let window = self.storage_window(holder)?;
        let backing = self.objects[window.storage].as_ref().expect("live storage edge");
        let (element, capacity) = backing.elements.as_ref().expect("typed storage layout");
        if window.access != WindowAccess::StorageOwner || window.elements.len() != expected_len
            || index > expected_len || expected_len >= *capacity || value.len() != element.bytes
        {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        self.validate_storage_references(element, value)?;
        let base = (window.elements.start + index) * element.bytes;
        let bytes = (expected_len - index) * element.bytes;
        let storage = &backing.storage[backing.start..];
        move_storage_bytes(storage, storage, base, base + element.bytes, bytes, true);
        write_storage_bytes(storage, base, value);
        let slot = self.by_address[&holder];
        self.windows.get_mut(&slot).expect("active storage owner").elements.end += 1;
        Ok(())
    }

    fn validate_storage_references(&self, element: &TraceRegion, value: &[u8]) -> Result<(), NativeHeapError> {
        let mut invalid = None;
        visit_references(element, |offset| usize::from_ne_bytes(value[offset..offset + WORD].try_into().unwrap()), |address| {
            if address != 0 && !self.by_address.contains_key(&address) {
                invalid.get_or_insert(address);
            }
        });
        if let Some(address) = invalid { return Err(NativeHeapError::UnknownReference(address)); }
        Ok(())
    }

    /// Freezes fresh byte storage, granting its own holder a read-only view of
    /// exactly the initialized range. The publisher must relinquish all writes
    /// to the backing bytes. Further holders can only retain a subrange.
    pub fn seal_byte_window(&mut self, backing: usize, elements: Range<usize>) -> Result<(), NativeHeapError> {
        let storage = *self.by_address.get(&backing).ok_or(NativeHeapError::UnknownReference(backing))?;
        let object = self.objects[storage].as_mut().expect("mapped native slot must be live");
        let ElementTrace::Windows { shared } = object.element_trace else {
            return Err(NativeHeapError::InvalidElementExtent);
        };
        if self.windows.contains_key(&storage) || elements.start > elements.end
            || !object.elements.as_ref().is_some_and(|(element, count)| {
                element.bytes == 1 && !element.has_references() && elements.end <= *count
            })
        {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        self.windows.insert(storage, TraceWindow { storage, elements, access: WindowAccess::ReadOnlyBytes });
        object.element_trace = ElementTrace::ReadOnlyBytes { shared };
        Ok(())
    }

    /// Transfers a read-only byte grant for a subrange to an unsealed holder.
    /// A trace edge, including one to frozen bytes, cannot issue such a grant.
    pub fn retain_byte_window(&mut self, holder: usize, source: usize, start: usize, end: usize) -> Result<(), NativeHeapError> {
        self.retain_window(holder, source, start..end, true)
    }

    fn retain_window(&mut self, holder: usize, source: usize, range: Range<usize>, read_only_bytes: bool) -> Result<(), NativeHeapError> {
        let holder = *self.by_address.get(&holder).ok_or(NativeHeapError::UnknownReference(holder))?;
        let source = *self.by_address.get(&source).ok_or(NativeHeapError::UnknownReference(source))?;
        let window = self.windows.get(&source).ok_or(NativeHeapError::InvalidElementExtent)?;
        if matches!(window.access, WindowAccess::StorageOwner | WindowAccess::StorageRead | WindowAccess::StorageWrite) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        if range.start > range.end || range.end > window.elements.len() || (read_only_bytes && window.access != WindowAccess::ReadOnlyBytes) {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        let retained = TraceWindow {
            storage: window.storage,
            elements: (window.elements.start + range.start)..(window.elements.start + range.end),
            access: if read_only_bytes { WindowAccess::ReadOnlyBytes } else { WindowAccess::TraceOnly },
        };
        self.replace_window(holder, retained)
    }

    fn byte_window(&self, holder: usize) -> Result<(&Allocation, &Range<usize>), NativeHeapError> {
        let slot = *self.by_address.get(&holder).ok_or(NativeHeapError::UnknownReference(holder))?;
        let window = self.windows.get(&slot).filter(|edge| edge.access == WindowAccess::ReadOnlyBytes).ok_or(NativeHeapError::InvalidElementExtent)?;
        let backing = self.objects[window.storage].as_ref().expect("live window must refer to live storage");
        debug_assert!(matches!(backing.element_trace, ElementTrace::ReadOnlyBytes { .. }));
        Ok((backing, &window.elements))
    }

    /// Reports the byte extent published by this receiver, independent of backing capacity.
    pub fn byte_window_len(&self, holder: usize) -> Result<usize, NativeHeapError> {
        self.byte_window(holder).map(|(_, range)| range.len())
    }

    /// Looks up the sealed range once. A native consumer must retain a root
    /// for the holder for the whole borrow and never write through this pointer.
    pub fn borrow_byte_window(&self, holder: usize) -> Result<(*const u8, usize), NativeHeapError> {
        let (backing, range) = self.byte_window(holder)?;
        let base = backing.storage.as_ptr().wrapping_add(backing.start).cast::<u8>();
        Ok((base.wrapping_add(backing.prefix.bytes + range.start), range.len()))
    }

    /// Consumes the sealed grant of a fresh, exclusive host input and makes
    /// only the selected bytes available through an unpublished fixed holder.
    /// No data is allocated or copied. A retained window, including a
    /// trace-only alias, never gains write access this way. The caller must
    /// have ended every temporary borrow of the source before transferring.
    pub fn transfer_byte_window_to_storage(&mut self, holder: usize, source: usize, range: Range<usize>) -> Result<(), NativeHeapError> {
        let holder = *self.by_address.get(&holder).ok_or(NativeHeapError::UnknownReference(holder))?;
        let source = *self.by_address.get(&source).ok_or(NativeHeapError::UnknownReference(source))?;
        let window = self.windows.get(&source).ok_or(NativeHeapError::InvalidElementExtent)?;
        let backing = self.objects[source].as_mut().expect("live source");
        if window.access != WindowAccess::ReadOnlyBytes || window.storage != source
            || !matches!(backing.element_trace, ElementTrace::ReadOnlyBytes { shared: false })
            || backing.prefix.bytes != 0 || self.windows.contains_key(&holder)
            || range.start > range.end || range.end > window.elements.len()
        {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        let elements = (window.elements.start + range.start)..(window.elements.start + range.end);
        backing.element_trace = ElementTrace::TypedStorage;
        self.windows.remove(&source);
        self.windows.insert(holder, TraceWindow { storage: source, elements, access: WindowAccess::StorageWrite });
        Ok(())
    }

    /// Copies a verified subrange into independent, writable storage of fixed extent.
    /// The destination can issue a direct borrow without allocating a second view.
    /// The destination cannot already have a range. Failure leaves it unchanged.
    /// This does not collect.
    pub fn copy_byte_window_to_storage(&mut self, holder: usize, source: usize, range: Range<usize>) -> Result<(), NativeHeapError> {
        let (_, visible) = self.byte_window(source)?;
        if range.start > range.end || range.end > visible.len() {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        self.allocate_storage(holder, 1, TraceRegion::new(1, [])?, range.len())?;
        let (source, visible) = self.byte_window(source).expect("allocation cannot invalidate the source");
        let slot = self.by_address[&holder];
        let storage = self.windows[&slot].storage;
        let backing = self.objects[storage].as_ref().expect("new storage backing");
        let start = source.prefix.bytes + visible.start + range.start;
        let skew = start % WORD;
        for (index, offset) in (0..range.len()).step_by(WORD).enumerate() {
            let word = source.start + start / WORD + index;
            let count = (range.len() - offset).min(WORD);
            let mut bytes = usize::from_le(source.storage[word].get()) >> (skew * 8);
            if count > WORD - skew {
                bytes |= usize::from_le(source.storage[word + 1].get()) << ((WORD - skew) * 8);
            }
            if count < WORD { bytes &= usize::MAX >> ((WORD - count) * 8); }
            backing.storage[backing.start + index].set(bytes.to_le());
        }
        let destination = self.windows.get_mut(&slot).expect("new storage owner");
        destination.elements.end = range.len();
        // Finish the transition before making the holder available to the caller.
        // Fixed views cannot append, truncate or replace this backing.
        destination.access = WindowAccess::StorageWrite;
        Ok(())
    }

    /// Reads one byte relative to a receiver's published window without exporting an address.
    pub fn read_window_byte(&self, holder: usize, index: usize) -> Result<u8, NativeHeapError> {
        let (backing, range) = self.byte_window(holder)?;
        if index >= range.len() {
            return Err(NativeHeapError::InvalidElementExtent);
        }
        let offset = backing.prefix.bytes + range.start + index;
        Ok(backing.storage[backing.start + offset / WORD].get().to_ne_bytes()[offset % WORD])
    }

    /// Reads the current counters without collecting or walking the object graph.
    pub fn stats(&self) -> NativeHeapStats {
        NativeHeapStats { live_objects: self.live_count(), ..self.stats }
    }

    /// Reads collection history and high water without walking the heap.
    pub fn collection_stats(&self) -> NativeCollectionStats {
        self.collections
    }

    // Include the per-object slot in the pacing estimate so tiny objects
    // accumulate debt even when their payloads are almost empty. Charge the
    // same weight to survivors to amortize tracing large live graphs. This
    // does not measure metadata allocations or change the backing quota.
    fn collection_weight(backing_bytes: usize, objects: usize) -> usize {
        backing_bytes.saturating_add(objects.saturating_mul(size_of::<Option<Allocation>>()))
    }

    /// At a safepoint, collects after new objects reach the estimated weight
    /// of the last live set, subject to a minimum interval. The estimate
    /// includes object backing bytes and one collector slot per object.
    /// All live objects must be reachable from the published roots.
    /// Allocation itself never triggers collection.
    pub fn collect_if_due(&mut self) -> Result<Option<usize>, NativeHeapError> {
        if self.allocation_debt < self.survivor_weight.max(MIN_COLLECTION_DEBT_BYTES) {
            return Ok(None);
        }
        let swept = self.collect()?;
        self.collections.debt_collections = self.collections.debt_collections.saturating_add(1);
        Ok(Some(swept))
    }

    /// Collects from every shadow frame and persistent host root in this heap.
    ///
    /// An unknown root or a reachable invalid edge aborts before sweeping. A pointer
    /// into an object body cannot serve as a root: callers must publish the base.
    pub fn collect(&mut self) -> Result<usize, NativeHeapError> {
        let slots = self.objects.len();
        self.marked.try_reserve(slots.saturating_sub(self.marked.len())).map_err(|_| NativeHeapError::AllocationTooLarge)?;
        self.pending.clear();
        self.pending.try_reserve(self.live_count()).map_err(|_| NativeHeapError::AllocationTooLarge)?;
        self.marked.resize(self.objects.len(), false);
        self.marked.fill(false);

        for address in self.root_slots.iter().chain(self.host_roots.values()).copied().filter(|address| *address != 0) {
            let slot = self.by_address.get(&address).copied().ok_or(NativeHeapError::UnknownReference(address))?;
            mark::enqueue(slot, &mut self.marked, &mut self.pending);
        }

        let mut invalid = None;
        let mut scanned = BTreeMap::new();
        while mark::scan_next(&mut self.marked, &mut self.pending, |slot, visit| {
            let object = self.objects[slot].as_ref().expect("mapped native slot must be live");
            let mut edge = |address| {
                if address != 0 {
                    match self.by_address.get(&address) {
                        Some(&child) => visit(child),
                        None => { invalid.get_or_insert(address); }
                    }
                }
            };
            object.visit_region(&object.prefix, 0, &mut edge);
            if let ElementTrace::Prefix(initialized) = object.element_trace {
                object.visit_elements(0..initialized, &mut edge);
            }
            if let Some(window) = self.windows.get(&slot) {
                let storage = self.objects[window.storage].as_ref().expect("live window must refer to live storage");
                if storage.elements.as_ref().is_some_and(|(element, _)| element.has_references()) {
                    visit_new_elements(&mut scanned, window.storage, window.elements.clone(), |range| {
                        storage.visit_elements(range, &mut edge);
                    });
                }
                visit(window.storage);
            }
        }) {
            if let Some(address) = invalid {
                return Err(NativeHeapError::UnknownReference(address));
            }
        }

        let before = self.live_count();
        let backing_before = self.stats.live_backing_bytes;
        let dead = self.by_address.values().filter(|&&slot| !self.marked[slot]).count();
        self.free.try_reserve(dead).map_err(|_| NativeHeapError::AllocationTooLarge)?;
        self.by_address.retain(|_, slot| {
            if self.marked[*slot] {
                true
            } else {
                let object = self.objects[*slot].take().expect("mapped native slot must be live");
                self.windows.remove(slot);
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
        self.collections.collections = self.collections.collections.saturating_add(1);
        self.collections.last_before_backing_bytes = backing_before;
        self.collections.last_after_backing_bytes = self.stats.live_backing_bytes;
        self.collections.last_before_objects = before;
        self.collections.last_after_objects = before - swept;
        self.collections.peak_surviving_backing_bytes = self.collections.peak_surviving_backing_bytes.max(self.stats.live_backing_bytes);
        self.collections.peak_surviving_objects = self.collections.peak_surviving_objects.max(before - swept);
        self.allocation_debt = 0;
        self.survivor_weight = Self::collection_weight(self.stats.live_backing_bytes, before - swept);
        if self.by_address.is_empty() && self.objects.capacity() > MAX_IDLE_SLOT_CAPACITY {
            // No window or root can refer to a swept object. The active frame
            // stack and its (now null) root slots remain valid across the trim.
            self.objects = Vec::new();
            self.free = Vec::new();
            self.marked = Vec::new();
            self.pending = Vec::new();
        }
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
    fn small_temporaries_collect_before_filling_a_large_slot_table() {
        let mut heap = NativeHeap::default();
        let owner = heap.allocate(WORD, region(1, &[0]), None).unwrap();
        let child = heap.allocate(WORD, region(1, &[]), None).unwrap();
        heap.word(owner, 0).set(child.addr());
        heap.word(child, 0).set(42);
        let root = heap.hold_host_root(owner.addr()).unwrap();

        for _ in 0..8192 {
            heap.allocate(WORD, region(1, &[]), None).unwrap();
            if heap.collect_if_due().unwrap().is_some() {
                assert_eq!(heap.live_count(), 2);
                assert_eq!(heap.word(child, 0).get(), 42);
                assert!(heap.release_host_root(root));
                assert_eq!(heap.collect(), Ok(2));
                return;
            }
        }
        panic!("one-word garbage filled 8192 object slots before automatic collection");
    }

    #[test]
    fn late_discovered_and_overlapping_windows_scan_each_visible_element_once() {
        use alloc::collections::BTreeMap;
        let mut scanned = BTreeMap::new();
        let mut visits = [0; 16];
        for range in [2..5, 10..12, 3..4, 6..8, 4..11, 1..3, 12..13, 15..16, 14..14] {
            super::visit_new_elements(&mut scanned, 3, range, |fresh| {
                visits[fresh].iter_mut().for_each(|count| *count += 1);
            });
        }
        assert_eq!(visits, [0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 1]);
        super::visit_new_elements(&mut scanned, 4, 2..3, |fresh| assert_eq!(fresh, 2..3));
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
    fn empty_domain_releases_large_slot_tables_without_invalidating_frames() {
        let mut heap = NativeHeap::default();
        let frame = heap.enter_root_frame(1).unwrap();
        let count = super::MAX_IDLE_SLOT_CAPACITY + 1;
        for _ in 0..2 {
            let retained = heap.allocate(WORD, region(1, &[]), None).unwrap();
            heap.publish_root(frame, 0, retained.addr()).unwrap();
            for _ in 1..count {
                heap.allocate(WORD, region(1, &[]), None).unwrap();
            }
            assert_eq!(heap.collect(), Ok(count - 1));
            assert_eq!(heap.word(retained, 0).get(), 0);
            assert!(heap.objects.capacity() >= count);
            heap.publish_root(frame, 0, 0).unwrap();
            assert_eq!(heap.collect(), Ok(1));
            assert_eq!(heap.current_root_frame(), Some(frame));
            assert_eq!([heap.objects.capacity(), heap.free.capacity(), heap.marked.capacity(), heap.pending.capacity()], [0; 4]);
            assert_eq!(heap.collection_stats().peak_object_slots, count);
        }
        assert_eq!(heap.stats().allocations, (2 * count) as u64);
        assert_eq!(heap.stats().live_backing_bytes, 0);
        heap.leave_root_frame(frame).unwrap();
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
