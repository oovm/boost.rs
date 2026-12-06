//! `yydb` 是嵌入式 YYDB 的产品作者面。
//!
//! 进程内资源、事务、读视图、结果与错误由 [`in_process`] 提供；远程 YY
//! 客户端位于 [`client`]，运行期测量位于 [`diagnostics`]。内部查询、执行、
//! 存储、集群、线协议和服务能力不从本模块整包转发。
//!
//! 内部执行路径不属于产品 API：
//!
//! ```compile_fail
//! use yydb::execution::Connection;
//! ```

#![warn(missing_docs)]

/// 进程内 YYDB 句柄、事务、读视图与原生值边界。
pub mod in_process;
/// 原生值、结果列与 schema 身份视图。
pub mod types;

/// 显式 JSON 导入导出与宿主适配边界。
pub mod json;

/// YY 线协议远程客户端。
pub mod client {
    pub use yydb_client::*;
}

/// 产品运行期诊断与发布计数。
pub mod diagnostics {
    pub use database_storage::local::publish::publish_runtime_snapshot;
    pub use database_storage::local::{PublishStats, WalWriteStats};
}

pub use database_types::{Error as DatabaseError, Value};
pub use in_process::*;
pub use types::{ColumnView, ResultSet, SchemaView, TypeView};
