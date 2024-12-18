//! §17.5.1 / §17.5.2 / §17.6 WP3 退出门：组提交、批量耐久屏障与预算可观测。
//!
//! 真实 `.yydx` 文件库 + 测量夹具（sync 计数、屏障延迟、屏障失败注入）证明：
//!
//! 1. N 笔并发提交（不同键）：存储层 sync 计数 == 组数（每组一次屏障），全部落盘。
//! 2. 组内同键竞争：后项对先行成员**未耐久**候选必须检出冲突（丢失更新与写偏斜各一例）。
//! 3. 屏障失败注入：整批 `CommitUnconfirmed`、root 未推进、冻结生效、recover 后可继续。
//! 4. 长读可观测：`read_view_count` / `oldest_read_sequence` 随视图存亡增减。
//!
//! 时序夹具只影响屏障的快慢，不改帧格式与提交语义；txn_handles 的九项证明
//! 单成员组与多成员组走同一条流水线后语义不变。

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Barrier},
    thread,
    time::Duration,
};

use database_embed::{EmbedDb, EmbedError};
use database_execution::engine::JournalMode;
use database_types::Error as DbError;

fn temp_db(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("yydb-group-{name}-{}.yydx", std::process::id()));
    let _ = fs::remove_file(&path);
    let _ = fs::remove_dir_all(path.parent().unwrap().join(format!("{}-objects", path.file_stem().unwrap().to_string_lossy())));
    path
}

/// 打开 WAL 模式的共享句柄：每笔独立提交帧与耐久屏障只在 WAL 模式下存在。
fn open_wal(path: &std::path::Path) -> Arc<EmbedDb> {
    let db = EmbedDb::open_shared(path).unwrap();
    db.set_journal_mode(JournalMode::Wal).unwrap();
    db
}

fn is_commit_unconfirmed(error: &EmbedError) -> bool {
    matches!(error, EmbedError::Database(DbError::CommitUnconfirmed { .. }))
}

fn is_conflict(error: &EmbedError) -> bool {
    matches!(error, EmbedError::Database(DbError::TransactionConflict { .. }))
}

