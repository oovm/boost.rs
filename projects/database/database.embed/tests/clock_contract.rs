//! §17.2 时钟合同（embed 面回归）：记录可见性走注入的快照时钟。
//!
//! 假钟确定性推进，无 sleep 裕量。钉住的 `EmbedView` 内容跨墙钟时间逐字节
//! 稳定（缺口 B）；事务快照内过期对读与暂存写对称（缺口 C）；root 即时钟读
//! 以本次操作时刻为快照。lease 豁免注入，恒读活系统时钟。

use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use database_embed::EmbedDb;

fn temp_db(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("yydb-clock-{name}-{}.yydx", std::process::id()));
    let _ = fs::remove_file(&path);
    path
}

#[test]
fn fake_clock_keeps_snapshots_stable() {
    let path = temp_db("stable");
    let db = EmbedDb::open_shared(&path).unwrap();
    let fake_now = Arc::new(AtomicU64::new(0));
    let clock = Arc::clone(&fake_now);
    db.set_clock_for_test(move || clock.load(Ordering::SeqCst));
    let tick = |ms: u64| fake_now.store(ms, Ordering::SeqCst);

    db.put_with_ttl("session/u/1", b"tok", Duration::from_millis(100)).unwrap();
    assert_eq!(db.get_raw("session/u/1").unwrap().as_deref(), Some(&b"tok"[..]), "deadline 前可见");

    // 缺口 B：视图钉住时钟，跨假钟推进读不变。钉住时钟与钉住镜像同代：
    // 视图在 T1=50 打开（deadline 100 在 T1 时刻仍活），推进到 T2=1000 后
    // 视图读仍按 T1 评估 T1 时刻的内容——「钉住钟」与「钉住内容」是同一代
    // 快照，不存在钟比镜像晚一代导致开视图时还活着的记录被误判过期。
    tick(50);
    let view = db.read().unwrap();
    tick(1000);
    assert_eq!(view.get_raw("session/u/1").unwrap().as_deref(), Some(&b"tok"[..]), "钉住视图跨墙钟时间字节稳定（时钟与镜像同代）");
    assert_eq!(db.get_raw("session/u/1").unwrap(), None, "root 即时钟读已翻 None");

    // 缺口 C：事务快照内 Some 恒 Some——钉在 live 时刻（T=50 < deadline 100），
    // 跨过 deadline 提交仍成功，钉住钟与钉住基座镜像同代评估。
    tick(50);
    let txn = db.begin_write().unwrap();
    assert_eq!(txn.get_raw("session/u/1").unwrap().as_deref(), Some(&b"tok"[..]));
    txn.put_raw("session/u/2", b"x").unwrap();
    tick(2000);
    txn.commit().unwrap();

    // 缺口 C 对称面：钉在 expired 时刻，读不可见、暂存写照常提交。
    let txn = db.begin_write().unwrap();
    assert_eq!(txn.get_raw("session/u/1").unwrap(), None, "快照内已过期：读不可见");
    txn.put_raw("session/u/1", b"revive").unwrap();
    tick(3000);
    txn.commit().unwrap();

    // 新视图取新快照：过期判定按打开时刻，与旧视图互不干扰。
    let fresh = db.read().unwrap();
    assert_eq!(fresh.get_raw("session/u/1").unwrap(), None, "新快照看到过期");
    assert_eq!(view.get_raw("session/u/1").unwrap().as_deref(), Some(&b"tok"[..]), "旧快照不受影响");
    let _ = fs::remove_file(&path);
}
