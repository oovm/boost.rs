//! YYDB 进程内门面：`EmbedDb`。
//!
//! 远端形态（`database-client` 的 `yy::Client`）走 `yydb serve` 的 TCP 线协议；
//! 本 crate 面向**同进程宿主**（桌面壳的 runtime、测试、CLI），直接复用
//! `database-execution` 的 [`Connection`]，因此 schema、查询语义与 `.yydx`
//! 落盘布局与远端完全一致，不需要第二套存储实现。
//!
//! 宿主只通过 [`EmbedDb`] 拿 JSON 进出：参数是 `serde_json::Map`，查询结果是
//! 行对象数组。带宽度/时标语义的值沿用 `database-types` 的 tagged JSON 形态
//! （`$database` 成员），避免 64 位整数与时间在 JSON 边界被降精度。
//!
//! # 一个路径只允许一个持有者
//!
//! 文件库是单写者：一个 `.yydx` 句柄持有排他锁，直到最后一个句柄释放。所以
//! **同一进程里第二次打开同一路径会失败**，错误码是 `database.busy`
//! （[`EmbedError::Database`] 包装的 [`database_types::Error::Busy`]），可以用
//! `Error::is_busy` 判定并按退避重试。
//!
//! 一个宿主里有多个组件都要读写同一个库时，用 [`EmbedDb::open_shared`]：它按
//! 规范化路径复用同一个 [`Arc<EmbedDb>`]，所有组件共享一个连接，不会再撞锁。
//! 直接重复调用 [`EmbedDb::open`] 只会拿到 `database.busy`。
//!
//! 还需要注意：句柄存活期间锁一直被持有。**不要在持有 `AccountStore` 之类的
//! 句柄时跨网络调用**，也不要让两个 helper 各自在内部开库而外层还握着句柄——
//! 这正是共享入口要解决的问题。
//!
//! # 事务归句柄（§17）
//!
//! 根句柄没有事务槽：[`EmbedDb::read`] 取得钉住已提交版本的 [`EmbedView`]，
//! [`EmbedDb::begin_write`] 取得独立的 [`EmbedTxn`] 写事务。事务的暂存写只对
//! 自己的句柄可见，同库的读者与别的事务互不阻塞；`commit` / `rollback`
//! 消费句柄，直接丢弃即回收未提交的变更。多笔事务并行准备，由引擎的提交
//! 协调器按可串行化规则排序提交。[`EmbedDb::transaction`] 是闭包式快捷入口，
//! [`JsonWrite`] 让同一批读写代码同时跑在根句柄与事务句柄上。
//!
//! # 身份 + 序号：宿主缓存协议（§17.2）
//!
//! 每个库有一个写进文件头、之后不随内容与重开变化的数据库身份
//! （[`EmbedDb::identity`]），每次提交推进一个提交序号。[`EmbedDb::read`]
//! 取得的 [`EmbedView`] 同时钉住这两者：[`EmbedView::query_versioned`]
//! 让每批查询结果自带
//! `(identity, sequence)` 版本戳，宿主不需要（也不应该）从别处拼装版本号，
//! 从根上杜绝结果与版本来自不同库或不同时刻的错配。
//!
//! 缓存侧的发布规则只有一条：先比身份，再比序号。身份不同的结果属于不同
//! 的库，永不互相覆盖；身份相同时，只有序号严格大于缓存中已发布序号的结果
//! 才允许写入。这样并发或乱序到达的响应里，迟到的旧结果会被判定为过期而
//! 丢弃，新结果不会被旧响应覆盖——即使它来自更早发出的请求。身份在建库时
//! 随机生成并写进页头，跨库互不相同，重开与改名都不变。
//!
//! 同一视图内多次查询与分页共用同一序号（[`EmbedView::sequence`]），宿主
//! 可以把多页结果安全地归到同一个版本戳下；要追新数据就重新
//! [`EmbedDb::read`] 取新视图，新视图在他人提交后序号必然前进。

#![warn(missing_docs)]

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
};

