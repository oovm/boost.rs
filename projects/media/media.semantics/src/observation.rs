//! 观察票据与会话生命周期（54 · A4）。
//!
//! 一张 [`ObservationTicket`] 固定会话身份、修订、时间检查点、相机、视图、
//! LOD、通道、可见掩码和后端；`render / measure / pick / inspect / export`
//! 都消费同一张票据。输出按票据声明的通道绑定，缺通道或多通道都显式失败；
//! 会话关闭后旧票据的校验与输出绑定永远返回 `SessionClosed`。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{SemanticsError, SemanticsErrorCode, UseId};

fn observation_error(code: SemanticsErrorCode, message: impl Into<String>) -> SemanticsError {
    SemanticsError::new(code, message)
}

/// 观察票据身份。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ObservationTicketId(u64);

impl ObservationTicketId {
    /// 原始编号。
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// 会话中的时间检查点（毫秒，避免浮点相等误差）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TimeCheckpoint(i64);

impl TimeCheckpoint {
    /// 时间为零的检查点。
    #[must_use]
    pub const fn zero() -> Self {
        Self(0)
    }

    /// 构造检查点，只接受非负毫秒。
    ///
    /// # Errors
    /// 负值返回 `InvalidObservationRequest`。
    pub fn from_millis(millis: i64) -> Result<Self, SemanticsError> {
        if millis < 0 {
            return Err(observation_error(SemanticsErrorCode::InvalidObservationRequest, "time checkpoint must be non-negative"));
        }
        Ok(Self(millis))
    }

    /// 毫秒数。
    #[must_use]
    pub const fn millis(self) -> i64 {
        self.0
    }
}

/// 视图种类；切换视图只改变派生观察，不改源定义或修订。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViewKind {
    /// 透视或正交三维视图。
    Perspective,
    /// 等轴测预览。
    Isometric,
    /// 正交投影。
    Orthographic,
}

/// 相机快照；数值直接固定进票据，观察期间不得漂移。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraSnapshot {
    /// 相机位置。
    pub eye: [f32; 3],
    /// 注视目标。
    pub target: [f32; 3],
    /// 上方向。
    pub up: [f32; 3],
    /// 垂直视场角（度）。
    pub fov_degrees: f32,
}

impl Default for CameraSnapshot {
    fn default() -> Self {
        Self { eye: [0.0, 0.0, 5.0], target: [0.0; 3], up: [0.0, 1.0, 0.0], fov_degrees: 45.0 }
    }
}

/// 视口与 LOD。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewSpec {
    /// 像素宽度。
    pub width: u32,
    /// 像素高度。
    pub height: u32,
    /// 视图种类。
    pub kind: ViewKind,
    /// LOD 级别。
    pub lod: u32,
}

impl Default for ViewSpec {
    fn default() -> Self {
        Self { width: 512, height: 512, kind: ViewKind::Isometric, lod: 0 }
    }
}

/// 后端声明；GPU 不可用时必须显式写 `gpu=false`，不得伪称 GPU 已通过。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendSpec {
    /// 后端名，例如 `cpu` 或 `d3d12`。
    pub name: String,
    /// 是否由真实 GPU 求值。
    pub gpu: bool,
    /// 是否明确声明 CPU 降级。
    pub degraded: bool,
}

impl BackendSpec {
    /// 纯 CPU 正确性后端。
    #[must_use]
    pub fn cpu() -> Self {
        Self { name: "cpu".to_owned(), gpu: false, degraded: false }
    }
}

/// 发起一次观察所需的全部固定输入。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationRequest {
    /// 时间检查点；静态观察为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<TimeCheckpoint>,
    /// 相机。
    pub camera: CameraSnapshot,
    /// 视口与 LOD。
    pub view: ViewSpec,
    /// 需要输出的通道，例如 `color`、`depth`、`id`、`pick`。
    pub channels: Vec<String>,
    /// 可见使用掩码；隐藏的使用不进入颜色、深度、ID 与拾取。
    pub visible: Vec<UseId>,
    /// 后端。
    pub backend: BackendSpec,
}

impl Default for ObservationRequest {
    fn default() -> Self {
        Self {
            time: None,
            camera: CameraSnapshot::default(),
            view: ViewSpec::default(),
            channels: vec!["color".to_owned()],
            visible: Vec::new(),
            backend: BackendSpec::cpu(),
        }
    }
}

/// 一张不可变的观察票据。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationTicket {
    /// 票据身份。
    pub id: ObservationTicketId,
    /// 发出票据的会话身份。
    pub session: u64,
    /// 固定的文档修订。
    pub revision: u32,
    /// 固定的时间检查点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<TimeCheckpoint>,
    /// 固定相机。
    pub camera: CameraSnapshot,
    /// 固定视图与 LOD。
    pub view: ViewSpec,
    /// 固定通道集合（去重排序）。
    pub channels: Vec<String>,
    /// 固定可见掩码。
    pub visible: Vec<UseId>,
    /// 固定后端。
    pub backend: BackendSpec,
}

/// 绑定到票据的输出：通道名到领域结果。
#[derive(Clone, Debug, PartialEq)]
pub struct Observed<T> {
    /// 输出所属票据。
    pub ticket: ObservationTicket,
    /// 按票据声明的通道输出；键集合与 `ticket.channels` 完全一致。
    pub channels: BTreeMap<String, T>,
}

impl<T> Observed<T> {
    /// 取某通道。
    #[must_use]
    pub fn channel(&self, name: &str) -> Option<&T> {
        self.channels.get(name)
    }
}

