//! Storage-independent marking over heap-local slot identities.

use alloc::vec::Vec;

/// Mark a heap slot and queue it for scanning unless it was already marked.
pub fn enqueue(slot: usize, marked: &mut [bool], pending: &mut Vec<usize>) {
    if let Some(bit) = marked.get_mut(slot)
        && !*bit
    {
        *bit = true;
        pending.push(slot);
    }
}

/// Scan one pending slot, asking the storage adapter to enumerate its outgoing edges.
///
/// The adapter owns slot validity and reference decoding; the mark table and the
/// work list must belong to the same collection. Returns whether a slot was scanned.
pub fn scan_next(
    marked: &mut [bool],
    pending: &mut Vec<usize>,
    visit_edges: impl FnOnce(usize, &mut dyn FnMut(usize)),
) -> bool {
    let Some(slot) = pending.pop() else { return false };
    visit_edges(slot, &mut |child| enqueue(child, marked, pending));
    true
}
