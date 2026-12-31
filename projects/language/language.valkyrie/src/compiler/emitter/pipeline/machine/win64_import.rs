//! Win64 system imports with a known scalar-only, synchronous effect.
//!
//! This catalog does not admit pointer or handle arguments. Those need use-site
//! lifetime, ownership and range facts in addition to the system prototype.

use crate::compiler::valkyrie_mir::types::SemanticType;

/// These queries read process/thread state and return a DWORD. They cannot
/// access a guest buffer, retain a guest object, or invoke guest code.
pub(super) fn scalar_query(library: &str, field: &str, parameters: &[SemanticType], result: &SemanticType) -> bool {
    (library.eq_ignore_ascii_case("kernel32") || library.eq_ignore_ascii_case("kernel32.dll"))
        && matches!(field, "GetCurrentProcessId" | "GetCurrentThreadId" | "GetLastError")
        && parameters.is_empty()
        && *result == (SemanticType::Integer32 { signed: false })
}