#[derive(Debug)]
struct SessionInner {
    id: u64,
    open: AtomicBool,
    revision: AtomicU32,
    next_ticket: AtomicU64,
}

/// 可克隆的观察会话句柄；关闭后所有共享句柄与旧票据立即失效。
#[derive(Clone, Debug)]
pub struct ObservationSession {
    inner: Arc<SessionInner>,
}

impl ObservationSession {
    /// 新会话，从给定修订开始。
    #[must_use]
    pub fn new(revision: u32) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            inner: Arc::new(SessionInner {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                open: AtomicBool::new(true),
                revision: AtomicU32::new(revision),
                next_ticket: AtomicU64::new(1),
            }),
        }
    }

    /// 会话稳定身份。
    #[must_use]
    pub fn id(&self) -> u64 {
        self.inner.id
    }

    /// 会话是否仍可操作。
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.inner.open.load(Ordering::Acquire)
    }

    /// 当前修订。
    ///
    /// # Errors
    /// 会话关闭后返回 `SessionClosed`。
    pub fn revision(&self) -> Result<u32, SemanticsError> {
        self.ensure_open()?;
        Ok(self.inner.revision.load(Ordering::Acquire))
    }

    /// 显式推进修订；必须严格向前，关闭后失败。
    ///
    /// # Errors
    /// 关闭返回 `SessionClosed`；非递增返回 `StaleRevision`。
    pub fn advance(&self, revision: u32) -> Result<(), SemanticsError> {
        self.ensure_open()?;
        let current = self.inner.revision.load(Ordering::Acquire);
        if revision <= current {
            return Err(observation_error(
                SemanticsErrorCode::StaleRevision,
                format!("revision {revision} must be greater than current {current}"),
            ));
        }
        self.inner.revision.store(revision, Ordering::Release);
        Ok(())
    }

    /// 关闭会话；之后旧票据、拾取与导出校验一律 `SessionClosed`。
    pub fn close(&self) {
        self.inner.open.store(false, Ordering::Release);
    }

    /// 按请求固定当前修订并发出票据。纯观察不推进修订、不改变状态。
    ///
    /// # Errors
    /// 会话关闭返回 `SessionClosed`；通道为空或重复返回 `InvalidObservationRequest`。
    pub fn issue(&self, request: &ObservationRequest) -> Result<ObservationTicket, SemanticsError> {
        self.ensure_open()?;
        if request.channels.is_empty() {
            return Err(observation_error(SemanticsErrorCode::InvalidObservationRequest, "at least one output channel is required"));
        }
        let mut channels: Vec<String> = request.channels.iter().map(|name| name.trim().to_owned()).collect();
        if channels.iter().any(|name| name.is_empty()) {
            return Err(observation_error(SemanticsErrorCode::InvalidObservationRequest, "channel names must not be empty"));
        }
        channels.sort();
        channels.dedup();
        if channels.len() != request.channels.len() {
            return Err(observation_error(SemanticsErrorCode::InvalidObservationRequest, "channel names must be unique"));
        }
        let mut visible = request.visible.clone();
        visible.sort();
        visible.dedup();
        let id = self.inner.next_ticket.fetch_add(1, Ordering::Relaxed);
        Ok(ObservationTicket {
            id: ObservationTicketId(id),
            session: self.inner.id,
            revision: self.inner.revision.load(Ordering::Acquire),
            time: request.time,
            camera: request.camera.clone(),
            view: request.view,
            channels,
            visible,
            backend: request.backend.clone(),
        })
    }

    /// 校验票据仍属于本会话、会话仍打开且修订未推进。
    ///
    /// # Errors
    /// 关闭返回 `SessionClosed`；他会话返回 `ForeignSession`；修订已变返回 `StaleRevision`。
    pub fn validate(&self, ticket: &ObservationTicket) -> Result<(), SemanticsError> {
        self.ensure_open()?;
        if ticket.session != self.inner.id {
            return Err(observation_error(SemanticsErrorCode::ForeignSession, "ticket belongs to another session"));
        }
        let current = self.inner.revision.load(Ordering::Acquire);
        if ticket.revision != current {
            return Err(observation_error(
                SemanticsErrorCode::StaleRevision,
                format!("ticket pins revision {}, session is at {current}", ticket.revision),
            ));
        }
        Ok(())
    }

    /// 把输出绑定到票据：校验票据有效，且输出通道集合与票据完全一致。
    ///
    /// # Errors
    /// 票据校验失败、缺通道或多通道时返回对应错误码。
    pub fn bind<T>(
        &self,
        ticket: ObservationTicket,
        outputs: BTreeMap<String, T>,
    ) -> Result<Observed<T>, SemanticsError> {
        self.validate(&ticket)?;
        for channel in &ticket.channels {
            if !outputs.contains_key(channel) {
                return Err(observation_error(
                    SemanticsErrorCode::MissingChannel,
                    format!("ticket requires channel `{channel}`"),
                ));
            }
        }
        if let Some(extra) = outputs.keys().find(|name| !ticket.channels.contains(name)) {
            return Err(observation_error(
                SemanticsErrorCode::UnexpectedChannel,
                format!("output channel `{extra}` is not declared by the ticket"),
            ));
        }
        Ok(Observed { ticket, channels: outputs })
    }

    fn ensure_open(&self) -> Result<(), SemanticsError> {
        if self.is_open() {
            Ok(())
        } else {
            Err(observation_error(SemanticsErrorCode::SessionClosed, "the observation session was closed"))
        }
    }
}