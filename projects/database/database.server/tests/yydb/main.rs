//! YY wire 服务端 smoke。
//!
//! 认证、授权与绑定策略的详细矩阵在下游 `yydb-conformance`。

mod remote_client;
mod session_txn;
mod tcp_roundtrip;
