//! §17.5 提交屏障耐久取证：断裂尾部、无回执提交、冻结与恢复、checkpoint 后缀。
//!
//! 全部走真实临时文件，不 mock 文件系统。故障由文件系统本身注入：只读主文件
//! 让写入在递交任何字节之前被拒绝，把 `-shm` 镜像路径占成目录让帧已同步之后
//! 的发布步骤失败。两种失败必须给出不同结果，这正是提交屏障的合同。

use std::path::{Path, PathBuf};

use database_formats::yy::yywl::{WAL_RECORD_HEADER_BYTES, committed_tail_lsn, parse_wal, wal_frame_offsets};
use database_storage::local::{Database, JournalMode, Snapshot, shm_path, wal_path};

const FRAME_TXN_COMMIT: u8 = 0x04;

fn temp_db(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("local-commit-barrier-{}-{}", std::process::id(), label));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("main.ydb")
}

fn cleanup(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

fn snapshot(records: &[(&str, &[u8])]) -> Snapshot {
    Snapshot { metadata: Default::default(), records: records.iter().map(|(k, v)| ((*k).to_string(), v.to_vec())).collect() }
}

/// Byte offset where the last commit frame of a journal image starts.
fn last_commit_start(bytes: &[u8]) -> usize {
    let offsets = wal_frame_offsets(bytes).unwrap();
    let index =
        parse_wal(bytes).unwrap().frames.iter().rposition(|frame| frame.frame_type == FRAME_TXN_COMMIT).expect("journal holds a commit frame");
    offsets[index]
}

/// (a) 半帧尾部：已提交前缀全部可见，半帧被丢弃，且不算损坏。
#[test]
fn torn_tail_keeps_the_committed_prefix() {
    let path = temp_db("torn-tail");
    {
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
        db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
    }
    let journal = wal_path(&path);
    let bytes = std::fs::read(&journal).unwrap();
    let commit_start = last_commit_start(&bytes);
    // 尾部提交帧只留下帧头加三个字节：它关闭的那笔事务从未完整落盘。
    std::fs::write(&journal, &bytes[..commit_start + WAL_RECORD_HEADER_BYTES + 3]).unwrap();

    let mut db = Database::open(&path, JournalMode::Wal).expect("a torn tail is an incomplete append, not corruption");
    let recovered = db.snapshot().unwrap();
    assert_eq!(recovered.records.get("alpha").map(Vec::as_slice), Some(b"one".as_slice()), "先行提交必须完整可见");
    assert_eq!(recovered.records.get("beta"), None, "半帧事务不得发布其页镜像");
    assert_eq!(std::fs::metadata(&journal).unwrap().len(), commit_start as u64, "恢复把断裂尾部截到最后一个完整帧，不多删一字节");
    assert!(!db.is_frozen(), "重开时断裂尾部已被确认，句柄不冻结");
    db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
    cleanup(&path);
}

/// (b) 完整提交帧、主文件里没有它：无成功回执的事务仍要恢复出来。
#[test]
fn a_committed_transaction_without_a_receipt_is_recovered() {
    // 基线：一个已 checkpoint 的主文件，只含 `alpha`。
    let path = temp_db("receipt");
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
    db.checkpoint().unwrap();
    drop(db);
    let base_main = std::fs::read(&path).unwrap();
    assert!(!wal_path(&path).exists(), "完成的 checkpoint 不留 WAL 边车");

    // `beta` 只进入 WAL：帧已递交、屏障已过，但主文件从未折叠它。
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
    drop(db);
    let journal = std::fs::read(wal_path(&path)).unwrap();
    let wal = parse_wal(&journal).unwrap();
    assert_eq!(wal.frames.iter().filter(|frame| frame.frame_type == FRAME_TXN_COMMIT).count(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), base_main, "WAL 提交不改写主文件");

    let mut reopened = Database::open(&path, JournalMode::Wal).unwrap();
    let recovered = reopened.snapshot().unwrap();
    assert_eq!(recovered.records.get("alpha").map(Vec::as_slice), Some(b"one".as_slice()));
    assert_eq!(recovered.records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()), "未折叠的提交帧就是它的持久副本");
    drop(reopened);

    // 手工样本：旧 checkpoint 主文件 + 含提交帧的 WAL。没有写者、没有回执、
    // 没有任何进程内状态，只剩崩溃留下的字节。
    let sample = temp_db("receipt-sample");
    std::fs::write(&sample, &base_main).unwrap();
    std::fs::write(wal_path(&sample), &journal).unwrap();
    let mut rebuilt = Database::open(&sample, JournalMode::Wal).unwrap();
    let restored = rebuilt.snapshot().unwrap();
    assert_eq!(restored.records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()), "手工样本同样恢复出该提交");
    let report = rebuilt.recover().unwrap();
    assert_eq!(report.committed_transactions, 1);
    let base_lsn = database_formats::yy::yydb::parse_page0(&base_main).unwrap().slot.checkpoint_lsn;
    assert_eq!(report.committed_lsn, committed_tail_lsn(&wal).max(base_lsn), "恢复报告的 LSN 即提交帧尾");
    assert_eq!(rebuilt.snapshot().unwrap(), restored, "第二遍恢复不改变已确认前缀");
    cleanup(&sample);
    cleanup(&path);
}

