//! `database-types`：共享值、标识、错误与跨层合同。
//!
//! 按能力落在 crate 根（值 / 标量 / 对象 / 约束 / 诊断等）；分布式分片与
//! fencing 合同在 [`cluster`]。不按产品品牌分模块。
//!
//! UDF 正式入口已提级到 `database-udf`；本 crate 的 [`udf`] 子树仅作过渡再导出。

#![warn(missing_docs)]
use std::{collections::BTreeMap, error, fmt, io, result, sync::Arc};

/// 规范十进制整数文本（存储格式与协议前端共用）。
pub mod canonical;

/// Catalog uniqueness metadata.
pub mod constraint;

/// Mongo 领域标识：ObjectId 生成。
pub mod mongo;

/// Machine-readable corruption reasons.
pub mod reason;

pub use reason::ReasonCode;

/// Exact calendar, clock, instant, and fixed-point decimal scalars.
pub mod scalar;

pub use constraint::{TableUniqueConstraint, UniqueConstraint, UniqueConstraintError};
pub use scalar::{Date, Decimal, ScalarError, Time, Timestamp};

/// Largest `bytes` payload kept inside a row cell instead of the object store.
///
/// A row must fit one leaf page payload and row storage encodes octets as hex,
/// so a payload occupies twice its size on disk plus its key and cell header.
/// Payloads above this boundary are placed in the content-addressed object
/// store and referenced from the row, which keeps every stored row storable.
pub const INLINE_BYTES_MAX: usize = 1024;

/// 宿主对声明的 `vector<N>` 列接受的最大维度。
///
/// 这是**运行时宿主约束**，不是 VOS 语言合同。VOS
/// 允许任意正 `u32` 维度；宿主必须拒绝
/// dimensions it cannot safely execute. At `16384` components the wire payload
/// is ~64 KiB of `f32`, well above the inline budget and still well below the
/// ~4 GiB that a `Vec<f32>` could theoretically hold before exhausting a
/// process address space. The inline/object placement boundary
/// (内联/对象分界见执行层 `INLINE_VECTOR_DIM_MAX` = 120) is independent and handled at
/// write time.
pub const MAX_VECTOR_DIM: u32 = 16384;

/// Default chunk size for chunked file writes (1 MiB).
pub const DEFAULT_CHUNK_SIZE: usize = 1024 * 1024;

/// 本 crate 通用结果别名。
pub type Result<T = ()> = result::Result<T, Error>;

/// Machine-readable diagnostic envelope. Every boundary surface (N-API reason,
/// WASM JSON error field, wire error body) serializes to this shape so hosts
/// can parse it without knowing which variant produced it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiagnosticEnvelope {
    /// Stable dotted code (`database.schema.invalid`).
    pub code: String,
    /// Operation category (`io`, `schema`, `udf`, …).
    pub operation: String,
    /// Whether the caller may retry with the same arguments.
    pub retryable: bool,
    /// Human-readable display text (locale-aware only at render time; do not
    /// branch on this string).
    pub message: String,
    /// Structured parameters for catalog templating.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<std::collections::BTreeMap<String, String>>,
}