use database_execution::engine::{Connection, QueryRow, ReadView, WriteTxn, catalog::RenameMap};
use database_types::{Error as DbError, Value, scalar};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

pub use database_execution::engine::ReadProfile;
pub use database_storage::local::publish::{PUBLISH_SPOTS, publish_runtime_snapshot, set_publish_runtime_enabled};

/// One live handle registered for a canonical database path.
///
/// `live` keeps the entry observable for exactly as long as its owner holds the
/// handle: the owner owns a strong `Arc`, the registry only a `Weak`. Entries
/// whose strong count dropped are pruned on the next open, so a closed database
/// can be reopened without any explicit deregistration.
struct OpenEntry {
    live: Weak<()>,
    /// Present when the handle was created through [`EmbedDb::open_shared`].
    shared: Option<Weak<EmbedDb>>,
}

/// Process-wide ownership table keyed by canonical path.
static OPEN: LazyLock<Mutex<HashMap<PathBuf, OpenEntry>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Canonical key for an open path, tolerating a file that does not exist yet.
fn open_key(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    match parent.canonicalize() {
        Ok(parent) => path.file_name().map(|name| parent.join(name)).unwrap_or(parent),
        Err(_) => path.to_path_buf(),
    }
}

/// Drop registry entries whose owner released the handle.
fn prune_open(map: &mut HashMap<PathBuf, OpenEntry>) {
    map.retain(|_, entry| entry.live.strong_count() > 0);
}

/// Build the contention error a second open reports.
fn already_open(key: &Path) -> EmbedError {
    EmbedError::Database(DbError::Busy { path: key.display().to_string(), mode: "writer" })
}

/// 嵌入库失败分类。
#[derive(Debug, thiserror::Error)]
pub enum EmbedError {
    /// 底层引擎错误（schema、约束、IO、事务）。
    #[error("database error: {0}")]
    Database(#[from] DbError),
    /// 参数里的 JSON 形状超出了 VOS 绑定支持的范围。
    #[error("unsupported json value: {0}")]
    UnsupportedJson(String),
}

/// 嵌入库结果别名。
pub type Result<T = ()> = std::result::Result<T, EmbedError>;

/// 进程内 YYDB 句柄。
///
/// 一个 [`EmbedDb`] 对应一个应用自己的 `.yydx` 主文件；宿主按应用隔离实例，
/// 不要把多个应用的记录写进同一个库。
pub struct EmbedDb {
    conn: Connection,
    /// Stable identity of the durable database image, taken at open (§17.2).
    identity: [u8; 16],
    /// Keeps this handle's registry entry observable for its whole lifetime.
    _live: Arc<()>,
}

impl std::fmt::Debug for EmbedDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbedDb").finish_non_exhaustive()
    }
}

/// 共享根句柄的 JSON 读写入口：`Arc` 直接实现 [`JsonWrite`]。
///
/// 宿主普遍把根句柄放在 `Arc` 后面。引擎的写路径内部自带提交协调锁，
/// 读路径无锁，因此按引用借用即可执行读写；剖析路径与根句柄走同一入口。
impl JsonWrite for Arc<EmbedDb> {
    fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        EmbedDb::execute(self, source, params)
    }

    fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        EmbedDb::query(self, source, params)
    }

    fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)> {
        EmbedDb::query_profiled(self, source, params)
    }

    fn as_root(&self) -> Option<&EmbedDb> {
        Some(self)
    }

    fn begin_write(&self) -> Result<EmbedTxn> {
        EmbedDb::begin_write(self)
    }
}

