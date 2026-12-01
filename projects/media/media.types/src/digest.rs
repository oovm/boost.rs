//! Content digests for assets and other bytes a work depends on.
//!
//! One algorithm lives here so a production book, a render report and an
//! import step all quote the same value for the same bytes. A digest is
//! provenance, not a security primitive: it detects "this file changed", it
//! does not authenticate a publisher.

/// FNV-1a over `bytes`, rendered as lowercase hex.
///
/// The value matches what every render report already quotes for fonts and
/// imported assets, so a stored `Asset.digest` can be compared with a fresh
/// render without translation.
#[must_use]
pub fn digest(bytes: &[u8]) -> String {
    let mut state = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        state ^= u64::from(*byte);
        state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{state:016x}")
}