impl DiagnosticEnvelope {
    /// Build from an [`Error`].
    pub fn from_error(error: &Error) -> Self {
        let params = error.params().map(|pairs| pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
        Self {
            code: error.code().to_owned(),
            operation: error.operation().to_owned(),
            retryable: error.retryable(),
            message: error.to_string(),
            params,
        }
    }

    /// Serialize to a compact JSON string.
    pub fn to_string(&self) -> String {
        serde_json::to_string(self).expect("DiagnosticEnvelope serialize cannot fail")
    }

    /// Parse from a JSON string. Returns `Err` on malformed input.
    pub fn from_string(json: &str) -> std::result::Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

/// 打开 / 读 / 写 / UDF / 对象路径产生的错误。
#[derive(Debug)]
pub enum Error {
    /// Underlying filesystem or I/O failure.
    Io(io::Error),
    /// File contents do not match the expected layout.
    Corrupt(&'static str),
    /// File contents do not match the expected layout, with a classified reason.
    CorruptReason {
        /// Machine-readable failure class.
        reason: ReasonCode,
        /// Human-readable detail.
        message: &'static str,
    },
    /// Stored schema version does not match the caller’s expectation.
    SchemaConflict {
        /// Expected schema version.
        expected: u32,
        /// Stored schema version.
        found: u32,
    },
    /// No scalar UDF is registered under this name.
    UdfNotFound {
        /// Missing UDF name.
        name: String,
    },
    /// UDF called with the wrong number of arguments.
    UdfArity {
        /// UDF name.
        name: String,
        /// Expected argument count.
        expected: usize,
        /// Supplied argument count.
        got: usize,
    },
    /// UDF body failed or rejected its arguments.
    Udf {
        /// UDF name.
        name: String,
        /// Failure message from the UDF host.
        message: String,
    },
    /// Schema document failed VOS validation (shared language contract).
    Schema {
        /// Validation failure message.
        message: String,
    },
    /// CAS object missing on disk / hot cache.
    ObjectNotFound {
        /// Lowercase hex digest of the missing object.
        hash_hex: String,
    },
    /// Chunked read or manifest is inconsistent.
    ObjectCorrupt {
        /// Corruption detail message.
        message: String,
    },
    /// Feature exists as a product surface but is not implemented yet.
    Unsupported(&'static str),
    /// The host environment cannot supply a capability the contract requires.
    ///
    /// Distinct from [`Self::Unsupported`]: the feature exists, but this host
    /// (browser, sandbox, embedded runtime) cannot provide the primitive that
    /// makes it correct. Callers must surface the missing capability instead of
    /// falling back to an emulation that reports success.
    NativeCapabilityMissing {
        /// Stable capability label, for example `opfs.sync_access_handle`.
        capability: &'static str,
    },
    /// Wire protocol / serve client failure.
    Protocol {
        /// Protocol error message.
        message: String,
    },
    /// Parameter binding error on a prepared statement: missing / extra /
    /// wrong-type values.
    QueryBind {
        /// Parameter name (always set).
        parameter: String,
        /// Human-readable detail for diagnostics.
        message: String,
    },
    /// Independent compare-and-set failed.
    CasConflict {
        /// Key that failed the compare.
        key: String,
    },
    /// Transaction commit found the durable state ahead of the transaction
    /// base. Nothing was published and the transaction is over; retry with a
    /// fresh `begin`.
    TransactionConflict {
        /// Commit sequence the transaction started from.
        expected: u64,
        /// Commit sequence the durable state had reached at commit time.
        found: u64,
    },
    /// Lease cannot be claimed under the given expectation.
    LeaseUnavailable {
        /// Lease key.
        key: String,
    },
    /// Lease token does not match the active claim.
    FencingMismatch {
        /// Lease key.
        key: String,
    },
    /// Lease has expired.
    LeaseExpired {
        /// Lease key.
        key: String,
    },
    /// Registered UDF version does not match the invocation.
    UdfVersionMismatch {
        /// UDF name.
        name: String,
        /// Expected registered version.
        expected: u32,
        /// Supplied invocation version.
        got: u32,
    },
    /// Namespace quota cannot admit another record.
    QuotaExceeded {
        /// Namespace that exceeded quota.
        namespace: String,
    },
    /// YYDB's configured memory budget cannot admit another resident page,
    /// decoded page, live-view version, or full-state image.
    ///
    /// The budget bounds the database's retained working set; it is not a
    /// process-wide allocator limit. A failed operation publishes nothing and
    /// leaves the previously committed image intact.
    MemoryBudgetExceeded {
        /// Maximum bytes configured by the host.
        limit_bytes: u64,
        /// Bytes already charged before the refused allocation.
        used_bytes: u64,
        /// Additional bytes the operation needed beyond `used_bytes`.
        requested_bytes: u64,
    },
    /// Session handle is closed and can no longer serve operations.
    SessionClosed,
    /// Client supplied a bearer token that does not match any bootstrap
    /// principal or active session (wrong-length, wrong-value, or token
    /// format that the server cannot map to a principal).
    AuthTokenInvalid {
        /// Human-readable detail (for example "token not in bootstrap registry").
        message: String,
    },
    /// Client presented a session token that the server knows but whose
    /// `expiration` timestamp has passed.
    AuthSessionExpired {
        /// Human-readable detail (for example "session expired at …").
        message: String,
    },
    /// Bootstrap principal or named identity referenced by the connection
    /// (for example via an auth-config file) does not exist on this server.
    AuthPrincipalNotFound {
        /// Human-readable detail (for example "principal `svc-worker-07` not configured").
        message: String,
    },
    /// Connection originated from a non-loopback address and is attempting
    /// to authenticate as an anonymous principal — server refuses to open
    /// any work for an anonymous remote peer.
    AuthAnonymousRemoteDenied {
        /// Human-readable detail.
        message: String,
    },
    /// Server started with a non-loopback bind address but no bootstrap
    /// principals were configured (neither env vars nor an auth-config
    /// file). Startup must refuse to expose the process anonymously.
    AuthConfigMissing {
        /// Human-readable detail (for example expected env var names or
        /// auth-config file path hints).
        message: String,
    },
    /// Principal authenticated successfully but does not hold the permission
    /// required for the requested frame. Emitted by dispatch gates before
    /// any connection-side write / schema op runs.
    AuthInsufficientPermission {
        /// Stable label of the permission the frame required (`read`,
        /// `write`, `schema`).
        required: String,
        /// Short human-readable description of the frame that was denied
        /// (`KvPut`, `SchemaEnsure`, …).
        frame: String,
    },
    /// Prepared statement bound to a schema that has since been migrated or
    /// invalidated. Re-prepare with the current schema.
    SchemaInvalidated {
        /// FNV-1a fingerprint of the schema document captured at prepare time.
        expected_fingerprint: String,
        /// FNV-1a fingerprint of the schema document currently active.
        current_fingerprint: String,
        /// Schema revision at prepare time (IdentityHistory.revision).
        schema_revision: u64,
    },
    /// Failure reported by a remote YY wire peer (code plus peer message).
    Remote {
        /// Stable code the peer reported (for example `database.schema.invalid`).
        code: String,
        /// Display message the peer reported.
        message: String,
    },
    /// Exact scalar text or bytes rejected by a temporal/decimal parser.
    Scalar {
        /// Scalar kind (`date`, `time`, `timestamp`, `decimal`, or `scalar`).
        kind: &'static str,
        /// Human-readable rejection detail.
        message: String,
    },
    /// A write would violate a declared unique constraint.
    UniqueViolation {
        /// Storage table name.
        table: String,
        /// Constraint name from the catalog.
        constraint: String,
        /// Columns covered by the constraint.
        columns: Vec<String>,
    },
    /// A write violates a declared non-unique constraint (`NOT NULL`, `CHECK`,
    /// `FOREIGN KEY`). `kind` is one of `not-null`, `check` or `foreign-key`, so
    /// hosts keep the constraint families distinguishable.
    Constraint {
        /// Constraint family.
        kind: &'static str,
        /// Human-readable rejection detail.
        message: &'static str,
    },
    /// A result row cannot be rendered in the requested format without
    /// inventing a representation for the value.
    ResultFormat {
        /// Result column that cannot be represented.
        column: String,
        /// Scalar kind the format cannot carry (for example `bytes`).
        kind: &'static str,
    },
    /// 声明的 `vector<N>` 列超过宿主最大维度。
    VectorDimensionExceeded {
        /// Dimension the schema declared.
        dimension: u32,
        /// 宿主接受的最大维度。
        max: u32,
    },
    /// Another holder owns the database's cross-process lock.
    ///
    /// A file-backed database allows one writer at a time, so opening the same
    /// path twice — from another process or from another component of the same
    /// process — lands here. The condition is retryable once the holder
    /// releases its handle, which is why it carries its own code instead of
    /// masquerading as [`Self::Io`].
    Busy {
        /// Database path whose lock is held.
        path: String,
        /// Lock mode the caller asked for (`writer` or `reader`).
        mode: &'static str,
    },
    /// A commit's outcome is unknown: its frames may have reached durable
    /// storage, but the durability barrier or a later publication step failed
    /// before the result could be confirmed.
    ///
    /// The writer freezes on this error: further commits are refused with the
    /// same variant until recovery re-establishes the durable committed
    /// prefix, which may itself bring the unacknowledged transaction back.
    /// Distinct from [`Self::Io`] (the attempt landed nothing and the same
    /// commit may be retried), [`Self::Corrupt`] (the bytes on disk are damaged)
    /// and [`Self::Busy`] (another holder owns the lock).
    CommitUnconfirmed {
        /// Database path whose commit result is unconfirmed.
        path: String,
    },
    /// 分片与集群路径抛出的原始错误。
    ///
    /// 边界层（线服务、宿主 FFI）用它把执行与存储失败原样带出：诊断码、操作
    /// 类别与参数都由 [`cluster::Error`] 自己提供，不压成 [`Self::Protocol`]
    /// 或字符串。
    Shard(crate::cluster::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Corrupt(message) => write!(f, "corrupt database file: {message}"),
            Self::CorruptReason { reason, message } => write!(f, "corrupt database file ({reason}): {message}"),
            Self::SchemaConflict { expected, found } => {
                write!(f, "schema version conflict: expected {expected}, found {found}")
            }
            Self::UdfNotFound { name } => write!(f, "UDF not found: {name}"),
            Self::UdfArity { name, expected, got } => {
                write!(f, "UDF {name} arity mismatch: expected {expected} args, got {got}")
            }
            Self::Udf { name, message } => write!(f, "UDF {name}: {message}"),
            Self::Schema { message } => write!(f, "VOS schema: {message}"),
            Self::ObjectNotFound { hash_hex } => {
                write!(f, "object not found: {hash_hex}")
            }
            Self::ObjectCorrupt { message } => write!(f, "object corrupt: {message}"),
            Self::Unsupported(feature) => write!(f, "unsupported: {feature}"),
            Self::NativeCapabilityMissing { capability } => {
                write!(f, "host capability missing: {capability}")
            }
            Self::Protocol { message } => write!(f, "protocol: {message}"),
            Self::QueryBind { parameter, message } => {
                write!(f, "query bind `${parameter}: {message}")
            }
            Self::CasConflict { key } => write!(f, "CAS conflict on key {key}"),
            Self::TransactionConflict { expected, found } => {
                write!(f, "transaction conflict: durable state advanced to {found}, transaction based on {expected}")
            }
            Self::LeaseUnavailable { key } => write!(f, "lease unavailable on key {key}"),
            Self::FencingMismatch { key } => {
                write!(f, "fencing mismatch on key {key}")
            }
            Self::LeaseExpired { key } => write!(f, "lease expired on key {key}"),
            Self::UdfVersionMismatch { name, expected, got } => {
                write!(f, "UDF {name} version mismatch: expected {expected}, got {got}")
            }
            Self::QuotaExceeded { namespace } => {
                write!(f, "quota exceeded for namespace {namespace}")
            }
            Self::MemoryBudgetExceeded { limit_bytes, used_bytes, requested_bytes } => write!(
                f,
                "memory budget exceeded: limit {limit_bytes} bytes, used {used_bytes} bytes, requested {requested_bytes} bytes"
            ),
            Self::SessionClosed => write!(f, "session closed"),
            Self::AuthTokenInvalid { message } => write!(f, "auth: invalid token — {message}"),
            Self::AuthSessionExpired { message } => write!(f, "auth: session expired — {message}"),
            Self::AuthPrincipalNotFound { message } => write!(f, "auth: principal not found — {message}"),
            Self::AuthAnonymousRemoteDenied { message } => {
                write!(f, "auth: anonymous remote denied — {message}")
            }
            Self::AuthConfigMissing { message } => write!(f, "auth: config missing — {message}"),
            Self::AuthInsufficientPermission { required, frame } => {
                write!(f, "auth: insufficient permission — frame `{frame}` requires `{required}`")
            }
            Self::SchemaInvalidated { expected_fingerprint, current_fingerprint, schema_revision } => {
                write!(
                    f,
                    "schema invalidated at revision {schema_revision}: expected fingerprint `{expected_fingerprint}`, current `{current_fingerprint}`"
                )
            }
            Self::Remote { code, message } => write!(f, "{code}: {message}"),
            Self::Scalar { kind, message } => write!(f, "invalid {kind}: {message}"),
            Self::UniqueViolation { table, constraint, columns } => {
                write!(f, "unique constraint `{constraint}` violated on table `{table}` (columns: {})", columns.join(", "))
            }
            Self::Constraint { message, .. } => write!(f, "{message}"),
            Self::ResultFormat { column, kind } => {
                write!(f, "result format: column `{column}` carries `{kind}` values that the requested format cannot represent")
            }
            Self::VectorDimensionExceeded { dimension, max } => {
                write!(f, "vector dimension {dimension} exceeds host maximum {max} — split into multiple vectors or use object storage")
            }
            Self::Busy { path, mode } => {
                write!(f, "database busy: the {mode} lock on {path} is held by another holder")
            }
            Self::CommitUnconfirmed { path } => write!(
                f,
                "database commit unconfirmed on {path}: the result is unknown, writes stay frozen until recovery confirms the durable prefix"
            ),
            Self::Shard(error) => error.fmt(f),
        }
    }
}

impl Error {
    /// Stable diagnostic code for wire and host surfaces.
    ///
    /// Codes use dotted lowercase segments (`database.schema.invalid`) and stay
    /// stable across releases. Hosts and tests must branch on these codes and
    /// never on [`Display`](fmt::Display) text. A [`Self::Remote`] error reports
    /// the code from the peer unchanged.
    pub fn code(&self) -> &str {
        match self {
            Self::Io(_) => "database.io",
            Self::Corrupt(_) | Self::CorruptReason { .. } => "database.corrupt",
            Self::SchemaConflict { .. } => "database.schema.conflict",
            Self::UdfNotFound { .. } => "database.udf.not_found",
            Self::UdfArity { .. } => "database.udf.arity",
            Self::Udf { .. } => "database.udf.failed",
            Self::Schema { .. } => "database.schema.invalid",
            Self::ObjectNotFound { .. } => "database.object.not_found",
            Self::ObjectCorrupt { .. } => "database.object.corrupt",
            Self::Unsupported(_) => "database.unsupported",
            Self::NativeCapabilityMissing { .. } => "database.native_capability_missing",
            Self::Protocol { .. } => "database.protocol",
            Self::QueryBind { .. } => "database.query.bind",
            Self::CasConflict { .. } => "database.cas.conflict",
            Self::TransactionConflict { .. } => "database.transaction.conflict",
            Self::LeaseUnavailable { .. } => "database.lease.unavailable",
            Self::FencingMismatch { .. } => "database.fencing.mismatch",
            Self::LeaseExpired { .. } => "database.lease.expired",
            Self::UdfVersionMismatch { .. } => "database.udf.version_mismatch",
            Self::QuotaExceeded { .. } => "database.quota.exceeded",
            Self::MemoryBudgetExceeded { .. } => "database.memory.budget_exceeded",
            Self::SessionClosed => "database.session.closed",
            Self::AuthTokenInvalid { .. } => "database.auth.token_invalid",
            Self::AuthSessionExpired { .. } => "database.auth.session_expired",
            Self::AuthPrincipalNotFound { .. } => "database.auth.principal_not_found",
            Self::AuthAnonymousRemoteDenied { .. } => "database.auth.anonymous_remote_denied",
            Self::AuthConfigMissing { .. } => "database.auth.config_missing",
            Self::AuthInsufficientPermission { .. } => "database.auth.insufficient_permission",
            Self::SchemaInvalidated { .. } => "database.schema.invalidated",
            Self::Remote { code, .. } => code,
            Self::Scalar { .. } => "database.scalar.invalid",
            Self::UniqueViolation { .. } => "database.unique.violation",
            Self::Constraint { .. } => "database.constraint",
            Self::ResultFormat { .. } => "database.result.format",
            Self::VectorDimensionExceeded { .. } => "database.schema.vector_dimension_exceeded",
            Self::Busy { .. } => "database.busy",
            Self::CommitUnconfirmed { .. } => "database.commit_unconfirmed",
            Self::Shard(error) => error.code(),
        }
    }

    /// Whether the failure is contention for the database lock.
    ///
    /// Hosts retry [`Self::Busy`] after backoff and surface it as "busy" in the
    /// UI; every other code is a real failure. Branch on this instead of
    /// matching the display text.
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Busy { .. })
    }

    /// Whether a commit's durable outcome is still unconfirmed.
    ///
    /// The storage layer refuses further writes once it reports this, and the
    /// caller must run recovery before retrying: the unacknowledged transaction
    /// may already be part of the durable prefix. Branch on this instead of
    /// matching the display text or the [`Self::Io`] variant the failed
    /// durability barrier surfaced.
    pub fn is_commit_unconfirmed(&self) -> bool {
        matches!(self, Self::CommitUnconfirmed { .. })
    }

    /// Rebuild an equal error so one failure can be handed to several owners.
    ///
    /// `Error` cannot derive `Clone` because [`Self::Io`] carries a
    /// `std::io::Error`, which is itself not `Clone`. Fan-out sites (a group
    /// commit delivering one barrier outcome to every member) need a per-
    /// recipient value, so this method clones every variant's data faithfully
    /// and reconstructs an I/O failure from its kind and message — the kind and
    /// the display text survive; a custom `io::Error` payload does not. A
    /// [`Self::Shard`] error is reconstructed the same way through its own
    /// display text, which is all a second owner could observe from it anyway.
    pub fn clone_for_fanout(&self) -> Error {
        match self {
            Self::Io(error) => Self::Io(io::Error::new(error.kind(), error.to_string())),
            Self::Corrupt(message) => Self::Corrupt(message),
            Self::CorruptReason { reason, message } => Self::CorruptReason { reason: *reason, message },
            Self::SchemaConflict { expected, found } => Self::SchemaConflict { expected: *expected, found: *found },
            Self::UdfNotFound { name } => Self::UdfNotFound { name: name.clone() },
            Self::UdfArity { name, expected, got } => Self::UdfArity { name: name.clone(), expected: *expected, got: *got },
            Self::Udf { name, message } => Self::Udf { name: name.clone(), message: message.clone() },
            Self::Schema { message } => Self::Schema { message: message.clone() },
            Self::ObjectNotFound { hash_hex } => Self::ObjectNotFound { hash_hex: hash_hex.clone() },
            Self::ObjectCorrupt { message } => Self::ObjectCorrupt { message: message.clone() },
            Self::Unsupported(message) => Self::Unsupported(message),
            Self::NativeCapabilityMissing { capability } => Self::NativeCapabilityMissing { capability },
            Self::Protocol { message } => Self::Protocol { message: message.clone() },
            Self::QueryBind { parameter, message } => Self::QueryBind { parameter: parameter.clone(), message: message.clone() },
            Self::CasConflict { key } => Self::CasConflict { key: key.clone() },
            Self::TransactionConflict { expected, found } => Self::TransactionConflict { expected: *expected, found: *found },
            Self::LeaseUnavailable { key } => Self::LeaseUnavailable { key: key.clone() },
            Self::FencingMismatch { key } => Self::FencingMismatch { key: key.clone() },
            Self::LeaseExpired { key } => Self::LeaseExpired { key: key.clone() },
            Self::UdfVersionMismatch { name, expected, got } => Self::UdfVersionMismatch { name: name.clone(), expected: *expected, got: *got },
            Self::QuotaExceeded { namespace } => Self::QuotaExceeded { namespace: namespace.clone() },
            Self::MemoryBudgetExceeded { limit_bytes, used_bytes, requested_bytes } => {
                Self::MemoryBudgetExceeded { limit_bytes: *limit_bytes, used_bytes: *used_bytes, requested_bytes: *requested_bytes }
            }
            Self::SessionClosed => Self::SessionClosed,
            Self::AuthTokenInvalid { message } => Self::AuthTokenInvalid { message: message.clone() },
            Self::AuthSessionExpired { message } => Self::AuthSessionExpired { message: message.clone() },
            Self::AuthPrincipalNotFound { message } => Self::AuthPrincipalNotFound { message: message.clone() },
            Self::AuthAnonymousRemoteDenied { message } => Self::AuthAnonymousRemoteDenied { message: message.clone() },
            Self::AuthConfigMissing { message } => Self::AuthConfigMissing { message: message.clone() },
            Self::AuthInsufficientPermission { required, frame } => Self::AuthInsufficientPermission { required: required.clone(), frame: frame.clone() },
            Self::SchemaInvalidated { expected_fingerprint, current_fingerprint, schema_revision } => Self::SchemaInvalidated {
                expected_fingerprint: expected_fingerprint.clone(),
                current_fingerprint: current_fingerprint.clone(),
                schema_revision: *schema_revision,
            },
            Self::Remote { code, message } => Self::Remote { code: code.clone(), message: message.clone() },
            Self::Scalar { kind, message } => Self::Scalar { kind, message: message.clone() },
            Self::UniqueViolation { table, constraint, columns } => Self::UniqueViolation { table: table.clone(), constraint: constraint.clone(), columns: columns.clone() },
            Self::Constraint { kind, message } => Self::Constraint { kind, message },
            Self::ResultFormat { column, kind } => Self::ResultFormat { column: column.clone(), kind },
            Self::VectorDimensionExceeded { dimension, max } => Self::VectorDimensionExceeded { dimension: *dimension, max: *max },
            Self::Busy { path, mode } => Self::Busy { path: path.clone(), mode },
            Self::CommitUnconfirmed { path } => Self::CommitUnconfirmed { path: path.clone() },
            Self::Shard(error) => Self::Io(io::Error::new(io::ErrorKind::Other, error.to_string())),
        }
    }

    /// Stable diagnostic code rewritten under a product namespace.
    ///
    /// The facade keeps [`Self::code`] reporting `database.*`. A product host
    /// that ships this crate under another name (for example `yydb.*`) uses
    /// this method so its diagnostics stay distinguishable without forking the
    /// error set. An empty `product` leaves the code unchanged, and a
    /// [`Self::Remote`] error always reports the peer code verbatim.
    pub fn code_with_prefix(&self, product: &str) -> String {
        match self {
            Self::Remote { code, .. } => code.clone(),
            _ => {
                let code = self.code();
                if product.is_empty() {
                    return code.to_owned();
                }
                match code.strip_prefix("database") {
                    Some(rest) => format!("{product}{rest}"),
                    None => code.to_owned(),
                }
            }
        }
    }

    /// Machine-readable corruption reason when the variant carries one.
    ///
    /// Untyped [`Self::Corrupt`] errors predate classification and answer
    /// `None`. Decoders that know why the bytes were rejected use
    /// [`ReasonCode`] and answer `Some`.
    pub fn reason(&self) -> Option<ReasonCode> {
        match self {
            Self::CorruptReason { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    /// High-level operation category for diagnostic catalog routing.
    ///
    /// One of: `"io"` / `"schema"` / `"udf"` / `"object"` / `"cas"` /
    /// `"transaction"` / `"lease"` / `"fencing"` / `"protocol"` / `"session"` / `"auth"` /
    /// `"quota"` / `"unsupported"` / `"remote"`. Hosts use this to pick the right section
    /// of a locale catalog.
    pub fn operation(&self) -> &'static str {
        match self {
            Self::Io(_) => "io",
            Self::Corrupt(_) | Self::CorruptReason { .. } => "object",
            Self::SchemaConflict { .. } | Self::Schema { .. } => "schema",
            Self::UdfNotFound { .. } | Self::UdfArity { .. } | Self::Udf { .. } | Self::UdfVersionMismatch { .. } => "udf",
            Self::ObjectNotFound { .. } | Self::ObjectCorrupt { .. } => "object",
            Self::Unsupported(_) => "unsupported",
            Self::NativeCapabilityMissing { .. } => "unsupported",
            Self::Protocol { .. } => "protocol",
            Self::QueryBind { .. } => "query",
            Self::CasConflict { .. } => "cas",
            Self::TransactionConflict { .. } => "transaction",
            Self::LeaseUnavailable { .. } => "lease",
            Self::FencingMismatch { .. } => "fencing",
            Self::LeaseExpired { .. } => "lease",
            Self::QuotaExceeded { .. } | Self::MemoryBudgetExceeded { .. } => "quota",
            Self::SessionClosed => "session",
            Self::AuthTokenInvalid { .. }
            | Self::AuthSessionExpired { .. }
            | Self::AuthPrincipalNotFound { .. }
            | Self::AuthAnonymousRemoteDenied { .. }
            | Self::AuthConfigMissing { .. }
            | Self::AuthInsufficientPermission { .. } => "auth",
            Self::SchemaInvalidated { .. } => "query",
            Self::Scalar { .. } | Self::UniqueViolation { .. } | Self::Constraint { .. } => "query",
            Self::ResultFormat { .. } => "query",
            Self::VectorDimensionExceeded { .. } => "schema",
            Self::Busy { .. } => "io",
            Self::CommitUnconfirmed { .. } => "transaction",
            Self::Remote { .. } => "remote",
            Self::Shard(error) => error.operation(),
        }
    }

    /// Structured key/value pairs for diagnostic templating, if the variant
    /// carries machine-readable parameters.
    ///
    /// Example: [`Self::UdfArity`] returns `[("name", "…"), ("expected", "3"),
    /// ("got", "5")]`. Hosts pass these to `@vmz/diagnostic` as the `args` field.
    pub fn params(&self) -> Option<Vec<(&'static str, String)>> {
        let p: Vec<(&'static str, String)> = match self {
            Self::Io(_) | Self::Corrupt(_) | Self::Unsupported(_) | Self::SessionClosed => {
                return None;
            }
            Self::NativeCapabilityMissing { capability } => vec![("capability", (*capability).to_owned())],
            Self::CorruptReason { reason, message } => {
                vec![("reason", reason.as_str().to_owned()), ("detail", (*message).to_owned())]
            }
            Self::AuthTokenInvalid { message }
            | Self::AuthSessionExpired { message }
            | Self::AuthPrincipalNotFound { message }
            | Self::AuthAnonymousRemoteDenied { message }
            | Self::AuthConfigMissing { message } => vec![("detail", message.clone())],
            Self::AuthInsufficientPermission { required, frame } => {
                vec![("required", required.clone()), ("frame", frame.clone())]
            }
            Self::SchemaConflict { expected, found } => vec![("expected", expected.to_string()), ("found", found.to_string())],
            Self::UdfNotFound { name } | Self::Udf { name, .. } => {
                vec![("name", name.clone())]
            }
            Self::UdfArity { name, expected, got } => {
                vec![("name", name.clone()), ("expected", expected.to_string()), ("got", got.to_string())]
            }
            Self::Schema { message } => vec![("message", message.clone())],
            Self::ObjectNotFound { hash_hex } => vec![("hash", hash_hex.clone())],
            Self::ObjectCorrupt { message } => vec![("detail", message.clone())],
            Self::Protocol { message } => vec![("detail", message.clone())],
            Self::QueryBind { parameter, message } => vec![("parameter", parameter.clone()), ("detail", message.clone())],
            Self::CasConflict { key } => vec![("key", key.clone())],
            Self::TransactionConflict { expected, found } => {
                vec![("expected", expected.to_string()), ("found", found.to_string())]
            }
            Self::LeaseUnavailable { key } | Self::FencingMismatch { key } => {
                vec![("key", key.clone())]
            }
            Self::LeaseExpired { key } => vec![("key", key.clone())],
            Self::UdfVersionMismatch { name, expected, got } => {
                vec![("name", name.clone()), ("expected", expected.to_string()), ("got", got.to_string())]
            }
            Self::QuotaExceeded { namespace } => vec![("namespace", namespace.clone())],
            Self::MemoryBudgetExceeded { limit_bytes, used_bytes, requested_bytes } => vec![
                ("limit_bytes", limit_bytes.to_string()),
                ("used_bytes", used_bytes.to_string()),
                ("requested_bytes", requested_bytes.to_string()),
            ],
            Self::SchemaInvalidated { expected_fingerprint, current_fingerprint, schema_revision } => vec![
                ("expected_fingerprint", expected_fingerprint.clone()),
                ("current_fingerprint", current_fingerprint.clone()),
                ("schema_revision", schema_revision.to_string()),
            ],
            Self::Remote { code, message } => {
                vec![("code", code.clone()), ("message", message.clone())]
            }
            Self::Scalar { kind, message } => vec![("kind", (*kind).to_owned()), ("message", message.clone())],
            Self::UniqueViolation { table, constraint, columns } => {
                vec![("table", table.clone()), ("constraint", constraint.clone()), ("columns", columns.join(","))]
            }
            Self::Constraint { kind, message } => vec![("kind", (*kind).to_owned()), ("message", (*message).to_owned())],
            Self::ResultFormat { column, kind } => vec![("column", column.clone()), ("kind", (*kind).to_owned())],
            Self::VectorDimensionExceeded { dimension, max } => {
                vec![("dimension", dimension.to_string()), ("max", max.to_string())]
            }
            Self::Busy { path, mode } => vec![("path", path.clone()), ("mode", (*mode).to_owned())],
            Self::CommitUnconfirmed { path } => vec![("path", path.clone())],
            Self::Shard(error) => return error.params(),
        };
        Some(p)
    }

    /// Whether the caller may retry the same operation after backing off.
    ///
    /// `true` for transient failures (`Io`, `Busy`, `Protocol`,
    /// `LeaseUnavailable`, `LeaseExpired`). All other variants are non-retryable
    /// and require the caller to fix the underlying cause.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Io(_) | Self::Busy { .. } | Self::Protocol { .. } | Self::LeaseUnavailable { .. } | Self::LeaseExpired { .. })
            || matches!(self, Self::Shard(error) if error.retryable())
    }

    /// Encode the full diagnostic contract as a JSON object.
    ///
    /// Every boundary surface (N-API, WASM, wire) serializes this object so
    /// that the host side receives a machine-identifiable error with stable
    /// keys: `code`, `operation`, `retryable`, `message`, and `params`
    /// (when present). The `message` field carries the human-readable
    /// [`Display`](fmt::Display) text so hosts can render it immediately
    /// without further resolution.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(DiagnosticEnvelope::from_error(self)).expect("DiagnosticEnvelope serialize cannot fail")
    }

    /// Serialize as a JSON string (compact, no whitespace).
    pub fn to_diagnostic_json_string(&self) -> String {
        DiagnosticEnvelope::from_error(self).to_string()
    }
}

/// Monotonic commit counter returned from fenced batch commits.
pub type CommitSequence = u64;

/// Handle proving an active lease claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseToken {
    /// Frontier or work item key under lease.
    pub key: String,
    /// Worker that holds the claim.
    pub worker_id: String,
    /// Monotonic fencing token assigned at claim time.
    pub fencing_token: u64,
    /// Wall-clock expiry in milliseconds since UNIX epoch.
    pub lease_until: u64,
}

