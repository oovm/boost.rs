//! Machine operations for the versioned native runtime boundary.

use super::X64TextInstruction::{self, *};

/// Where the product's native runtime ABI is linked. All calls in an image
/// use the same binding; a local definition never becomes a host import.
#[derive(Debug, Clone, Copy)]
pub enum NativeRuntimeLink<'a> {
    /// The product supplies the ABI symbols as local function definitions.
    InImage,
    /// Resolve the ABI symbols in a separately linked module.
    Import(&'a str),
}

impl NativeRuntimeLink<'_> {
    /// Emit a call to one entry of the selected runtime ABI.
    pub fn call(self, symbol: &str) -> X64TextInstruction {
        match self {
            Self::InImage => Call(symbol.into()),
            Self::Import(module) => CallImport { module: module.into(), field: symbol.into() },
        }
    }
}

/// Publish a snapshot of already-verified object base pointers from physical
/// frame slots. The emitter does not infer GC roots from word width or types.
///
/// The caller provides a scratch range of at least roots.len() + 2 slots
/// beginning at scratch, and must include it in the function's frame.
/// The ABI status is returned in the integer return register.
pub fn replace_root_snapshot(runtime: NativeRuntimeLink<'_>, heap: u16, roots: &[u16], scratch: u16) -> Result<Vec<X64TextInstruction>, String> {
    emit_root_snapshot(runtime, "nyar_gc_v0_replace_roots", heap, roots, scratch)
}

/// Publish the active frame and allow the runtime to collect if due. The root
/// slots, scratch range and returned status follow [replace_root_snapshot].
pub fn publish_safepoint(runtime: NativeRuntimeLink<'_>, heap: u16, roots: &[u16], scratch: u16) -> Result<Vec<X64TextInstruction>, String> {
    emit_root_snapshot(runtime, "nyar_gc_v0_safepoint", heap, roots, scratch)
}

fn emit_root_snapshot(runtime: NativeRuntimeLink<'_>, symbol: &str, heap: u16, roots: &[u16], scratch: u16) -> Result<Vec<X64TextInstruction>, String> {
    let count = u16::try_from(roots.len()).map_err(|_| "native root snapshot exceeds frame slot capacity")?;
    let last = scratch
        .checked_add(count)
        .and_then(|slot| slot.checked_add(1))
        .filter(|slot| *slot < u16::MAX)
        .ok_or("native root snapshot exceeds frame slot capacity")?;
    if (scratch..=last).contains(&heap) || roots.iter().any(|slot| (scratch..=last).contains(slot)) {
        return Err("native root snapshot scratch overlaps an input slot".into());
    }
    let pointer = last - 1;
    let mut operations = Vec::with_capacity(2 * roots.len() + 8);
    if count == 0 {
        operations.push(LoadI64(0));
    }
    else {
        // Slot addresses descend within the frame. The ABI reads ascending
        // addresses starting at the highest numbered slot used by the roots.
        for (&root, target) in roots.iter().zip((scratch..pointer).rev()) {
            operations.extend([LoadSlot(root), StoreSlot(target)]);
        }
        operations.push(LoadSlotAddress(pointer - 1));
    }
    operations.extend([
        StoreSlot(pointer),
        LoadI64(i64::from(count)),
        StoreSlot(last),
        LoadSlotToArg { slot: heap, index: 0 },
        LoadSlotToArg { slot: pointer, index: 1 },
        LoadSlotToArg { slot: last, index: 2 },
        runtime.call(symbol),
    ]);
    Ok(operations)
}