impl EmbedDb {
    /// 打开（或创建）`path` 指向的 `.yydx` 主文件。
    ///
    /// 扩展名必须是 `yydx`：大对象随同落在同级 `<stem>-objects/` 目录。
    ///
    /// 一个进程里同一路径只能有一个持有者。路径已经被打开时返回
    /// `database.busy`，而不是让第二次 `open` 撞上底层的排他锁；需要用同一个库
    /// 的多个组件请改用 [`Self::open_shared`]。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let key = open_key(path);
        let mut map = OPEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_open(&mut map);
        if map.contains_key(&key) {
            return Err(already_open(&key));
        }
        // Reserve the key before creating the connection so a racing open in
        // another thread sees a live entry instead of competing for the lock.
        let live = Arc::new(());
        map.insert(key.clone(), OpenEntry { live: Arc::downgrade(&live), shared: None });
        match Connection::open_yydx(path)
            .map_err(EmbedError::Database)
            .and_then(|conn| conn.database_id().map(|identity| (conn, identity)).map_err(EmbedError::Database))
        {
            Ok((conn, identity)) => Ok(Self { conn, identity, _live: live }),
            Err(error) => {
                map.remove(&key);
                Err(error)
            }
        }
    }

    /// 打开（或复用）`path` 的进程内共享句柄。
    ///
    /// 同一个规范化路径第一次调用会创建连接，之后返回同一个 [`Arc`]；宿主各组件
    /// 因此共用一份连接与一把锁，不会再出现「A 持句柄、B 再开一次」的
    /// `database.busy`。最后一个 [`Arc`] 释放时连接关闭，下一次调用重新打开。
    ///
    /// 路径已经被 [`Self::open`] 独占时返回 `database.busy`。
    pub fn open_shared(path: impl AsRef<Path>) -> Result<Arc<Self>> {
        let path = path.as_ref();
        let key = open_key(path);
        let mut map = OPEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_open(&mut map);
        if let Some(entry) = map.get(&key) {
            if let Some(shared) = entry.shared.as_ref().and_then(Weak::upgrade) {
                return Ok(shared);
            }
            return Err(already_open(&key));
        }
        let conn = Connection::open_yydx(path)?;
        let identity = conn.database_id()?;
        let live = Arc::new(());
        let db = Arc::new(Self { conn, identity, _live: live.clone() });
        map.insert(key, OpenEntry { live: Arc::downgrade(&live), shared: Some(Arc::downgrade(&db)) });
        Ok(db)
    }

    /// 打开一个私有内存库（测试与一次性计算用，进程退出即丢）。
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let identity = conn.database_id()?;
        Ok(Self { conn, identity, _live: Arc::new(()) })
    }

    /// 本库的持久数据库身份（§17.2）。
    ///
    /// 取自主文件页头的 `database_id`：建库时随机生成，之后不随内容、重开或
    /// 改名变化，跨库互不相同。宿主把它与 [`EmbedView::sequence`] 一起作为
    /// 缓存版本戳：身份相同才比较序号，旧序号的结果永不覆盖新序号。
    /// 内存库沿用引擎为进程内库分配的固定身份。
    pub fn identity(&self) -> [u8; 16] {
        self.identity
    }

    /// 确保 schema 与 `document`（VOS 文档）一致；重复调用必须幂等。
    pub fn ensure_schema(&self, document: &str) -> Result<()> {
        self.conn.ensure_schema(document)?;
        Ok(())
    }

    /// 当前持久化的 VOS schema 文档；空库返回 `None`。
    pub fn schema_document(&self) -> Result<Option<String>> {
        Ok(self.conn.schema()?.map(|schema| schema.document))
    }

    /// 以新的 VOS 文档推进 schema 版本，保留既有类型与字段身份。
    ///
    /// 文档必须包含全部既有表：`migrate_schema` 只演进，不删除未列出的定义。
    /// 新库请先 [`Self::ensure_schema`]。
    pub fn migrate_schema(&self, document: &str) -> Result<()> {
        self.conn.migrate_schema(document, &RenameMap::default())?;
        Ok(())
    }

    /// 当前 schema 修订号；空库返回 `None`。
    pub fn schema_version(&self) -> Result<Option<u32>> {
        Ok(self.conn.schema_version()?)
    }

    /// 执行一条只读 VOS 查询，返回行对象数组。
    pub fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        let named = bind(params)?;
        let rows: Vec<QueryRow> = self.conn.query_vos_with_params(source, &named)?;
        Ok(rows.iter().map(row_to_json).collect())
    }

    /// 执行一条只读 VOS 查询，并附带这次执行的逐阶段剖析数据。
    ///
    /// 诊断专用路径：引擎只在这里启动计时器，普通 [`Self::query`] 不付任何
    /// 计时成本。行数据与 `query` 完全一致；`profile` 给出 bind、元数据读取、
    /// schema 漂移检查、窗口规划、分页读取与执行（扫描/过滤/投影/排序）各阶段
    /// 的纳秒数与行计数，宿主据此把慢查询归因到具体阶段。
    pub fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)> {
        let named = bind(params)?;
        let stmt = self.conn.prepare_vos(source)?;
        // 声明槽位按 index 升序；把命名参数摆成有序值，走带计时的执行入口。
        let mut values: Vec<Value> = Vec::with_capacity(stmt.parameters.len());
        for parameter in &stmt.parameters {
            let value = named.get(&parameter.name).ok_or_else(|| EmbedError::UnsupportedJson(format!("缺少参数 `${}`", parameter.name)))?;
            values.push(value.clone());
        }
        if let Some(extra) = named.keys().find(|key| !stmt.parameters.iter().any(|parameter| parameter.name == **key)) {
            return Err(EmbedError::UnsupportedJson(format!("多余参数 `${extra}`")));
        }
        let mut profile = ReadProfile::default();
        let rows = self.conn.query_prepared_ordered_profiled(&stmt, &values, &mut profile)?;
        Ok((rows.iter().map(row_to_json).collect(), profile))
    }

    /// 执行一条 VOS 写语句（`insert` / `update` / `delete` / 迁移脚本）。
    pub fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        let named = bind(params)?;
        self.conn.execute_vos_write_with_params(source, &named)?;
        Ok(())
    }

    /// 取得一个已提交版本的读视图（§17.2）。
    ///
    /// 视图绑定打开时的提交序号与数据库身份：多次查询与分页共用同一个
    /// [`EmbedView`]，[`EmbedView::query_versioned`] 把「身份 + 序号」随结果
    /// 一起返回，宿主用它给缓存排序，迟到的旧响应不会覆盖新结果。
    /// 读不等待任何写：视图的读取不走提交锁。
    pub fn read(&self) -> Result<EmbedView> {
        Ok(EmbedView { view: self.conn.read_view()?, identity: self.identity })
    }

    /// 打开一个显式写事务句柄（§17.2）。
    ///
    /// 事务的私有暂存写只对句柄可见：同库的其他读与写事务都不受影响，多笔
    /// 事务可并行准备，由提交协调器按可串行化规则排序提交。`commit` 与
    /// `rollback` 消费句柄；直接丢弃句柄回收尚未接单的私有变更。
    pub fn begin_write(&self) -> Result<EmbedTxn> {
        Ok(EmbedTxn { txn: std::cell::RefCell::new(self.conn.begin_write()?) })
    }

    /// 在一个事务里运行 `body`：期间的多条写合并成一次提交、一次落盘。
    ///
    /// 每条独立的 [`Self::execute`] 都会走一遍完整发布（写临时文件、fsync、
    /// 原子替换），实测单行写约九成耗时花在这一步。凡是"一条主记录加若干
    /// 子行"这类多语句写，都应放进事务，让持久化只发生一次。`body` 出错、
    /// panic 或主动取消即回滚，期间的写全部作废；事务内的读写对 `body`
    /// 可见，但同库的其他读者读不到。提交冲突返回
    /// [`database_types::Error::TransactionConflict`]，调用方用新事务重试。
    pub fn transaction<T>(&self, body: impl FnOnce(&EmbedTxn) -> Result<T>) -> Result<T> {
        let txn = self.begin_write()?;
        let output = match body(&txn) {
            Ok(value) => value,
            Err(error) => {
                txn.rollback();
                return Err(error);
            }
        };
        txn.commit()?;
        Ok(output)
    }

    /// 写入一个原始 KV 记录（不经 schema；供宿主内部状态使用）。
    pub fn put_raw(&self, key: &str, bytes: &[u8]) -> Result<()> {
        self.conn.put(key, bytes)?;
        Ok(())
    }

    /// 写入一个在 `ttl` 后可见的记录。过期判定走连接的快照时钟（§17.2）：
    /// deadline 由写入时刻（root 即时钟）加 `ttl` 得出。
    pub fn put_with_ttl(&self, key: &str, bytes: &[u8], ttl: std::time::Duration) -> Result<()> {
        self.conn.put_with_ttl(key, bytes, ttl)?;
        Ok(())
    }

    /// 读取一个原始 KV 记录。
    pub fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.conn.get(key)?)
    }

    /// 累计发布计数器（WAL 帧、耐久屏障、shm 镜像）。测量面：读它不改变行为。
    pub fn publish_stats(&self) -> Option<database_storage::local::PublishStats> {
        self.conn.publish_stats()
    }

    /// 设置 WAL 字节预算：已确认提交后未折叠 WAL 超过预算即同步触发 checkpoint
    /// 折叠（§17.5.2 WAL 增长预算）。折叠失败不会反转已确认提交。内存库无日志，
    /// 忽略此设置。
    pub fn set_wal_budget(&self, bytes: u64) {
        self.conn.set_wal_budget(bytes);
    }

    /// 当前存活的钉住读视图数量（§17.6 WP3 长读可观测）。宿主用这个计数与
    /// [`Self::oldest_read_sequence`] 判断长读是否超预算；取消读仍由调用方
    /// 负责（§17.2）。
    pub fn read_view_count(&self) -> usize {
        self.conn.read_view_count()
    }

    /// 最老存活读视图的提交序号；与最新序号的差距就是长读钉住的版本距离。
    pub fn oldest_read_sequence(&self) -> Option<u64> {
        self.conn.oldest_read_sequence()
    }

    /// 设置长读版本距离预算（§17.3）。默认 `None`：长读可观测但不设限。
    /// 设定后，落后提交头超过 `max_distance` 个序号的存活读视图，其下一次
    /// 访问被显式终止（`Busy{mode:"read-view-budget"}`），绝不静默换到新
    /// 快照；句柄释放即解除钉住，版本保留随存活视图有界。预算不再靠强制
    /// 折叠 WAL 维持。
    pub fn set_read_view_budget(&self, max_distance: Option<u64>) {
        self.conn.set_read_view_budget(max_distance);
    }

    /// 当前长读版本距离预算。
    pub fn read_view_budget(&self) -> Option<u64> {
        self.conn.read_view_budget()
    }

    /// 把已耐久的 WAL 帧折叠进主文件（维护动作；不影响钉住视图的可读性）。
    pub fn checkpoint(&self) -> Result {
        self.conn.checkpoint().map_err(EmbedError::Database)
    }

    /// 替换记录可见性时钟（毫秒）。仅测量夹具：测试装确定性假钟并显式推进，
    /// 彻底消除对 sleep 裕量的依赖。默认墙钟毫秒；租约校验不受影响（运维锁
    /// 恒读系统时钟）。已钉住的视图/事务快照保留各自钉住的时刻。
    #[doc(hidden)]
    pub fn set_clock_for_test(&self, clock: impl Fn() -> u64 + Send + Sync + 'static) {
        self.conn.set_clock_for_test(clock);
    }

    /// 未折叠 WAL 的磁盘字节数（内存库恒为 0）。
    #[doc(hidden)]
    pub fn wal_bytes(&self) -> u64 {
        self.conn.wal_bytes()
    }

    /// 唯一键缓存的累计探测计数 `(hits, misses)`。仅测量面。
    #[doc(hidden)]
    pub fn unique_index_stats(&self) -> (u64, u64) {
        let stats = self.conn.unique_index_stats();
        (stats.hits, stats.misses)
    }

    /// 存储句柄是否因「提交结果不明」而冻结：冻结期间写入一律返回
    /// [`database_types::Error::CommitUnconfirmed`]，直到 [`Self::recover_storage`]
    /// 重建耐久已提交前缀（§17.5.2）。
    pub fn is_storage_frozen(&self) -> bool {
        self.conn.is_storage_frozen()
    }

    /// 恢复耐久已提交前缀并解除冻结（见 [`Self::is_storage_frozen`]）。
    pub fn recover_storage(&self) -> Result<()> {
        self.conn.recover_storage()?;
        Ok(())
    }

    /// 切换日志模式。`Wal` 启用每笔独立提交帧、组屏障与 `-shm` 镜像（§17.5.1）；
    /// `Delete` 回到单文件直写。内存库恒为 `Delete`，切换是空操作。
    pub fn set_journal_mode(&self, mode: database_execution::engine::JournalMode) -> Result<()> {
        self.conn.set_journal_mode(mode)?;
        Ok(())
    }

    /// 让接下来 `count` 次耐久屏障失败。仅测量夹具。
    #[doc(hidden)]
    pub fn test_fail_next_publish_syncs(&self, count: usize) {
        self.conn.test_fail_next_publish_syncs(count);
    }

    /// 让每次耐久屏障延迟 `ms` 毫秒。仅测量夹具：用于把组屏障窗口撑开，
    /// 观察后到的提交进入同一组。
    #[doc(hidden)]
    pub fn test_set_publish_sync_delay(&self, ms: u64) {
        self.conn.test_set_publish_sync_delay(ms);
    }
}

