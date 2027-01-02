//! FNV-1a 64-bit hash for protocol fingerprints and cache signatures.
//!
//! Streaming updates process bytes in order, so a value hashed in chunks is
//! identical to hashing the concatenated buffer.

/// FNV-1a 64-bit offset basis.
pub const FNV1A64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime.
pub const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Incremental FNV-1a 64-bit hasher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fnv1a64 {
    state: u64,
}

impl Fnv1a64 {
    /// Creates a hasher initialized with the FNV-1a offset basis.
    #[inline]
    pub const fn new() -> Self {
        Self { state: FNV1A64_OFFSET_BASIS }
    }

    /// Resumes hashing from a previous [`value`](Self::value).
    #[inline]
    pub const fn with_value(value: u64) -> Self {
        Self { state: value }
    }

    /// Feeds `data` into the hash in byte order.
    #[inline]
    pub fn update(&mut self, data: &[u8]) {
        let mut hash = self.state;
        for &byte in data {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV1A64_PRIME);
        }
        self.state = hash;
    }

    /// Returns the current 64-bit hash value.
    #[inline]
    pub const fn value(&self) -> u64 {
        self.state
    }
}

impl Default for Fnv1a64 {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes FNV-1a 64-bit hash over `data`.
pub fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = Fnv1a64::new();
    hash.update(data);
    hash.value()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a64(b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x85944171f73967e8);
    }

    #[test]
    fn streaming_and_resume_match_single_buffer() {
        let expected = fnv1a64(b"foobar");
        let mut streamed = Fnv1a64::new();
        streamed.update(b"foo");
        streamed.update(b"bar");
        assert_eq!(streamed.value(), expected);

        let mut resumed = Fnv1a64::with_value(fnv1a64(b"foo"));
        resumed.update(b"bar");
        assert_eq!(resumed.value(), expected);
    }
}