/// Win64 allocation of a fixed, zeroed object. Offsets are computed by the
/// target adapter from physical layout facts. This call cannot collect; emit
/// a safepoint before it when collection is permitted.
///
/// Scratch requires offsets.len() + 7 disjoint frame slots. On success the
/// object base is in rax. Failure branches without using the out parameter.
pub fn allocate_traced_object_win64(
    runtime: NativeRuntimeLink<'_>, heap: u16, bytes: u32, alignment: u32, offsets: &[u32], scratch: u16,
    success: u32, failure: u32,
) -> Result<Vec<X64TextInstruction>, String> {
    if !alignment.is_power_of_two() || offsets.iter().any(|&offset| offset % 8 != 0 || bytes.checked_sub(offset).is_none_or(|n| n < 8)) {
        return Err("invalid native object trace layout".into());
    }
    emit_region_allocation_win64(runtime, heap, LoadI64(i64::from(bytes)), alignment, offsets, scratch, success, failure)
}

/// Win64 allocation of a zeroed region with a runtime byte count and no reference edges.
/// The count slot contains an unsigned Win64 size. The runtime checks size arithmetic
/// and allocation limits. Return and failure rules match [allocate_traced_object_win64].
/// This does not turn a raw address or a reference-bearing element region into bytes.
pub fn allocate_untraced_bytes_win64(
    runtime: NativeRuntimeLink<'_>, heap: u16, byte_count: u16, alignment: u32, scratch: u16, success: u32, failure: u32,
) -> Result<Vec<X64TextInstruction>, String> {
    if !alignment.is_power_of_two() || (scratch..=scratch.saturating_add(6)).contains(&byte_count) {
        return Err("invalid native byte region allocation".into());
    }
    emit_region_allocation_win64(runtime, heap, LoadSlot(byte_count), alignment, &[], scratch, success, failure)
}

/// A fixed physical region or one element in a trailing allocation.
/// The machine emitter consumes this layout; it does not infer references.
#[derive(Debug, Clone, Copy)]
pub struct Win64TraceRegion<'a> {
    /// Physical bytes occupied by the region, including padding.
    pub bytes: u32,
    /// Offsets of unconditionally active managed allocation bases.
    pub references: &'a [u32],
    /// Tag-dependent reference paths.
    pub conditional: &'a [Win64ConditionalReference<'a>],
}

/// A managed allocation base whose slot is active only under all listed tests.
#[derive(Debug, Clone, Copy)]
pub struct Win64ConditionalReference<'a> {
    /// Byte offset of the managed base pointer in the region.
    pub offset: u32,
    /// Outer-to-inner tests, so an inactive outer variant short-circuits inner tests.
    pub tests: &'a [Win64TagTest],
}

/// Physical integer discriminant test in a trace region.
#[derive(Debug, Clone, Copy)]
pub enum Win64TagTest {
    /// Test an aligned 32-bit tag (which may occupy the upper half of a word).
    U32 {
        /// Physical byte offset.
        offset: u32,
        /// Value of the active discriminant.
        expected: u32,
    },
    /// Test an aligned 64-bit tag.
    U64 {
        /// Physical byte offset.
        offset: u32,
        /// Value of the active discriminant.
        expected: u64,
    },
}

impl Win64TagTest {
    fn parts(self) -> (u32, u32, u64) {
        match self {
            Self::U32 { offset, expected } => (offset, 4, u64::from(expected)),
            Self::U64 { offset, expected } => (offset, 8, expected),
        }
    }
}

/// Allocation ABI operands. For a trailing region, capacity is read from a
/// slot and the visible extent starts at zero, even when requested capacity is nonzero.
#[derive(Debug, Clone, Copy)]
pub struct Win64GuardedAllocation<'a> {
    /// Physical base alignment, in bytes.
    pub alignment: u32,
    /// Fixed prefix layout.
    pub prefix: Win64TraceRegion<'a>,
    /// Element layout and runtime capacity slot, or no trailing elements.
    pub tail: Option<(Win64TraceRegion<'a>, u16)>,
}

struct Win64DescriptorWriter {
    cursor: u16,
    instructions: Vec<X64TextInstruction>,
}

impl Win64DescriptorWriter {
    fn reserve(&mut self, words: usize) -> Result<u16, String> {
        let words = u16::try_from(words).map_err(|_| "Win64 trace descriptor exceeds frame capacity")?;
        self.cursor = self.cursor.checked_add(words).ok_or("Win64 trace descriptor exceeds frame capacity")?;
        Ok(self.cursor - 1)
    }