/// 根句柄与事务句柄共有的 JSON 读写入口。
///
/// 宿主把同一段读写代码跑在自动提交的根上或暂存的事务里，只需换接收者，
/// 不需要复制查询文本。事务侧的写要等提交才耐久。
///
/// 接收者是共享引用：根句柄的写走引擎自动提交（内部自带提交协调锁），
/// 事务句柄的写靠内部可变缓冲暂存。
pub trait JsonWrite {
    /// 执行一条 VOS 写语句。
    fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()>;

    /// 执行一条只读 VOS 查询。
    fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>>;

    /// 执行一条带逐阶段剖析的只读 VOS 查询。
    ///
    /// 诊断专用：只有根句柄与读视图提供引擎剖析数据，事务句柄走普通读。
    fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)>;

    /// 根句柄返回自身，事务句柄返回 `None`。
    fn as_root(&self) -> Option<&EmbedDb> {
        None
    }

    /// 取得一个写事务句柄。
    ///
    /// 根句柄打开显式事务；事务句柄上再开事务没有意义，返回错误。
    fn begin_write(&self) -> Result<EmbedTxn>;
}

impl JsonWrite for EmbedDb {
    fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        EmbedDb::execute(self, source, params)
    }

    fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        EmbedDb::query(self, source, params)
    }

    fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)> {
        EmbedDb::query_profiled(self, source, params)
    }

    fn as_root(&self) -> Option<&EmbedDb> {
        Some(self)
    }

    fn begin_write(&self) -> Result<EmbedTxn> {
        EmbedDb::begin_write(self)
    }
}

