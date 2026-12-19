//! 秘密材料的生命周期类型。
//!
//! [`SecretBytes`] 是密码路径上所有私钥、共享秘密与派生密钥的载体：内存清零由本类型的
//! `Drop` 实现以 volatile 写保证，`Debug` 输出打码，不提供 `Deref`、`AsRef`、`Clone` 或
//! `PartialEq`，读取明文必须显式调用 [`SecretBytes::expose`]，让泄漏点在代码里可见。

use core::fmt::{self, Debug, Formatter};
use core::sync::atomic::{Ordering, compiler_fence};

fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: 指针来自有效可变切片；volatile 写避免被优化器消除。
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// 会在离开作用域时清零的秘密字节。
///
/// 内部以 `Vec<u8>` 持有；`Drop` 在释放堆缓冲前逐字节清零。
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    /// 从已有字节构造，立即接管其生命周期。
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// 秘密字节的长度。
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 显式读取明文字节。
    ///
    /// 这是唯一的读取入口：调用它意味着调用方承认此处将暴露秘密，应尽快把数据交给原语并让
    /// 副本随作用域结束。
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// 立即清零秘密字节。
    pub fn zeroize(&mut self) {
        wipe(&mut self.0);
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

impl Debug for SecretBytes {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretBytes").field("len", &self.0.len()).field("value", &"[redacted]").finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_content() {
        let secret = SecretBytes::new(b"super-secret-material".to_vec());
        let text = format!("{secret:?}");
        assert!(!text.contains("super"));
        assert!(!text.contains("secret-material"));
        assert!(text.contains("redacted"));
        assert_eq!(secret.len(), 21);
    }

    #[test]
    fn expose_returns_the_original_bytes() {
        let secret = SecretBytes::new(vec![0xAA; 8]);
        assert_eq!(secret.expose(), &[0xAAu8; 8]);
    }

    #[test]
    fn zeroize_clears_in_place() {
        let mut secret = SecretBytes::new(vec![0xBB; 16]);
        secret.zeroize();
        assert!(secret.expose().iter().all(|&b| b == 0));
    }
}