/// 1. N 笔并发提交（不同键）：sync 计数 == 组数，且每组确实只跑一次屏障。
#[test]
fn concurrent_commits_run_one_barrier_per_group() {
    let path = temp_db("barriers");
    let db = open_wal(&path);
    let before = db.publish_stats().unwrap();
    let threads = 8;
    let gate = Arc::new(Barrier::new(threads));
    let workers: Vec<_> = (0..threads)
        .map(|index| {
            let db = Arc::clone(&db);
            let gate = Arc::clone(&gate);
            thread::spawn(move || {
                let txn = db.begin_write().unwrap();
                txn.put_raw(&format!("row/Counter/{index}"), &[index as u8; 4]).unwrap();
                gate.wait();
                txn.commit().unwrap();
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    let after = db.publish_stats().unwrap();
    let barriers = after.wal.fsyncs - before.wal.fsyncs;
    let groups = after.delta_batches - before.delta_batches;
    assert_eq!(barriers, groups, "每笔组屏障恰好一次 fsync：sync 计数必须等于组数");
    assert!((1..=threads as u64).contains(&groups), "并发提交至少合并成一组：{groups}");
    for index in 0..threads {
        assert_eq!(db.get_raw(&format!("row/Counter/{index}")).unwrap().as_deref(), Some(&[index as u8; 4][..]), "全部成员落盘可见");
    }
    let _ = fs::remove_file(&path);
}

/// 2a. 组内同键竞争（丢失更新）：后项必须对先行成员的**未耐久**候选检出冲突。
///
/// 夹具把屏障撑开：A 先提交并停在屏障里；B、C 在屏障期间到队，被 leader 收进
/// 同一组串行校验。无论 B、C 谁先到，后到者对照「root + 先到候选」必然冲突。
#[test]
fn group_member_conflicts_on_earlier_un_durable_candidate() {
    let path = temp_db("lost-update");
    let db = open_wal(&path);
    db.put_raw("row/Counter/1", b"seed").unwrap();
    db.test_set_publish_sync_delay(300);

    let leader_db = Arc::clone(&db);
    let leader = thread::spawn(move || {
        let txn = leader_db.begin_write().unwrap();
        txn.put_raw("row/Counter/9", b"leader").unwrap();
        txn.commit()
    });
    thread::sleep(Duration::from_millis(80));

    let b_db = Arc::clone(&db);
    let b = thread::spawn(move || {
        let txn = b_db.begin_write().unwrap();
        txn.put_raw("row/Counter/1", b"from-b").unwrap();
        txn.commit()
    });
    thread::sleep(Duration::from_millis(40));
    let c_db = Arc::clone(&db);
    let c = thread::spawn(move || {
        let txn = c_db.begin_write().unwrap();
        txn.put_raw("row/Counter/1", b"from-c").unwrap();
        txn.commit()
    });

    leader.join().unwrap().unwrap();
    let rb = b.join().unwrap();
    let rc = c.join().unwrap();
    db.test_set_publish_sync_delay(0);

    let winner = match (&rb, &rc) {
        (Ok(_), Err(error)) if is_conflict(error) => "b",
        (Err(error), Ok(_)) if is_conflict(error) => "c",
        (Ok(_), Ok(_)) => panic!("同键后项必须对先行候选检出冲突，两笔都成功说明组内不可见"),
        (Err(first), Err(second)) => panic!("同键组里至少一笔应成功：{first:?} / {second:?}"),
        (first, second) => panic!("同键组结果异常：{first:?} / {second:?}"),
    };
    let expected = if winner == "b" { b"from-b".as_slice() } else { b"from-c".as_slice() };
    assert_eq!(db.get_raw("row/Counter/1").unwrap().as_deref(), Some(expected), "胜者发布，败者不落盘");
    let _ = fs::remove_file(&path);
}

/// 2b. 组内写偏斜：B 读 x 写 y、C 读 y 写 x，同组串行校验必须拒掉后项。
#[test]
fn group_write_skew_is_rejected_against_un_durable_candidate() {
    let path = temp_db("skew");
    let db = open_wal(&path);
    db.put_raw("row/x", b"1").unwrap();
    db.put_raw("row/y", b"1").unwrap();
    db.test_set_publish_sync_delay(300);

    let leader_db = Arc::clone(&db);
    let leader = thread::spawn(move || {
        let txn = leader_db.begin_write().unwrap();
        txn.put_raw("row/other", b"z").unwrap();
        txn.commit()
    });
    thread::sleep(Duration::from_millis(80));

    let b_db = Arc::clone(&db);
    let b = thread::spawn(move || {
        let txn = b_db.begin_write().unwrap();
        txn.get_raw("row/x").unwrap();
        txn.put_raw("row/y", b"2").unwrap();
        txn.commit()
    });
    thread::sleep(Duration::from_millis(40));
    let c_db = Arc::clone(&db);
    let c = thread::spawn(move || {
        let txn = c_db.begin_write().unwrap();
        txn.get_raw("row/y").unwrap();
        txn.put_raw("row/x", b"2").unwrap();
        txn.commit()
    });

    leader.join().unwrap().unwrap();
    let rb = b.join().unwrap();
    let rc = c.join().unwrap();
    db.test_set_publish_sync_delay(0);

    match (&rb, &rc) {
        (Ok(_), Err(error)) => assert!(is_conflict(error), "后项写偏斜必须冲突：{error:?}"),
        (Err(error), Ok(_)) => assert!(is_conflict(error), "后项写偏斜必须冲突：{error:?}"),
        (Ok(_), Ok(_)) => panic!("两笔都提交将留下 x=2,y=2 的写偏斜异常"),
        (Err(first), Err(second)) => panic!("至少一笔应成功：{first:?} / {second:?}"),
    };
    let x = db.get_raw("row/x").unwrap();
    let y = db.get_raw("row/y").unwrap();
    assert!(!(x.as_deref() == Some(b"2".as_slice()) && y.as_deref() == Some(b"2".as_slice())), "组内必须拒绝写偏斜组合");
    let _ = fs::remove_file(&path);
}

/// 3. 屏障失败注入：整批 `CommitUnconfirmed`、root 未推进、冻结生效、recover 后可继续。
///
/// B 的屏障被撑开并注入失败；C、D 在屏障期间到队，被收进 leader 的下一批。
/// 失败使存储句柄冻结，C、D 作为**同一批**成员一起拿到 `CommitUnconfirmed`，
/// 没有任何成员结果可见（多成员同批屏障失败在 storage 层
/// `barrier_failure_freezes_the_whole_batch_until_recovery` 直接证明）。
#[test]
fn barrier_failure_unconfirms_group_until_recovery() {
    let path = temp_db("barrier-fail");
    let db = open_wal(&path);
    db.put_raw("row/Counter/1", b"seed").unwrap();
    let sequence_before = db.read().unwrap().sequence();

    db.test_set_publish_sync_delay(300);
    db.test_fail_next_publish_syncs(1);
    let b_db = Arc::clone(&db);
    let b = thread::spawn(move || {
        let txn = b_db.begin_write().unwrap();
        txn.put_raw("row/Counter/1", b"b").unwrap();
        txn.commit()
    });
    thread::sleep(Duration::from_millis(60));
    let c_db = Arc::clone(&db);
    let c = thread::spawn(move || {
        let txn = c_db.begin_write().unwrap();
        txn.put_raw("row/Counter/2", b"c").unwrap();
        txn.commit()
    });
    thread::sleep(Duration::from_millis(40));
    let d_db = Arc::clone(&db);
    let d = thread::spawn(move || {
        let txn = d_db.begin_write().unwrap();
        txn.put_raw("row/Counter/3", b"d").unwrap();
        txn.commit()
    });

    let rb = b.join().unwrap();
    let rc = c.join().unwrap();
    let rd = d.join().unwrap();
    db.test_set_publish_sync_delay(0);
    assert!(rb.as_ref().err().is_some_and(is_commit_unconfirmed), "屏障失败成员必须 CommitUnconfirmed：{rb:?}");
    assert!(rc.as_ref().err().is_some_and(is_commit_unconfirmed), "同组后续批成员同样未确认：{rc:?}");
    assert!(rd.as_ref().err().is_some_and(is_commit_unconfirmed), "同组后续批成员同样未确认：{rd:?}");

    assert!(db.is_storage_frozen(), "结果不明必须冻结存储句柄");
    assert_eq!(db.read().unwrap().sequence(), sequence_before, "root 未推进：失败批次没有任何可见状态");
    let late = db.begin_write().unwrap();
    late.put_raw("row/Counter/4", b"late").unwrap();
    let late_error = late.commit().expect_err("冻结期间新写必须被拒");
    assert!(is_commit_unconfirmed(&late_error), "冻结拒单沿用 CommitUnconfirmed：{late_error:?}");

    db.recover_storage().unwrap();
    assert!(!db.is_storage_frozen(), "恢复确认前缀后解除冻结");
    let next = db.begin_write().unwrap();
    next.put_raw("row/Counter/5", b"next").unwrap();
    next.commit().unwrap();
    assert_eq!(db.get_raw("row/Counter/5").unwrap().as_deref(), Some(b"next".as_slice()), "恢复后管道继续可用");
    let _ = fs::remove_file(&path);
}

/// 4. 长读可观测：钉住视图的计数与最老序号随存亡变化（§17.6 WP3）。
#[test]
fn read_view_accounting_tracks_live_views() {
    let path = temp_db("read-budget");
    let db = open_wal(&path);
    assert_eq!(db.read_view_count(), 0);
    assert_eq!(db.oldest_read_sequence(), None);

    let old = db.read().unwrap();
    assert_eq!(db.read_view_count(), 1);
    assert_eq!(db.oldest_read_sequence(), Some(old.sequence()));

    let txn = db.begin_write().unwrap();
    txn.put_raw("row/Counter/1", b"1").unwrap();
    txn.commit().unwrap();
    let new = db.read().unwrap();
    assert_eq!(db.read_view_count(), 2);
    assert_eq!(db.oldest_read_sequence(), Some(old.sequence()), "最老视图钉住旧序号");

    drop(old);
    assert_eq!(db.read_view_count(), 1);
    assert_eq!(db.oldest_read_sequence(), Some(new.sequence()));
    drop(new);
    assert_eq!(db.read_view_count(), 0);
    assert_eq!(db.oldest_read_sequence(), None);
    let _ = fs::remove_file(&path);
}

/// 5. §17.4 唯一缓存按键维护：事务提交只折叠它移动的 (table, pk) 段，
/// 不再全量作废——未受影响表/键的后续唯一性探测必须仍走缓存命中，
/// 且提交写入的新唯一值进入缓存、被替换的旧值从缓存退场。
#[test]
fn commit_maintains_unique_cache_per_segment() {
    let path = temp_db("unique-warm");
    let db = open_wal(&path);
    db.ensure_schema("table Member { @@id: i64, [unique] email: utf8 }\ntable Dept { @@id: i64, [unique] name: utf8 }")
        .unwrap();
    let empty = &Default::default();
    db.execute("Member.insert({ id: 1, email: \"a@x\" })", empty).unwrap();
    db.execute("Member.insert({ id: 2, email: \"b@x\" })", empty).unwrap();
    db.execute("Dept.insert({ id: 1, name: \"eng\" })", empty).unwrap();
    let (hits0, misses0) = db.unique_index_stats();
    assert!(hits0 >= 1, "root 插入的重复探测走暖缓存：{hits0}");
    assert!(misses0 >= 2, "两张表各经历一次冷重建：{misses0}");

    // 一笔事务改写 Member id=2 的 email 并提交。
    let txn = db.begin_write().unwrap();
    txn.execute("Member.update({ id: 2, email: \"c@x\" })", empty).unwrap();
    txn.commit().unwrap();

    // 提交只做了按键折叠：没有任何表被作废，miss 计数纹丝不动。
    let (hits1, misses1) = db.unique_index_stats();
    assert_eq!(misses1, misses0, "提交不得作废任何表的缓存（按键维护）");
    assert!(hits1 > hits0, "提交把移动的段折叠进暖缓存");

    // 未受影响的表仍暖：Dept 重复名从缓存拒绝，且不引入新 miss。
    let dup = db.execute("Dept.insert({ id: 2, name: \"eng\" })", empty).unwrap_err();
    assert!(matches!(&dup, EmbedError::Database(DbError::UniqueViolation { .. })), "{dup:?}");
    let (_, misses2) = db.unique_index_stats();
    assert_eq!(misses2, misses1, "Member 提交不得波及 Dept 缓存");

    // 同表未触碰的键仍暖：对 id=1 的 email 重复同样从缓存拒绝。
    let dup = db.execute("Member.insert({ id: 3, email: \"a@x\" })", empty).unwrap_err();
    assert!(matches!(&dup, EmbedError::Database(DbError::UniqueViolation { .. })), "{dup:?}");

    // 提交写入的新值必须已进缓存（按键维护的健全性方向）。
    let dup = db.execute("Member.insert({ id: 4, email: \"c@x\" })", empty).unwrap_err();
    assert!(matches!(&dup, EmbedError::Database(DbError::UniqueViolation { .. })), "事务的新唯一值必须进缓存：{dup:?}");

    // 被替换的旧值必须已退场：b@x 重新可用。
    db.execute("Member.insert({ id: 5, email: \"b@x\" })", empty).unwrap();
    let _ = fs::remove_file(&path);
}

/// 6. §17.3 长读预算终止语义（取代旧的强制折叠）：钉住视图超预算后，其下一次
/// 访问被显式终止（`Busy{read-view-budget}`），绝不静默换到新快照；预算不再
/// 折叠 WAL，物理增长由 WAL 字节预算与页视图版本保留负责。视图序号在终止前后
/// 不变；释放视图后新视图正常。
#[test]
fn read_view_budget_terminates_expired_view() {
    let path = temp_db("budget-terminate");
    let db = open_wal(&path);
    db.put_raw("row/Counter/0", b"seed").unwrap();
    db.set_read_view_budget(Some(2));
    assert_eq!(db.read_view_budget(), Some(2));

    let view = db.read().unwrap();
    let pinned = view.sequence();

    // 预算内：视图仍读钉住内容，看不到钉住之后的提交。
    for index in 1..=2u32 {
        let txn = db.begin_write().unwrap();
        txn.put_raw(&format!("row/Counter/{index}"), b"x").unwrap();
        txn.commit().unwrap();
    }
    assert_eq!(view.get_raw("row/Counter/0").unwrap().as_deref(), Some(b"seed".as_slice()));
    assert_eq!(view.get_raw("row/Counter/2").unwrap(), None, "预算内视图看不到钉住后的提交");

    // 超预算：下一次访问显式终止。
    let txn = db.begin_write().unwrap();
    txn.put_raw("row/Counter/3", b"y").unwrap();
    txn.commit().unwrap();
    let expired = view.get_raw("row/Counter/0");
    let terminated = matches!(&expired, Err(EmbedError::Database(DbError::Busy { mode, .. })) if *mode == "read-view-budget");
    assert!(terminated, "超预算视图必须显式终止访问，不得静默换快照: {expired:?}");
    assert_eq!(view.sequence(), pinned, "终止不改变视图钉住的序号");

    // 预算不再强制折叠：已耐久未折叠的帧仍在 WAL 里，增长由字节预算管。
    assert!(db.wal_bytes() > 0, "预算不再折叠 WAL");

    // 释放视图后一切正常。
    drop(view);
    let txn = db.begin_write().unwrap();
    txn.put_raw("row/Counter/4", b"z").unwrap();
    txn.commit().unwrap();
    let fresh = db.read().unwrap();
    assert_eq!(fresh.get_raw("row/Counter/4").unwrap().as_deref(), Some(b"z".as_slice()));
    let _ = fs::remove_file(&path);
}

// ---------------------------------------------------------------------------
// §17.5.3 故障注入矩阵：fsync 前暂停、部分帧写入、delete 模式主文件升级样本。
// 每条断言恢复后无丢失、无脏读。屏障失败→CommitUnconfirmed→recover 的既有
// 用例使用 `test_fail_next_publish_syncs`（本文件测试 3）。
// ---------------------------------------------------------------------------

/// 7. fsync 前暂停（屏障延迟）：屏障在途时候选行对并发读者不可见（无脏读），
/// 已提交行照常可读；屏障返回后完整可见，且耐久跨重开。
#[test]
fn a_paused_barrier_exposes_nothing_until_durable() {
    let path = temp_db("paused-barrier");
    let db = open_wal(&path);
    let txn = db.begin_write().unwrap();
    txn.put_raw("row/Counter/0", b"seed").unwrap();
    txn.commit().unwrap();

    db.test_set_publish_sync_delay(400);
    let writer = {
        let db = Arc::clone(&db);
        thread::spawn(move || {
            let txn = db.begin_write().unwrap();
            txn.put_raw("row/Counter/1", b"candidate").unwrap();
            txn.commit().unwrap();
        })
    };
    thread::sleep(Duration::from_millis(150));
    assert_eq!(db.get_raw("row/Counter/1").unwrap(), None, "屏障暂停期间不得出现脏读");
    assert_eq!(db.get_raw("row/Counter/0").unwrap().as_deref(), Some(b"seed".as_slice()), "已提交数据照常可读");
    writer.join().unwrap();
    assert_eq!(db.get_raw("row/Counter/1").unwrap().as_deref(), Some(b"candidate".as_slice()), "屏障返回后完整可见");
    db.test_set_publish_sync_delay(0);
    drop(db);

    let db = open_wal(&path);
    assert_eq!(db.get_raw("row/Counter/1").unwrap().as_deref(), Some(b"candidate".as_slice()), "耐久跨重开");
    let _ = fs::remove_file(&path);
}

/// 8. 部分帧写入（torn tail）：往 WAL 尾部追加半帧垃圾字节后重开，恢复必须
/// 截掉撕裂尾、保留已提交前缀（无丢失），且后续提交照常工作。
#[test]
fn a_torn_wal_tail_recovers_the_committed_prefix() {
    let path = temp_db("torn-tail");
    {
        let db = open_wal(&path);
        let txn = db.begin_write().unwrap();
        txn.put_raw("row/Counter/0", b"a").unwrap();
        txn.commit().unwrap();
        let txn = db.begin_write().unwrap();
        txn.put_raw("row/Counter/1", b"b").unwrap();
        txn.commit().unwrap();
        let wal_path = format!("{}-wal", path.to_string_lossy());
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(&wal_path).expect("wal sidecar exists after commits");
            // 真实的部分写入形状：一帧写到一半崩了——帧头不完整（5 字节 <
            // 记录头）。合同上只有截断前缀是可撕裂尾；未知帧型是硬损坏。
            file.write_all(&[0x01, 0x00, 0x00, 0x00, 0x00]).unwrap();
            file.flush().unwrap();
        }
        drop(db);
    }
    let db = open_wal(&path);
    assert_eq!(db.get_raw("row/Counter/0").unwrap().as_deref(), Some(b"a".as_slice()));
    assert_eq!(db.get_raw("row/Counter/1").unwrap().as_deref(), Some(b"b".as_slice()), "撕裂尾不得吞掉已提交帧");
    let txn = db.begin_write().unwrap();
    txn.put_raw("row/Counter/2", b"c").unwrap();
    txn.commit().unwrap();
    drop(db);
    let db = open_wal(&path);
    assert_eq!(db.get_raw("row/Counter/2").unwrap().as_deref(), Some(b"c".as_slice()), "恢复后继续提交无丢失");
    let _ = fs::remove_file(&path);
}

/// 9. 旧 delete 模式主文件升级样本：delete 模式建库写入数据（无 WAL 边车），
/// 再以 WAL 模式重开同一主文件 → 旧数据完整、WAL 提交走日志、重开恢复后
/// 仍读得到完整镜像。
#[test]
fn a_delete_mode_main_file_upgrades_to_wal_without_loss() {
    let path = temp_db("delete-upgrade");
    {
        let db = EmbedDb::open_shared(&path).unwrap();
        db.set_journal_mode(JournalMode::Delete).unwrap();
        for index in 0..50_u32 {
            db.put_raw(&format!("row/Item/{index:02}"), b"v0").unwrap();
        }
        assert_eq!(db.wal_bytes(), 0, "delete 模式不写日志");
        drop(db);
    }
    {
        let db = open_wal(&path);
        for index in 0..50_u32 {
            assert_eq!(db.get_raw(&format!("row/Item/{index:02}")).unwrap().as_deref(), Some(b"v0".as_slice()), "升级样本无丢失");
        }
        let txn = db.begin_write().unwrap();
        txn.put_raw("row/Item/50", b"v1").unwrap();
        txn.commit().unwrap();
        assert!(db.wal_bytes() > 0, "升级后提交走 WAL");
        drop(db);
    }
    let db = open_wal(&path);
    assert_eq!(db.get_raw("row/Item/50").unwrap().as_deref(), Some(b"v1".as_slice()));
    assert_eq!(db.get_raw("row/Item/00").unwrap().as_deref(), Some(b"v0".as_slice()));
    let _ = fs::remove_file(&path);
}