impl JsonWrite for EmbedTxn {
    fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        // The handle stages through its interior buffer; the trait keeps the
        // root's shared-receiver shape so hosts pass `&db` and `&tx` to the
        // same helpers.
        self.staging().execute_vos_write_with_params(source, &bind(params)?)?;
        Ok(())
    }

    fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        let named = bind(params)?;
        let rows = self.staging().query_vos_with_params(source, &named)?;
        Ok(rows.iter().map(row_to_json).collect())
    }

    fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)> {
        // A transaction read has no profiled path; the plain read carries the rows.
        Ok((self.query(source, params)?, ReadProfile::default()))
    }

    fn begin_write(&self) -> Result<EmbedTxn> {
        Err(EmbedError::UnsupportedJson("a write transaction is already open on this handle".into()))
    }
}

/// 嵌入层写事务句柄：JSON 进出，资源语义与引擎 [`WriteTxn`] 一致。
///
/// 句柄可移动到其它线程；[`Self::commit`] / [`Self::rollback`] 消费它，丢弃
/// 句柄即回收未提交的私有变更。[`JsonWrite`] 的共享引用形态由内部缓冲借用
/// 提供，使宿主能把同一批读写代码同时跑在根句柄和事务句柄上。
pub struct EmbedTxn {
    txn: std::cell::RefCell<WriteTxn>,
}

