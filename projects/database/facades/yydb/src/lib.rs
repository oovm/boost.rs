//! `yydb` 门面：嵌入式 YYDB 的产品作者面。
//!
//! 下游绑定（N-API / PyO3 / WASM）只持有本门面的资源句柄并做宿主类型映射,
//! 不在绑定内实现数据库语义。能力按直接向下依赖的能力 crate 再导出,
//! 进程内读写走 [`in_process`]，远程客户端经 [`client`]（即 `yydb-client`）提供。

#![warn(missing_docs)]

/// 进程内 YYDB 门面：同进程宿主不开 TCP，直接读写 `.yydx`。
pub mod in_process;

/// 远程客户端门面。
pub mod client {
    pub use yydb_client::*;
}

/// 共享值、标识与基础合同。
pub mod types {
    pub use database_types::*;
}

/// 作者面 / 查询语言 / 命令输入。
pub mod input {
    pub use database_input::*;
}

/// 绑定、计划验证与结果描述。
pub mod query {
    pub use database_query::*;
}

/// 连接、游标、算子、写入与事务协调。
pub mod execution {
    pub use database_execution::*;
}

/// UDF 合同、注册表与调用运行时。
pub mod udf {
    pub use database_udf::*;
}

/// 磁盘字节布局。
pub mod formats {
    pub use database_formats::*;
}

/// 读写、锁、快照、恢复与对象存储。
pub mod storage {
    pub use database_storage::*;
}

/// 分片、路由、复制与分布式编排。
pub mod cluster {
    pub use database_cluster::*;
}

/// 线协议编解码与握手（按技术协议分化，不按产品品牌）。
pub mod protocol {
    pub use database_protocol::*;

    /// 共享 YY 线协议（嵌入式与分布式同一套；仅 magic / URI 头不同）。
    pub mod yy {
        pub use database_protocol_yy::*;
    }

    /// MySQL 线协议。
    pub mod mysql {
        pub use database_protocol_mysql::*;
    }

    /// PostgreSQL 线协议。
    pub mod pgsql {
        pub use database_protocol_pgsql::*;
    }

    /// Redis RESP 线协议。
    pub mod redis {
        pub use database_protocol_redis::*;
    }

    /// MongoDB BSON / OP_MSG 线协议。
    pub mod mongo {
        pub use database_protocol_mongo::*;
    }
}

/// 服务会话与请求分派。
pub mod server {
    pub use database_server::*;
}

/// 外部 PostgreSQL 源到本地引擎的表结构与数据迁移。
pub mod migration {
    pub use database_migration::*;
}

/// 测试与基准判定协议：语料身份、已知差异记录与报告信封。
pub mod harness {
    pub use database_harness::*;
}

/// 文件对象与 schema 合同（对象 API 的描述符与读取窗口类型）。
pub mod schema {
    pub use schema_types::*;
}

pub use in_process::*;
