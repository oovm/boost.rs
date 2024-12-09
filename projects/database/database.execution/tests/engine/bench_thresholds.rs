//! Group-commit 轮次上限基准（§17.6 storage 收尾 B 项）。
//!
//! 默认 `#[ignore]`，用
//! `cargo test --release -p database-execution --test engine -- bench_thresholds --ignored --nocapture`
//! 跑。8 个会话线程各自在互不重叠的键上循环「begin → put → commit」，
//! 扫描 `set_group_commit_limit` 的不同取值，输出吞吐与提交延迟 p50/p99。
//! 上限 1 时每轮只带一笔事务（每笔一个 fsync 屏障），上限 ≥ 并发到达数时
//! 一轮吸收全部排队者；断言只钉数量级合同：默认 64 不得比逐笔提交差，
//! 且不得比扫描到的最优吞吐低一个数量级。

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use database_execution::engine::Connection;

const THREADS: usize = 8;
const PER_THREAD: usize = 250;

fn temp_path(label: &str) -> PathBuf {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("engine-group-bench-{label}-{nonce}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("main.yydb")
}

fn run_cap(limit: usize) -> (f64, u128, u128) {
    let path = temp_path(&limit.to_string());
    let conn = Connection::open(&path).expect("open");
    conn.set_group_commit_limit(limit);
    let latencies = Arc::new(Mutex::new(Vec::new()));
    let start = Instant::now();
    let handles: Vec<_> = (0..THREADS)
        .map(|thread| {
            let conn = conn.session();
            let latencies = Arc::clone(&latencies);
            std::thread::spawn(move || {
                // Each thread owns a disjoint key, so every commit passes
                // validation and rides a group; the loop measures the
                // collect-barrier-publish pipeline, not conflict retries.
                let key = format!("bench/thread-{thread}");
                for round in 0..PER_THREAD {
                    let value = [(thread % 251) as u8, (round % 251) as u8, (round / 251) as u8];
                    let at = Instant::now();
                    let mut txn = conn.begin_write().expect("begin");
                    txn.put(&key, value).expect("put");
                    txn.commit().expect("commit");
                    latencies.lock().expect("latencies").push(at.elapsed().as_micros());
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("join");
    }
    let elapsed = start.elapsed();
    let mut sorted = latencies.lock().expect("latencies").clone();
    sorted.sort_unstable();
    let throughput = (THREADS * PER_THREAD) as f64 / elapsed.as_secs_f64();
    let p50 = sorted[sorted.len() / 2];
    let p99 = sorted[((sorted.len() - 1) as f64 * 0.99) as usize];
    drop(conn);
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
    (throughput, p50, p99)
}

#[test]
#[ignore = "group commit cap benchmark; run with --release -- --ignored --nocapture"]
fn group_commit_cap_bench() {
    let caps = [1_usize, 8, 32, 64, 256];
    let results: Vec<(usize, f64, u128, u128)> = caps.iter().copied().map(|limit| {
        let (throughput, p50, p99) = run_cap(limit);
        (limit, throughput, p50, p99)
    })
        .collect();
    println!("limit\tcommits\tthroughput_per_s\tp50_us\tp99_us");
    for (limit, throughput, p50, p99) in &results {
        println!("{limit}\t{}\t{throughput:.0}\t{p50}\t{p99}", THREADS * PER_THREAD);
    }
    let best = results.iter().map(|(_, throughput, _, _)| *throughput).fold(0.0_f64, f64::max);
    let serial = results[0].1;
    let default = results.iter().find(|(limit, ..)| *limit == 64).expect("default cap measured").1;
    // Order-of-magnitude contracts: grouping never loses an order of magnitude
    // against one-commit-per-barrier, and the shipped default sits within the
    // same order as the best scanned cap.
    assert!(default * 10.0 > serial, "cap 64 ({default}/s) must not be 10x worse than cap 1 ({serial}/s)");
    assert!(default * 10.0 > best, "cap 64 ({default}/s) must be within an order of the best ({best}/s)");
    assert!(results[1..].iter().all(|(_, throughput, _, _)| *throughput * 10.0 > best), "no cap in 8..=256 may be 10x off the best");
}
