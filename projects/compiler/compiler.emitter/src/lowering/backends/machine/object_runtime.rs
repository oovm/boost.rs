//! Statically linked exports of the native object runtime.
//!
//! The current allocator gives every live object one stable non-null reference.
//! A moving runtime must supply its own implementation of this ABI.

use super::{X64ProgramFunction, X64TextInstruction};

/// Versioned library name used at the external import boundary.
pub const ABI: &str = "object/v0";
/// Two borrowed live object references, returning a canonical boolean.
pub const SAME_OBJECT: &str = "same_object";

/// Build the private runtime function using the image's calling convention.
pub fn same_object(name: String) -> X64ProgramFunction {
    use X64TextInstruction::*;
    X64ProgramFunction {
        name,
        slot_count: 2,
        instructions: vec![
            LoadParam { index: 0, slot: 0 },
            LoadParam { index: 1, slot: 1 },
            LoadSlot(0),
            LoadSlotToRcx(1),
            Eq,
            Return,
        ],
    }
}
