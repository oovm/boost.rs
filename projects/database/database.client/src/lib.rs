//! `database-client`：连接、认证、请求/响应传输与结果读取。
#![warn(missing_docs)]

/// MongoDB 方言客户端。
#[cfg(feature = "mongo")]
pub mod mongo;
/// MySQL 方言客户端。
#[cfg(feature = "mysql")]
pub mod mysql;
/// PostgreSQL 方言客户端。
#[cfg(feature = "pgsql")]
pub mod pgsql;
/// Redis 方言客户端。
#[cfg(feature = "redis")]
pub mod redis;

/// 共享 YY 远端客户端（嵌入式 / 分布式只差端点 magic / URI）。
#[cfg(feature = "yy")]
pub mod yy;
