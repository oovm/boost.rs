//! Machine operations for the versioned native runtime boundary.

use super::X64TextInstruction::{self, *};

/// Publish a snapshot of already-verified object base pointers from physical
/// frame slots. The emitter does not infer GC roots from word width or types.
///
/// The caller provides a scratch range of at least roots.len() + 2 slots
/// beginning at scratch, and must include it in the function's frame.
/// The ABI status is returned in the integer return register.
pub fn replace_root_snapshot(runtime_module: &str, heap: u16, roots: &[u16], scratch: u16) -> Result<Vec<X64TextInstruction>, String> {
    emit_root_snapshot(runtime_module, "nyar_gc_v0_replace_roots", heap, roots, scratch)
}

/// Publish the active frame and allow the runtime to collect if due. The root
/// slots, scratch range and returned status follow [replace_root_snapshot].
pub fn publish_safepoint(runtime_module: &str, heap: u16, roots: &[u16], scratch: u16) -> Result<Vec<X64TextInstruction>, String> {
    emit_root_snapshot(runtime_module, "nyar_gc_v0_safepoint", heap, roots, scratch)
}

fn emit_root_snapshot(runtime_module: &str, symbol: &str, heap: u16, roots: &[u16], scratch: u16) -> Result<Vec<X64TextInstruction>, String> {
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
        CallImport { module: runtime_module.into(), field: symbol.into() },
    ]);
    Ok(operations)
}
