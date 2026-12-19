use hardware_ir::Domain;
use boost_error::Error;

pub type Result<T> = std::result::Result<T, Error>;

/// Stable application-facing error class (downstream adapters map this, not strings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// Graph failed [`hardware_ir::Graph::validate`].
    Ir,
    /// No registered backend matches placement / pin.
    NoBackend,
    /// Backends exist, but none accepts the task signature (see refusal details).
    Infeasible,
    /// A backend returned a driver or submit failure (including missing GPU).
    Backend,
    /// Soft capacity policy rejected the graph.
    CapacityExceeded,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Ir(#[from] hardware_ir::Error),
    #[error("no backend registered for unit `{0}`")]
    NoBackend(String),
    #[error("no feasible backend for `{task}`: {detail}")]
    Infeasible {
        /// Task label used in the message.
        task: String,
        /// Joined per-backend refusal reasons.
        detail: String,
    },
    #[error("backend `{0}` failed: {1}")]
    Backend(String, String),
    #[error("backend `{backend}` failed: {message} (hresult {hresult:#010x})")]
    BackendHresult {
        /// Backend that reported the failure.
        backend: String,
        /// Driver message, verbatim.
        message: String,
        /// Raw platform status code, kept so a caller can classify the failure
        /// without parsing prose.
        hresult: i32,
    },
    #[error("capacity exceeded on {domain:?}: used {used} bytes, limit {limit}")]
    CapacityExceeded { domain: Domain, used: u64, limit: u64 },
}

impl Error {
    /// Stable class for adapters (inspect / debugger), independent of message text.
    pub fn code(&self) -> ErrorCode {
        match self {
            Error::Ir(_) => ErrorCode::Ir,
            Error::NoBackend(_) => ErrorCode::NoBackend,
            Error::Infeasible { .. } => ErrorCode::Infeasible,
            Error::Backend(..) | Error::BackendHresult { .. } => ErrorCode::Backend,
            Error::CapacityExceeded { .. } => ErrorCode::CapacityExceeded,
        }
    }

    /// Raw platform status code, when the backend reported one.
    pub fn hresult(&self) -> Option<i32> {
        match self {
            Error::BackendHresult { hresult, .. } => Some(*hresult),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hardware_ir::{Access, Domain, ResourceGraph, ResourceId, ResourceKind, ResourceNode, TaskGraph};

    #[test]
    fn error_code_covers_variants() {
        let ir = Error::Ir(hardware_ir::Error::UnknownResource(9));
        assert_eq!(ir.code(), ErrorCode::Ir);
        assert_eq!(Error::NoBackend("cpu".into()).code(), ErrorCode::NoBackend);
        assert_eq!(Error::Backend("cuda".into(), "missing".into()).code(), ErrorCode::Backend);
        let coded = Error::BackendHresult { backend: "dx12".into(), message: "device removed".into(), hresult: 0x887A_0005u32 as i32 };
        assert_eq!(coded.code(), ErrorCode::Backend);
        assert_eq!(coded.hresult(), Some(0x887A_0005u32 as i32));
        assert_eq!(Error::Backend("cuda".into(), "missing".into()).hresult(), None);
        assert_eq!(Error::CapacityExceeded { domain: Domain::Vram, used: 2, limit: 1 }.code(), ErrorCode::CapacityExceeded);
    }

    #[test]
    fn prepare_rejects_invalid_graph() {
        use crate::Scheduler;
        let graph = hardware_ir::Graph {
            resources: ResourceGraph {
                nodes: vec![ResourceNode {
                    id: ResourceId(1),
                    kind: ResourceKind::Buffer,
                    domain: Domain::Host,
                    access: Access::ReadWrite,
                    byte_size: Some(4),
                }],
            },
            tasks: TaskGraph {
                nodes: vec![],
                edges: vec![hardware_ir::DepEdge {
                    from_task: None,
                    from_resource: Some(ResourceId(1)),
                    to_task: hardware_ir::TaskId(99),
                    kind: hardware_ir::DepKind::Data,
                }],
            },
        };
        let mut sched = Scheduler::new();
        let err = sched.prepare(&graph).expect_err("unknown task");
        assert_eq!(err.code(), ErrorCode::Ir);
    }
}