    fn store(&mut self, value: u64, slot: u16) {
        self.instructions.extend([LoadI64(value as i64), StoreSlot(slot)]);
    }

    fn address(&mut self, first: Option<u16>, target: u16) {
        self.instructions.extend([first.map_or(LoadI64(0), LoadSlotAddress), StoreSlot(target)]);
    }

    fn region(&mut self, region: Win64TraceRegion<'_>) -> Result<u16, String> {
        let valid = |offset: u32, width| offset % width == 0 && region.bytes.checked_sub(offset).is_some_and(|n| n >= width);
        let descriptor = self.reserve(5)?;
        self.store(u64::from(region.bytes), descriptor);
        let offsets = if region.references.is_empty() { None } else { Some(self.reserve(region.references.len())?) };
        for (index, &offset) in region.references.iter().enumerate() {
            if !valid(offset, 8) { return Err("invalid unconditional reference offset".into()); }
            self.store(u64::from(offset), offsets.unwrap() - index as u16);
        }
        self.address(offsets, descriptor - 1);
        self.store(region.references.len() as u64, descriptor - 2);
        let conditional = if region.conditional.is_empty() { None } else {
            Some(self.reserve(region.conditional.len().checked_mul(3).ok_or("too many conditional references")?)?)
        };
        for (index, reference) in region.conditional.iter().enumerate() {
            if !valid(reference.offset, 8) || reference.tests.is_empty() {
                return Err("invalid conditional reference path".into());
            }
            let entry = conditional.unwrap() - (index * 3) as u16;
            let tests = self.reserve(reference.tests.len().checked_mul(3).ok_or("too many reference tag tests")?)?;
            for (index, test) in reference.tests.iter().enumerate() {
                let (offset, width, expected) = test.parts();
                if !valid(offset, width) || offset / 8 == reference.offset / 8 {
                    return Err("invalid reference tag test offset".into());
                }
                let slot = tests - (index * 3) as u16;
                self.store(u64::from(offset), slot);
                self.store(u64::from(width), slot - 1);
                self.store(expected, slot - 2);
            }
            self.store(u64::from(reference.offset), entry);
            self.address(Some(tests), entry - 1);
            self.store(reference.tests.len() as u64, entry - 2);
        }
        self.address(conditional, descriptor - 3);
        self.store(region.conditional.len() as u64, descriptor - 4);
        Ok(descriptor)
    }
}

/// Emits a Win64 guarded allocation. Returns the operations and exclusive end
/// of their scratch slots; include that range in the caller's frame. Allocation
/// cannot collect. On success rax contains the base; on failure the code branches.
pub fn allocate_guarded_win64(
    runtime: NativeRuntimeLink<'_>, heap: u16, layout: Win64GuardedAllocation<'_>, scratch: u16,
    success: u32, failure: u32,
) -> Result<(Vec<X64TextInstruction>, u16), String> {
    emit_guarded_allocation_win64(runtime, "nyar_gc_v0_allocate_guarded", heap, layout, scratch, success, failure)
}

/// Allocates trailing storage traced through explicitly published holder
/// windows. A trailing region is required. Scratch, result and failure
/// follow allocate_guarded_win64. This operation cannot collect.
pub fn allocate_windowed_win64(
    runtime: NativeRuntimeLink<'_>, heap: u16, layout: Win64GuardedAllocation<'_>, scratch: u16,
    success: u32, failure: u32,
) -> Result<(Vec<X64TextInstruction>, u16), String> {
    if layout.tail.is_none() { return Err("Win64 windowed storage requires an element layout".into()); }
    emit_guarded_allocation_win64(runtime, "nyar_gc_v0_allocate_windowed", heap, layout, scratch, success, failure)
}

