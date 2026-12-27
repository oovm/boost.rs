//! 世代句柄、时间单位与关闭语义。唯一所有者：`sparkle-types`。

use core::fmt;

/// 每秒对应的微秒数（整数时间基准）。
pub const MICROS_PER_SECOND: u64 = 1_000_000;

/// 世代资源句柄：低 32 位槽位索引，高 32 位世代号。
///
/// 槽位复用时世代号递增，旧句柄自动失效。跨 crate 传递使用同一类型，无需复制或转换。
/// 唯一所有者：`sparkle-types`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceHandle(u64);

impl ResourceHandle {
    /// 由槽位与世代构造。
    pub const fn from_parts(index: u32, generation: u32) -> Self {
        Self(((generation as u64) << 32) | index as u64)
    }

    /// 槽位索引。
    pub const fn index(self) -> u32 {
        self.0 as u32
    }

    /// 世代号。
    pub const fn generation(self) -> u32 {
        (self.0 >> 32) as u32
    }

    /// 打包为 `u64`。
    pub const fn to_bits(self) -> u64 {
        self.0
    }

    /// 由 `u64` 还原（不校验存活）。
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }
}

impl fmt::Display for ResourceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rh:{}:{}", self.index(), self.generation())
    }
}

/// 固定模拟步序号。时间步长与累加由运行时域决定。唯一所有者：`sparkle-types`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Tick(pub u64);

/// 整数微秒时间量。唯一所有者：`sparkle-types`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Micros(pub u64);

impl Micros {
    /// 零时间量。
    pub const ZERO: Self = Self(0);

    /// 微秒值。
    pub const fn as_micros(self) -> u64 {
        self.0
    }
}

/// 关闭原因（权威枚举身份，不做字符串匹配）。唯一所有者：`sparkle-types`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseReason {
    /// 窗口或宿主关闭。
    WindowClosed,
    /// 调用方或用户请求退出。
    UserRequested,
    /// 插件或内部系统请求退出。
    PluginRequested,
    /// 不可恢复错误触发关闭。
    Error,
}
