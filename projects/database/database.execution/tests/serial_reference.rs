//! §17.6 WP3 退出门：串行化对照参考模型 + 随机并发差分测试（扩展面）。
//!
//! 三个互相独立的裁判，全部只看引擎的**提交历史**，不复用引擎内部机制：
//!
//! 1. **参考模型**：内存中的串行执行器。把每笔已提交事务按提交顺序施加到
//!    `BTreeMap<表, BTreeMap<主键, 行>>` 上；施加前校验该事务记录的读集
//!    （点读值 / 窄读窗口内容）与模型在其提交位置的镜像一致——丢失更新、
//!    脏读、过期读直接暴露；最后逐表逐键比对引擎终态（Rec / Aux / Uq）。
//! 2. **依赖图串行化检查器**：对提交历史构造 WW / WR / RW 依赖（RW 用
//!    first-consistent-read 定义：T 读了被后提交者改写的值），加上实时提交
//!    链，检测环 ⇒ 非可串行化 ⇒ FAIL。
//! 3. **虚假中止审计**（弱形式）：每笔被拒事务必须能构造一条具体冲突证据链
//!    ——键级证据（它读/写的键确实在其 base 之后被某个已提交者改动），或
//!    wholesale 事件证据（DDL / 根路径唯一写属整体发布，围栏 base 之后、
//!    拒绝时刻之前的一切开放 delta 事务）；构造不出记为可疑虚假中止并 FAIL。
//!
//! 扩展面（探针 `probe_extended_surface` 钉住的引擎行为）：
//! - 多表 schema：`Rec`（id, v）、`Aux`（id, v）、`Uq`（id, [unique] email）；
//!   Aux 键进入点读/写宇宙，范围读窗口覆盖 Rec 与 Aux 两表（跨表范围幻读）。
//! - 事件线程（仅 lockstep 轮）：`Ddl` = `migrate_schema` 加列（每程序 ≤1 次，
//!   schema_version 必须严格 +1 且终值 = 初始 + DDL 数）；`RootUnique` =
//!   根路径 `Uq::insert`（新 email 应成功；与可见前缀重复的 email 必须
//!   UniqueViolation，否则记「虚假唯一拒绝」违例）。成功事件作为 pseudo-commit
//!   进入提交历史，参与实时链与终态校验；失败事件不发布、不围栏。
//! - 不变量：终态 Uq 无重复 email。
//! - 事务内唯一写（协调器组内复校验 `merged_constraints`/`check_member_unique`
//!   修复后进入随机轮）：delta 事务可 stage `Uq::insert/delete`——同值不同主键
//!   冲突对、删后重插同唯一值。语句时冲突（email 在 base 图像）返回
//!   UniqueViolation 回滚；提交时冲突（并发先行提交占值）由协调器复校验返回
//!   UniqueViolation，键级改动则返回 TransactionConflict。三裁判断言：成功
//!   提交后终态无重复唯一值；每笔 UniqueViolation 拒绝必须能在模型可见前缀
//!   找到占值证据（虚假唯一拒绝 ⇒ FAIL）；TransactionConflict 拒绝走键级 /
//!   wholesale 证据链。同值重写保守围栏由
//!   `same_value_rewrite_fence_is_conservative`（#[ignore]）钉住，
//!   若引擎改为值感知会显式翻红。
//! - 深层 savepoint 链（≥3 层）+ 中间回滚 + 部分释放进入随机轮：回滚只撤销
//!   暂存写，journal 键与读围栏保留（§17.4 撤销写不撤销读）；被撤销的写键
//!   仍参与提交校验，虚假中止审计把 undone 键计入证据宇宙。
//!   `deep_savepoint_nested_rollback_keeps_read_fence` 做确定性钉住。
//! - TTL/lease 过期交错（`ttl_lease_expiry_commit_mirror_interleaving`）：
//!   记录可见性走连接注入的快照时钟（root 即时钟、视图/事务钉住钟，§17.2），
//!   lease 豁免恒读活时钟；测试装假钟确定性推进，无 sleep 裕量。
//! - TTL 单一权威可见性（`ttl_visibility_is_one_authority_across_surfaces`）：
//!   过期记录在 KV 点读、KV 前缀扫描、VOS/SQL 查询管线、钉住视图与事务快照
//!   全部读面按同一 deadline 行权威一致隐藏/一致保留；evict 走 root delta
//!   发布，窗口外大记录的 spill 块行经冷重开证明不被误删。
//! - 长读预算强制折叠（`read_view_budget_forced_fold_keeps_pinned_view`）：
//!   文件库 + WAL + `set_read_view_budget` 钉住视图与并发提交交错，断言折叠
//!   只搬运已耐久帧，钉住视图的序号与内容不受影响（与任务 A 不变量对齐）。
//!
//! 排序基准说明：裁判的实时顺序采用测试侧提交完成计数器（rt），引擎序号
//! 照常记录并交叉校验——序号必须由协调器从当前镜像单调分配（§17.2），
//! 并发提交同 base 也必须各得严格递增的不同序号，见
//! `concurrent_commits_share_sequence_is_engine_defect`（缺陷已修复，此测试
//! 作为回归守卫常开）。wholesale 证据链按引擎序号窗口 (base, reject_seq] 判定。
//!
//! 随机程序：4–8 线程 × 每线程 3–6 笔事务，Rec 键空间 16（10 个预置键 +
//! 6 个幻读键）+ Aux 键空间 7（4 个预置键 + 3 个幻读键），刻意制造同键竞争、
//! 写偏斜对、跨表范围幻读对；约 30% 事务带事务内 Uq 写（同值不同主键 /
//! 删后重插），约 35% 事务带 ≥3 层 savepoint 链 + 中间回滚 + 部分释放；
//! ~40% 的 lockstep 轮注入 1–2 个 wholesale 事件。种子来自
//! `SERIAL_REFERENCE_SEEDS`（逗号分隔），缺省 0..64。失败时打印完整程序与
//! 事务历史。

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use database_embed::{EmbedDb, EmbedError};
use database_execution::engine::{Batch, Connection, JournalMode, LeaseExpectation};
use database_types::Error as DbError;
use serde_json::{json, Map as JsonMap, Value as JsonValue};

const TABLE: &str = "Rec";
const AUX: &str = "Aux";
const UQ: &str = "Uq";
const SCHEMA: &str = "table Rec { @@id: utf8, v: i64 }";
const SCHEMA_MULTI: &str = "table Rec { @@id: utf8, v: i64 } table Aux { @@id: utf8, v: i64 } table Uq { @@id: utf8, [unique] email: utf8 }";
const SCHEMA_WIDE: &str = "table Rec { @@id: utf8, v: i64, w: i64 } table Aux { @@id: utf8, v: i64 } table Uq { @@id: utf8, [unique] email: utf8 }";

/// Uq 的 email 在裁判侧编码为 i64（复用点读 / 写值 / 依赖图的整数值域）：
/// 种子 `e01..e03` → 1..3；根事件新值 `e10..e15` → 10..15；
/// 事务争用值 `x1..x6` → 101..106。编码是纯函数，模型与引擎读回可互推。
fn email_of(code: i64) -> String {
    if (1..=3).contains(&code) {
        format!("e{code:02}")
    } else if (10..=99).contains(&code) {
        format!("e{code}")
    } else {
        format!("x{}", code - 100)
    }
}

fn code_of(email: &str) -> i64 {
    if let Some(rest) = email.strip_prefix('x') {
        100 + rest.parse::<i64>().expect("contested email xN")
    } else {
        email
            .strip_prefix('e')
            .and_then(|d| d.parse::<i64>().ok())
            .expect("seeded email eNN")
    }
}

/// 测试侧提交时钟：`begin_write` 与 `commit` 都在 `lock` 下与 `counter` 交互，
/// 使观测序（rt）与引擎实际发布序严格一致——引擎自身虽有提交锁，但测试
/// 若不持锁取号，publish 与 fetch_add 之间可能被抢占而错序，产生假阳性。
/// 事务的暂存读写仍在锁外并发，冲突面不受影响。事件（DDL / 根路径唯一写）
/// 同样在此锁下发布，故全部发布点（delta 提交与 wholesale 事件）的
/// rt 序 == 引擎序号序。
struct RoundClock {
    lock: std::sync::Mutex<()>,
    counter: AtomicU64,
}

impl RoundClock {
    fn new() -> Self {
        Self { lock: std::sync::Mutex::new(()), counter: AtomicU64::new(0) }
    }
    fn begin(&self, db: &EmbedDb) -> (u64, Result<database_embed::EmbedTxn, EmbedError>) {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let begin_rt = self.counter.load(Ordering::SeqCst);
        (begin_rt, db.begin_write())
    }
    fn commit(&self, txn: database_embed::EmbedTxn) -> (u64, database_embed::Result<u64>) {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let result = txn.commit();
        let stamp = match &result {
            Ok(_) => self.counter.fetch_add(1, Ordering::SeqCst),
            Err(_) => self.counter.load(Ordering::SeqCst),
        };
        (stamp, result)
    }
}

fn empty() -> JsonMap<String, JsonValue> {
    JsonMap::new()
}

// ---------------------------------------------------------------------------
// 确定性随机源（SplitMix64），测试内自足，不引外部 crate。
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xDEAD_BEEF_CAFE_BABE)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len() as u64) as usize]
    }
}

// ---------------------------------------------------------------------------
// 事务程序（脚本）与执行记录
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Op {
    /// 点读：`<表>.first(r => r.id == "k")`，引擎侧登记为单键窄窗口。
    ReadPoint(String, String),
    /// 窄范围读：`<表>.all().filter(r => r.id >= lo && r.id <= hi).collect()`。
    /// Rec 与 Aux 两表都进入范围谓词（跨表范围幻读面）。
    ReadRange(String, String, String),
    /// 依赖观察值的更新：仅当脚本内更早的读看到该键存在时才写。
    UpdateObserved(String, String, i64),
    /// 依赖观察值的删除：仅当更早的读看到该键存在时才删。
    DeleteObserved(String, String),
    /// 幻读形态（Rec / Aux）：仅当更早的读看到该键不存在时才插入。
    InsertPhantom(String, String, i64),
    /// Uq 点读：`Uq.first(r => r.id == "id")`，观察值编码为 email code。
    UqReadPoint(String),
    /// 事务内唯一写：仅当更早的读看到该主键不存在时才插唯一值 email。
    /// email 在 base 图像已被占用 ⇒ 语句时 UniqueViolation（合法拒绝，
    /// 回滚不发布）；仅被并发先行提交占用 ⇒ 提交时协调器复校验拒绝。
    UqInsertObserved(String, String),
    /// 事务内唯一行删除：仅当更早的读看到该主键存在时才删（删后重插面）。
    UqDeleteObserved(String),
    /// 建立保存点 `spN`（链 ≥3 层）。
    Savepoint(usize),
    /// 回滚到保存点 `spN`：撤销其后暂存写，journal 键与读围栏保留（§17.4）。
    RollbackTo(usize),
    /// 释放保存点 `spN`（部分释放组合）。
    ReleaseSp(usize),
}

