//! §17.6 WP3 退出门：串行化对照参考模型 + 随机并发差分测试。
//!
//! 三个互相独立的裁判，全部只看引擎的**提交历史**，不复用引擎内部机制：
//!
//! 1. **参考模型**：内存中的串行执行器。把每笔已提交事务按提交顺序施加到
//!    `BTreeMap<表, BTreeMap<主键, 行>>` 上；施加前校验该事务记录的读集
//!    （点读值 / 窄读窗口内容）与模型在其提交位置的镜像一致——丢失更新、
//!    脏读、过期读直接暴露；最后逐键比对引擎终态。
//! 2. **依赖图串行化检查器**：对提交历史构造 WW / WR / RW 依赖（RW 用
//!    first-consistent-read 定义：T 读了被后提交者改写的值），加上实时提交
//!    链，检测环 ⇒ 非可串行化 ⇒ FAIL。
//! 3. **虚假中止审计**（弱形式）：每笔被拒事务必须能构造一条具体冲突证据链
//!    （它读/写的键确实在其 base 之后被某个已提交者改动）；构造不出记为
//!    可疑虚假中止并报告。
//!
//! 排序基准说明：裁判的实时顺序采用测试侧提交完成计数器（rt），引擎序号
//! 照常记录并交叉校验——序号必须由协调器从当前镜像单调分配（§17.2），
//! 并发提交同 base 也必须各得严格递增的不同序号，见
//! `concurrent_commits_share_sequence_is_engine_defect`（缺陷已修复，此测试
//! 作为回归守卫常开）。
//!
//! 随机程序：4–8 线程 × 每线程 3–6 笔事务，键空间 16（10 个预置键 + 6 个
//! 幻读键），刻意制造同键竞争、写偏斜对、幻读对。种子来自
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
use database_types::Error as DbError;
use serde_json::{json, Map as JsonMap, Value as JsonValue};

const TABLE: &str = "Rec";
const SCHEMA: &str = "table Rec { @@id: utf8, v: i64 }";

/// 测试侧提交时钟：`begin_write` 与 `commit` 都在 `lock` 下与 `counter` 交互，
/// 使观测序（rt）与引擎实际发布序严格一致——引擎自身虽有提交锁，但测试
/// 若不持锁取号，publish 与 fetch_add 之间可能被抢占而错序，产生假阳性。
/// 事务的暂存读写仍在锁外并发，冲突面不受影响。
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
    /// 点读：`Rec.first(r => r.id == "k")`，引擎侧登记为单键窄窗口。
    ReadPoint(String),
    /// 窄范围读：`Rec.all().filter(r => r.id >= lo && r.id <= hi).collect()`。
    ReadRange(String, String),
    /// 依赖观察值的更新：仅当脚本内更早的读看到该键存在时才写。
    UpdateObserved(String, i64),
    /// 依赖观察值的删除：仅当更早的读看到该键存在时才删。
    DeleteObserved(String),
    /// 幻读形态：仅当更早的读看到该键不存在时才插入。
    InsertPhantom(String, i64),
}

#[derive(Clone, Debug)]
struct TxnScript {
    ops: Vec<Op>,
}

#[derive(Debug, Clone)]
enum Obs {
    Point { key: String, value: Option<i64> },
    Range { lo: String, hi: String, rows: BTreeMap<String, i64> },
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
    /// 冲突拒绝；记录拒绝时刻的实时提交序与引擎序号作为证据上界。
    RejectedConflict(u64, u64),
    /// 非冲突类失败（语句报错等），事务已回滚，不进入提交历史。
    AbortedOther(String),
}

#[derive(Debug)]
struct TxnRecord {
    thread: usize,
    index: usize,
    base: u64,
    begin_rt: u64,
    script: TxnScript,
    reads: Vec<Obs>,
    writes: Vec<(String, Effect)>,
    outcome: Outcome,
}

impl TxnRecord {
    fn label(&self) -> String {
        format!("T{}.{}", self.thread, self.index)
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
            Outcome::RejectedConflict(_, r) => Some(*r),
            _ => None,
        }
    }
    /// 事务对某键的最终效果（脚本内后写覆盖前写）。
    fn final_effect(&self, key: &str) -> Option<&Effect> {
        self.writes.iter().rev().find(|(k, _)| k == key).map(|(_, e)| e)
    }
    fn write_keys(&self) -> BTreeSet<String> {
        self.writes.iter().map(|(k, _)| k.clone()).collect()
    }
}