/// `claim_lease` 的前置条件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseExpectation {
    /// Key has no active claim or the prior claim expired.
    AbsentOrExpired,
    /// Key is in the queued state.
    Queued,
}

/// Per-key version counter returned from TTL writes.
pub type RecordVersion = u64;

/// Namespace byte and record limits with an eviction policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceQuota {
    /// Maximum total payload bytes under the namespace prefix.
    pub max_bytes: u64,
    /// Maximum record count under the namespace prefix.
    pub max_records: u64,
    /// How to choose victims when limits are exceeded.
    pub eviction_policy: EvictionPolicy,
}

/// Eviction strategy for namespace quota enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvictionPolicy {
    /// Evict the least recently touched record first.
    Lru,
    /// Evict the soonest-expiring TTL record first.
    TtlFirst,
}

/// Observed usage for a namespace prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NamespaceStats {
    /// Total bytes stored under the prefix.
    pub bytes_used: u64,
    /// Number of records under the prefix.
    pub records_used: u64,
}

/// Upper bound for a single eviction pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvictBudget {
    /// Maximum records to evict in one call.
    pub max_records: usize,
}

/// Severity for a [`DoctorIssue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DoctorSeverity {
    /// Non-fatal inconsistency or lag.
    Warn,
    /// Data or contract violation.
    Error,
}

