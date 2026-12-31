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

/// The target owns the system prototype. Guest calls supply a fixed readable
/// UTF-16 window instead of importing a raw PCWSTR. The address stays inside
/// the synchronous, non-retaining call.
pub(super) const WINDOW_ABI: &str = "win64-system-window/v0";

#[derive(Clone, Copy)]
pub(super) enum WidePathCall {
    DeleteFile,
    ReplaceFile,
}

impl WidePathCall {
    pub(super) fn bind(role: &str) -> Option<Self> {
        match role {
            "delete_file" => Some(Self::DeleteFile),
            "replace_file" => Some(Self::ReplaceFile),
            _ => None,
        }
    }

    pub(super) fn borrows(self) -> &'static [(usize, bool)] {
        match self {
            Self::DeleteFile => &[(0, false)],
            Self::ReplaceFile => &[(0, false), (1, false)],
        }
    }

    pub(super) fn export(self) -> &'static str {
        match self {
            Self::DeleteFile => "DeleteFileW",
            Self::ReplaceFile => "MoveFileExW",
        }
    }
}
