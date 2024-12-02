//! 新建库身份唯一且耐久：`database_id` 区分每个文件库，并在页头与 WAL 头里
//! 一直保持下去。身份是宿主缓存的判据，共用一个常量身份会让换掉的镜像
//! 被当成同一个库。

use std::path::{Path, PathBuf};

use database_formats::yy::{yydb::parse_page0, yywl::parse_wal};
use database_storage::local::{Database, JournalMode, Snapshot, wal_path};

fn temp_db(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("local-identity-{}-{}", std::process::id(), label));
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

#[test]
fn two_new_databases_do_not_share_an_identity() {
    let first = temp_db("first");
    let second = temp_db("second");
    let first_id = Database::open(&first, JournalMode::Wal).unwrap().database_id();
    let second_id = Database::open(&second, JournalMode::Wal).unwrap().database_id();
    assert_ne!(first_id, [0_u8; 16], "a real database carries a non-empty identity");
    assert_ne!(second_id, [0_u8; 16]);
    assert_ne!(first_id, second_id, "同一进程同一时刻新建的两个库也必须区分");
    cleanup(&first);
    cleanup(&second);
}

#[test]
fn the_identity_is_durable_across_commit_checkpoint_and_reopen() {
    let path = temp_db("stable");
    let created;
    {
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        created = db.database_id();
        assert_eq!(created, parse_page0(&std::fs::read(&path).unwrap()).unwrap().slot.database_id, "身份写在页头");

        db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
        let journal = std::fs::read(wal_path(&path)).unwrap();
        assert_eq!(parse_wal(&journal).unwrap().header.database_id, created, "WAL 头复制同一身份");

        db.checkpoint().unwrap();
        assert_eq!(db.database_id(), created, "checkpoint 换页头槽位不改身份");
        assert_eq!(parse_page0(&std::fs::read(&path).unwrap()).unwrap().slot.database_id, created);
    }

    let mut reopened = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(reopened.database_id(), created, "重开读到的仍是建库时写入的身份");
    reopened.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
    assert_eq!(reopened.database_id(), created);
    drop(reopened);

    let journal = std::fs::read(wal_path(&path)).unwrap();
    assert_eq!(parse_wal(&journal).unwrap().header.database_id, created, "重开后新建的 WAL 仍带原身份");
    let mut final_db = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(final_db.database_id(), created);
    assert_eq!(final_db.snapshot().unwrap().records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));
    cleanup(&path);
}