/// (c1) 确定未写入：不冻结，同一笔提交可直接重试。
#[test]
fn a_commit_that_landed_nothing_stays_retryable() {
    let path = temp_db("landed-nothing");
    let mut db = Database::open(&path, JournalMode::Delete).unwrap();
    db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();

    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions).unwrap();
    let error = db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap_err();
    assert!(!error.is_commit_unconfirmed(), "写入在递交任何字节前被拒绝，结果是确定的：{error}");
    assert!(!db.is_frozen(), "确定未写入不得冻结句柄");
    assert_eq!(db.snapshot().unwrap().records.get("beta"), None, "未落盘的候选不得对读可见");

    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(false);
    std::fs::set_permissions(&path, permissions).unwrap();
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
    assert_eq!(db.snapshot().unwrap().records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));
    drop(db);
    let mut reopened = Database::open(&path, JournalMode::Delete).unwrap();
    assert_eq!(reopened.snapshot().unwrap().records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));
    cleanup(&path);
}

/// (c2) 结果不明：冻结、拒单、恢复确认前缀后再接单。
#[test]
fn an_unconfirmed_publication_freezes_until_recovery() {
    let path = temp_db("freeze");
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();

    // 把屏障之后那一步（`-shm` 镜像）占成目录：帧已 append 且 sync，发布失败。
    let shm = shm_path(&path);
    std::fs::remove_file(&shm).unwrap();
    std::fs::create_dir(&shm).unwrap();
    let error = db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap_err();
    assert!(error.is_commit_unconfirmed(), "帧已落盘后的发布故障结果不明：{error}");
    assert_eq!(error.code(), "database.commit_unconfirmed");
    assert!(db.is_frozen(), "未确认前不得再写");

    let journal_len = std::fs::metadata(wal_path(&path)).unwrap().len();
    let refused = db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap_err();
    assert!(refused.is_commit_unconfirmed(), "冻结期间的后续写给出同一个专用错误");
    assert!(db.checkpoint().is_err(), "checkpoint 会发布全部驻留页，冻结时同样拒接");
    assert_eq!(std::fs::metadata(wal_path(&path)).unwrap().len(), journal_len, "被拒的提交不再写文件");

    // 帧确实落盘了：已确认前缀本身就含这笔无回执提交。
    let prefix = db.snapshot().unwrap();
    assert_eq!(prefix.records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));

    std::fs::remove_dir(&shm).unwrap();
    let report = db.recover().unwrap();
    assert!(!db.is_frozen(), "恢复确认有效前缀后解除冻结");
    assert_eq!(report.committed_transactions, 2);
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two"), ("gamma", b"three")]), &[]).unwrap();
    drop(db);

    let mut reopened = Database::open(&path, JournalMode::Wal).unwrap();
    let durable = reopened.snapshot().unwrap();
    assert_eq!(durable.records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));
    assert_eq!(durable.records.get("gamma").map(Vec::as_slice), Some(b"three".as_slice()));
    cleanup(&path);
}