fn emit_guarded_allocation_win64(
    runtime: NativeRuntimeLink<'_>, symbol: &str, heap: u16, layout: Win64GuardedAllocation<'_>, scratch: u16,
    success: u32, failure: u32,
) -> Result<(Vec<X64TextInstruction>, u16), String> {
    if !layout.alignment.is_power_of_two() || layout.tail.is_some_and(|(tail, _)| tail.bytes == 0) {
        return Err("invalid Win64 guarded allocation layout".into());
    }
    let mut writer = Win64DescriptorWriter { cursor: scratch, instructions: Vec::new() };
    let prefix = writer.region(layout.prefix)?;
    let tail = layout.tail.map(|(region, _)| writer.region(region)).transpose()?;
    let capacity = layout.tail.map(|(_, slot)| slot);
    let args = writer.reserve(4)?;
    let end = writer.cursor;
    if (scratch..end).contains(&heap) || capacity.is_some_and(|slot| (scratch..end).contains(&slot)) {
        return Err("Win64 guarded allocation scratch overlaps an input slot".into());
    }
    writer.address(Some(prefix), args);
    writer.address(tail, args - 1);
    writer.store(u64::from(layout.alignment), args - 2);
    writer.instructions.extend([
        LoadSlotToArg { slot: heap, index: 0 }, LoadSlotToArg { slot: args - 2, index: 1 },
        LoadSlotToArg { slot: args, index: 2 }, LoadSlotToArg { slot: args - 1, index: 3 },
        capacity.map_or(ZeroStackArg(0), |slot| StoreSlotToStackArg { slot, index: 0 }),
        StoreSlotAddressToStackArg { slot: args - 3, index: 1 },
        runtime.call(symbol),
        ZeroExtend32, JumpIfZero(success), Jump(failure), Label(success), LoadSlot(args - 3),
    ]);
    Ok((writer.instructions, end))
}

/// Attach an initially empty typed region to a fresh holder. The guest must
/// keep the holder live, use the same closed element shape for all access, and
/// publish the holder only after success. This call does not collect.
pub fn allocate_typed_storage_win64(
    runtime: NativeRuntimeLink<'_>, heap: u16, holder: u16, alignment: u32, element: Win64TraceRegion<'_>,
    capacity: u16, scratch: u16, success: u32, failure: u32,
) -> Result<(Vec<X64TextInstruction>, u16), String> {
    if !alignment.is_power_of_two() || element.bytes == 0 || element.bytes % alignment != 0 {
        return Err("invalid Win64 typed storage layout".into());
    }
    let mut writer = Win64DescriptorWriter { cursor: scratch, instructions: Vec::new() };
    let descriptor = writer.region(element)?;
    let args = writer.reserve(2)?;
    let end = writer.cursor;
    if [heap, holder, capacity].iter().any(|slot| (scratch..end).contains(slot)) {
        return Err("Win64 typed storage scratch overlaps an input slot".into());
    }
    writer.store(u64::from(alignment), args);
    writer.address(Some(descriptor), args - 1);
    writer.instructions.extend([
        LoadSlotToArg { slot: heap, index: 0 }, LoadSlotToArg { slot: holder, index: 1 },
        LoadSlotToArg { slot: args, index: 2 }, LoadSlotToArg { slot: args - 1, index: 3 },
        StoreSlotToStackArg { slot: capacity, index: 0 }, runtime.call("nyar_gc_v0_storage_allocate"),
        ZeroExtend32, JumpIfZero(success), Jump(failure), Label(success),
    ]);
    Ok((writer.instructions, end))
}

/// Set the initialized extent after all new active references are valid. The
/// caller owns the visibility proof, including any existing views. The status
/// is returned in rax; this operation cannot collect.
pub fn publish_initialized_extent_win64(runtime: NativeRuntimeLink<'_>, heap: u16, base: u16, count: u16) -> [X64TextInstruction; 5] {
    [LoadSlotToArg { slot: heap, index: 0 }, LoadSlotToArg { slot: base, index: 1 },
        LoadSlotToArg { slot: count, index: 2 }, runtime.call("nyar_gc_v0_set_initialized"), ZeroExtend32]
}