/// One consistency finding from [`DoctorReport`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DoctorIssue {
    /// How severe the finding is.
    pub severity: DoctorSeverity,
    /// Stable diagnostic code such as `database.doctor.half_batch`.
    pub code: String,
    /// Human-readable detail.
    pub message: String,
    /// Optional record key hint.
    pub key_hint: Option<String>,
}

/// Per-namespace usage included in [`DoctorReport`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DoctorNamespaceStats {
    /// Namespace prefix.
    pub prefix: String,
    /// Records under the prefix.
    pub record_count: u64,
    /// Payload bytes under the prefix.
    pub bytes_used: u64,
    /// Referenced CAS payload bytes.
    pub object_bytes: u64,
    /// Configured byte quota, if any.
    pub quota_max_bytes: Option<u64>,
    /// TTL records past expiry but not yet evicted.
    pub ttl_expired_pending: u64,
}

/// Read-only consistency report from `Connection::doctor`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DoctorReport {
    /// Filesystem path when file-backed.
    pub file_path: Option<String>,
    /// Latest committed sequence number.
    pub last_commit_sequence: u64,
    /// Sequence folded into the main file at last checkpoint.
    pub last_checkpoint_sequence: u64,
    /// Commits not yet checkpointed.
    pub checkpoint_lag_records: u64,
    /// Uncheckpointed WAL bytes when in WAL mode.
    pub wal_bytes_uncheckpointed: u64,
    /// CAS objects without metadata references.
    pub orphan_object_count: u64,
    /// Namespace usage snapshots.
    pub namespaces: Vec<DoctorNamespaceStats>,
    /// Findings requiring attention.
    pub issues: Vec<DoctorIssue>,
}