#[derive(Clone, Debug)]
struct TxnScript {
    ops: Vec<Op>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TxnKind {
    /// delta 事务（暂存读写 + commit）。
    Delta,
    /// DDL：`migrate_schema` 加列，整体发布。
    Ddl,
    /// 根路径 `Uq::insert`（唯一约束冲突对），整体发布。
    RootUnique,
}

#[derive(Debug, Clone)]
enum Obs {
    Point { table: String, key: String, value: Option<i64> },
    Range { table: String, lo: String, hi: String, rows: BTreeMap<String, i64> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Effect {
    Upsert(i64),
    Delete,
}

impl Effect {
    fn value(&self) -> Option<i64> {
        match self {
            Effect::Upsert(v) => Some(*v),
            Effect::Delete => None,
        }
    }
}

#[derive(Debug)]
enum Outcome {
    /// (引擎返回的提交序号, 测试侧实时提交序)。
    Committed(u64, u64),
    /// 冲突拒绝；记录拒绝时刻的引擎序号与实时提交序作为证据上界。
    RejectedConflict(u64, u64),
    /// 根路径唯一写被 UniqueViolation 拒绝（未发布、不围栏）；
    /// 记录拒绝时刻的引擎序号与实时提交序。
    UniqueRejected(u64, u64),
    /// 非冲突类失败（语句报错等），事务已回滚，不进入提交历史。
    AbortedOther(String),
}

#[derive(Debug)]
struct TxnRecord {
    thread: usize,
    index: usize,
    kind: TxnKind,
    base: u64,
    begin_rt: u64,
    script: TxnScript,
    reads: Vec<Obs>,
    writes: Vec<(String, String, Effect)>,
    /// savepoint 回滚撤销的写：不进参考模型终态，但引擎 journal 仍按首次
    /// 触达的前像校验该键（§17.4 撤销写不撤销围栏），虚假中止审计计入证据。
    undone: Vec<(String, String, Effect)>,
    /// UniqueViolation 拒绝（事件或 delta 事务）涉及的 email；delta 提交时
    /// 拒绝取最后一条存活 Uq 插入。
    reject_email: Option<String>,
    /// true ⇒ 语句执行时即被拒（对照 base 图像）；false ⇒ 提交/根路径拒绝。
    reject_at_exec: bool,
    /// RootUnique 事件插入的 (id, email)；成功时施加到模型 Uq 表。
    uq_row: Option<(String, String)>,
    /// DDL 事件的 (version_before, version_after)。
    ddl_versions: Option<(u32, u32)>,
    outcome: Outcome,
}

impl TxnRecord {
    fn label(&self) -> String {
        if self.thread == usize::MAX {
            format!("E{}", self.index)
        } else {
            format!("T{}.{}", self.thread, self.index)
        }
    }
    fn seq(&self) -> Option<u64> {
        match &self.outcome {
            Outcome::Committed(s, _) => Some(*s),
            _ => None,
        }
    }
    fn rt(&self) -> Option<u64> {
        match &self.outcome {
            Outcome::Committed(_, r) => Some(*r),
            _ => None,
        }
    }
    fn reject_rt(&self) -> Option<u64> {
        match &self.outcome {
            Outcome::RejectedConflict(_, r) | Outcome::UniqueRejected(_, r) => Some(*r),
            _ => None,
        }
    }
    /// 被拒时刻的引擎序号（wholesale 证据窗口上界）。
    fn reject_seq(&self) -> Option<u64> {
        match &self.outcome {
            Outcome::RejectedConflict(s, _) | Outcome::UniqueRejected(s, _) => Some(*s),
            _ => None,
        }
    }
    /// 引擎提交校验的键宇宙：存活写 ∪ 被 savepoint 回滚撤销的写。
    fn fenced_keys(&self) -> Vec<(String, String)> {
        self.writes.iter().chain(self.undone.iter()).map(|(t, k, _)| (t.clone(), k.clone())).collect()
    }
    fn is_wholesale(&self) -> bool {
        self.kind != TxnKind::Delta
    }
    /// 事务对某表某键的最终效果（脚本内后写覆盖前写）。
    fn final_effect(&self, table: &str, key: &str) -> Option<&Effect> {
        self.writes.iter().rev().find(|(t, k, _)| t == table && k == key).map(|(_, _, e)| e)
    }
    fn write_keys(&self) -> BTreeSet<(String, String)> {
        self.writes.iter().map(|(t, k, _)| (t.clone(), k.clone())).collect()
    }
}

/// 脚本内更早的读对 `(table, key)` 的观察：`None` = 没读过；`Some(None)` = 读到不存在。
fn observation(reads: &[Obs], table: &str, key: &str) -> Option<Option<i64>> {
    for obs in reads {
        match obs {
            Obs::Point { table: t, key: k, value } if t == table && k == key => return Some(*value),
            Obs::Range { table: t, lo, hi, rows } if t == table && key >= lo.as_str() && key <= hi.as_str() => return Some(rows.get(key).copied()),
            _ => {}
        }
    }
    None
}

/// 写语句的执行前提判断：本事务更早的写（覆盖层当前态）优先于读观察。
/// 例如先删后改：删除效果让键变为不存在，后续更新自动跳过。
fn effective_observation(reads: &[Obs], writes: &[(String, String, Effect)], table: &str, key: &str) -> Option<Option<i64>> {
    if let Some((_, _, effect)) = writes.iter().rev().find(|(t, k, _)| t == table && k == key) {
        return Some(effect.value());
    }
    observation(reads, table, key)
}

// ---------------------------------------------------------------------------
// 程序生成
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum EventSpec {
    /// `migrate_schema(SCHEMA_WIDE)`：Rec 加列 w，整体发布，版本 +1。
    Ddl,
    /// 根路径 `Uq::insert({ id, email })`：email 与可见前缀重复时确定性
    /// UniqueViolation（根路径整体发布被 wholesale 序列化）。
    RootUnique { id: String, email: String },
}

struct Program {
    threads: Vec<Vec<TxnScript>>,
    lockstep: bool,
    seeded: Vec<String>,
    aux: Vec<String>,
    /// 每轮（lockstep 才非空）注入的 wholesale 事件，事件线程按序执行。
    events: Vec<Vec<EventSpec>>,
}

fn gen_window(rng: &mut Rng, universe: &[String]) -> (String, String) {
    let a = rng.pick(universe).clone();
    let b = rng.pick(universe).clone();
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

fn gen_txn(rng: &mut Rng, seeded: &[String], aux: &[String], universe: &[String], unassigned: &mut BTreeSet<String>, aux_universe: &[String], unassigned_aux: &mut BTreeSet<String>) -> TxnScript {
    let mut ops: Vec<Op> = Vec::new();
    let mut read_keys: Vec<(String, String)> = Vec::new();
    // 读阶段：1–2 个读，全部先于写。范围读覆盖 Rec 与 Aux 两表。
    if rng.chance(35) {
        if rng.chance(40) {
            let (lo, hi) = gen_window(rng, aux_universe);
            ops.push(Op::ReadRange(AUX.to_owned(), lo, hi));
            read_keys.extend(aux_universe.iter().map(|k| (AUX.to_owned(), k.clone())));
        } else {
            let (lo, hi) = gen_window(rng, universe);
            ops.push(Op::ReadRange(TABLE.to_owned(), lo.clone(), hi.clone()));
            read_keys.extend(universe.iter().map(|k| (TABLE.to_owned(), k.clone())));
        }
    }
    if rng.chance(25) {
        let k = rng.pick(aux).clone();
        ops.push(Op::ReadPoint(AUX.to_owned(), k.clone()));
        read_keys.push((AUX.to_owned(), k));
    } else {
        let k = rng.pick(seeded).clone();
        ops.push(Op::ReadPoint(TABLE.to_owned(), k.clone()));
        read_keys.push((TABLE.to_owned(), k));
    }
    if rng.chance(35) {
        if rng.chance(25) {
            let k = rng.pick(aux).clone();
            ops.push(Op::ReadPoint(AUX.to_owned(), k.clone()));
            read_keys.push((AUX.to_owned(), k));
        } else {
            let k = rng.pick(universe).clone();
            ops.push(Op::ReadPoint(TABLE.to_owned(), k.clone()));
            read_keys.push((TABLE.to_owned(), k));
        }
    }
    // 写阶段：1–2 个写，全部依赖观察值，避免语句报错。VOS 字面量不支持负数，
    // delta 取正。幻读键 Rec 与 Aux 各有池。
    let mut write_ops: Vec<Op> = Vec::new();
    let n_writes = 1 + rng.below(2) as usize;
    for _ in 0..n_writes {
        let mode = rng.below(100);
        if mode < 22 && !(unassigned.is_empty() && unassigned_aux.is_empty()) {
            // 优先挑落在同表已有范围读窗口内的幻读键，制造幻读形态。
            let use_aux = !unassigned_aux.is_empty() && (unassigned.is_empty() || rng.chance(35));
            let (tbl, pool): (&str, &mut BTreeSet<String>) = if use_aux { (AUX, unassigned_aux) } else { (TABLE, unassigned) };
            let mut in_window: Vec<String> = Vec::new();
            for op in &ops {
                if let Op::ReadRange(t, lo, hi) = op {
                    if t == tbl {
                        in_window.extend(pool.iter().filter(|k| **k >= *lo && **k <= *hi).cloned());
                    }
                }
            }
            let pk = if in_window.is_empty() { pool.iter().next().cloned().expect("non-empty") } else { rng.pick(&in_window).clone() };
            ops.push(Op::ReadPoint(tbl.to_owned(), pk.clone()));
            write_ops.push(Op::InsertPhantom(tbl.to_owned(), pk.clone(), rng.below(100) as i64));
            pool.remove(&pk);
        } else if mode < 38 {
            let (t, k) = rng.pick(&read_keys).clone();
            write_ops.push(Op::DeleteObserved(t, k));
        } else {
            let (t, k) = rng.pick(&read_keys).clone();
            let delta = *rng.pick(&[1i64, 2, 5, 9, 3, 7]);
            write_ops.push(Op::UpdateObserved(t, k, delta));
        }
    }
    // 深层 savepoint 链（≥3 层）+ 中间回滚 + 部分释放，包裹写阶段。
    if rng.chance(35) && !write_ops.is_empty() {
        ops.push(Op::Savepoint(0));
        ops.push(write_ops.remove(0));
        ops.push(Op::Savepoint(1));
        if let Some(w) = write_ops.into_iter().next() {
            ops.push(w);
        }
        ops.push(Op::Savepoint(2));
        if rng.chance(55) {
            ops.push(Op::RollbackTo(1));
        }
        if rng.chance(30) {
            ops.push(Op::ReleaseSp(0));
        }
    } else {
        ops.extend(write_ops);
    }
    // 事务内唯一写（约 30% 轮）：同值不同主键冲突对 / 删后重插同唯一值。
    // 每事务至多一条 Uq 插入，避免同事务自冲突干扰虚假唯一拒绝审计。
    if rng.chance(30) {
        let shape = rng.below(100);
        let zid = format!("z{}", 1 + rng.below(6));
        if shape < 45 {
            // 争用池 email（base 不含，除非并发先行提交已占）⇒ 冲突只可能来自
            // 并发事务：语句时或提交时 UniqueViolation，均须有占值证据。
            let email = email_of(101 + rng.below(6) as i64);
            ops.push(Op::UqReadPoint(zid.clone()));
            ops.push(Op::UqInsertObserved(zid, email));
        } else if shape < 75 {
            // 删后重插：删 u0j 释放 ej，本事务以 z 主键重插 ej。并发同形事务
            // 或根事件重插 ej ⇒ 提交时复校验拒绝。
            let j = 1 + rng.below(3) as i64;
            let uid = format!("u{j:02}");
            ops.push(Op::UqReadPoint(uid.clone()));
            ops.push(Op::UqDeleteObserved(uid));
            ops.push(Op::UqReadPoint(zid.clone()));
            ops.push(Op::UqInsertObserved(zid, email_of(j)));
        } else {
            // 直接以 z 主键插种子 email：base 含 ej ⇒ 语句时 UniqueViolation
            // （对照 base 图像的合法拒绝）；ej 已被删 ⇒ 可能成功提交。
            let j = 1 + rng.below(3) as i64;
            ops.push(Op::UqReadPoint(zid.clone()));
            ops.push(Op::UqInsertObserved(zid, email_of(j)));
        }
    }
    TxnScript { ops }
}

/// wholesale 事件排程（仅 lockstep 轮）：≤1 次 DDL；每轮 ~40% 注入 1–2 个
/// 事件（含 DDL 的轮只再配 1 个唯一写）。唯一写 email 60% 取新值（成功），
/// 40% 复用已知 email（确定性 UniqueViolation 冲突对）。
fn gen_events(rng: &mut Rng, n_txns: usize) -> Vec<Vec<EventSpec>> {
    let mut events: Vec<Vec<EventSpec>> = vec![Vec::new(); n_txns];
    let ddl_round: Option<usize> = if rng.chance(50) { Some(rng.below(n_txns as u64) as usize) } else { None };
    let mut fresh: Vec<String> = (10..16).map(|i| format!("e{i:02}")).collect();
    let mut known: Vec<String> = (1..=3).map(|i| format!("e{i:02}")).collect();
    let mut next_id = 10usize;
    for r in 0..n_txns {
        let mut round_events: Vec<EventSpec> = Vec::new();
        if ddl_round == Some(r) {
            round_events.push(EventSpec::Ddl);
        }
        if rng.chance(40) {
            let n = (1 + rng.below(2) as usize).min(2 - round_events.len());
            for _ in 0..n {
                let email = if !fresh.is_empty() && rng.chance(60) {
                    let e = rng.pick(&fresh).clone();
                    fresh.retain(|x| x != &e);
                    known.push(e.clone());
                    e
                } else {
                    rng.pick(&known).clone()
                };
                let id = format!("u{next_id:02}");
                next_id += 1;
                round_events.push(EventSpec::RootUnique { id, email });
            }
        }
        events[r] = round_events;
    }
    events
}

fn generate(seed: u64) -> Program {
    let mut rng = Rng::new(seed);
    let n_threads = 4 + rng.below(5) as usize; // 4..=8
    let n_txns = 3 + rng.below(4) as usize; // 3..=6
    let seeded: Vec<String> = (0..10).map(|i| format!("k{i:02}")).collect();
    let phantoms: Vec<String> = (0..6).map(|i| format!("p{i:02}")).collect();
    let aux: Vec<String> = (1..5).map(|i| format!("a{i:02}")).collect();
    let aux_phantoms: Vec<String> = (1..=3).map(|i| format!("q{i:02}")).collect();
    let universe: Vec<String> = seeded.iter().chain(phantoms.iter()).cloned().collect();
    let aux_universe: Vec<String> = aux.iter().chain(aux_phantoms.iter()).cloned().collect();
    let mut unassigned: BTreeSet<String> = phantoms.iter().cloned().collect();
    let mut unassigned_aux: BTreeSet<String> = aux_phantoms.iter().cloned().collect();
    let lockstep = rng.chance(50);
    let mut threads: Vec<Vec<TxnScript>> = vec![Vec::new(); n_threads];
    for _ in 0..n_txns {
        for t in 0..n_threads {
            threads[t].push(gen_txn(&mut rng, &seeded, &aux, &universe, &mut unassigned, &aux_universe, &mut unassigned_aux));
        }
    }
    // 写偏斜对：同一轮次两个线程互相「读 A 写 B / 读 B 写 A」，替换掉原脚本。
    if rng.chance(75) && n_threads >= 2 {
        let round = rng.below(n_txns as u64) as usize;
        let t1 = rng.below(n_threads as u64) as usize;
        let mut t2 = rng.below(n_threads as u64) as usize;
        if t2 == t1 {
            t2 = (t2 + 1) % n_threads;
        }
        let a = rng.pick(&seeded).clone();
        let b = loop {
            let c = rng.pick(&seeded).clone();
            if c != a {
                break c;
            }
        };
        threads[t1][round] = TxnScript {
            ops: vec![Op::ReadPoint(TABLE.to_owned(), a.clone()), Op::UpdateObserved(TABLE.to_owned(), b.clone(), 1)],
        };
        threads[t2][round] = TxnScript {
            ops: vec![Op::ReadPoint(TABLE.to_owned(), b), Op::UpdateObserved(TABLE.to_owned(), a, 1)],
        };
    }
    // 幻读对：线程 X 范围读窗口后插入窗口内新键；线程 Y 同窗口纯范围读。
    if rng.chance(75) && !unassigned.is_empty() {
        let round = rng.below(n_txns as u64) as usize;
        let t1 = rng.below(n_threads as u64) as usize;
        let mut t2 = rng.below(n_threads as u64) as usize;
        if t2 == t1 {
            t2 = (t2 + 1) % n_threads;
        }
        let pk = unassigned.iter().next().cloned().expect("non-empty");
        let lo = rng.pick(&seeded).clone();
        let (lo, hi) = if lo <= pk { (lo, pk.clone()) } else { (pk.clone(), lo) };
        threads[t1][round] = TxnScript {
            ops: vec![
                Op::ReadRange(TABLE.to_owned(), lo.clone(), hi.clone()),
                Op::ReadPoint(TABLE.to_owned(), pk.clone()),
                Op::InsertPhantom(TABLE.to_owned(), pk.clone(), rng.below(100) as i64),
            ],
        };
        threads[t2][round] = TxnScript { ops: vec![Op::ReadRange(TABLE.to_owned(), lo, hi)] };
        unassigned.remove(&pk);
    }
    // 跨表范围幻读对：Aux 窗口范围读 + 窗口内插新键 / 同窗口纯范围读。
    if rng.chance(40) && !unassigned_aux.is_empty() {
        let round = rng.below(n_txns as u64) as usize;
        let t1 = rng.below(n_threads as u64) as usize;
        let mut t2 = rng.below(n_threads as u64) as usize;
        if t2 == t1 {
            t2 = (t2 + 1) % n_threads;
        }
        let qk = unassigned_aux.iter().next().cloned().expect("non-empty");
        let lo = rng.pick(&aux).clone();
        let (lo, hi) = if lo <= qk { (lo, qk.clone()) } else { (qk.clone(), lo) };
        threads[t1][round] = TxnScript {
            ops: vec![
                Op::ReadRange(AUX.to_owned(), lo.clone(), hi.clone()),
                Op::ReadPoint(AUX.to_owned(), qk.clone()),
                Op::InsertPhantom(AUX.to_owned(), qk.clone(), rng.below(100) as i64),
            ],
        };
        threads[t2][round] = TxnScript { ops: vec![Op::ReadRange(AUX.to_owned(), lo, hi)] };
        unassigned_aux.remove(&qk);
    }
    let events = if lockstep { gen_events(&mut rng, n_txns) } else { vec![Vec::new(); n_txns] };
    Program {
        threads,
        lockstep,
        seeded,
        aux,
        events,
    }
}

// ---------------------------------------------------------------------------
// 引擎执行
// ---------------------------------------------------------------------------

/// 软性回合屏障：所有线程到齐才放行，超时 5 秒兜底（防线程 panic 挂死）。
struct RoundGate {
    pending: AtomicUsize,
}

impl RoundGate {
    fn new(threads: usize) -> Self {
        Self { pending: AtomicUsize::new(threads) }
    }
    fn pass(&self) {
        self.pending.fetch_sub(1, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.pending.load(Ordering::SeqCst) > 0 {
            if Instant::now() > deadline {
                break;
            }
            thread::yield_now();
        }
    }
}

fn run_script(db: &Arc<EmbedDb>, clock: &RoundClock, thread: usize, index: usize, script: &TxnScript, gate: Option<&RoundGate>, jitter: bool) -> TxnRecord {
    let (begin_rt, opened) = clock.begin(db);
    let mut record = TxnRecord {
        thread,
        index,
        kind: TxnKind::Delta,
        base: 0,
        begin_rt,
        script: script.clone(),
        reads: Vec::new(),
        writes: Vec::new(),
        undone: Vec::new(),
        reject_email: None,
        reject_at_exec: false,
        uq_row: None,
        ddl_versions: None,
        outcome: Outcome::AbortedOther("not-run".into()),
    };
    let txn = match opened {
        Ok(t) => t,
        Err(error) => {
            record.outcome = Outcome::AbortedOther(format!("begin_write: {error:?}"));
            return record;
        }
    };
    record.base = txn.base_sequence();
    let mut failed: Option<String> = None;
    // 存活的保存点：(槽位, 快照时 record.writes 长度)。回滚把快照之后的写
    // 移入 undone——引擎 journal 仍保留这些键的前像校验（§17.4）。
    let mut sp_stack: Vec<(usize, usize)> = Vec::new();
    for op in &script.ops {
        if jitter && (index + thread) % 2 == 0 {
            thread::yield_now();
        }
        match op {
            Op::ReadPoint(table, key) => match txn.query(&format!("{table}.first(r => r.id == \"{key}\")"), &empty()) {
                Ok(rows) => {
                    let value = rows.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64);
                    record.reads.push(Obs::Point { table: table.clone(), key: key.clone(), value });
                }
                Err(error) => {
                    failed = Some(format!("read {table}.{key}: {error:?}"));
                    break;
                }
            },
            Op::ReadRange(table, lo, hi) => {
                match txn.query(&format!("{table}.all().filter(r => r.id >= \"{lo}\" && r.id <= \"{hi}\").collect()"), &empty()) {
                    Ok(rows) => {
                        let mut map = BTreeMap::new();
                        for row in rows {
                            let Some(id) = row.get("id").and_then(JsonValue::as_str) else {
                                failed = Some(format!("range row missing id: {row}"));
                                break;
                            };
                            let v = row.get("v").and_then(JsonValue::as_i64).unwrap_or(i64::MIN);
                            map.insert(id.to_owned(), v);
                        }
                        if failed.is_none() {
                            record.reads.push(Obs::Range {
                                table: table.clone(),
                                lo: lo.clone(),
                                hi: hi.clone(),
                                rows: map,
                            });
                        } else {
                            break;
                        }
                    }
                    Err(error) => {
                        failed = Some(format!("range {table} [{lo},{hi}]: {error:?}"));
                        break;
                    }
                }
            }
            Op::UpdateObserved(table, key, delta) => {
                if let Some(Some(v)) = effective_observation(&record.reads, &record.writes, table, key) {
                    let next = v + delta;
                    if let Err(error) = txn.execute(&format!("{table}::update({{ id: \"{key}\", v: {next} }})"), &empty()) {
                        failed = Some(format!("update {table}.{key}: {error:?}"));
                        break;
                    }
                    record.writes.push((table.clone(), key.clone(), Effect::Upsert(next)));
                }
            }
            Op::DeleteObserved(table, key) => {
                if let Some(Some(_)) = effective_observation(&record.reads, &record.writes, table, key) {
                    if let Err(error) = txn.execute(&format!("{table}::delete({{ id: \"{key}\" }})"), &empty()) {
                        failed = Some(format!("delete {table}.{key}: {error:?}"));
                        break;
                    }
                    record.writes.push((table.clone(), key.clone(), Effect::Delete));
                }
            }
            Op::InsertPhantom(table, key, value) => {
                if let Some(None) = effective_observation(&record.reads, &record.writes, table, key) {
                    if let Err(error) = txn.execute(&format!("{table}::insert({{ id: \"{key}\", v: {value} }})"), &empty()) {
                        failed = Some(format!("insert {table}.{key}: {error:?}"));
                        break;
                    }
                    record.writes.push((table.clone(), key.clone(), Effect::Upsert(*value)));
                }
            }
            Op::UqReadPoint(id) => match txn.query(&format!("{UQ}.first(r => r.id == \"{id}\")"), &empty()) {
                Ok(rows) => {
                    let value = rows
                        .first()
                        .and_then(|r| r.get("email"))
                        .and_then(JsonValue::as_str)
                        .map(code_of);
                    record.reads.push(Obs::Point { table: UQ.to_owned(), key: id.clone(), value });
                }
                Err(error) => {
                    failed = Some(format!("uq read {id}: {error:?}"));
                    break;
                }
            },
            Op::UqInsertObserved(id, email) => {
                if let Some(None) = effective_observation(&record.reads, &record.writes, UQ, id) {
                    match txn.execute(&format!("{UQ}::insert({{ id: \"{id}\", email: \"{email}\" }})"), &empty()) {
                        Ok(()) => {
                            record.writes.push((UQ.to_owned(), id.clone(), Effect::Upsert(code_of(email))));
                        }
                        // 语句时唯一冲突：email 已在 base 图像被占（事务的
                        // base+overlay 校验）。合法拒绝，回滚不发布。
                        Err(EmbedError::Database(DbError::UniqueViolation { .. })) => {
                            txn.rollback();
                            let engine_seq = db.read().map(|view| view.sequence()).unwrap_or(u64::MAX);
                            record.reject_email = Some(email.clone());
                            record.reject_at_exec = true;
                            record.outcome = Outcome::UniqueRejected(engine_seq, clock.counter.load(Ordering::SeqCst));
                            if let Some(gate) = gate {
                                gate.pass();
                            }
                            return record;
                        }
                        Err(error) => {
                            failed = Some(format!("uq insert {id}: {error:?}"));
                            break;
                        }
                    }
                }
            }
            Op::UqDeleteObserved(id) => {
                if let Some(Some(_)) = effective_observation(&record.reads, &record.writes, UQ, id) {
                    if let Err(error) = txn.execute(&format!("{UQ}::delete({{ id: \"{id}\" }})"), &empty()) {
                        failed = Some(format!("uq delete {id}: {error:?}"));
                        break;
                    }
                    record.writes.push((UQ.to_owned(), id.clone(), Effect::Delete));
                }
            }
            Op::Savepoint(slot) => {
                if let Err(error) = txn.savepoint(&format!("sp{slot}")) {
                    failed = Some(format!("savepoint sp{slot}: {error:?}"));
                    break;
                }
                sp_stack.push((*slot, record.writes.len()));
            }
            Op::RollbackTo(slot) => {
                let name = format!("sp{slot}");
                if let Err(error) = txn.rollback_to_savepoint(&name) {
                    failed = Some(format!("rollback {name}: {error:?}"));
                    break;
                }
                let index = sp_stack
                    .iter()
                    .rposition(|(s, _)| *s == *slot)
                    .expect("generator only rolls back to live savepoints");
                let (_, mark) = sp_stack[index];
                // 撤销快照之后的暂存写：模型不施加，但键留在围栏宇宙里。
                record.undone.extend(record.writes.drain(mark..));
                sp_stack.truncate(index);
            }
            Op::ReleaseSp(slot) => {
                let name = format!("sp{slot}");
                if let Err(error) = txn.release_savepoint(&name) {
                    failed = Some(format!("release {name}: {error:?}"));
                    break;
                }
                sp_stack.retain(|(s, _)| *s != *slot);
            }
        }
    }
    if let Some(message) = failed {
        txn.rollback();
        record.outcome = Outcome::AbortedOther(message);
        if let Some(gate) = gate {
            gate.pass();
        }
        return record;
    }
    if let Some(gate) = gate {
        gate.pass();
    }
    let (stamp, result) = clock.commit(txn);
    record.outcome = match result {
        Ok(sequence) => Outcome::Committed(sequence, stamp),
        Err(EmbedError::Database(DbError::TransactionConflict { .. })) => {
            let engine_seq = db.read().map(|view| view.sequence()).unwrap_or(u64::MAX);
            Outcome::RejectedConflict(engine_seq, stamp)
        }
        // 提交时唯一冲突：协调器对照「root + 先行成员已应用图像」复校验
        // stage 的 Uq 行返回 UniqueViolation。拒绝时刻的可见前缀为
        // rt < stamp（提交在时钟锁下，先于本尝试的发布都已计数）。
        Err(EmbedError::Database(DbError::UniqueViolation { .. })) => {
            record.reject_email = pending_uq_email(&record);
            record.reject_at_exec = false;
            let engine_seq = db.read().map(|view| view.sequence()).unwrap_or(u64::MAX);
            Outcome::UniqueRejected(engine_seq, stamp)
        }
        Err(error) => Outcome::AbortedOther(format!("commit: {error:?}")),
    };
    record
}

/// 事务当前 overlay 里最后一条存活 Uq 插入的 email（提交时唯一复校验
/// 只可能针对它报 UniqueViolation；savepoint 回滚撤销后自动为空）。
fn pending_uq_email(record: &TxnRecord) -> Option<String> {
    record
        .writes
        .iter()
        .rev()
        .find(|(t, _, e)| t == UQ && matches!(e, Effect::Upsert(_)))
        .and_then(|(_, _, e)| e.value())
        .map(email_of)
}

/// wholesale 事件执行：在时钟锁内发布，与 delta 提交严格全序（rt == 引擎
/// 序号序）。成功事件作为 pseudo-commit 进入提交历史；根路径唯一冲突记
/// UniqueRejected（不发布、不围栏）。
fn run_event(db: &Arc<EmbedDb>, clock: &RoundClock, index: usize, spec: &EventSpec) -> TxnRecord {
    let _guard = clock.lock.lock().unwrap_or_else(|p| p.into_inner());
    let begin_rt = clock.counter.load(Ordering::SeqCst);
    let mut record = TxnRecord {
        thread: usize::MAX,
        index,
        kind: match spec {
            EventSpec::Ddl => TxnKind::Ddl,
            EventSpec::RootUnique { .. } => TxnKind::RootUnique,
        },
        base: 0,
        begin_rt,
        script: TxnScript { ops: Vec::new() },
        reads: Vec::new(),
        writes: Vec::new(),
        undone: Vec::new(),
        reject_email: None,
        reject_at_exec: false,
        uq_row: None,
        ddl_versions: None,
        outcome: Outcome::AbortedOther("not-run".into()),
    };
    match spec {
        EventSpec::Ddl => {
            let before = db.schema_version().ok().flatten().unwrap_or(0);
            match db.migrate_schema(SCHEMA_WIDE) {
                Ok(()) => {
                    let after = db.schema_version().ok().flatten().unwrap_or(0);
                    let seq = db.read().map(|view| view.sequence()).unwrap_or(u64::MAX);
                    record.base = seq.saturating_sub(1);
                    record.ddl_versions = Some((before, after));
                    let rt = clock.counter.fetch_add(1, Ordering::SeqCst);
                    record.outcome = Outcome::Committed(seq, rt);
                }
                Err(error) => record.outcome = Outcome::AbortedOther(format!("ddl: {error:?}")),
            }
        }
        EventSpec::RootUnique { id, email } => {
            record.base = db.read().map(|view| view.sequence()).unwrap_or(0);
            record.uq_row = Some((id.clone(), email.clone()));
            let result = db.execute(&format!("{UQ}::insert({{ id: \"{id}\", email: \"{email}\" }})"), &empty());
            match result {
                Ok(()) => {
                    let seq = db.read().map(|view| view.sequence()).unwrap_or(u64::MAX);
                    let rt = clock.counter.fetch_add(1, Ordering::SeqCst);
                    record.outcome = Outcome::Committed(seq, rt);
                }
                Err(EmbedError::Database(DbError::UniqueViolation { .. })) => {
                    let seq = db.read().map(|view| view.sequence()).unwrap_or(u64::MAX);
                    let rt = clock.counter.load(Ordering::SeqCst);
                    record.reject_email = Some(email.clone());
                    record.reject_at_exec = true;
                    record.outcome = Outcome::UniqueRejected(seq, rt);
                }
                Err(error) => record.outcome = Outcome::AbortedOther(format!("root unique: {error:?}")),
            }
        }
    }
    record
}

// ---------------------------------------------------------------------------
// 裁判结果分类
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Verdict {
    /// 已知引擎缺陷（并发提交共享提交序号造成的校验盲区）命中次数与样例。
    known_defects: Vec<String>,
    /// 无法归因于已知缺陷的串行化违例 ⇒ 测试失败。
    violations: Vec<String>,
}

/// 已知缺陷签名：漏掉的写 W 发生在读者 begin 之后（rt 序），但其引擎序号
/// ≤ 受害者 base ⇒ 引擎校验按序号不可见。若 W 在读者 begin 之前就提交，
/// 或其序号确实大于 base 仍被漏掉，则是无法归因的违例。
fn classify_missed_write(victim: &TxnRecord, culprit: &TxnRecord, key: &str, detail: String) -> String {
    let defect = culprit.rt().unwrap_or(0) >= victim.begin_rt && culprit.seq().unwrap_or(0) <= victim.base;
    if defect {
        format!(
            "[已知缺陷:共享提交序号盲区] {} (base {}) 漏掉 {} (seq {}) 对 {key} 的已提交写: {detail}",
            victim.label(),
            victim.base,
            culprit.label(),
            culprit.seq().unwrap_or(0),
        )
    } else {
        format!("[违例] {} (base {}) 漏掉 {} (seq {}, rt {}) 对 {key} 的已提交写: {detail}", victim.label(), victim.base, culprit.label(), culprit.seq().unwrap_or(0), culprit.rt().unwrap_or(0))
    }
}

// ---------------------------------------------------------------------------
// 参考模型（裁判一）
// ---------------------------------------------------------------------------

type Model = BTreeMap<String, BTreeMap<String, JsonValue>>;

fn initial_model(program: &Program) -> Model {
    let mut model: Model = BTreeMap::new();
    model.insert(TABLE.to_owned(), program.seeded.iter().map(|k| (k.clone(), json!({ "id": k, "v": 0 }))).collect());
    model.insert(AUX.to_owned(), program.aux.iter().map(|k| (k.clone(), json!({ "id": k, "v": 0 }))).collect());
    model.insert(
        UQ.to_owned(),
        (1..=3u32)
            .map(|i| {
                let id = format!("u{i:02}");
                (id.clone(), json!({ "id": id, "email": format!("e{i:02}"), "v": i64::from(i) }))
            })
            .collect(),
    );
    model
}

fn model_point(model: &Model, table: &str, key: &str) -> Option<i64> {
    model.get(table)?.get(key)?.get("v")?.as_i64()
}

fn model_window(model: &Model, table: &str, lo: &str, hi: &str) -> BTreeMap<String, i64> {
    model
        .get(table)
        .map(|t| {
            t.range(lo.to_owned()..=hi.to_owned())
                .map(|(k, row)| (k.clone(), row.get("v").and_then(JsonValue::as_i64).unwrap_or(i64::MIN)))
                .collect()
        })
        .unwrap_or_default()
}

fn model_apply(model: &mut Model, table: &str, key: &str, effect: &Effect) {
    let t = model.entry(table.to_owned()).or_default();
    match effect {
        Effect::Upsert(v) => {
            if table == UQ {
                // Uq 的值域是 email code；行同时带 email（终态比对用）与
                // v=code（点读校验复用 model_point 的 "v" 通道）。
                t.insert(key.to_owned(), json!({ "id": key, "email": email_of(*v), "v": v }));
            } else {
                t.insert(key.to_owned(), json!({ "id": key, "v": v }));
            }
        }
        Effect::Delete => {
            t.remove(key);
        }
    }
}

fn model_apply_uq(model: &mut Model, id: &str, email: &str) {
    model.entry(UQ.to_owned()).or_default().insert(id.to_owned(), json!({ "id": id, "email": email }));
}

/// 断言一：按实时提交顺序把已提交记录（delta 事务 + 成功事件）施加到参考
/// 模型；施加前校验读集，施加后与引擎终态逐表逐键相等（Uq 行比 email）。
/// 读集不符时按缺陷签名分类。
fn check_reference_model(db: &EmbedDb, committed: &[&TxnRecord], program: &Program, verdict: &mut Verdict) -> Result<(), String> {
    let mut model = initial_model(program);
    for (pos, txn) in committed.iter().enumerate() {
        for obs in &txn.reads {
            match obs {
                Obs::Point { table, key, value } => {
                    let now = model_point(&model, table, key);
                    if &now != value {
                        // culprit = 提交位置前对该键的最后一个写入者。
                        let culprit = committed[..pos].iter().rev().find(|c| c.final_effect(table, key).is_some());
                        let detail = format!("点读 {table}.{key} 观察到 {value:?}，参考模型在其提交位置为 {now:?}");
                        match culprit {
                            Some(c) => {
                                let message = classify_missed_write(txn, c, &format!("{table}.{key}"), detail);
                                if message.starts_with("[违例]") {
                                    verdict.violations.push(format!(
                                        "{} (base {}, seq {}, rt {}) {message}",
                                        txn.label(),
                                        txn.base,
                                        txn.seq().unwrap_or(0),
                                        txn.rt().unwrap_or(0)
                                    ));
                                } else {
                                    verdict.known_defects.push(message);
                                }
                            }
                            None => {
                                return Err(format!(
                                    "{} (base {}, seq {}): {detail}（无法归因到任何提交）",
                                    txn.label(),
                                    txn.base,
                                    txn.seq().unwrap_or(0)
                                ));
                            }
                        }
                    }
                }
                Obs::Range { table, lo, hi, rows } => {
                    let now = model_window(&model, table, lo, hi);
                    if now != *rows {
                        let mut diff: BTreeSet<String> = BTreeSet::new();
                        for (k, v) in rows {
                            if now.get(k) != Some(v) {
                                diff.insert(k.clone());
                            }
                        }
                        for (k, v) in &now {
                            if rows.get(k) != Some(v) {
                                diff.insert(k.clone());
                            }
                        }
                        for key in diff {
                            let culprit = committed[..pos].iter().rev().find(|c| c.final_effect(table, &key).is_some());
                            let detail = format!("范围读 {table} [{lo},{hi}] 看到 {key}={:?}，模型提交位置为 {:?}", rows.get(&key), now.get(&key));
                            match culprit {
                                Some(c) => {
                                    let message = classify_missed_write(txn, c, &format!("{table}.{key}"), detail);
                                    if message.starts_with("[违例]") {
                                        verdict.violations.push(format!(
                                            "{} (base {}, seq {}, rt {}) {message}",
                                            txn.label(),
                                            txn.base,
                                            txn.seq().unwrap_or(0),
                                            txn.rt().unwrap_or(0)
                                        ));
                                    } else {
                                        verdict.known_defects.push(message);
                                    }
                                }
                                None => {
                                    return Err(format!(
                                        "{} (base {}, seq {}): {detail}（无法归因到任何提交）",
                                        txn.label(),
                                        txn.base,
                                        txn.seq().unwrap_or(0)
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        for (table, key, effect) in &txn.writes {
            model_apply(&mut model, table, key, effect);
        }
        if txn.kind == TxnKind::RootUnique {
            if let Some((id, email)) = &txn.uq_row {
                model_apply_uq(&mut model, id, email);
            }
        }
    }
    // 引擎终态逐表比对。
    let view = db.read().map_err(|e| format!("final read: {e:?}"))?;
    for table in [TABLE, AUX] {
        let rows = view
            .query(&format!("{table}.all().collect()"), &empty())
            .map_err(|e| format!("final scan {table}: {e:?}"))?;
        let mut engine: BTreeMap<String, i64> = BTreeMap::new();
        for row in &rows {
            let id = row
                .get("id")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| format!("engine {table} row without id: {row}"))?;
            engine.insert(id.to_owned(), row.get("v").and_then(JsonValue::as_i64).unwrap_or(i64::MIN));
        }
        let mut reference: BTreeMap<String, i64> = BTreeMap::new();
        for (key, row) in model.get(table).cloned().unwrap_or_default() {
            reference.insert(key, row.get("v").and_then(JsonValue::as_i64).unwrap_or(i64::MIN));
        }
        if engine != reference {
            return Err(format!(
                "引擎终态 {table} 与参考模型不一致:\n  engine    = {engine:?}\n  reference = {reference:?}"
            ));
        }
    }
    // Uq：终态无重复 email（唯一不变量），且与模型逐行相等。
    let rows = view.query(&format!("{UQ}.all().collect()"), &empty()).map_err(|e| format!("final scan Uq: {e:?}"))?;
    let mut engine: BTreeMap<String, String> = BTreeMap::new();
    let mut emails: BTreeSet<String> = BTreeSet::new();
    for row in &rows {
        let id = row
            .get("id")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("engine Uq row without id: {row}"))?;
        let email = row
            .get("email")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("engine Uq row without email: {row}"))?;
        if !emails.insert(email.to_owned()) {
            return Err(format!("唯一不变量被破坏: {UQ} 终态存在重复 email {email}"));
        }
        engine.insert(id.to_owned(), email.to_owned());
    }
    let mut reference: BTreeMap<String, String> = BTreeMap::new();
    for (key, row) in model.get(UQ).cloned().unwrap_or_default() {
        reference.insert(key, row.get("email").and_then(JsonValue::as_str).unwrap_or_default().to_owned());
    }
    if engine != reference {
        return Err(format!(
            "引擎终态 {UQ} 与参考模型不一致:\n  engine    = {engine:?}\n  reference = {reference:?}"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 依赖图串行化检查器（裁判二）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeKind {
    Realtime,
    WriteWrite,
    WriteRead,
    ReadWrite,
}

#[derive(Debug)]
struct Edge {
    from: usize,
    to: usize,
    kind: EdgeKind,
    key: String,
    detail: String,
    /// true ⇒ 该 RW 边由已知缺陷（共享提交序号盲区）解释，环命中它时计入
    /// 缺陷统计而不是违例。
    defect: bool,
}

/// 已提交前缀（rt ≤ limit）对 `(table, key)` 的最后写入者索引与其值
/// （删除 = 不存在）。前缀内无人写过才回退到初始值。`committed` 必须按 rt
/// 升序；`limit = None` 表示空前缀。
fn last_writer_at_rt(committed: &[&TxnRecord], limit: Option<u64>, table: &str, key: &str, initials: &BTreeMap<String, BTreeMap<String, i64>>) -> (Option<usize>, Option<i64>) {
    let mut last: Option<(usize, Option<i64>)> = None;
    for (i, c) in committed.iter().enumerate() {
        match limit {
            Some(l) if c.rt().unwrap_or(0) > l => break,
            None => break,
            _ => {}
        }
        if let Some(effect) = c.final_effect(table, key) {
            last = Some((i, effect.value()));
        }
    }
    match last {
        Some((i, v)) => (Some(i), v),
        None => (None, initials.get(table).and_then(|t| t.get(key)).copied()),
    }
}

/// 读者 base 图像对应的 rt 上界：begin 之前完成的提交数恰为 begin_rt，
/// 故可见前缀为 rt ≤ begin_rt - 1；begin_rt = 0 时无可见前缀。
fn base_limit(t: &TxnRecord) -> Option<u64> {
    if t.begin_rt == 0 {
        None
    } else {
        Some(t.begin_rt - 1)
    }
}

/// 断言二：WW / WR / RW（first-consistent-read）依赖 + 实时提交链（rt 序），
/// 检环。环中若含已知缺陷边 ⇒ 计入缺陷统计；纯一致边成环 ⇒ 违例。
/// wholesale 事件无键读写，只通过实时链参与。
fn check_serialization_graph(committed: &[&TxnRecord], initials: &BTreeMap<String, BTreeMap<String, i64>>, verdict: &mut Verdict) -> Result<(), String> {
    let n = committed.len();
    let mut edges: Vec<Edge> = Vec::new();
    // 实时提交链（rt 序）。
    for i in 0..n.saturating_sub(1) {
        edges.push(Edge {
            from: i,
            to: i + 1,
            kind: EdgeKind::Realtime,
            key: String::new(),
            detail: format!("rt {} 先于 rt {} 提交", committed[i].rt().unwrap_or(0), committed[i + 1].rt().unwrap_or(0)),
            defect: false,
        });
    }
    for (ti, t) in committed.iter().enumerate() {
        let t_rt = t.rt().unwrap_or(0);
        // WW：同表同键写入按实时提交序。
        for (ui, u) in committed.iter().enumerate() {
            if u.rt().unwrap_or(0) <= t_rt {
                continue;
            }
            for (wt, key) in t.write_keys().intersection(&u.write_keys()) {
                edges.push(Edge {
                    from: ti,
                    to: ui,
                    kind: EdgeKind::WriteWrite,
                    key: format!("{wt}.{key}"),
                    detail: format!("{} 与 {} 写同键 {wt}.{key}", t.label(), u.label()),
                    defect: false,
                });
            }
        }
        // WR / RW：基于观察值与 first-consistent-read。
        for obs in &t.reads {
            match obs {
                Obs::Point { table, key, value } => {
                    // base 图像应包含所有 begin 之前已提交（rt < begin_rt）的写。
                    let (lw, base_value) = last_writer_at_rt(committed, base_limit(t), table, key, initials);
                    if value != &base_value {
                        if let Some(w) = lw {
                            let message = format!(
                                "{} 点读 {table}.{key}={value:?}，但 {} 在其 begin 之前已提交 {base_value:?}",
                                t.label(),
                                committed[w].label()
                            );
                            verdict.violations.push(format!("[违例] {message}"));
                            edges.push(Edge { from: ti, to: w, kind: EdgeKind::ReadWrite, key: format!("{table}.{key}"), detail: message, defect: false });
                        }
                    } else if let Some(w) = lw {
                        edges.push(Edge {
                            from: w,
                            to: ti,
                            kind: EdgeKind::WriteRead,
                            key: format!("{table}.{key}"),
                            detail: format!("{} 读到 {} 写入的 {table}.{key}={value:?}", t.label(), committed[w].label()),
                            defect: false,
                        });
                    }
                    // begin 之后提交的写：RW 反依赖。
                    for (ui, u) in committed.iter().enumerate() {
                        let u_rt = u.rt().unwrap_or(0);
                        if ui == ti || u_rt < t.begin_rt {
                            continue;
                        }
                        if let Some(effect) = u.final_effect(table, key) {
                            if effect.value() != *value {
                                let defect = u.rt().unwrap_or(0) >= t.begin_rt && u.seq().unwrap_or(0) <= t.base;
                                edges.push(Edge {
                                    from: ti,
                                    to: ui,
                                    kind: EdgeKind::ReadWrite,
                                    key: format!("{table}.{key}"),
                                    detail: format!("{} 点读 {table}.{key}={value:?}，{} 后提交并改写为 {:?}", t.label(), u.label(), effect.value()),
                                    defect,
                                });
                            }
                        }
                    }
                }
                Obs::Range { table, lo, hi, rows } => {
                    let mut candidates: BTreeSet<String> = initials
                        .get(table)
                        .map(|init| init.keys().filter(|k| k.as_str() >= lo.as_str() && k.as_str() <= hi.as_str()).cloned().collect())
                        .unwrap_or_default();
                    candidates.extend(rows.keys().cloned());
                    for c in committed {
                        candidates.extend(c.write_keys().into_iter().filter(|(wt, k)| wt == table && k.as_str() >= lo.as_str() && k.as_str() <= hi.as_str()).map(|(_, k)| k));
                    }
                    let mut expected: BTreeMap<String, i64> = BTreeMap::new();
                    let mut writers: BTreeMap<String, Option<usize>> = BTreeMap::new();
                    for key in &candidates {
                        let (w, v) = last_writer_at_rt(committed, base_limit(t), table, key, initials);
                        writers.insert(key.clone(), w);
                        if let Some(v) = v {
                            expected.insert(key.clone(), v);
                        }
                    }
                    if rows != &expected {
                        let mut diff: BTreeSet<String> = BTreeSet::new();
                        for (k, v) in rows {
                            if expected.get(k) != Some(v) {
                                diff.insert(k.clone());
                            }
                        }
                        for (k, v) in &expected {
                            if rows.get(k) != Some(v) {
                                diff.insert(k.clone());
                            }
                        }
                        for k in diff {
                            if let Some(Some(w)) = writers.get(&k) {
                                let message = format!(
                                    "{} 范围读 {table} [{lo},{hi}] 看到 {k}={:?}，其 base 图像应为 {:?}",
                                    t.label(),
                                    rows.get(&k),
                                    expected.get(&k)
                                );
                                verdict.violations.push(format!("[违例] {message}"));
                                edges.push(Edge { from: ti, to: *w, kind: EdgeKind::ReadWrite, key: format!("{table}.{k}"), detail: message, defect: false });
                            }
                        }
                    } else {
                        for (k, v) in rows {
                            if let Some(Some(w)) = writers.get(k) {
                                edges.push(Edge {
                                    from: *w,
                                    to: ti,
                                    kind: EdgeKind::WriteRead,
                                    key: format!("{table}.{k}"),
                                    detail: format!("{} 范围读看到 {} 写入的 {table}.{k}={v}", t.label(), committed[*w].label()),
                                    defect: false,
                                });
                            }
                        }
                    }
                    for (ui, u) in committed.iter().enumerate() {
                        let u_rt = u.rt().unwrap_or(0);
                        if ui == ti || u_rt < t.begin_rt {
                            continue;
                        }
                        for (wt, key) in u.write_keys() {
                            if wt != *table || key.as_str() < lo.as_str() || key.as_str() > hi.as_str() {
                                continue;
                            }
                            let effect = u.final_effect(&wt, &key).expect("present");
                            let changed = match effect {
                                Effect::Upsert(v) => rows.get(&key) != Some(v),
                                Effect::Delete => rows.contains_key(&key),
                            };
                            if changed {
                                let defect = u.rt().unwrap_or(0) >= t.begin_rt && u.seq().unwrap_or(0) <= t.base;
                                edges.push(Edge {
                                    from: ti,
                                    to: ui,
                                    kind: EdgeKind::ReadWrite,
                                    key: format!("{table}.{key}"),
                                    detail: format!("{} 范围读 {table} [{lo},{hi}]，{} 后提交并改动窗口键→{:?}", t.label(), u.label(), effect.value()),
                                    defect,
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    // 环检测（DFS）。
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (ei, edge) in edges.iter().enumerate() {
        adj[edge.from].push(ei);
    }
    let mut color = vec![0u8; n];
    let mut path: Vec<usize> = Vec::new();
    if let Some(cycle) = dfs_cycle(n, &adj, &edges, &mut color, &mut path) {
        let mut report = String::from("依赖图存在环 ⇒ 非可串行化:\n");
        let mut all_defect = true;
        for window in cycle.windows(2) {
            let (a, b) = (window[0], window[1]);
            let edge = edges.iter().find(|e| e.from == a && e.to == b).expect("edge on cycle path");
            if !edge.defect && edge.kind != EdgeKind::Realtime {
                all_defect = false;
            }
            report.push_str(&format!(
                "  {} --{:?}({})--> {}\n     {}\n",
                committed[a].label(),
                edge.kind,
                edge.key,
                committed[b].label(),
                edge.detail
            ));
        }
        if all_defect {
            verdict.known_defects.push(format!("环由已知缺陷边构成（共享提交序号盲区）:\n{report}"));
        } else {
            verdict.violations.push(format!("[违例] 依赖图成环:\n{report}"));
        }
    }
    Ok(())
}

fn dfs_cycle(n: usize, adj: &[Vec<usize>], edges: &[Edge], color: &mut Vec<u8>, path: &mut Vec<usize>) -> Option<Vec<usize>> {
    fn visit(u: usize, adj: &[Vec<usize>], edges: &[Edge], color: &mut Vec<u8>, path: &mut Vec<usize>) -> Option<Vec<usize>> {
        color[u] = 1;
        path.push(u);
        for &ei in &adj[u] {
            let v = edges[ei].to;
            match color[v] {
                1 => {
                    let start = path.iter().position(|&x| x == v).expect("v on path");
                    let mut cycle = path[start..].to_vec();
                    cycle.push(v);
                    return Some(cycle);
                }
                0 => {
                    if let Some(cycle) = visit(v, adj, edges, color, path) {
                        return Some(cycle);
                    }
                }
                _ => {}
            }
        }
        color[u] = 2;
        path.pop();
        None
    }
    for s in 0..n {
        if color[s] == 0 {
            if let Some(cycle) = visit(s, adj, edges, color, path) {
                return Some(cycle);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 虚假中止审计（裁判三）
// ---------------------------------------------------------------------------

/// 为被拒事务构造冲突证据链。
///
/// 第一遍（键级证据）：存在已提交 W，begin_rt(R) ≤ rt(W) ≤ 拒绝时刻，且
/// W 的写改动 R 的读集或写集键在 R base 图像处的值。
///
/// 第二遍（wholesale 围栏证据）：存在已提交的 wholesale 事件（DDL / 根路径
/// 唯一写，整体发布），其引擎序号落在 (base(R), reject_seq(R)]——按合同这
/// 足以围栏 R 的一切窗口，即使键不相交。base ≥ 事件序号的事务不受其围栏，
/// 落在窗口外 ⇒ 不构成证据（隐含断言：DDL 之后开启且键干净的事务
/// 不得被 wholesale 拒）。
///
/// 第二点五遍（保守围栏证据）：窗口内已提交 W 的 journal 触达键（含
/// savepoint 撤销写与同值重写）与 R 的读/写宇宙相交即可解释拒绝——引擎
/// change index 按键记录不比值（钉住的保守方向行为）。
///
/// 第三遍（回归归因）：若前两遍都构造不出，但存在 W 满足引擎自身的可见性
/// 判据 seq(W) > base(R) 且 W 写过 R 读/写过的键，而 W 实际在 R begin 之前
/// 就已提交（rt(W) < begin_rt(R)）——说明发布序号被并发提交回拨，R 的基线
/// 图像其实已含 W 的改动，拒绝是序号回归造成的虚假围栏 ⇒ 归入已知缺陷。
fn find_reject_evidence(r: &TxnRecord, committed: &[&TxnRecord], initials: &BTreeMap<String, BTreeMap<String, i64>>) -> Option<(String, bool)> {
    let reject_rt = r.reject_rt().unwrap_or(0);
    for w in committed {
        let w_rt = w.rt().unwrap_or(0);
        if w_rt < r.begin_rt || w_rt > reject_rt {
            continue;
        }
        for (wt, key) in w.write_keys() {
            let effect = w.final_effect(&wt, &key).expect("present");
            // 围栏键宇宙 = 存活写 ∪ savepoint 回滚撤销的写（§17.4：撤销写
            // 不撤销 journal 前像校验）。
            if r.fenced_keys().iter().any(|(t, k)| *t == wt && *k == key) {
                let prior = last_writer_at_rt(committed, base_limit(r), &wt, &key, initials).1;
                if effect.value() != prior {
                    return Some((
                        format!(
                            "WW: {} 写 {wt}.{key}（base 处值 {prior:?}），{} (rt {w_rt}) 改为 {:?}",
                            r.label(),
                            w.label(),
                            effect.value()
                        ),
                        false,
                    ));
                }
            }
            for obs in &r.reads {
                match obs {
                    Obs::Point { table, key: rk, value } if *table == wt && *rk == key => {
                        if effect.value() != *value {
                            return Some((
                                format!("RW: {} 点读 {wt}.{key}={value:?}，{} (rt {w_rt}) 改写为 {:?}", r.label(), w.label(), effect.value()),
                                false,
                            ));
                        }
                    }
                    Obs::Range { table, lo, hi, rows } if *table == wt && key.as_str() >= lo.as_str() && key.as_str() <= hi.as_str() => {
                        let changed = match effect {
                            Effect::Upsert(v) => rows.get(&key) != Some(v),
                            Effect::Delete => rows.contains_key(&key),
                        };
                        if changed {
                            return Some((
                                format!(
                                    "RW: {} 范围读 {wt} [{lo},{hi}]={rows:?}，{} (rt {w_rt}) 改动窗口键 {key}→{:?}",
                                    r.label(),
                                    w.label(),
                                    effect.value()
                                ),
                                false,
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // 第二遍：wholesale 事件围栏。
    if let Some(reject_seq) = r.reject_seq() {
        for w in committed {
            if !w.is_wholesale() {
                continue;
            }
            if let Some(w_seq) = w.seq() {
                if w_seq > r.base && w_seq <= reject_seq {
                    return Some((
                        format!(
                            "wholesale: {} (base {}) 被整体发布事件 {} ({:?}, seq {w_seq}) 围栏，序号落在 (base, reject_seq {reject_seq}]",
                            r.label(),
                            r.base,
                            w.label(),
                            w.kind
                        ),
                        false,
                    ));
                }
            }
        }
    }
    // 第二点五遍（保守围栏证据）：引擎 change index 按 journal 键记录发布——
    // 包括 savepoint 回滚撤销的写与同值重写（`same_value_rewrite_fence_is_
    // conservative` 钉住的方向性保守行为，值未变也围栏，只损并发不损正确性）。
    // 窗口内已提交 W 的 journal 触达键（存活 ∪ 撤销）与 R 的读/写宇宙相交，
    // 即足以解释拒绝；不再要求值必然变化。
    for w in committed {
        let w_rt = w.rt().unwrap_or(0);
        if w_rt < r.begin_rt || w_rt > reject_rt {
            continue;
        }
        for (wt, key) in w.fenced_keys() {
            let hits = r.fenced_keys().iter().any(|(t, k)| *t == wt && *k == key)
                || r.reads.iter().any(|obs| match obs {
                    Obs::Point { table, key: rk, .. } if *table == wt && *rk == key => true,
                    Obs::Range { table, lo, hi, .. } if *table == wt && key.as_str() >= lo.as_str() && key.as_str() <= hi.as_str() => true,
                    _ => false,
                });
            if hits {
                return Some((
                    format!(
                        "保守围栏: {} (rt {w_rt}) 的 journal 触达键 {wt}.{key}（含 savepoint 撤销写/同值重写）与 {} 的读/写宇宙相交",
                        w.label(),
                        r.label()
                    ),
                    false,
                ));
            }
        }
    }
    // 第三遍：序号回归造成的虚假围栏。
    for w in committed {
        let w_rt = w.rt().unwrap_or(0);
        if w_rt > reject_rt || w_rt >= r.begin_rt {
            continue;
        }
        if w.seq().unwrap_or(0) <= r.base {
            continue;
        }
        let touches = w.write_keys().into_iter().any(|(wt, key)| {
            r.fenced_keys().iter().any(|(t, k)| *t == wt && *k == key)
                || r.reads.iter().any(|obs| match obs {
                    Obs::Point { table, key: rk, .. } if *table == wt && *rk == key => true,
                    Obs::Range { table, lo, hi, .. } if *table == wt && key.as_str() >= lo.as_str() && key.as_str() <= hi.as_str() => true,
                    _ => false,
                })
        });
        if touches {
            return Some((
                format!(
                    "[已知缺陷:序号回拨虚假围栏] {} (base {}) 被拒，但 culprit {} (seq {}, rt {}) 在其 begin (rt {}) 之前就已提交，序号仍大于 base",
                    r.label(),
                    r.base,
                    w.label(),
                    w.seq().unwrap_or(0),
                    w_rt,
                    r.begin_rt
                ),
                true,
            ));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 扩展面断言
// ---------------------------------------------------------------------------

/// 重放模型 Uq 表到已提交前缀（rt ≤ limit；`None` = 空前缀），返回可见
/// email 集合。种子行 u01..u03 起步，delta 事务的 Uq 写与根事件插入按
/// rt 序施加，删除释放占值。
fn uq_emails_at(committed: &[&TxnRecord], limit: Option<u64>) -> BTreeSet<String> {
    let mut rows: BTreeMap<String, String> = (1..=3u32)
        .map(|i| (format!("u{i:02}"), format!("e{i:02}")))
        .collect();
    for c in committed {
        match limit {
            Some(l) if c.rt().unwrap_or(0) > l => break,
            None => break,
            _ => {}
        }
        for (t, k, e) in &c.writes {
            if t != UQ {
                continue;
            }
            match e {
                Effect::Upsert(code) => {
                    rows.insert(k.clone(), email_of(*code));
                }
                Effect::Delete => {
                    rows.remove(k);
                }
            }
        }
        if c.kind == TxnKind::RootUnique {
            if let Some((id, email)) = &c.uq_row {
                rows.insert(id.clone(), email.clone());
            }
        }
    }
    rows.into_values().collect()
}

/// 断言 b：每笔 UniqueViolation 拒绝（根路径事件或 delta 事务）必须能在
/// 模型可见前缀找到该 email 的占值者，否则记「虚假唯一拒绝」违例。
/// - 语句时 / 根路径拒绝：前缀 = 事务 base（rt ≤ begin_rt - 1，base 图像
///   钉在 begin，之后的并发提交对语句时校验不可见）；
/// - delta 提交时拒绝：前缀 = 本次提交尝试之前的全部已提交（rt ≤
///   reject_rt - 1，提交在时钟锁下，协调器复校验对照的正是该 root）。
fn check_unique_rejections(committed: &[&TxnRecord], rejected: &[&TxnRecord], verdict: &mut Verdict) {
    for e in rejected {
        let Some(email) = &e.reject_email else {
            verdict.violations.push(format!("[违例] UniqueRejected {} 缺少 reject_email", e.label()));
            continue;
        };
        let limit = if e.reject_at_exec {
            e.begin_rt.checked_sub(1)
        } else {
            e.reject_rt().and_then(|r| r.checked_sub(1))
        };
        let visible = uq_emails_at(committed, limit);
        if !visible.contains(email) {
            verdict.violations.push(format!(
                "[虚假唯一拒绝] {} (email {email}) 在{}被 UniqueViolation 拒绝，但模型可见前缀 (rt≤{limit:?}) 不含该 email: {visible:?}",
                e.label(),
                if e.reject_at_exec { "语句时" } else { "提交时" },
            ));
        }
    }
}

/// 断言 a：schema_version 严格单调（每次 DDL 恰好 +1、无空洞），终值 =
/// 初始 + DDL 数。
fn check_schema_versions(db: &EmbedDb, committed: &[&TxnRecord], v_start: u32, verdict: &mut Verdict) {
    let mut expect = v_start;
    for c in committed {
        if c.kind != TxnKind::Ddl {
            continue;
        }
        match c.ddl_versions {
            Some((before, after)) => {
                if before != expect {
                    verdict.violations.push(format!(
                        "[schema 版本非单调] {} version_before {before} ≠ 期望 {expect}",
                        c.label()
                    ));
                }
                if after <= before {
                    verdict.violations.push(format!(
                        "[schema 版本未推进] {} migrate 后版本 {before} -> {after}",
                        c.label()
                    ));
                }
                expect = after;
            }
            None => verdict.violations.push(format!("[违例] DDL 事件 {} 缺少版本记录", c.label())),
        }
    }
    match db.schema_version() {
        Ok(Some(v)) => {
            if v != expect {
                verdict.violations.push(format!(
                    "[schema 终值不符] 最终版本 {v} ≠ 初始 {v_start} + DDL 推进后的 {expect}"
                ));
            }
        }
        Ok(None) => verdict.violations.push("[schema 终值不符] 最终 schema_version 为空".to_owned()),
        Err(error) => verdict.violations.push(format!("[违例] 读取 schema_version 失败: {error:?}")),
    }
}

// ---------------------------------------------------------------------------
// 一轮差分
// ---------------------------------------------------------------------------

struct RoundStats {
    committed: usize,
    rejected: usize,
    duplicate_seq: usize,
    ddl: usize,
    root_unique: usize,
    unique_violations: usize,
    /// delta 事务被 UniqueViolation 拒的次数（语句时 + 提交时）。
    uq_delta_rejects: usize,
    /// 含事务内 Uq 写（插 / 删）的 delta 事务数。
    uq_txns: usize,
    /// 含 savepoint 的 delta 事务数。
    savepoint_txns: usize,
    /// Aux 表范围读语句数（跨表范围幻读面）。
    aux_range_reads: usize,
    verdict: Verdict,
}

fn run_round(seed: u64) -> RoundStats {
    let program = generate(seed);
    let db = Arc::new(EmbedDb::open_in_memory().expect("open in-memory"));
    db.ensure_schema(SCHEMA_MULTI).expect("ensure multi-table schema");
    for key in &program.seeded {
        db.execute(&format!("{TABLE}::insert({{ id: \"{key}\", v: 0 }})"), &empty()).expect("seed Rec");
    }
    for key in &program.aux {
        db.execute(&format!("{AUX}::insert({{ id: \"{key}\", v: 0 }})"), &empty()).expect("seed Aux");
    }
    for i in 1..=3u32 {
        db.execute(&format!("{UQ}::insert({{ id: \"u{i:02}\", email: \"e{i:02}\" }})"), &empty()).expect("seed Uq");
    }
    let v_start = db.schema_version().expect("schema version").expect("non-empty");
    let n_threads = program.threads.len();
    let n_txns = program.threads[0].len();
    let has_events = program.events.iter().any(|e| !e.is_empty());
    let gate_threads = n_threads + usize::from(has_events);
    let gates: Arc<Vec<RoundGate>> = Arc::new((0..n_txns).map(|_| RoundGate::new(gate_threads)).collect());
    let clock: Arc<RoundClock> = Arc::new(RoundClock::new());
    let mut handles = Vec::new();
    for t in 0..n_threads {
        let db = Arc::clone(&db);
        let scripts = program.threads[t].clone();
        let gates = Arc::clone(&gates);
        let clock = Arc::clone(&clock);
        let lockstep = program.lockstep;
        handles.push(thread::spawn(move || {
            let mut records = Vec::with_capacity(scripts.len());
            for (i, script) in scripts.iter().enumerate() {
                records.push(run_script(&db, &clock, t, i, script, if lockstep { Some(&gates[i]) } else { None }, !lockstep));
            }
            records
        }));
    }
    if has_events {
        let db = Arc::clone(&db);
        let clock = Arc::clone(&clock);
        let gates = Arc::clone(&gates);
        let events = program.events.clone();
        handles.push(thread::spawn(move || {
            let mut records = Vec::new();
            let mut index = 0usize;
            for (r, round_events) in events.iter().enumerate() {
                gates[r].pass();
                for spec in round_events {
                    records.push(run_event(&db, &clock, index, spec));
                    index += 1;
                }
            }
            records
        }));
    }
    let mut history: Vec<TxnRecord> = Vec::new();
    for handle in handles {
        history.extend(handle.join().expect("thread joined"));
    }

    let mut initials: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    initials.insert(TABLE.to_owned(), program.seeded.iter().map(|k| (k.clone(), 0i64)).collect());
    initials.insert(AUX.to_owned(), program.aux.iter().map(|k| (k.clone(), 0i64)).collect());
    initials.insert(UQ.to_owned(), (1..=3i64).map(|i| (format!("u{i:02}"), i)).collect());
    let mut committed: Vec<&TxnRecord> = history.iter().filter(|r| matches!(r.outcome, Outcome::Committed(..))).collect();
    // 排序基准：测试侧实时提交序（引擎序号在并发提交下可重复，见缺陷说明）。
    committed.sort_by_key(|r| r.rt().unwrap_or(0));
    // 统计引擎序号重复（已知缺陷的直接证据）。
    let mut seqs: Vec<u64> = committed.iter().filter_map(|r| r.seq()).collect();
    seqs.sort_unstable();
    let duplicate_seq = seqs.len() - seqs.iter().collect::<BTreeSet<_>>().len();
    let rejected: Vec<&TxnRecord> = history.iter().filter(|r| matches!(r.outcome, Outcome::RejectedConflict(..))).collect();
    let unique_rejected: Vec<&TxnRecord> = history.iter().filter(|r| matches!(r.outcome, Outcome::UniqueRejected(..))).collect();
    let aborted: Vec<&TxnRecord> = history.iter().filter(|r| matches!(r.outcome, Outcome::AbortedOther(_))).collect();
    if !aborted.is_empty() {
        panic!(
            "seed {seed}: 出现非冲突类事务/事件失败（语句报错或引擎异常）:\n{}\n程序:\n{}",
            aborted
                .iter()
                .map(|r| format!("  {} {:?}: {:?}", r.label(), r.kind, r.outcome))
                .collect::<Vec<_>>()
                .join("\n"),
            dump_program(seed, &program, &history),
        );
    }

    let mut verdict = Verdict::default();
    if let Err(problem) = check_reference_model(&db, &committed, &program, &mut verdict) {
        panic!("seed {seed}: 参考模型不一致\n{problem}\n程序:\n{}", dump_program(seed, &program, &history));
    }
    check_serialization_graph(&committed, &initials, &mut verdict).ok();
    for r in &rejected {
        match find_reject_evidence(r, &committed, &initials) {
            None => {
                verdict.violations.push(format!(
                    "[可疑虚假中止] seed {seed}: {} (base {}, begin_rt {}, 拒绝于 rt {}/seq {}) 构造不出冲突证据链\n  脚本: {:?}\n  读集: {:?}\n  写集: {:?}",
                    r.label(),
                    r.base,
                    r.begin_rt,
                    r.reject_rt().unwrap_or(0),
                    r.reject_seq().unwrap_or(0),
                    r.script.ops,
                    r.reads,
                    r.writes
                ));
            }
            Some((message, true)) => verdict.known_defects.push(message),
            Some((_, false)) => {}
        }
    }
    check_unique_rejections(&committed, &unique_rejected, &mut verdict);
    check_schema_versions(&db, &committed, v_start, &mut verdict);
    let savepoint_txns = history.iter().filter(|r| r.script.ops.iter().any(|op| matches!(op, Op::Savepoint(_)))).count();
    let uq_txns = history
        .iter()
        .filter(|r| r.script.ops.iter().any(|op| matches!(op, Op::UqInsertObserved(..) | Op::UqDeleteObserved(..))))
        .count();
    let aux_range_reads = history
        .iter()
        .flat_map(|r| r.script.ops.iter())
        .filter(|op| matches!(op, Op::ReadRange(t, _, _) if *t == AUX))
        .count();
    RoundStats {
        committed: committed.len(),
        rejected: rejected.len(),
        duplicate_seq,
        ddl: committed.iter().filter(|c| c.kind == TxnKind::Ddl).count(),
        root_unique: history.iter().filter(|r| r.kind == TxnKind::RootUnique).count(),
        unique_violations: unique_rejected.len(),
        uq_delta_rejects: unique_rejected.iter().filter(|r| r.thread != usize::MAX).count(),
        uq_txns,
        savepoint_txns,
        aux_range_reads,
        verdict,
    }
}

fn dump_program(seed: u64, program: &Program, history: &[TxnRecord]) -> String {
    let mut out = format!(
        "seed = {seed}, lockstep = {}, threads = {}, txns/thread = {}\n",
        program.lockstep,
        program.threads.len(),
        program.threads[0].len()
    );
    for (t, scripts) in program.threads.iter().enumerate() {
        for (i, script) in scripts.iter().enumerate() {
            let record = history.iter().find(|r| r.thread == t && r.index == i);
            let outcome = record
                .map(|r| match &r.outcome {
                    Outcome::Committed(s, rt) => format!("committed(seq {s}, rt {rt})"),
                    Outcome::RejectedConflict(s, rt) => format!("rejected(seq≤{s}, rt≤{rt})"),
                    Outcome::UniqueRejected(s, rt) => format!("unique-rejected(seq≤{s}, rt≤{rt})"),
                    Outcome::AbortedOther(m) => format!("aborted({m})"),
                })
                .unwrap_or_default();
            let base = record.map(|r| (r.base, r.begin_rt)).unwrap_or((0, 0));
            out.push_str(&format!("  T{}.{} base={} begin_rt={} {:?} -> {}\n", t, i, base.0, base.1, script.ops, outcome));
        }
    }
    let mut ei = 0usize;
    for (r, round_events) in program.events.iter().enumerate() {
        for spec in round_events {
            let record = history.iter().find(|x| x.thread == usize::MAX && x.index == ei);
            let outcome = record
                .map(|x| match &x.outcome {
                    Outcome::Committed(s, rt) => format!("committed(seq {s}, rt {rt})"),
                    Outcome::UniqueRejected(s, rt) => format!("unique-rejected(seq {s}, rt {rt})"),
                    other => format!("{other:?}"),
                })
                .unwrap_or_default();
            out.push_str(&format!("  E{ei} (round {r}) {spec:?} -> {outcome}\n"));
            ei += 1;
        }
    }
    out
}

fn seeds() -> Vec<u64> {
    match std::env::var("SERIAL_REFERENCE_SEEDS") {
        Ok(spec) => spec
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<u64>().expect("seed must be u64"))
            .collect(),
        Err(_) => (0..64).collect(),
    }
}

// ---------------------------------------------------------------------------
// 测试入口
// ---------------------------------------------------------------------------

/// 主差分测试：默认 64 轮随机并发程序（含多表、DDL、根路径唯一 wholesale
/// 事件）。三个裁判 + 扩展面断言全部执行；已知引擎缺陷（共享提交序号盲区）
/// 命中计入统计并打印，其余违例（含可疑虚假中止、虚假唯一拒绝、唯一不变量
/// 破坏、schema 版本异常）一律 FAIL。
#[test]
fn serialization_differential_random() {
    let seed_list = seeds();
    let mut totals = (0usize, 0usize, 0usize);
    let mut event_totals = (0usize, 0usize, 0usize);
    let mut surface = (0usize, 0usize, 0usize, 0usize);
    let mut defects: Vec<String> = Vec::new();
    let mut violations: Vec<String> = Vec::new();
    for seed in &seed_list {
        let stats = run_round(*seed);
        totals.0 += stats.committed;
        totals.1 += stats.rejected;
        totals.2 += stats.duplicate_seq;
        event_totals.0 += stats.ddl;
        event_totals.1 += stats.root_unique;
        event_totals.2 += stats.unique_violations;
        surface.0 += stats.uq_txns;
        surface.1 += stats.savepoint_txns;
        surface.2 += stats.aux_range_reads;
        surface.3 += stats.uq_delta_rejects;
        defects.extend(stats.verdict.known_defects);
        violations.extend(stats.verdict.violations);
    }
    eprintln!(
        "serial_reference: {} 轮 — 提交 {}（含事件），冲突拒绝 {}，wholesale 事件: DDL {} / 根唯一写 {}（UniqueViolation 合计 {}），重复提交序号事件 {}，已知缺陷命中 {}，违例 {}",
        seed_list.len(),
        totals.0,
        totals.1,
        event_totals.0,
        event_totals.1,
        event_totals.2,
        totals.2,
        defects.len(),
        violations.len()
    );
    eprintln!(
        "  扩展面: 事务内 Uq 写事务 {}（其中 UniqueViolation 拒 {}），savepoint 事务 {}，Aux 范围读 {}",
        surface.0, surface.3, surface.1, surface.2
    );
    for sample in defects.iter().take(5) {
        eprintln!("  已知缺陷样例: {sample}");
    }
    if !violations.is_empty() {
        panic!("发现 {} 例无法归因于已知缺陷的违例:\n{}", violations.len(), violations.join("\n"));
    }
}

/// 句柄丢弃回收与参考模型无交互污染：丢弃的事务不得出现在提交历史，
/// 不得改动终态与提交序号，后续同键事务仍能提交。
#[test]
fn dropped_handle_leaves_no_commit_trace() {
    let db = Arc::new(EmbedDb::open_in_memory().expect("open"));
    db.ensure_schema(SCHEMA).expect("schema");
    db.execute(&format!("{TABLE}::insert({{ id: \"k01\", v: 0 }})"), &empty()).expect("seed");
    let before = db.read().expect("view").sequence();

    let txn = db.begin_write().expect("begin");
    txn.execute(&format!("{TABLE}::update({{ id: \"k01\", v: 99 }})"), &empty()).expect("stage");
    drop(txn);

    let after = db.read().expect("view").sequence();
    assert_eq!(before, after, "dropped handle must not advance the commit sequence");
    let rows = db.query(&format!("{TABLE}.first(r => r.id == \"k01\")"), &empty()).expect("read");
    assert_eq!(
        rows.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64),
        Some(0),
        "dropped handle must not publish"
    );

    // 丢弃未留下任何围栏：同键新事务照常提交。
    let retry = db.begin_write().expect("begin retry");
    retry.execute(&format!("{TABLE}::update({{ id: \"k01\", v: 5 }})"), &empty()).expect("stage retry");
    retry.commit().expect("retry commit");
    let rows = db.query(&format!("{TABLE}.first(r => r.id == \"k01\")"), &empty()).expect("read");
    assert_eq!(rows.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64), Some(5));
}

/// 合同 §17.4：savepoint 回滚只撤销写，读依赖必须保留。
/// 事务 A 先读 K，savepoint，写 K，回滚到 savepoint；B 改 K 提交；
/// A 提交必须被拒（读/写依赖仍在）。
#[test]
fn savepoint_rollback_keeps_read_dependency() {
    let db = Arc::new(EmbedDb::open_in_memory().expect("open"));
    db.ensure_schema(SCHEMA).expect("schema");
    db.execute(&format!("{TABLE}::insert({{ id: \"k01\", v: 0 }})"), &empty()).expect("seed");

    let a = db.begin_write().expect("begin a");
    let seen = a.query(&format!("{TABLE}.first(r => r.id == \"k01\")"), &empty()).expect("a reads k01");
    assert_eq!(seen.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64), Some(0));
    a.savepoint("sp").expect("savepoint");
    a.execute(&format!("{TABLE}::update({{ id: \"k01\", v: 42 }})"), &empty()).expect("a writes k01");
    a.rollback_to_savepoint("sp").expect("rollback to savepoint");

    let b = db.begin_write().expect("begin b");
    b.execute(&format!("{TABLE}::update({{ id: \"k01\", v: 7 }})"), &empty()).expect("b writes k01");
    b.commit().expect("b commits");

    let error = a.commit().expect_err("savepoint rollback must not drop the dependency on k01");
    assert!(
        matches!(error, EmbedError::Database(DbError::TransactionConflict { .. })),
        "expected TransactionConflict, got {error:?}"
    );
    let rows = db.query(&format!("{TABLE}.first(r => r.id == \"k01\")"), &empty()).expect("read");
    assert_eq!(rows.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64), Some(7), "the loser publishes nothing");
}

/// 序号缺陷回归守卫（曾为差分测试命中的真实缺陷，修复后常开）：
/// `write_transaction_delta` 曾用事务自身 base 图像 bump 提交序号，并发
/// 提交同一 base 时返回相同序号，且提交校验按「记录序号 > base」判改动，
/// 序号等于 base 的迟到提交对后续读者不可见 ⇒ 可串行化被破坏。
///
/// 场景（全单线程句柄交错，无时钟依赖）：
/// 1. A、B 同 base 开启；A 改 k1 提交得 s；C 开启（base s）读 k2；
/// 2. B 改 k2 提交必须得严格大于 s 的新序号（不再是 s）；
/// 3. C 提交：合同要求被拒（B 先于 C 提交、C 漏读 B 的写）。
#[test]
fn concurrent_commits_share_sequence_is_engine_defect() {
    let db = Arc::new(EmbedDb::open_in_memory().expect("open"));
    db.ensure_schema(SCHEMA).expect("schema");
    db.execute(&format!("{TABLE}::insert({{ id: \"k01\", v: 0 }})"), &empty()).expect("seed k01");
    db.execute(&format!("{TABLE}::insert({{ id: \"k02\", v: 0 }})"), &empty()).expect("seed k02");

    let a = db.begin_write().expect("begin a");
    let b = db.begin_write().expect("begin b");
    assert_eq!(a.base_sequence(), b.base_sequence(), "A and B share one base");

    a.execute(&format!("{TABLE}::update({{ id: \"k01\", v: 1 }})"), &empty()).expect("a writes k01");
    let seq_a = a.commit().expect("a commits");

    let c = db.begin_write().expect("begin c");
    assert_eq!(c.base_sequence(), seq_a, "C sees A's commit as its base");
    let seen = c.query(&format!("{TABLE}.first(r => r.id == \"k02\")"), &empty()).expect("c reads k02");
    assert_eq!(seen.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64), Some(0), "C reads k02 before B commits");

    b.execute(&format!("{TABLE}::update({{ id: \"k02\", v: 2 }})"), &empty()).expect("b writes k02");
    let seq_b = b.commit().expect("b commits");
    assert!(seq_b > seq_a, "DEFECT: every commit must advance the sequence, got a={seq_a} b={seq_b}");

    // B 已先于 C 提交；C 读漏了 B 对 k02 的写 ⇒ 可串行化要求拒绝 C。
    let error = c.commit().expect_err("DEFECT: C missed B's committed write to its read set and must be rejected");
    assert!(matches!(error, EmbedError::Database(DbError::TransactionConflict { .. })), "got {error:?}");
}

/// §17.4 确定性钉住：savepoint 链 ≥4 层 + 中间回滚 + 部分释放的组合。
/// 三类围栏在回滚后都必须保留：
/// - 读围栏：A 读 k01，多层保存点之间写 k02..k04，回滚到 sp1（撤销 k03/k04）
///   并释放 sp0；B 提交改 k01 ⇒ A 提交必须被拒（撤销写不撤销读）；
/// - journal 键围栏：C 纯写 k05（无读）后回滚撤销写；D 提交改 k05 ⇒ C 被拒
///   （被撤销的写仍按首次触达前像参与提交校验）；
/// - 部分释放语义：E 释放 sp0 后继续写并提交成功；回滚到已随链丢弃的 sp2
///   是语句错误而非冲突。
#[test]
fn deep_savepoint_nested_rollback_keeps_read_fence() {
    let db = Arc::new(EmbedDb::open_in_memory().expect("open"));
    db.ensure_schema(SCHEMA).expect("schema");
    for key in ["k01", "k02", "k03", "k04", "k05", "k06", "k07"] {
        db.execute(&format!("{TABLE}::insert({{ id: \"{key}\", v: 0 }})"), &empty()).expect("seed");
    }
    let value_of = |rows: &[JsonValue], id: &str| {
        rows.iter()
            .find(|r| r.get("id").and_then(JsonValue::as_str) == Some(id))
            .and_then(|r| r.get("v"))
            .and_then(JsonValue::as_i64)
    };

    // A：四层链 + 中间回滚 + 部分释放，读围栏必须保留。
    let a = db.begin_write().expect("begin a");
    let seen = a.query(&format!("{TABLE}.first(r => r.id == \"k01\")"), &empty()).expect("a reads k01");
    assert_eq!(seen.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64), Some(0));
    a.savepoint("sp0").expect("sp0");
    a.execute(&format!("{TABLE}::update({{ id: \"k02\", v: 20 }})"), &empty()).expect("a writes k02");
    a.savepoint("sp1").expect("sp1");
    a.execute(&format!("{TABLE}::update({{ id: \"k03\", v: 30 }})"), &empty()).expect("a writes k03");
    a.savepoint("sp2").expect("sp2");
    a.execute(&format!("{TABLE}::update({{ id: \"k04\", v: 40 }})"), &empty()).expect("a writes k04");
    a.savepoint("sp3").expect("sp3");
    a.rollback_to_savepoint("sp1").expect("rollback to sp1 undoes k03/k04");
    a.release_savepoint("sp0").expect("partial release of sp0");
    let gone = a.rollback_to_savepoint("sp2");
    assert!(gone.is_err(), "savepoints above the rollback point must be gone: {gone:?}");

    let b = db.begin_write().expect("begin b");
    b.execute(&format!("{TABLE}::update({{ id: \"k01\", v: 7 }})"), &empty()).expect("b writes k01");
    b.commit().expect("b commits");

    let error = a.commit().expect_err("nested rollback must not drop the read fence (§17.4)");
    assert!(matches!(error, EmbedError::Database(DbError::TransactionConflict { .. })), "got {error:?}");
    let rows = db.query(&format!("{TABLE}.all().collect()"), &empty()).expect("read");
    assert_eq!(value_of(&rows, "k01"), Some(7));
    assert_eq!(value_of(&rows, "k02"), Some(0), "the rejected transaction publishes nothing");
    assert_eq!(value_of(&rows, "k03"), Some(0), "undone writes never publish");
    assert_eq!(value_of(&rows, "k04"), Some(0));

    // C：纯写被撤销（无读），journal 前像围栏仍在。
    let c = db.begin_write().expect("begin c");
    c.savepoint("sp").expect("c sp");
    c.execute(&format!("{TABLE}::update({{ id: \"k05\", v: 50 }})"), &empty()).expect("c writes k05");
    c.rollback_to_savepoint("sp").expect("c undo k05 write");
    let d = db.begin_write().expect("begin d");
    d.execute(&format!("{TABLE}::update({{ id: \"k05\", v: 9 }})"), &empty()).expect("d writes k05");
    d.commit().expect("d commits");
    let error = c.commit().expect_err("the undone write key stays fenced by the journal pre-image");
    assert!(matches!(error, EmbedError::Database(DbError::TransactionConflict { .. })), "got {error:?}");

    // E：部分释放后正常提交不受影响。
    let e = db.begin_write().expect("begin e");
    e.savepoint("sp0").expect("e sp0");
    e.execute(&format!("{TABLE}::update({{ id: \"k06\", v: 60 }})"), &empty()).expect("e writes k06");
    e.release_savepoint("sp0").expect("e release sp0");
    e.execute(&format!("{TABLE}::update({{ id: \"k07\", v: 70 }})"), &empty()).expect("e writes k07");
    e.commit().expect("e commits");
    let rows = db.query(&format!("{TABLE}.all().collect()"), &empty()).expect("read");
    assert_eq!(value_of(&rows, "k06"), Some(60));
    assert_eq!(value_of(&rows, "k07"), Some(70));
    assert_eq!(value_of(&rows, "k05"), Some(9), "the disjoint winner keeps its value");
}

/// TTL/lease 过期交错（引擎走 `Connection` 的 KV/lease 面）。§17.2 时钟合同
/// （本波修复，常开守卫）：记录可见性由连接注入的快照时钟判定——root 即时钟
/// 读以本次操作时刻为快照；`ReadView`/`WriteTxn` 在打开时钉住时钟，快照内容
/// 跨墙钟时间逐字节稳定（缺口 B 闭合）；过期在事务快照内对读与暂存写对称
/// （缺口 C 闭合）。lease 是运维锁，豁免注入，恒读活系统时钟。假钟确定性
/// 推进，无 sleep 裕量（缺口 A 闭合）。
#[test]
fn ttl_lease_expiry_commit_mirror_interleaving() {
    let conn = Connection::open_in_memory().expect("open");
    let fake_now = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&fake_now);
    conn.set_clock_for_test(move || clock.load(Ordering::SeqCst));
    let tick = |ms: u64| fake_now.store(ms, Ordering::SeqCst);

    // --- 缺口 B：钉住视图内容逐字节稳定 ---
    conn.put_with_ttl("session/a", b"live", Duration::from_millis(100)).expect("ttl put");
    assert_eq!(conn.get("session/a").expect("get").as_deref(), Some(&b"live"[..]), "deadline 前可见");
    let view = conn.read_view().expect("read view");
    let pinned_seq = view.sequence();
    assert_eq!(view.get("session/a").expect("view read").as_deref(), Some(&b"live"[..]));
    tick(500);
    assert_eq!(conn.get("session/a").expect("get"), None, "root 即时钟读：deadline 后翻 None");
    assert_eq!(view.get("session/a").expect("view read after expiry").as_deref(), Some(&b"live"[..]), "缺口 B：钉住视图跨墙钟时间字节稳定");
    assert_eq!(view.sequence(), pinned_seq, "视图序号钉住不变");

    // --- 缺口 C：事务快照内可见性对称 ---
    // 钉在 live 时刻的事务：Some 恒 Some，提交校验按钉住钟评估、不随墙钟漂移。
    tick(0);
    let mut a = conn.begin_write().expect("begin a");
    assert_eq!(a.get("session/a").expect("txn read").as_deref(), Some(&b"live"[..]), "基线未过期");
    a.put("session/other", b"x").expect("stage other");
    tick(900);
    a.commit().expect("live-snapshot 事务不得被过期漂移打断");

    // 钉在 expired 时刻的事务：读不可见、前像按缺席记录，暂存写照常提交
    // （与读可见性对称，不再是「只读不可见、暂存写可见」的分裂语义）。
    let mut w = conn.begin_write().expect("begin w");
    assert_eq!(w.get("session/a").expect("txn read"), None, "快照内已过期：读不可见");
    w.put("session/a", b"rewritten").expect("stage write over expired record");
    tick(1000);
    w.commit().expect("expired-snapshot 暂存写不得因漂移冲突");

    // --- evict 发布走正常提交围栏（无特判）---
    tick(0);
    let mut witness = conn.begin_write().expect("begin witness");
    assert_eq!(witness.get("session/a").expect("witness read").as_deref(), Some(&b"rewritten"[..]), "快照内仍可见");
    witness.put("session/w", b"1").expect("stage witness");
    tick(100000);
    let report = conn.evict_expired("session/", database_types::EvictBudget { max_records: usize::MAX }).expect("evict");
    assert!(report.evicted_records >= 1, "过期记录必须被物理移除：{report:?}");
    let error = witness.commit().expect_err("观察了被 evict 键的事务必须被正常提交围栏拒绝");
    assert!(matches!(error, DbError::TransactionConflict { .. }), "evict 围栏：{error}");

    // 钉住视图对物理 evict 免疫：快照图像独立于后续发布。
    assert_eq!(view.get("session/a").expect("view read after evict").as_deref(), Some(&b"live"[..]), "视图对 evict 免疫");
    assert_eq!(conn.get("session/a").expect("get"), None, "新 root 读看到 evict");

    // --- lease 豁免：租约恒读活时钟，假钟推进不能使它过期 ---
    let token = conn
        .claim_lease("job/1", "worker-1", Duration::from_secs(60), LeaseExpectation::AbsentOrExpired)
        .expect("claim lease");
    tick(10 * 60 * 1000 + 100000);
    let mut batch = Batch::new();
    batch.put("row/out/1", b"result");
    conn.commit_with_lease(&token, batch).expect("lease 读活时钟：假钟推进十分钟不影响它");
    // ttl=0 的 lease 在活时钟下立即过期（`deadline <= now`，确定性、无 sleep）。
    let dead_token = conn
        .claim_lease("job/2", "worker-2", Duration::ZERO, LeaseExpectation::AbsentOrExpired)
        .expect("claim zero ttl");
    let mut batch2 = Batch::new();
    batch2.put("row/out/2", b"late");
    let error = conn.commit_with_lease(&dead_token, batch2).expect_err("zero-ttl lease 必须立即过期");
    assert!(matches!(error, DbError::LeaseExpired { .. }), "zero-ttl lease：{error}");
    // 过期 lease 按 AbsentOrExpired 重领成功（活时钟语义）。
    let token3 = conn
        .claim_lease("job/2", "worker-3", Duration::from_secs(60), LeaseExpectation::AbsentOrExpired)
        .expect("reclaim after expiry");
    let mut batch3 = Batch::new();
    batch3.put("row/out/2", b"result3");
    conn.commit_with_lease(&token3, batch3).expect("fresh lease commits");
    assert_eq!(conn.get("row/out/2").expect("get").as_deref(), Some(&b"result3"[..]));
}

/// Install a deterministic fake clock on the connection and hand back its
/// counter so the test advances it explicitly (§17.2, no sleep margins).
fn fake_clock(conn: &Connection) -> Arc<AtomicU64> {
    let fake_now = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&fake_now);
    conn.set_clock_for_test(move || clock.load(Ordering::SeqCst));
    fake_now
}

/// TTL 单一权威可见性守卫（第七轮任务 2，常开）。deadline 行是唯一过期权威
/// （`retention::expired_keys` / `is_expired_bytes`），所有读面必须一致：
/// - root 即时钟：KV 点读、KV 前缀扫描、VOS 查询、SQL 查询在 deadline 后全部
///   隐藏同一记录（此前只有点读过滤，查询/扫描面与它分裂）。
/// - 钉住视图与事务快照：钉在 deadline 之前 ⇒ 跨墙钟推进三个面仍全部可见
///   （§17.2 字节稳定），暂存写照常提交；钉在 deadline 之后 ⇒ 三个面全部
///   不可见。
/// 文件后端额外钉住两条合同：收窄读窗随语句窗携带 deadline 行（冷重开后查询
/// 仍隐藏过期行），且 evict 走 root delta 发布——窗口外的大记录（spill 块行
/// 不在语句窗内）与预算外未逐出的记录经冷重开证明字节完整。
#[test]
fn ttl_visibility_is_one_authority_across_surfaces() {
    /// One full visibility round against any backend, at fake clock 0 → 200.
    fn assert_ttl_surfaces(conn: &Connection) {
        let fake_now = fake_clock(conn);
        let tick = |ms: u64| fake_now.store(ms, Ordering::SeqCst);
        let empty = std::collections::BTreeMap::new();

        conn.ensure_schema("table Doc { @@id: i64, body: utf8 }").expect("schema");
        conn.execute_vos_write(r#"Doc.insert({ id: 1, body: "live" })"#).expect("insert row");
        // The physical row record, via a reserved-prefix scan (row keys are
        // reserved, so only a non-empty prefix surfaces them).
        let mut rows = conn.scan_prefix("__yydb/v0/row/", None, 100).expect("scan");
        assert_eq!(rows.len(), 1, "exactly one row record");
        let (row_key, bytes) = rows.remove(0);

        // Stamp a TTL deadline on the row record itself: from the deadline on,
        // every read surface must hide it by the same verdict.
        conn.put_with_ttl(&row_key, bytes.clone(), Duration::from_millis(100)).expect("ttl row");
        assert_eq!(conn.query_vos("Doc.all().collect()").expect("live vos").len(), 1, "deadline 前查询可见");
        assert_eq!(conn.query_sql("SELECT id FROM Doc").expect("live sql").len(), 1, "deadline 前 SQL 可见");

        // Pin a view and a transaction at the live instant.
        let view = conn.read_view().expect("view");
        assert_eq!(view.get(&row_key).expect("view get").as_deref(), Some(&bytes[..]));
        assert_eq!(view.query_vos_with_params("Doc.all().collect()", &empty).expect("view vos").len(), 1);
        let mut txn = conn.begin_write().expect("txn");
        assert_eq!(txn.get(&row_key).expect("txn get").as_deref(), Some(&bytes[..]));
        assert_eq!(txn.query_vos_with_params("Doc.all().collect()", &empty).expect("txn vos").len(), 1);
        assert!(txn.scan_prefix("__yydb/v0/row/", None, 100).expect("txn scan").iter().any(|(key, _)| *key == row_key), "txn scan live");

        tick(200);
        // Root surfaces: all four hide the expired record (§17.2 single clock).
        assert_eq!(conn.get(&row_key).expect("get"), None, "KV 点读隐藏");
        assert!(conn.scan_prefix("__yydb/v0/row/", None, 100).expect("scan").iter().all(|(key, _)| *key != row_key), "KV 扫描隐藏");
        assert_eq!(conn.query_vos("Doc.all().collect()").expect("vos").len(), 0, "VOS 查询隐藏");
        assert_eq!(conn.query_sql("SELECT id FROM Doc").expect("sql").len(), 0, "SQL 查询隐藏");

        // Pinned surfaces: the row was live at their instant, so it stays
        // visible across all three of each handle's surfaces.
        assert_eq!(view.get(&row_key).expect("view get").as_deref(), Some(&bytes[..]), "视图点读保留");
        assert!(view.scan_prefix("__yydb/v0/row/", None, 100).expect("view scan").iter().any(|(key, _)| *key == row_key), "视图扫描保留");
        assert_eq!(view.query_vos_with_params("Doc.all().collect()", &empty).expect("view vos").len(), 1, "视图查询保留");
        assert_eq!(txn.get(&row_key).expect("txn get").as_deref(), Some(&bytes[..]), "事务点读保留");
        assert!(txn.scan_prefix("__yydb/v0/row/", None, 100).expect("txn scan").iter().any(|(key, _)| *key == row_key), "事务扫描保留");
        assert_eq!(txn.query_vos_with_params("Doc.all().collect()", &empty).expect("txn vos").len(), 1, "事务查询保留");
        // The live-pinned transaction still commits: the expiry verdict it
        // read with is the verdict validation compares against (§17.2).
        txn.put("session/t", b"1").expect("stage disjoint key");
        txn.commit().expect("live-pinned 事务不被过期漂移打断");
        drop(view);

        // Handles pinned after the deadline hide it on every surface.
        let late_view = conn.read_view().expect("late view");
        assert_eq!(late_view.get(&row_key).expect("late view get"), None, "晚视图点读隐藏");
        assert!(late_view.scan_prefix("__yydb/v0/row/", None, 100).expect("late view scan").iter().all(|(key, _)| *key != row_key), "晚视图扫描隐藏");
        assert_eq!(late_view.query_vos_with_params("Doc.all().collect()", &empty).expect("late view vos").len(), 0, "晚视图查询隐藏");
        let mut late_txn = conn.begin_write().expect("late txn");
        assert_eq!(late_txn.get(&row_key).expect("late txn get"), None, "晚事务点读隐藏");
        assert!(late_txn.scan_prefix("__yydb/v0/row/", None, 100).expect("late txn scan").iter().all(|(key, _)| *key != row_key), "晚事务扫描隐藏");
        assert_eq!(late_txn.query_vos_with_params("Doc.all().collect()", &empty).expect("late txn vos").len(), 0, "晚事务查询隐藏");
        late_txn.rollback();
    }

    // --- Memory backend: the whole-image read layer ---
    let conn = Connection::open_in_memory().expect("open memory");
    assert_ttl_surfaces(&conn);

    // --- Single-file `.yydb` backend: narrowed windows and delta eviction ---
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0x5EED);
    let dir = std::env::temp_dir().join(format!("serial_ref_ttl_{nonce}"));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("guard.yydb");
    let big = vec![b'z'; 6_000];
    {
        let conn = Connection::open(&path).expect("open file");
        assert_ttl_surfaces(&conn);
        // Eviction publishes a root delta: the spilled chunks of records
        // outside its windows (window-external `other/big`, budget-skipped
        // `cache/b`) must survive the fold and the publish untouched. The
        // survivors carry no deadline, so the cold reopen can read them back.
        let fake_now = fake_clock(&conn);
        conn.put_with_ttl("cache/a", big.clone(), Duration::from_millis(100)).expect("ttl a");
        conn.put("cache/b", big.clone()).expect("put b");
        conn.put("other/big", big.clone()).expect("put other");
        conn.execute_vos_write(r#"Doc.insert({ id: 3, body: "narrowed" })"#).expect("narrowed write");
        // A witness transaction that observed the doomed record must be
        // fenced by the evict's delta publish: the deleted keys are named in
        // the change index exactly like any other narrowed write's deletes.
        let mut witness = conn.begin_write().expect("witness");
        assert_eq!(witness.get("cache/a").expect("witness get").as_deref(), Some(&big[..]), "witness pins the live record");
        witness.put("session/e", b"1").expect("stage disjoint key");
        fake_now.store(200, Ordering::SeqCst);
        let report = conn.evict_expired("cache/", database_types::EvictBudget { max_records: 1 }).expect("evict");
        assert_eq!(report.evicted_records, 1, "budget one: {report:?}");
        assert_eq!(report.evicted_bytes, big.len() as u64, "the evicted record's bytes: {report:?}");
        let error = witness.commit().expect_err("delta evict 必须围栏观察了被删键的事务");
        assert!(matches!(error, DbError::TransactionConflict { .. }), "file evict 围栏：{error}");
    }
    let conn = Connection::open(&path).expect("cold reopen");
    assert_eq!(conn.get("cache/a").expect("get a"), None, "evicted record stays gone across reopen");
    assert_eq!(conn.get("cache/b").expect("get b").as_deref(), Some(&big[..]), "budget-skipped spill record survives the delta publish");
    assert_eq!(conn.get("other/big").expect("get other").as_deref(), Some(&big[..]), "window-external spill chunks survive the delta publish");
    assert_eq!(conn.namespace_stats("cache/").expect("stats").records_used, 1, "quota usage counts durable records");
    // The real clock is far past the fake deadlines: the narrowed cold read
    // loads the deadline rows with the window and hides the expired row,
    // while the un-stamped row stays visible.
    let cold = conn.query_vos("Doc.all().collect()").expect("cold vos");
    assert_eq!(cold.len(), 1, "冷重开：过期行隐藏、未打 TTL 的行保留");
    drop(conn);
    // 只删本测试创建的具体文件，不做递归删除。
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(dir.join("guard.yydb-wal"));
    let _ = std::fs::remove_file(dir.join("guard.yydb-shm"));
    let _ = std::fs::remove_dir(dir);
}

/// §17.6 WP3 长读预算交互：文件库 WAL + `set_read_view_budget`，钉住视图与
/// 并发提交流交错。预算强制折叠只把已耐久 WAL 帧搬进主文件，钉住视图读
/// 的是钉住的内存镜像——断言：折叠确实被预算触发；视图序号与内容在折叠
/// 前后完全不变（与任务 A 的不变量对齐）；新视图看到全部提交；视图释放后
/// 计数归零。
#[test]
fn read_view_budget_forced_fold_keeps_pinned_view() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0x5EED);
    let dir = std::env::temp_dir().join(format!("serial_ref_budget_{}_{nonce}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("budget.yydx");
    let db = Arc::new(EmbedDb::open(&path).expect("open file db"));
    db.ensure_schema(SCHEMA).expect("schema");
    db.set_journal_mode(JournalMode::Wal).expect("wal mode");
    for t in 0..4usize {
        db.execute(&format!("{TABLE}::insert({{ id: \"k0{}\", v: 0 }})", t + 1), &empty()).expect("seed");
    }
    db.set_read_view_budget(Some(2));
    let view = db.read().expect("pin view");
    let pinned_seq = view.sequence();
    let snapshot = view.query(&format!("{TABLE}.all().collect()"), &empty()).expect("snapshot");
    assert_eq!(db.read_view_count(), 1, "the pinned view is registered");
    assert_eq!(db.oldest_read_sequence(), Some(pinned_seq));

    // 并发提交流：4 线程各钉一个键 × 4 笔事务，键互不相交，全部应提交成功；
    // 头指针被推离钉住序号远超预算 ⇒ 提交路径必须强制折叠。
    let mut handles = Vec::new();
    for t in 0..4usize {
        let db = Arc::clone(&db);
        handles.push(thread::spawn(move || {
            for i in 0..4u64 {
                let txn = db.begin_write().expect("begin");
                txn.execute(&format!("{TABLE}::update({{ id: \"k0{}\", v: {} }})", t + 1, i + 1), &empty()).expect("stage");
                txn.commit().expect("disjoint-key commits all succeed");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("committer joined");
    }

    let folds = db.read_view_forced_folds();
    assert!(folds >= 1, "the read-view budget must force WAL folds while the view is pinned past it");
    assert_eq!(view.sequence(), pinned_seq, "a forced fold must not move the pinned view's sequence");
    let after = view.query(&format!("{TABLE}.all().collect()"), &empty()).expect("re-read pinned view");
    assert_eq!(after, snapshot, "pinned view content must be byte-identical across forced folds");
    assert_eq!(db.read_view_count(), 1);
    assert_eq!(db.oldest_read_sequence(), Some(pinned_seq));

    let fresh = db.read().expect("fresh view");
    assert!(fresh.sequence() > pinned_seq, "a fresh view sees the commit head");
    let fresh_rows = fresh.query(&format!("{TABLE}.all().collect()"), &empty()).expect("fresh read");
    for row in &fresh_rows {
        assert_eq!(row.get("v").and_then(JsonValue::as_i64), Some(4), "every committer's last write published: {fresh_rows:?}");
    }
    drop(fresh);
    drop(view);
    assert_eq!(db.read_view_count(), 0, "releasing the view leaves the long-read accounting");
    drop(db);
    // 只删本测试创建的具体文件与空目录，不做递归删除。
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(dir.join("budget-wal"));
    let _ = std::fs::remove_file(dir.join("budget-shm"));
    let _ = std::fs::remove_file(dir.join("budget.yydx-wal"));
    let _ = std::fs::remove_file(dir.join("budget.yydx-shm"));
    let _ = std::fs::remove_dir(dir.join("budget-objects"));
    let _ = std::fs::remove_dir(dir);
}

/// 扩展面探针：多表 schema 文档、migrate_schema 加列与版本推进、DDL 后写面、
/// 唯一约束语法、根路径唯一写是否走整体发布（围栏开放 delta 事务）、事务内
/// 唯一检查对未提交冲突的行为。全部为行为钉住，输出供扩展设计引用。
#[test]
fn probe_extended_surface() {
    let db = Arc::new(EmbedDb::open_in_memory().expect("open"));
    // 1. 多表文档一次声明。
    let doc = "table Rec { @@id: utf8, v: i64 } table Aux { @@id: utf8, v: i64 } table Uq { @@id: utf8, [unique] email: utf8 }";
    db.ensure_schema(doc).expect("multi-table ensure_schema");
    let v0 = db.schema_version().expect("version").expect("non-empty");
    // 2. 唯一约束：根路径插入重复 email 必须 UniqueViolation。
    db.execute("Uq::insert({ id: \"u1\", email: \"a@x\" })", &empty()).expect("uq insert");
    let dup = db.execute("Uq::insert({ id: \"u2\", email: \"a@x\" })", &empty());
    assert!(matches!(dup, Err(EmbedError::Database(DbError::UniqueViolation { .. }))), "root dup: {dup:?}");
    // 3. 根路径唯一表写是整体发布：应围栏一个键不相交的开放 delta 事务。
    db.execute("Rec::insert({ id: \"k01\", v: 1 })", &empty()).expect("rec insert");
    let open = db.begin_write().expect("begin open");
    open.execute("Aux::update({ id: \"a1\", v: 0 })", &empty()).ok();
    let open_base = open.base_sequence();
    db.execute("Uq::insert({ id: \"u3\", email: \"c@x\" })", &empty()).expect("uq root insert (wholesale publish)");
    let after_seq = db.read().expect("view").sequence();
    let fence = open.commit();
    eprintln!("PROBE root-unique fence: base={open_base} after={after_seq} rejected={}", matches!(fence, Err(EmbedError::Database(DbError::TransactionConflict { .. }))));
    // 4. migrate_schema 加列 + 版本推进。
    let doc_wide = "table Rec { @@id: utf8, v: i64, w: i64 } table Aux { @@id: utf8, v: i64 } table Uq { @@id: utf8, [unique] email: utf8 }";
    db.migrate_schema(doc_wide).expect("migrate add column");
    let v1 = db.schema_version().expect("version").expect("non-empty");
    eprintln!("PROBE schema version: {v0} -> {v1}");
    assert!(v1 > v0, "schema version must advance on migrate");
    let rows = db.query("Rec.first(r => r.id == \"k01\")", &empty()).expect("read after ddl");
    eprintln!("PROBE row after add column: {rows:?}");
    // 3b. DDL 后写面：部分字段更新（不含新列）与 delta 事务必须仍可用——
    //     随机轮的写语句在 DDL 后继续原样发出，模型不跟踪新列。
    db.execute("Rec::update({ id: \"k01\", v: 2 })", &empty()).expect("root update after ddl");
    let rows = db.query("Rec.first(r => r.id == \"k01\")", &empty()).expect("read after ddl update");
    assert_eq!(rows.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64), Some(2), "update after ddl must keep value");
    let t = db.begin_write().expect("begin after ddl");
    t.execute("Rec::update({ id: \"k01\", v: 4 })", &empty()).expect("delta update after ddl");
    t.commit().expect("delta commit after ddl");
    let rows = db.query("Rec.first(r => r.id == \"k01\")", &empty()).expect("read after ddl delta");
    assert_eq!(rows.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64), Some(4), "delta write after ddl must publish");
    db.execute("Aux::insert({ id: \"a9\", v: 1 })", &empty()).expect("aux insert after ddl");
    // 5. 事务内唯一检查：自己的 overlay 冲突必须可见；并发未提交冲突不可见。
    let t1 = db.begin_write().expect("begin t1");
    t1.execute("Uq::insert({ id: \"u4\", email: \"d@x\" })", &empty()).expect("t1 stages unique row");
    let self_conflict = t1.execute("Uq::insert({ id: \"u5\", email: \"d@x\" })", &empty());
    assert!(matches!(self_conflict, Err(EmbedError::Database(DbError::UniqueViolation { .. }))), "txn self-conflict: {self_conflict:?}");
    let t2 = db.begin_write().expect("begin t2");
    let cross_ok = t2.execute("Uq::insert({ id: \"u6\", email: \"d@x\" })", &empty());
    eprintln!("PROBE txn cross-txn uncommitted conflict accepted: {}", cross_ok.is_ok());
    let seq1 = t1.commit().expect("t1 commits");
    let seq2 = t2.commit();
    eprintln!("PROBE unique write-skew: t1 seq={seq1}, t2 commit ok={}", seq2.is_ok());
    let rows = db.query("Uq.all().filter(r => r.email == \"d@x\").collect()", &empty()).expect("scan");
    eprintln!("PROBE duplicate unique rows in final state: {}", rows.len());
    // 6. 同值重写围栏：A 把 k01 更新为原值并提交；B1（点读 k01）与 B2（范围
    //    读覆盖 k01）在 A 之前开启、之后提交——是否被拒？钉住当前行为。
    let db2 = Arc::new(EmbedDb::open_in_memory().expect("open2"));
    db2.ensure_schema("table Rec { @@id: utf8, v: i64 }").expect("schema2");
    db2.execute("Rec::insert({ id: \"k01\", v: 5 })", &empty()).expect("seed k01");
    db2.execute("Rec::insert({ id: \"k05\", v: 5 })", &empty()).expect("seed k05");
    let b1 = db2.begin_write().expect("begin b1");
    b1.query("Rec.first(r => r.id == \"k01\")", &empty()).expect("b1 point reads k01");
    b1.execute("Rec::update({ id: \"k05\", v: 6 })", &empty()).expect("b1 writes k05");
    let a = db2.begin_write().expect("begin a");
    a.query("Rec.first(r => r.id == \"k01\")", &empty()).expect("a reads k01");
    a.execute("Rec::update({ id: \"k01\", v: 5 })", &empty()).expect("a same-value rewrites k01");
    a.commit().expect("a commits");
    let b1_commit = b1.commit();
    eprintln!("PROBE same-value rewrite fences point reader: {}", matches!(b1_commit, Err(EmbedError::Database(DbError::TransactionConflict { .. }))));
    let b2 = db2.begin_write().expect("begin b2");
    b2.query("Rec.all().filter(r => r.id >= \"k01\" && r.id <= \"k09\").collect()", &empty()).expect("b2 range reads");
    b2.execute("Rec::update({ id: \"k05\", v: 7 })", &empty()).expect("b2 writes k05");
    let a2 = db2.begin_write().expect("begin a2");
    a2.execute("Rec::update({ id: \"k01\", v: 5 })", &empty()).expect("a2 same-value rewrites k01 again");
    a2.commit().expect("a2 commits");
    let b2_commit = b2.commit();
    eprintln!("PROBE same-value rewrite fences range reader: {}", matches!(b2_commit, Err(EmbedError::Database(DbError::TransactionConflict { .. }))));
}

/// VOS 语句面探针：确认差分测试依赖的形状（行含 id、字面量比较、窄窗口）。
#[test]
fn probe_vos_surface_shapes() {
    let db = Arc::new(EmbedDb::open_in_memory().expect("open"));
    db.ensure_schema(SCHEMA).expect("schema");
    db.execute(&format!("{TABLE}::insert({{ id: \"k01\", v: 1 }})"), &empty()).expect("insert");
    db.execute(&format!("{TABLE}::insert({{ id: \"k02\", v: 2 }})"), &empty()).expect("insert");
    let rows = db.query(&format!("{TABLE}.first(r => r.id == \"k01\")"), &empty()).expect("point read");
    assert_eq!(rows.len(), 1, "point read returns one row");
    assert_eq!(rows[0].get("id").and_then(JsonValue::as_str), Some("k01"), "row carries the primary key");
    assert_eq!(rows[0].get("v").and_then(JsonValue::as_i64), Some(1));
    let rows = db
        .query(&format!("{TABLE}.all().filter(r => r.id >= \"k01\" && r.id <= \"k09\").collect()"), &empty())
        .expect("range read");
    assert_eq!(rows.len(), 2, "range read returns both rows");
    db.execute(&format!("{TABLE}::update({{ id: \"k02\", v: 9 }})"), &empty()).expect("update");
    db.execute(&format!("{TABLE}::delete({{ id: \"k01\" }})"), &empty()).expect("delete");
    let rows = db.query(&format!("{TABLE}.all().collect()"), &empty()).expect("scan");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("v").and_then(JsonValue::as_i64), Some(9));
}

/// 引擎缺陷复现（探针已确认，修复代理落地前应保持红色）：事务内唯一写
/// 偏斜——t1、t2 各自 stage 同 email 不同主键的行，双方 execute 与 commit
/// 都通过，终态出现 2 行同 email，唯一不变量被破坏。本测试断言**正确**
/// 行为（后提交者必须被拒或终态不变量成立），故在缺陷树上失败；唯一索引
/// 改为按键维护后应转绿并移除 ignore。
///
/// 常开守卫（§17.4/§17.5.1）：组提交协调器必须对照「root + 先行成员已应用
/// 图像」重做唯一性判定，本测试防止该缺陷回归。
#[test]
fn unique_write_skew_is_engine_defect() {
    let db = Arc::new(EmbedDb::open_in_memory().expect("open"));
    db.ensure_schema(SCHEMA_MULTI).expect("schema");
    db.execute(&format!("{UQ}::insert({{ id: \"u01\", email: \"e01\" }})"), &empty()).expect("seed uq");
    let t1 = db.begin_write().expect("begin t1");
    t1.execute(&format!("{UQ}::insert({{ id: \"u4\", email: \"d@x\" }})"), &empty()).expect("t1 stages d@x");
    let t2 = db.begin_write().expect("begin t2");
    let staged = t2.execute(&format!("{UQ}::insert({{ id: \"u6\", email: \"d@x\" }})"), &empty());
    eprintln!("t2 staged same-email row while t1 uncommitted: ok={}", staged.is_ok());
    t1.commit().expect("t1 commits");
    let c2 = t2.commit();
    let rows = db.query(&format!("{UQ}.all().filter(r => r.email == \"d@x\").collect()"), &empty()).expect("scan");
    assert!(
        rows.len() <= 1,
        "DEFECT: t2 commit ok={} and final state has {} rows with email d@x (unique invariant broken)",
        c2.is_ok(),
        rows.len()
    );
}

/// 行为钉住（非合同要求，故 #[ignore]）：同值重写围栏是保守的——A 把 k01
/// update 为原值提交后，先于 A 开启的点读 B1 与范围读 B2 提交**都被拒**。
/// 机制：点读登记窄 range，范围检查走 change index 按键不比值。合同语义
/// 「被改动」应指值变化 ⇒ 引擎偏保守（安全方向，仅损并发）。若引擎改为
/// 值感知（跳过值未变键），本测试会转红——届时删除本钉住测试并在文档
/// 记录新语义。
#[test]
#[ignore = "pins the current conservative same-value-rewrite fence; flips red if the engine becomes value-aware"]
fn same_value_rewrite_fence_is_conservative() {
    let db = Arc::new(EmbedDb::open_in_memory().expect("open"));
    db.ensure_schema(SCHEMA).expect("schema");
    db.execute(&format!("{TABLE}::insert({{ id: \"k01\", v: 5 }})"), &empty()).expect("seed k01");
    db.execute(&format!("{TABLE}::insert({{ id: \"k05\", v: 5 }})"), &empty()).expect("seed k05");
    let b1 = db.begin_write().expect("begin b1");
    b1.query(&format!("{TABLE}.first(r => r.id == \"k01\")"), &empty()).expect("b1 point reads k01");
    b1.execute(&format!("{TABLE}::update({{ id: \"k05\", v: 6 }})"), &empty()).expect("b1 writes k05");
    let a = db.begin_write().expect("begin a");
    a.execute(&format!("{TABLE}::update({{ id: \"k01\", v: 5 }})"), &empty()).expect("a same-value rewrites k01");
    a.commit().expect("a commits");
    let b1_commit = b1.commit();
    assert!(
        matches!(b1_commit, Err(EmbedError::Database(DbError::TransactionConflict { .. }))),
        "conservative fence broken: same-value rewrite no longer fences the point reader, got {b1_commit:?}"
    );
    let b2 = db.begin_write().expect("begin b2");
    b2.query(&format!("{TABLE}.all().filter(r => r.id >= \"k01\" && r.id <= \"k09\").collect()"), &empty()).expect("b2 range reads");
    b2.execute(&format!("{TABLE}::update({{ id: \"k05\", v: 7 }})"), &empty()).expect("b2 writes k05");
    let a2 = db.begin_write().expect("begin a2");
    a2.execute(&format!("{TABLE}::update({{ id: \"k01\", v: 5 }})"), &empty()).expect("a2 same-value rewrites k01 again");
    a2.commit().expect("a2 commits");
    let b2_commit = b2.commit();
    assert!(
        matches!(b2_commit, Err(EmbedError::Database(DbError::TransactionConflict { .. }))),
        "conservative fence broken: same-value rewrite no longer fences the range reader, got {b2_commit:?}"
    );
}

/// 扩展面差分审计：跑 256 个种子并打印统计（主测试已断言违例为零，此入口
/// 供报告引用更长种子带的证据：wholesale 事件围栏、唯一冲突对、DDL 链）。
#[test]
#[ignore = "extended audit: run with --ignored to sweep 256 seeds and print extended-surface stats"]
fn extended_surface_differential() {
    let mut defects = 0usize;
    let mut violations = Vec::new();
    let mut totals = (0usize, 0usize, 0usize);
    let mut event_totals = (0usize, 0usize, 0usize);
    let mut surface = (0usize, 0usize, 0usize, 0usize);
    for seed in 0..256u64 {
        let stats = run_round(seed);
        totals.0 += stats.committed;
        totals.1 += stats.rejected;
        totals.2 += stats.duplicate_seq;
        event_totals.0 += stats.ddl;
        event_totals.1 += stats.root_unique;
        event_totals.2 += stats.unique_violations;
        surface.0 += stats.uq_txns;
        surface.1 += stats.savepoint_txns;
        surface.2 += stats.aux_range_reads;
        surface.3 += stats.uq_delta_rejects;
        defects += stats.verdict.known_defects.len();
        violations.extend(stats.verdict.violations);
    }
    eprintln!(
        "extended audit: 提交 {}，冲突拒绝 {}，DDL {}，根唯一写 {}（UniqueViolation 合计 {}），重复序号事件 {}，已知缺陷命中 {}，违例 {}",
        totals.0, totals.1, event_totals.0, event_totals.1, event_totals.2, totals.2, defects, violations.len()
    );
    eprintln!(
        "  扩展面: 事务内 Uq 写事务 {}（UniqueViolation 拒 {}），savepoint 事务 {}，Aux 范围读 {}",
        surface.0, surface.3, surface.1, surface.2
    );
    assert!(violations.is_empty(), "发现 {} 例违例:\n{}", violations.len(), violations.join("\n"));
}
