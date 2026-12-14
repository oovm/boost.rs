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
    format!("{:016x}", extend(OFFSET, bytes))
}

const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

fn extend(mut state: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        state ^= u64::from(*byte);
        state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
    state
}

/// Returns the byte count and FNV-1a digest using a fixed-size buffer.
pub fn digest_reader(mut reader: impl std::io::Read) -> std::io::Result<(u64, String)> {
    let mut buffer = [0; 32 * 1024];
    let (mut count, mut state) = (0u64, OFFSET);
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok((count, format!("{state:016x}"))),
            Ok(n) => {
                count += n as u64;
                state = extend(state, &buffer[..n]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{ErrorKind, Read};

    #[test]
    fn stream_preserves_digest_format() {
        assert_eq!(digest_reader(&b"hello"[..]).unwrap(), (5, "a430d84680aabd0b".into()));
        assert_eq!(digest_reader(std::io::empty()).unwrap(), (0, "cbf29ce484222325".into()));
    }

    #[test]
    fn stream_counts_short_reads_and_retries_interruptions() {
        struct ShortReads<R>(R, bool);
        impl<R: Read> Read for ShortReads<R> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                if std::mem::take(&mut self.1) {
                    return Err(ErrorKind::Interrupted.into());
                }
                let limit = buffer.len().min(1021);
                self.0.read(&mut buffer[..limit])
            }
        }
        let data: Vec<_> = (0..70_001).map(|i| (i % 251) as u8).collect();
        let expected = (data.len() as u64, digest(&data));
        assert_eq!(digest_reader(data.as_slice()).unwrap(), expected);
        assert_eq!(digest_reader(ShortReads(data.as_slice(), true)).unwrap(), expected);
    }
}