impl EmbedTxn {
    /// 借用私有缓冲执行暂存读写。
    fn staging(&self) -> std::cell::RefMut<'_, WriteTxn> {
        self.txn.borrow_mut()
    }

    /// 事务基线的提交序号。
    pub fn base_sequence(&self) -> u64 {
        self.txn.borrow().base_sequence()
    }

    /// 执行一条只读 VOS 查询（事务内可见自己的写）。
    ///
    /// 读路径会登记实际观察到的逻辑范围，提交时据此拒绝幻读。
    pub fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        let named = bind(params)?;
        let rows = self.staging().query_vos_with_params(source, &named)?;
        Ok(rows.iter().map(row_to_json).collect())
    }

    /// 执行一条 VOS 写语句（`insert` / `update` / `delete` / 迁移脚本）。
    pub fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        let named = bind(params)?;
        self.staging().execute_vos_write_with_params(source, &named)?;
        Ok(())
    }

    /// 写入一个原始 KV 记录。
    pub fn put_raw(&self, key: &str, bytes: &[u8]) -> Result<()> {
        self.staging().put(key, bytes)?;
        Ok(())
    }

    /// 读取一个原始 KV 记录。
    pub fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.staging().get(key)?)
    }

    /// 建立保存点。
    pub fn savepoint(&self, name: &str) -> Result<()> {
        self.staging().savepoint(name)?;
        Ok(())
    }

    /// 回滚到保存点（事务转为整体提交围栏）。
    pub fn rollback_to_savepoint(&self, name: &str) -> Result<()> {
        self.staging().rollback_to_savepoint(name)?;
        Ok(())
    }

    /// 释放保存点。
    pub fn release_savepoint(&self, name: &str) -> Result<()> {
        self.staging().release_savepoint(name)?;
        Ok(())
    }

    /// 提交事务，返回新的提交序号。
    pub fn commit(self) -> Result<u64> {
        Ok(self.txn.into_inner().commit()?)
    }

    /// 回滚事务，丢弃所有未提交的写。
    pub fn rollback(self) {
        self.txn.into_inner().rollback();
    }
}

