//! WAL 字节预算基准（§17.6 storage 收尾 B 项）。
//!
//! 默认 `#[ignore]`，用
//! `cargo test --release -p database-storage --test local -- wal_budget_bench --ignored --nocapture`
//! 跑。测量不同 `set_wal_budget` 下小 delta 提交的 p50/p99 延迟与折叠耗时：
//! 折叠发生在预算越限的那次提交内（wal_bytes 回落即判定），所以折叠成本以
//! 「fold 提交的延迟分布」呈现，未折叠提交单独统计。
//!
//! 合同断言只钉数量级：预算 1MiB 时 p50 提交延迟不劣于无预算基线的 10 倍，
//! 且预算确实驱动了折叠（fold 次数 > 0、wal_bytes 不越过预算一个帧宽）。

use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use database_storage::local::{Database, JournalMode, RecordDelta};

const RECORDS: usize = 2_000;
const COMMITS: usize = 6_000;
/// One leaf cell must fit a page payload, so the per-commit frame is ~1KiB.
const VALUE_LEN: usize = 1_024;

fn temp_db(label: &str) -> PathBuf {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("local-wal-budget-bench-{label}-{nonce}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("main.ydb")
}

#[derive(Debug)]
struct Stats {
    budget: u64,
    p50_us: u128,
    p99_us: u128,
    max_us: u128,
    folds: usize,
    fold_p50_us: u128,
    fold_max_us: u128,
    final_wal_bytes: u64,
}

fn percentile(sorted: &[u128], q: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((sorted.len() as f64 - 1.0) * q) as usize]
}

fn run_budget(budget: u64) -> Stats {
    let path = temp_db(&budget.to_string());
    let mut db = Database::open(&path, JournalMode::Wal).expect("open");
    db.set_wal_budget(budget);
    let metadata = BTreeMap::new();
    let seed = RecordDelta {
        puts: (0..RECORDS).map(|index| (format!("row-{index:05}"), vec![(index % 251) as u8; 64])).collect(),
        deletes: Vec::new(),
    };
    db.commit_delta(&metadata, &seed, &[]).expect("seed");

    let mut plain = Vec::with_capacity(COMMITS);
    let mut folded = Vec::new();
    for round in 0..COMMITS {
        let key = format!("row-{}", (round * 7919) % RECORDS);
        let delta = RecordDelta { puts: vec![(key, vec![(round % 251) as u8; VALUE_LEN])], deletes: Vec::new() };
        let before = db.wal_bytes();
        let start = Instant::now();
        db.commit_delta(&metadata, &delta, &[]).expect("commit");
        let elapsed = start.elapsed().as_micros();
        let after = db.wal_bytes();
        // A fold rewrites the journal from scratch, so the file shrinks to a
        // fraction of its previous size; an ordinary append only grows it by
        // the frame just written. (A torn-tail trim at open shrinks by a few
        // bytes at most, which this ratio test rejects.)
        if after < before / 2 {
            folded.push(elapsed);
        }
        else {
            plain.push(elapsed);
        }
    }
    plain.sort_unstable();
    folded.sort_unstable();
    let stats = Stats {
        budget,
        p50_us: percentile(&plain, 0.50),
        p99_us: percentile(&plain, 0.99),
        max_us: *plain.last().unwrap_or(&0),
        folds: folded.len(),
        fold_p50_us: percentile(&folded, 0.50),
        fold_max_us: *folded.last().unwrap_or(&0),
        final_wal_bytes: db.wal_bytes(),
    };
    drop(db);
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
    stats
}

#[test]
#[ignore = "wal budget benchmark; run with --release -- --ignored --nocapture"]
fn wal_budget_bench() {
    let budgets = [1_u64 << 20, 8 << 20, 64 << 20, u64::MAX];
    let results: Vec<Stats> = budgets.iter().copied().map(run_budget).collect();
    println!("budget_bytes\tcommits\tfolds\tp50_us\tp99_us\tmax_us\tfold_p50_us\tfold_max_us\tfinal_wal");
    for stats in &results {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            stats.budget,
            COMMITS,
            stats.folds,
            stats.p50_us,
            stats.p99_us,
            stats.max_us,
            stats.fold_p50_us,
            stats.fold_max_us,
            stats.final_wal_bytes,
        );
    }
    let baseline = results.last().expect("no-budget baseline");
    let tight = &results[0];
    assert!(tight.folds > 0, "a 1MiB budget must drive folds");
    assert!(baseline.folds == 0, "an unbounded budget must never fold");
    // Order-of-magnitude contract: folding at the tightest budget must not
    // degrade the median commit by 10x, and the journal must stay bounded.
    assert!(tight.p50_us <= baseline.p50_us.saturating_mul(10).max(10_000), "tight budget p50 {} degrades baseline {}", tight.p50_us, baseline.p50_us);
    assert!(tight.final_wal_bytes <= (1 << 20) + VALUE_LEN as u64 * 8, "the journal must stay near its budget");
    // The default budget is a safety bound, not a periodic tax: on a ~78MiB
    // journal it must fire only as the bound itself dictates (once per 64MiB
    // of growth), never per-commit.
    assert!(results[2].folds <= 2, "the 64MiB default must stay rare next to a 1MiB budget's folds");
}
