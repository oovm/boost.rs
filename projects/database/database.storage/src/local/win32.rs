//! 存储层直接使用的 Win32 文件锁与原子替换 FFI 声明。
//!
//! 仅声明实际调用的四个系统函数与对应常量，避免引入外部绑定 crate。

use core::ffi::c_void;

/// Win32 句柄。
pub type Handle = *mut c_void;

/// Win32 `OVERLAPPED`，与系统布局一致（x64 32 字节，x86 20 字节）。
#[repr(C)]
pub struct Overlapped {
    /// 内部状态。
    pub internal: usize,
    /// 内部高字。
    pub internal_high: usize,
    /// 低 32 位文件偏移。
    pub offset: u32,
    /// 高 32 位文件偏移。
    pub offset_high: u32,
    /// 事件句柄。
    pub h_event: Handle,
}

impl Default for Overlapped {
    fn default() -> Self {
        Self { internal: 0, internal_high: 0, offset: 0, offset_high: 0, h_event: core::ptr::null_mut() }
    }
}

/// 立即失败的文件锁标志。
pub const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x1;
/// 独占文件锁标志。
pub const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x2;
/// 异步操作挂起错误码。
pub const ERROR_IO_PENDING: u32 = 997;
/// 锁冲突错误码。
pub const ERROR_LOCK_VIOLATION: u32 = 33;
/// 替换已存在目标文件。
pub const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
/// 等待替换写穿到磁盘。
pub const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

unsafe extern "system" {
    /// 锁定文件字节范围。
    pub fn LockFileEx(
        file: Handle,
        flags: u32,
        reserved: u32,
        bytes_low: u32,
        bytes_high: u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    /// 解锁文件字节范围。
    pub fn UnlockFileEx(file: Handle, reserved: u32, bytes_low: u32, bytes_high: u32, overlapped: *mut Overlapped) -> i32;
    /// 读取当前线程最后错误码。
    pub fn GetLastError() -> u32;
    /// 移动或替换文件。
    pub fn MoveFileExW(existing: *const u16, new_path: *const u16, flags: u32) -> i32;
}