/// 嵌入层读视图：绑定一个已提交版本，JSON 进出。
pub struct EmbedView {
    view: ReadView,
    identity: [u8; 16],
}

/// 一次视图查询的行数据，连同实际读取的数据库身份与提交序号（§17.2）。
///
/// 宿主把 `(identity, sequence)` 作为缓存版本戳：发布结果时只有序号
/// 更新（且身份相同）才允许覆盖，迟到的旧响应因此永远无法覆盖新结果。
pub struct ViewedRows {
    /// 实际读取的数据库身份，与 [`EmbedDb::identity`] 一致。
    pub identity: [u8; 16],
    /// 视图钉住的提交序号。
    pub sequence: u64,
    /// 行对象数组，与 [`EmbedView::query`] 完全一致。
    pub rows: Vec<JsonValue>,
}

impl EmbedView {
    /// 视图钉住的提交序号；宿主用它给缓存结果排序与拒绝迟到旧值。
    pub fn sequence(&self) -> u64 {
        self.view.sequence()
    }

    /// 视图所属数据库的稳定身份。
    pub fn identity(&self) -> [u8; 16] {
        self.identity
    }

    /// 执行一条只读 VOS 查询，行数据与版本身份一起返回（§17.2）。
    ///
    /// 这是给宿主缓存用的版本化入口：结果自带 `(identity, sequence)`，
    /// 缓存按「身份相同才比较序号」发布，无需再从别处取版本号，也杜绝
    /// 了结果与序号来自不同库、不同时刻的错配。
    pub fn query_versioned(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<ViewedRows> {
        let rows = self.query(source, params)?;
        Ok(ViewedRows { identity: self.identity, sequence: self.sequence(), rows })
    }

    /// 执行一条只读 VOS 查询。
    pub fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        let named = bind(params)?;
        let rows = self.view.query_vos_with_params(source, &named)?;
        Ok(rows.iter().map(row_to_json).collect())
    }

