//! 离屏渲染公共错误类型。

use std::fmt;

/// 离屏渲染失败分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OffscreenError {
    /// 当前设备没有可用的硬件适配器。
    NoAdapter(String),
    /// 目标尺寸为零或溢出。
    InvalidSize {
        /// 请求宽度。
        width: u32,
        /// 请求高度。
        height: u32,
    },
    /// 场景内容非法。
    InvalidScene(String),
    /// 设备或提交流程失败。
    Device(String),
    /// 读回失败或超时。
    Readback(String),
    /// 读回字节数与目标尺寸不一致。
    SizeMismatch {
        /// 期望字节数。
        expected: usize,
        /// 实际字节数。
        actual: usize,
    },
    /// 读回帧未满足设备身份、尺寸、新鲜度或非空画面契约。
    FrameRejected(String),
    /// 等待 GPU 读回超时。
    Timeout(String),
    /// PNG 写出失败。
    Io(String),
}

impl fmt::Display for OffscreenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter(reason) => write!(f, "offscreen gpu unavailable: {reason}"),
            Self::InvalidSize { width, height } => write!(f, "invalid offscreen size {width}x{height}"),
            Self::InvalidScene(reason) => write!(f, "invalid offscreen scene: {reason}"),
            Self::Device(reason) => write!(f, "offscreen device error: {reason}"),
            Self::Readback(reason) => write!(f, "offscreen readback error: {reason}"),
            Self::SizeMismatch { expected, actual } => write!(f, "offscreen readback size mismatch: expected {expected}, got {actual}"),
            Self::FrameRejected(reason) => write!(f, "offscreen frame rejected: {reason}"),
            Self::Timeout(reason) => write!(f, "offscreen readback timeout: {reason}"),
            Self::Io(reason) => write!(f, "offscreen artifact io error: {reason}"),
        }
    }
}

impl std::error::Error for OffscreenError {}

