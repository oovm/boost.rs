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