    /// 读取一个原始 KV 记录。
    pub fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.view.get(key)?)
    }
}

fn bind(params: &JsonMap<String, JsonValue>) -> Result<BTreeMap<String, Value>> {
    let mut named = BTreeMap::new();
    for (key, value) in params {
        named.insert(key.clone(), json_to_value(value)?);
    }
    Ok(named)
}

/// JSON → VOS 绑定值。
///
/// 覆盖标量、字节（tagged `bytes`）、UUID/时标（tagged 形态）、列表与嵌套行；
/// 数组映射为 `[T]` 列表值，对象映射为嵌套行。对象与数组都不是标量，但都是
/// VOS schema 声明过的容器形态，因此这里保留结构而不是静默丢字段。
pub fn json_to_value(json: &JsonValue) -> Result<Value> {
    if let Some(tagged) = scalar::tagged_value_from_json(json) {
        return tagged.map_err(|error| EmbedError::UnsupportedJson(error.to_string()));
    }
    match json {
        JsonValue::Null => Ok(Value::Null),
        JsonValue::Bool(inner) => Ok(Value::Bool(*inner)),
        JsonValue::Number(inner) => {
            if let Some(int) = inner.as_i64() {
                return Ok(Value::I64(int));
            }
            if let Some(uint) = inner.as_u64() {
                return Ok(Value::U64(uint));
            }
            inner.as_f64().map(Value::F64).ok_or_else(|| EmbedError::UnsupportedJson(inner.to_string()))
        }
        JsonValue::String(inner) => Ok(Value::Text(inner.clone())),
        JsonValue::Object(inner) if inner.contains_key(scalar::TAGGED_JSON_KEY) => {
            Err(EmbedError::UnsupportedJson(format!("unknown tagged scalar: {inner:?}")))
        }
        JsonValue::Object(inner) => {
            let mut row = BTreeMap::new();
            for (key, value) in inner {
                row.insert(key.clone(), json_to_value(value)?);
            }
            Ok(Value::Row(row))
        }
        JsonValue::Array(items) => {
            let mut list = Vec::with_capacity(items.len());
            for item in items {
                list.push(json_to_value(item)?);
            }
            Ok(Value::List(list))
        }
    }
}

/// VOS 查询行 → JSON 行对象。
///
/// 行内的 UUID/时标/精确整数沿用 tagged 形态，宿主可以原样回传给下一次查询。
pub fn row_to_json(row: &QueryRow) -> JsonValue {
    let mut object = JsonMap::new();
    for (key, value) in row {
        object.insert(key.clone(), value_to_json(value));
    }
    JsonValue::Object(object)
}

/// 单个值 → JSON。
pub fn value_to_json(value: &Value) -> JsonValue {
    if let Some(tagged) = scalar::tagged_value_json(value) {
        return tagged;
    }
    match value {
        Value::Null => JsonValue::Null,
        Value::Bool(inner) => JsonValue::Bool(*inner),
        Value::I64(inner) => json!(inner),
        Value::U64(inner) => json!(inner),
        Value::F64(inner) => json!(inner),
        Value::Text(inner) => JsonValue::String(inner.clone()),
        Value::Row(inner) => {
            let mut object = JsonMap::new();
            for (key, value) in inner {
                object.insert(key.clone(), value_to_json(value));
            }
            JsonValue::Object(object)
        }
        Value::List(items) => JsonValue::Array(items.iter().map(value_to_json).collect()),
        // 向量 / 对象 / 文件不参与应用数据面；保底给出 kind 标签，避免 panic。
        other => json!({ "$database": "unsupported", "kind": other.kind() }),
    }
}
