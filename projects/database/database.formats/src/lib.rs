//! `database-formats`：磁盘字节布局，YY 家族按文件后缀分模块，SQLite format-3 单列。
#![warn(missing_docs)]

/// Mongo 集合/索引 catalog 记录与 oplog 条目编码。
#[cfg(feature = "mongo")]
pub mod mongo;
/// SQLite format-3 只读解析。
pub mod sqlite;
/// YY 家族格式编解码（`.yydb` / `.yydx` / WAL / `-shm` / `.yyds` / `.yykv`）。
pub mod yy;

/// Resolved VOS contract carried by `.yyds` catalogs.
pub use schema_types::ResolvedContract;