/// 损坏（非尾部断裂）的帧：恢复报告损坏并保持冻结。
#[test]
fn a_damaged_frame_keeps_the_handle_frozen() {
    let path = temp_db("damaged");
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();

    let journal = wal_path(&path);
    let mut bytes = std::fs::read(&journal).unwrap();
    let commit_start = last_commit_start(&bytes);
    // 完整帧内部翻动一个字节：校验和不符，不是可用的断裂尾部。
    bytes[commit_start + WAL_RECORD_HEADER_BYTES + 2] ^= 0xFF;
    std::fs::write(&journal, &bytes).unwrap();

    let error = db.recover().err().expect("a damaged frame aborts recovery");
    assert!(matches!(error, database_types::Error::Corrupt(_)), "损坏帧报告为 Corrupt：{error}");
    assert!(db.is_frozen(), "确认不了前缀就不能接单");
    assert!(db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap_err().is_commit_unconfirmed());
    assert_eq!(std::fs::metadata(&journal).unwrap().len(), bytes.len() as u64, "损坏字节留在盘上供取证");
    cleanup(&path);
}

/// (d) checkpoint 之后：主文件 + 剩余 WAL 后缀重开等价于 checkpoint 前状态。
#[test]
fn a_checkpoint_keeps_the_wal_suffix_new_commits_need() {
    let path = temp_db("suffix");
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
    db.checkpoint().unwrap();
    let folded = db.snapshot().unwrap();
    assert_eq!(folded.records.get("beta"), None);

    // checkpoint 之后的新提交只存在于新的 WAL 后缀里。
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
    let before_reopen = db.snapshot().unwrap();
    assert!(db.has_pending_wal(), "后缀尚未折叠");
    let main_at_checkpoint = std::fs::read(&path).unwrap();
    let suffix = std::fs::read(wal_path(&path)).unwrap();
    drop(db);

    let mut reopened = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(reopened.snapshot().unwrap(), before_reopen, "主文件 + 后缀 == 重开前状态");
    reopened.checkpoint().unwrap();
    assert_eq!(reopened.snapshot().unwrap(), before_reopen, "折叠后缀不改变任何可见数据");
    drop(reopened);
    let mut after_fold = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(after_fold.snapshot().unwrap(), before_reopen);
    // 后缀继续存在且能接新单：新 LSN 严格高于新 checkpoint。
    after_fold.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two"), ("gamma", b"three")]), &[]).unwrap();
    drop(after_fold);
    let mut final_db = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(final_db.snapshot().unwrap().records.get("gamma").map(Vec::as_slice), Some(b"three".as_slice()));
    drop(final_db);

    // 崩溃窗口样本：旧一点的 checkpoint 主文件 + 它之后新提交所需的 WAL 后缀。
    let sample = temp_db("suffix-sample");
    std::fs::write(&sample, &main_at_checkpoint).unwrap();
    std::fs::write(wal_path(&sample), &suffix).unwrap();
    let mut rebuilt = Database::open(&sample, JournalMode::Wal).unwrap();
    assert_eq!(rebuilt.snapshot().unwrap(), before_reopen, "旧 checkpoint 必须能配上新提交留下的后缀");
    rebuilt.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two"), ("gamma", b"three")]), &[]).unwrap();
    drop(rebuilt);
    let mut reopened = Database::open(&sample, JournalMode::Wal).unwrap();
    let durable = reopened.snapshot().unwrap();
    assert_eq!(durable.records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()), "后缀里的旧提交不被误删");
    assert_eq!(durable.records.get("gamma").map(Vec::as_slice), Some(b"three".as_slice()), "新提交落在后缀之上");
    cleanup(&sample);
    cleanup(&path);
}