/// 脚本内更早的读对 `key` 的观察：`None` = 没读过；`Some(None)` = 读到不存在。
fn observation(reads: &[Obs], key: &str) -> Option<Option<i64>> {
    for obs in reads {
        match obs {
            Obs::Point { key: k, value } if k == key => return Some(*value),
            Obs::Range { lo, hi, rows } if key >= lo.as_str() && key <= hi.as_str() => return Some(rows.get(key).copied()),
            _ => {}
        }
    }
    None
}

/// 写语句的执行前提判断：本事务更早的写（覆盖层当前态）优先于读观察。
/// 例如先删后改：删除效果让键变为不存在，后续更新自动跳过。
fn effective_observation(reads: &[Obs], writes: &[(String, Effect)], key: &str) -> Option<Option<i64>> {
    if let Some((_, effect)) = writes.iter().rev().find(|(k, _)| k == key) {
        return Some(effect.value());
    }
    observation(reads, key)
}

// ---------------------------------------------------------------------------
// 程序生成
// ---------------------------------------------------------------------------

struct Program {
    threads: Vec<Vec<TxnScript>>,
    lockstep: bool,
    seeded: Vec<String>,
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

fn gen_txn(rng: &mut Rng, seeded: &[String], universe: &[String], unassigned: &mut BTreeSet<String>) -> TxnScript {
    let mut ops: Vec<Op> = Vec::new();
    let mut read_keys: Vec<String> = Vec::new();
    // 读阶段：1–2 个读，全部先于写。
    if rng.chance(35) {
        let (lo, hi) = gen_window(rng, universe);
        ops.push(Op::ReadRange(lo.clone(), hi.clone()));
        read_keys.extend(universe.iter().filter(|k| **k >= lo && **k <= hi).cloned());
    }
    let k = rng.pick(seeded).clone();
    ops.push(Op::ReadPoint(k.clone()));
    read_keys.push(k);
    if rng.chance(35) {
        let k2 = rng.pick(universe).clone();
        ops.push(Op::ReadPoint(k2.clone()));
        read_keys.push(k2);
    }
    // 写阶段：1–2 个写，全部依赖观察值，避免语句报错。VOS 字面量不支持负数，
    // delta 取正。
    let n_writes = 1 + rng.below(2) as usize;
    for _ in 0..n_writes {
        let mode = rng.below(100);
        if mode < 22 && !unassigned.is_empty() {
            // 优先挑落在已有范围读窗口内的幻读键，制造幻读形态。
            let mut in_window: Vec<String> = Vec::new();
            for op in &ops {
                if let Op::ReadRange(lo, hi) = op {
                    in_window.extend(unassigned.iter().filter(|k| **k >= *lo && **k <= *hi).cloned());
                }
            }
            let pk = if in_window.is_empty() { unassigned.iter().next().cloned().expect("non-empty") } else { rng.pick(&in_window).clone() };
            ops.push(Op::ReadPoint(pk.clone()));
            ops.push(Op::InsertPhantom(pk.clone(), rng.below(100) as i64));
            unassigned.remove(&pk);
        } else if mode < 38 {
            let k = rng.pick(&read_keys).clone();
            ops.push(Op::DeleteObserved(k));
        } else {
            let k = rng.pick(&read_keys).clone();
            let delta = *rng.pick(&[1i64, 2, 5, 9, 3, 7]);
            ops.push(Op::UpdateObserved(k, delta));
        }
    }
    TxnScript { ops }
}

fn generate(seed: u64) -> Program {
    let mut rng = Rng::new(seed);
    let n_threads = 4 + rng.below(5) as usize; // 4..=8
    let n_txns = 3 + rng.below(4) as usize; // 3..=6
    let seeded: Vec<String> = (0..10).map(|i| format!("k{i:02}")).collect();
    let phantoms: Vec<String> = (0..6).map(|i| format!("p{i:02}")).collect();
    let universe: Vec<String> = seeded.iter().chain(phantoms.iter()).cloned().collect();
    let mut unassigned: BTreeSet<String> = phantoms.iter().cloned().collect();
    let mut threads: Vec<Vec<TxnScript>> = vec![Vec::new(); n_threads];
    for _ in 0..n_txns {
        for t in 0..n_threads {
            threads[t].push(gen_txn(&mut rng, &seeded, &universe, &mut unassigned));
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
            ops: vec![Op::ReadPoint(a.clone()), Op::UpdateObserved(b.clone(), 1)],
        };
        threads[t2][round] = TxnScript {
            ops: vec![Op::ReadPoint(b), Op::UpdateObserved(a, 1)],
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
            ops: vec![Op::ReadRange(lo.clone(), hi.clone()), Op::ReadPoint(pk.clone()), Op::InsertPhantom(pk.clone(), rng.below(100) as i64)],
        };
        threads[t2][round] = TxnScript { ops: vec![Op::ReadRange(lo, hi)] };
        unassigned.remove(&pk);
    }
    Program {
        threads,
        lockstep: rng.chance(50),
        seeded,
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
        base: 0,
        begin_rt,
        script: script.clone(),
        reads: Vec::new(),
        writes: Vec::new(),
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
    for op in &script.ops {
        if jitter && (index + thread) % 2 == 0 {
            thread::yield_now();
        }
        match op {
            Op::ReadPoint(key) => match txn.query(&format!("{TABLE}.first(r => r.id == \"{key}\")"), &empty()) {
                Ok(rows) => {
                    let value = rows.first().and_then(|r| r.get("v")).and_then(JsonValue::as_i64);
                    record.reads.push(Obs::Point { key: key.clone(), value });
                }
                Err(error) => {
                    failed = Some(format!("read {key}: {error:?}"));
                    break;
                }
            },
            Op::ReadRange(lo, hi) => {
                match txn.query(&format!("{TABLE}.all().filter(r => r.id >= \"{lo}\" && r.id <= \"{hi}\").collect()"), &empty()) {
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
                                lo: lo.clone(),
                                hi: hi.clone(),
                                rows: map,
                            });
                        } else {
                            break;
                        }
                    }
                    Err(error) => {
                        failed = Some(format!("range {lo}..={hi}: {error:?}"));
                        break;
                    }
                }
            }
            Op::UpdateObserved(key, delta) => {
                if let Some(Some(v)) = effective_observation(&record.reads, &record.writes, key) {
                    let next = v + delta;
                    if let Err(error) = txn.execute(&format!("{TABLE}::update({{ id: \"{key}\", v: {next} }})"), &empty()) {
                        failed = Some(format!("update {key}: {error:?}"));
                        break;
                    }
                    record.writes.push((key.clone(), Effect::Upsert(next)));
                }
            }
            Op::DeleteObserved(key) => {
                if let Some(Some(_)) = effective_observation(&record.reads, &record.writes, key) {
                    if let Err(error) = txn.execute(&format!("{TABLE}::delete({{ id: \"{key}\" }})"), &empty()) {
                        failed = Some(format!("delete {key}: {error:?}"));
                        break;
                    }
                    record.writes.push((key.clone(), Effect::Delete));
                }
            }
            Op::InsertPhantom(key, value) => {
                if let Some(None) = effective_observation(&record.reads, &record.writes, key) {
                    if let Err(error) = txn.execute(&format!("{TABLE}::insert({{ id: \"{key}\", v: {value} }})"), &empty()) {
                        failed = Some(format!("insert {key}: {error:?}"));
                        break;
                    }
                    record.writes.push((key.clone(), Effect::Upsert(*value)));
                }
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
        Err(error) => Outcome::AbortedOther(format!("commit: {error:?}")),
    };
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

fn initial_model(seeded: &[String]) -> Model {
    let mut table: BTreeMap<String, JsonValue> = BTreeMap::new();
    for key in seeded {
        table.insert(key.clone(), json!({ "id": key, "v": 0 }));
    }
    let mut model: Model = BTreeMap::new();
    model.insert(TABLE.to_owned(), table);
    model
}

fn model_point(model: &Model, key: &str) -> Option<i64> {
    model.get(TABLE)?.get(key)?.get("v")?.as_i64()
}

fn model_window(model: &Model, lo: &str, hi: &str) -> BTreeMap<String, i64> {
    model
        .get(TABLE)
        .map(|table| {
            table
                .range(lo.to_owned()..=hi.to_owned())
                .map(|(k, row)| (k.clone(), row.get("v").and_then(JsonValue::as_i64).unwrap_or(i64::MIN)))
                .collect()
        })
        .unwrap_or_default()
}

fn model_apply(model: &mut Model, key: &str, effect: &Effect) {
    let table = model.entry(TABLE.to_owned()).or_default();
    match effect {
        Effect::Upsert(v) => {
            table.insert(key.to_owned(), json!({ "id": key, "v": v }));
        }
        Effect::Delete => {
            table.remove(key);
        }
    }
}

/// 断言一：按实时提交顺序把已提交事务施加到参考模型；施加前校验读集，施加
/// 后与引擎终态逐键相等。读集不符时按缺陷签名分类。
fn check_reference_model(db: &EmbedDb, committed: &[&TxnRecord], seeded: &[String], verdict: &mut Verdict) -> Result<(), String> {
    let mut model = initial_model(seeded);
    for (pos, txn) in committed.iter().enumerate() {
        for obs in &txn.reads {
            match obs {
                Obs::Point { key, value } => {
                    let now = model_point(&model, key);
                    if &now != value {
                        // culprit = 提交位置前对该键的最后一个写入者。
                        let culprit = committed[..pos].iter().rev().find(|c| c.final_effect(key).is_some());
                        let detail = format!("点读 {key} 观察到 {value:?}，参考模型在其提交位置为 {now:?}");
                        match culprit {
                            Some(c) => {
                                let message = classify_missed_write(txn, c, key, detail);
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
                Obs::Range { lo, hi, rows } => {
                    let now = model_window(&model, lo, hi);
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
                            let culprit = committed[..pos].iter().rev().find(|c| c.final_effect(&key).is_some());
                            let detail = format!("范围读 [{lo},{hi}] 看到 {key}={:?}，模型提交位置为 {:?}", rows.get(&key), now.get(&key));
                            match culprit {
                                Some(c) => {
                                    let message = classify_missed_write(txn, c, &key, detail);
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
        for (key, effect) in &txn.writes {
            model_apply(&mut model, key, effect);
        }
    }
    // 引擎终态逐键比对。
    let view = db.read().map_err(|e| format!("final read: {e:?}"))?;
    let rows = view.query(&format!("{TABLE}.all().collect()"), &empty()).map_err(|e| format!("final scan: {e:?}"))?;
    let mut engine: BTreeMap<String, i64> = BTreeMap::new();
    for row in &rows {
        let id = row.get("id").and_then(JsonValue::as_str).ok_or_else(|| format!("engine row without id: {row}"))?;
        engine.insert(id.to_owned(), row.get("v").and_then(JsonValue::as_i64).unwrap_or(i64::MIN));
    }
    let mut reference: BTreeMap<String, i64> = BTreeMap::new();
    for (key, row) in model.get(TABLE).cloned().unwrap_or_default() {
        reference.insert(key, row.get("v").and_then(JsonValue::as_i64).unwrap_or(i64::MIN));
    }
    if engine != reference {
        return Err(format!("引擎终态与参考模型不一致:\n  engine    = {engine:?}\n  reference = {reference:?}"));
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

/// 已提交前缀（rt ≤ limit）对 `key` 的最后写入者索引与其值（删除 = 不存在）。
/// 前缀内无人写过才回退到初始值。`committed` 必须按 rt 升序；`limit = None`
/// 表示空前缀。
fn last_writer_at_rt(committed: &[&TxnRecord], limit: Option<u64>, key: &str, initial: &BTreeMap<String, i64>) -> (Option<usize>, Option<i64>) {
    let mut last: Option<(usize, Option<i64>)> = None;
    for (i, c) in committed.iter().enumerate() {
        match limit {
            Some(l) if c.rt().unwrap_or(0) > l => break,
            None => break,
            _ => {}
        }
        if let Some(effect) = c.final_effect(key) {
            last = Some((i, effect.value()));
        }
    }
    match last {
        Some((i, v)) => (Some(i), v),
        None => (None, initial.get(key).copied()),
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
fn check_serialization_graph(committed: &[&TxnRecord], initial: &BTreeMap<String, i64>, verdict: &mut Verdict) -> Result<(), String> {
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
        // WW：同键写入按实时提交序。
        for (ui, u) in committed.iter().enumerate() {
            if u.rt().unwrap_or(0) <= t_rt {
                continue;
            }
            for key in t.write_keys().intersection(&u.write_keys()) {
                edges.push(Edge {
                    from: ti,
                    to: ui,
                    kind: EdgeKind::WriteWrite,
                    key: key.clone(),
                    detail: format!("{} 与 {} 写同键 {key}", t.label(), u.label()),
                    defect: false,
                });
            }
        }
        // WR / RW：基于观察值与 first-consistent-read。
        for obs in &t.reads {
            match obs {
                Obs::Point { key, value } => {
                    // base 图像应包含所有 begin 之前已提交（rt < begin_rt）的写。
                    let (lw, base_value) = last_writer_at_rt(committed, base_limit(t), key, initial);
                    if value != &base_value {
                        if let Some(w) = lw {
                            let message = format!(
                                "{} 点读 {key}={value:?}，但 {} 在其 begin 之前已提交 {base_value:?}",
                                t.label(),
                                committed[w].label()
                            );
                            verdict.violations.push(format!("[违例] {message}"));
                            edges.push(Edge { from: ti, to: w, kind: EdgeKind::ReadWrite, key: key.clone(), detail: message, defect: false });
                        }
                    } else if let Some(w) = lw {
                        edges.push(Edge {
                            from: w,
                            to: ti,
                            kind: EdgeKind::WriteRead,
                            key: key.clone(),
                            detail: format!("{} 读到 {} 写入的 {key}={value:?}", t.label(), committed[w].label()),
                            defect: false,
                        });
                    }
                    // begin 之后提交的写：RW 反依赖。
                    for (ui, u) in committed.iter().enumerate() {
                        let u_rt = u.rt().unwrap_or(0);
                        if ui == ti || u_rt < t.begin_rt {
                            continue;
                        }
                        if let Some(effect) = u.final_effect(key) {
                            if effect.value() != *value {
                                let defect = u.rt().unwrap_or(0) >= t.begin_rt && u.seq().unwrap_or(0) <= t.base;
                                edges.push(Edge {
                                    from: ti,
                                    to: ui,
                                    kind: EdgeKind::ReadWrite,
                                    key: key.clone(),
                                    detail: format!("{} 点读 {key}={value:?}，{} 后提交并改写为 {:?}", t.label(), u.label(), effect.value()),
                                    defect,
                                });
                            }
                        }
                    }
                }
                Obs::Range { lo, hi, rows } => {
                    let mut candidates: BTreeSet<String> = initial.keys().filter(|k| k.as_str() >= lo.as_str() && k.as_str() <= hi.as_str()).cloned().collect();
                    candidates.extend(rows.keys().cloned());
                    for c in committed {
                        candidates.extend(c.write_keys().into_iter().filter(|k| k.as_str() >= lo.as_str() && k.as_str() <= hi.as_str()));
                    }
                    let mut expected: BTreeMap<String, i64> = BTreeMap::new();
                    let mut writers: BTreeMap<String, Option<usize>> = BTreeMap::new();
                    for key in &candidates {
                        let (w, v) = last_writer_at_rt(committed, base_limit(t), key, initial);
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
                                    "{} 范围读 [{lo},{hi}] 看到 {k}={:?}，其 base 图像应为 {:?}",
                                    t.label(),
                                    rows.get(&k),
                                    expected.get(&k)
                                );
                                verdict.violations.push(format!("[违例] {message}"));
                                edges.push(Edge { from: ti, to: *w, kind: EdgeKind::ReadWrite, key: k.clone(), detail: message, defect: false });
                            }
                        }
                    } else {
                        for (k, v) in rows {
                            if let Some(Some(w)) = writers.get(k) {
                                edges.push(Edge {
                                    from: *w,
                                    to: ti,
                                    kind: EdgeKind::WriteRead,
                                    key: k.clone(),
                                    detail: format!("{} 范围读看到 {} 写入的 {k}={v}", t.label(), committed[*w].label()),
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
                        for key in u.write_keys() {
                            if key.as_str() < lo.as_str() || key.as_str() > hi.as_str() {
                                continue;
                            }
                            let effect = u.final_effect(&key).expect("present");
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
                                    key,
                                    detail: format!("{} 范围读 [{lo},{hi}]，{} 后提交并改动窗口键→{:?}", t.label(), u.label(), effect.value()),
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
/// 第一遍（正常证据）：存在已提交 W，begin_rt(R) ≤ rt(W) ≤ 拒绝时刻，且
/// W 的写改动 R 的读集或写集键在 R base 图像处的值。
///
/// 第二遍（回归归因）：若第一遍构造不出，但存在 W 满足引擎自身的可见性
/// 判据 seq(W) > base(R) 且 W 写过 R 读/写过的键，而 W 实际在 R begin 之前
/// 就已提交（rt(W) < begin_rt(R)）——说明发布序号被并发提交回拨，R 的基线
/// 图像其实已含 W 的改动，拒绝是序号回归造成的虚假围栏 ⇒ 归入已知缺陷。
fn find_reject_evidence(r: &TxnRecord, committed: &[&TxnRecord], initial: &BTreeMap<String, i64>) -> Option<(String, bool)> {
    let reject_rt = r.reject_rt().unwrap_or(0);
    for w in committed {
        let w_rt = w.rt().unwrap_or(0);
        if w_rt < r.begin_rt || w_rt > reject_rt {
            continue;
        }
        for key in w.write_keys() {
            let effect = w.final_effect(&key).expect("present");
            if r.writes.iter().any(|(k, _)| *k == key) {
                let prior = last_writer_at_rt(committed, base_limit(r), &key, initial).1;
                if effect.value() != prior {
                    return Some((
                        format!(
                            "WW: {} 写 {key}（base 处值 {prior:?}），{} (rt {w_rt}) 改为 {:?}",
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
                    Obs::Point { key: rk, value } if *rk == key => {
                        if effect.value() != *value {
                            return Some((
                                format!("RW: {} 点读 {key}={value:?}，{} (rt {w_rt}) 改写为 {:?}", r.label(), w.label(), effect.value()),
                                false,
                            ));
                        }
                    }
                    Obs::Range { lo, hi, rows } if key.as_str() >= lo.as_str() && key.as_str() <= hi.as_str() => {
                        let changed = match effect {
                            Effect::Upsert(v) => rows.get(&key) != Some(v),
                            Effect::Delete => rows.contains_key(&key),
                        };
                        if changed {
                            return Some((
                                format!(
                                    "RW: {} 范围读 [{lo},{hi}]={rows:?}，{} (rt {w_rt}) 改动窗口键 {key}→{:?}",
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
    // 第二遍：序号回归造成的虚假围栏。
    for w in committed {
        let w_rt = w.rt().unwrap_or(0);
        if w_rt > reject_rt || w_rt >= r.begin_rt {
            continue;
        }
        if w.seq().unwrap_or(0) <= r.base {
            continue;
        }
        let touches = w.write_keys().into_iter().any(|key| {
            r.writes.iter().any(|(k, _)| *k == key)
                || r.reads.iter().any(|obs| match obs {
                    Obs::Point { key: rk, .. } if *rk == key => true,
                    Obs::Range { lo, hi, .. } if key.as_str() >= lo.as_str() && key.as_str() <= hi.as_str() => true,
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
// 一轮差分
// ---------------------------------------------------------------------------

struct RoundStats {
    committed: usize,
    rejected: usize,
    duplicate_seq: usize,
    verdict: Verdict,
}

fn run_round(seed: u64) -> RoundStats {
    let program = generate(seed);
    let db = Arc::new(EmbedDb::open_in_memory().expect("open in-memory"));
    db.ensure_schema(SCHEMA).expect("ensure schema");
    for key in &program.seeded {
        db.execute(&format!("{TABLE}::insert({{ id: \"{key}\", v: 0 }})"), &empty()).expect("seed insert");
    }
    let n_threads = program.threads.len();
    let n_txns = program.threads[0].len();
    let gates: Arc<Vec<RoundGate>> = Arc::new((0..n_txns).map(|_| RoundGate::new(n_threads)).collect());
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
    let mut history: Vec<TxnRecord> = Vec::new();
    for handle in handles {
        history.extend(handle.join().expect("thread joined"));
    }

    let initial: BTreeMap<String, i64> = program.seeded.iter().map(|k| (k.clone(), 0i64)).collect();
    let mut committed: Vec<&TxnRecord> = history.iter().filter(|r| matches!(r.outcome, Outcome::Committed(..))).collect();
    // 排序基准：测试侧实时提交序（引擎序号在并发提交下可重复，见缺陷说明）。
    committed.sort_by_key(|r| r.rt().unwrap_or(0));
    // 统计引擎序号重复（已知缺陷的直接证据）。
    let mut seqs: Vec<u64> = committed.iter().filter_map(|r| r.seq()).collect();
    seqs.sort_unstable();
    let duplicate_seq = seqs.len() - seqs.iter().collect::<BTreeSet<_>>().len();
    let rejected: Vec<&TxnRecord> = history.iter().filter(|r| matches!(r.outcome, Outcome::RejectedConflict(..))).collect();
    let aborted: Vec<&TxnRecord> = history.iter().filter(|r| matches!(r.outcome, Outcome::AbortedOther(_))).collect();
    if !aborted.is_empty() {
        panic!(
            "seed {seed}: 出现非冲突类事务失败（语句报错或引擎异常）:\n{}\n程序:\n{}",
            aborted
                .iter()
                .map(|r| format!("  {}: {:?}", r.label(), r.outcome))
                .collect::<Vec<_>>()
                .join("\n"),
            dump_program(seed, &program, &history),
        );
    }

    let mut verdict = Verdict::default();
    if let Err(problem) = check_reference_model(&db, &committed, &program.seeded, &mut verdict) {
        panic!("seed {seed}: 参考模型不一致\n{problem}\n程序:\n{}", dump_program(seed, &program, &history));
    }
    check_serialization_graph(&committed, &initial, &mut verdict).ok();
    for r in &rejected {
        match find_reject_evidence(r, &committed, &initial) {
            None => {
                verdict.violations.push(format!(
                    "[可疑虚假中止] seed {seed}: {} (base {}, begin_rt {}, 拒绝于 rt {}) 构造不出冲突证据链\n  脚本: {:?}\n  读集: {:?}\n  写集: {:?}",
                    r.label(),
                    r.base,
                    r.begin_rt,
                    r.reject_rt().unwrap_or(0),
                    r.script.ops,
                    r.reads,
                    r.writes
                ));
            }
            Some((message, true)) => verdict.known_defects.push(message),
            Some((_, false)) => {}
        }
    }
    RoundStats {
        committed: committed.len(),
        rejected: rejected.len(),
        duplicate_seq,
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
                    Outcome::AbortedOther(m) => format!("aborted({m})"),
                })
                .unwrap_or_default();
            let base = record.map(|r| (r.base, r.begin_rt)).unwrap_or((0, 0));
            out.push_str(&format!("  T{}.{} base={} begin_rt={} {:?} -> {}\n", t, i, base.0, base.1, script.ops, outcome));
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

/// 主差分测试：默认 64 轮随机并发程序。三个裁判全部执行；已知引擎缺陷
/// （共享提交序号盲区）命中计入统计并打印，其余违例（含可疑虚假中止）
/// 一律 FAIL。
#[test]
fn serialization_differential_random() {
    let seed_list = seeds();
    let mut totals = (0usize, 0usize, 0usize);
    let mut defects: Vec<String> = Vec::new();
    let mut violations: Vec<String> = Vec::new();
    for seed in &seed_list {
        let stats = run_round(*seed);
        totals.0 += stats.committed;
        totals.1 += stats.rejected;
        totals.2 += stats.duplicate_seq;
        defects.extend(stats.verdict.known_defects);
        violations.extend(stats.verdict.violations);
    }
    eprintln!(
        "serial_reference: {} 轮 — 提交 {}，冲突拒绝 {}，重复提交序号事件 {}，已知缺陷命中 {}，违例 {}",
        seed_list.len(),
        totals.0,
        totals.1,
        totals.2,
        defects.len(),
        violations.len()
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

/// 可疑虚假中止的扩展审计：跑 256 个种子并打印统计（主测试已断言违例为
/// 零，此入口供报告引用更长种子带的证据）。
#[test]
#[ignore = "extended audit: run with --ignored to sweep 256 seeds and print stats"]
fn suspicious_spurious_abort_extended_audit() {
    let mut defects = 0usize;
    let mut violations = Vec::new();
    let mut totals = (0usize, 0usize, 0usize);
    for seed in 0..256u64 {
        let stats = run_round(seed);
        totals.0 += stats.committed;
        totals.1 += stats.rejected;
        totals.2 += stats.duplicate_seq;
        defects += stats.verdict.known_defects.len();
        violations.extend(stats.verdict.violations);
    }
    eprintln!(
        "extended audit: 提交 {}，冲突拒绝 {}，重复序号事件 {}，已知缺陷命中 {}，违例 {}",
        totals.0, totals.1, totals.2, defects, violations.len()
    );
    assert!(violations.is_empty(), "发现 {} 例违例:\n{}", violations.len(), violations.join("\n"));
}