/// Summary of CAS objects removed by orphan reclamation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ReclaimReport {
    /// Objects deleted from the store.
    pub reclaimed_objects: u64,
}

/// 一次压缩通过的摘要（checkpoint + 安全孤儿回收）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct CompactReport {
    /// Whether WAL was folded into the main file.
    pub checkpointed: bool,
    /// Orphan blobs removed during the pass.
    pub orphans_reclaimed: u64,
}

/// Summary of keys removed by TTL or quota eviction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EvictReport {
    /// Records removed.
    pub evicted_records: u64,
    /// Payload bytes removed.
    pub evicted_bytes: u64,
}

/// How to release a lease after work finishes or fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseOutcome {
    /// Return the item to the queued state.
    Requeue,
    /// Schedule a retry at a future timestamp.
    RetryAt {
        /// Milliseconds since UNIX epoch.
        when: u64,
    },
    /// Mark the item failed with a reason string.
    Failed {
        /// Human-readable failure reason.
        reason: String,
    },
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Shard(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// 分片与集群错误保留结构进入统一错误面，供线协议与宿主边界原样带出。
impl From<cluster::Error> for Error {
    fn from(error: cluster::Error) -> Self {
        Self::Shard(error)
    }
}

/// 分布式分片、fencing、目录 schema 与运维合同。
pub mod cluster;

mod hex;
mod object;
/// 过渡：正式合同见 `database_udf`。
pub mod udf;
mod value;

pub use object::*;
pub use value::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_keeps_the_database_namespace() {
        assert_eq!(Error::Corrupt("broken").code(), "database.corrupt");
    }

    #[test]
    fn code_with_prefix_rewrites_the_product_namespace() {
        assert_eq!(Error::Corrupt("broken").code_with_prefix("yydb"), "yydb.corrupt");
        assert_eq!(Error::SessionClosed.code_with_prefix("yydb"), "yydb.session.closed");
        assert_eq!(Error::Corrupt("broken").code_with_prefix(""), "database.corrupt");
    }

    #[test]
    fn remote_codes_are_never_rewritten() {
        let remote = Error::Remote { code: "yydb.session.closed".to_owned(), message: "closed".to_owned() };
        assert_eq!(remote.code_with_prefix("postgres"), "yydb.session.closed");
    }

    #[test]
    fn structured_corruption_exposes_a_reason() {
        let error = Error::CorruptReason { reason: ReasonCode::ChecksumMismatch, message: "bad checksum" };
        assert_eq!(error.reason(), Some(ReasonCode::ChecksumMismatch));
        assert_eq!(error.code(), "database.corrupt");
        assert!(Error::Corrupt("broken").reason().is_none());
    }

    /// Fan-out fidelity: every variant keeps its shape and data; the two
    /// variants that carry a non-`Clone` payload reconstruct kind + message.
    #[test]
    fn clone_for_fanout_preserves_variants() {
        let conflict = Error::TransactionConflict { expected: 3, found: 7 };
        assert!(matches!(conflict.clone_for_fanout(), Error::TransactionConflict { expected: 3, found: 7 }));
        let unconfirmed = Error::CommitUnconfirmed { path: "db/main.yydx".into() };
        assert!(unconfirmed.clone_for_fanout().is_commit_unconfirmed());
        let busy = Error::Busy { path: "db".into(), mode: "commit-queue" };
        let cloned = busy.clone_for_fanout();
        assert!(matches!(&cloned, Error::Busy { path, mode } if path == "db" && *mode == "commit-queue"));
        assert_eq!(cloned.to_string(), busy.to_string());
        let violation = Error::UniqueViolation { table: "Uq".into(), constraint: "Uq_email_key".into(), columns: vec!["email".into()] };
        assert!(matches!(violation.clone_for_fanout(), Error::UniqueViolation { ref table, .. } if table == "Uq"));
        let io = Error::Io(io::Error::new(io::ErrorKind::NotFound, "gone"));
        let cloned = io.clone_for_fanout();
        assert!(matches!(&cloned, Error::Io(inner) if inner.kind() == io::ErrorKind::NotFound));
        assert_eq!(cloned.to_string(), io.to_string());
        assert_eq!(cloned.code(), "database.io");
    }
}
