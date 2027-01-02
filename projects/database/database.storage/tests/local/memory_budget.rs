//! Pager/working-set memory budget for embedded YYDB.

use std::{collections::BTreeMap, path::PathBuf};

use database_storage::local::{Database, JournalMode, RecordDelta};
use database_types::{Error, Result};

fn temp_path(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("yydb-memory-budget-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("app.yydb")
}

fn commit_puts(db: &mut Database, puts: Vec<(String, Vec<u8>)>) -> Result<()> {
    let metadata: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let delta = RecordDelta { puts, deletes: Vec::new() };
    db.commit_delta(&metadata, &delta, &[])
}

#[test]
fn file_pager_memory_budget_bounds_pages_and_reclaims() {
    let path = temp_path("bounds");
    let budget = 96 * 4096;
    {
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        db.set_memory_budget(budget).unwrap();
        assert_eq!(db.memory_budget(), Some(budget));
        for batch in 0..12 {
            let puts = (0..30)
                .map(|row| (format!("row-{batch:02}-{row:02}"), vec![b'x'; 1_500]))
                .collect();
            commit_puts(&mut db, puts).expect("batch fits the budget");
            assert!(db.memory_usage() <= budget, "usage {} exceeded budget {budget}", db.memory_usage());
        }
        db.checkpoint().unwrap();
        assert!(db.memory_usage() <= budget, "checkpoint must reclaim clean pages");
    }
    let mut reopened = Database::open(&path, JournalMode::Wal).unwrap();
    let snapshot = reopened.snapshot().unwrap();
    assert_eq!(snapshot.records.len(), 360);
}

#[test]
fn oversized_commit_is_refused_and_keeps_previous_image() {
    let path = temp_path("refuse");
    let budget = 32 * 4096;
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    db.set_memory_budget(budget).unwrap();
    commit_puts(&mut db, vec![("keep".into(), b"committed-value".to_vec())]).unwrap();
    let before = db.get_record("keep").unwrap().unwrap();

    let puts = (0..400)
        .map(|row| (format!("big-{row:04}"), vec![b'y'; 1_000]))
        .collect();
    let error = commit_puts(&mut db, puts).expect_err("a commit larger than the budget must be refused");
    assert!(
        matches!(error, Error::MemoryBudgetExceeded { limit_bytes, .. } if limit_bytes == budget),
        "unexpected error: {error}"
    );
    assert!(!db.is_frozen(), "a budget refusal lands nothing and must not freeze the handle");
    assert_eq!(db.get_record("keep").unwrap().unwrap(), before);
    assert!(db.get_record("big-0000").unwrap().is_none(), "the refused batch must not leak rows");

    commit_puts(&mut db, vec![("after".into(), b"ok".to_vec())]).unwrap();
    assert_eq!(db.get_record("after").unwrap().unwrap(), b"ok");
}

#[test]
fn read_scan_over_budget_is_refused_and_clears_when_unbounded() {
    let path = temp_path("read");
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    let puts = (0..40)
        .map(|row| (format!("row-{row:03}"), vec![b'z'; 1_000]))
        .collect();
    commit_puts(&mut db, puts).unwrap();

    let tight = 8 * 4096;
    db.set_memory_budget(tight).unwrap();
    let error = db.snapshot().expect_err("a whole snapshot larger than the budget must be refused");
    assert!(
        matches!(error, Error::MemoryBudgetExceeded { limit_bytes, .. } if limit_bytes == tight),
        "unexpected error: {error}"
    );

    db.set_memory_budget(0).unwrap();
    assert_eq!(db.memory_budget(), None);
    assert_eq!(db.snapshot().unwrap().records.len(), 40);
}

#[test]
fn budget_below_page0_is_rejected_without_changing_the_limit() {
    let path = temp_path("tiny");
    let mut db = Database::open(&path, JournalMode::Delete).unwrap();
    let error = db.set_memory_budget(1_024).expect_err("the page 0 header alone does not fit");
    assert!(matches!(error, Error::MemoryBudgetExceeded { .. }), "unexpected error: {error}");
    assert_eq!(db.memory_budget(), None);
}
