use core::fmt;
use core::sync::atomic::{Ordering, compiler_fence};

fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: 指针来自有效可变切片；volatile 写避免被优化器消除。
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// A secret string handle whose contents never leak through formatting.
///
/// The value is zeroized when the last clone goes out of scope. There is no
/// `Display` implementation and `Debug` prints only a redaction marker, so
/// secrets cannot enter logs, error args, or result envelopes by accident.
#[derive(Clone)]
pub struct SecretString(String);

impl SecretString {
    /// Wraps a freshly collected secret value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Explicitly reveals the secret for the shortest possible lifetime.
    ///
    /// Callers must not store the returned borrow, print it, or place it
    /// into any error, envelope, or audit record.
    pub fn expose_secret(&self) -> &str {
        self.0.as_str()
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // SAFETY: `self` 独占该字符串，drop 前改写字节不会破坏 UTF-8 之外的不变量，
        // 因为随后字符串会被直接释放；清空后仍保证长度为 0。
        let bytes = unsafe { self.0.as_mut_vec() };
        wipe(bytes);
        bytes.clear();
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString(▮)")
    }
}