/// Replaces the holder's edge to the backing allocation and publishes the
/// half-open element range. The adapter must prove initialization and ownership.
/// This cannot collect and returns a zero-extended ABI status in rax.
pub fn publish_trace_window_win64(
    runtime: NativeRuntimeLink<'_>, heap: u16, holder: u16, backing: u16, start: u16, end: u16,
) -> [X64TextInstruction; 7] {
    [LoadSlotToArg { slot: heap, index: 0 }, LoadSlotToArg { slot: holder, index: 1 },
        LoadSlotToArg { slot: backing, index: 2 }, LoadSlotToArg { slot: start, index: 3 },
        StoreSlotToStackArg { slot: end, index: 0 }, runtime.call("nyar_gc_v0_set_trace_window"), ZeroExtend32]
}

/// Retains a subrange of a published window, using relative start and end.
/// This cannot collect and returns a zero-extended ABI status in rax.
pub fn retain_trace_window_win64(
    runtime: NativeRuntimeLink<'_>, heap: u16, holder: u16, source: u16, start: u16, end: u16,
) -> [X64TextInstruction; 7] {
    [LoadSlotToArg { slot: heap, index: 0 }, LoadSlotToArg { slot: holder, index: 1 },
        LoadSlotToArg { slot: source, index: 2 }, LoadSlotToArg { slot: start, index: 3 },
        StoreSlotToStackArg { slot: end, index: 0 }, runtime.call("nyar_gc_v0_retain_trace_window"), ZeroExtend32]
}

/// Removes a holder's edge after its guest representation stops using it.
/// This cannot collect and returns a zero-extended ABI status in rax.
pub fn clear_trace_window_win64(runtime: NativeRuntimeLink<'_>, heap: u16, holder: u16) -> [X64TextInstruction; 4] {
    [LoadSlotToArg { slot: heap, index: 0 }, LoadSlotToArg { slot: holder, index: 1 },
        runtime.call("nyar_gc_v0_clear_trace_window"), ZeroExtend32]
}

fn emit_region_allocation_win64(
    runtime: NativeRuntimeLink<'_>, heap: u16, load_size: X64TextInstruction, alignment: u32, offsets: &[u32], scratch: u16,
    success: u32, failure: u32,
) -> Result<Vec<X64TextInstruction>, String> {
    let count = u16::try_from(offsets.len()).map_err(|_| "native trace descriptor exceeds frame slot capacity")?;
    let last = scratch.checked_add(count).and_then(|slot| slot.checked_add(6)).filter(|slot| *slot < u16::MAX)
        .ok_or("native trace descriptor exceeds frame slot capacity")?;
    if (scratch..=last).contains(&heap) {
        return Err("native trace descriptor scratch overlaps heap slot".into());
    }
    let start = scratch + count;
    let mut out = Vec::with_capacity(2 * offsets.len() + 32);
    for (&offset, slot) in offsets.iter().zip((scratch..start).rev()) {
        out.extend([LoadI64(i64::from(offset)), StoreSlot(slot)]);
    }
    if count == 0 { out.push(LoadI64(0)); } else { out.push(LoadSlotAddress(start - 1)); }
    // The frame slot numbering is inverse to a C struct's field addresses.
    out.extend([
        StoreSlot(start + 1),
        LoadI64(i64::from(count)), StoreSlot(start),
        load_size, StoreSlot(start + 2),
        LoadSlotAddress(start + 2), StoreSlot(start + 3),
        LoadI64(i64::from(alignment)), StoreSlot(start + 4),
        LoadI64(0), StoreSlot(start + 5),
        LoadSlotToArg { slot: heap, index: 0 },
        LoadSlotToArg { slot: start + 4, index: 1 },
        LoadSlotToArg { slot: start + 3, index: 2 },
        LoadSlotToArg { slot: start + 5, index: 3 },
        ZeroStackArg(0),
        StoreSlotAddressToStackArg { slot: last, index: 1 },
        runtime.call("nyar_gc_v0_allocate"),
        JumpIfZero(success), Jump(failure), Label(success), LoadSlot(last),
    ]);
    Ok(out)
}
