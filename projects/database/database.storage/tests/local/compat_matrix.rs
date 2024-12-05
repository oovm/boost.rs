//! WP4 备份 / 复制 / .yydx 兼容矩阵：全部走真实临时文件。
//!
//! 覆盖合同要求的组合：写入→备份→重开→读；「主文件 + WAL 后缀」整体复制后
//! 恢复等价；checkpoint 崩溃窗口（头提交前 / 头提交后未截 WAL / 非活动槽撕裂）；
//! 多提交帧与断裂尾部；`.yydx` 内容寻址对象经目录复制后的往返；`BlobRefs`
//! 帧体的手写解码（formats 无解码入口，布局在此钉死）。

use std::path::{Path, PathBuf};

use database_formats::yy::{
    yydb::parse_page0,
    yydx::{blob_chunk_hash, parse_blob_chunk},
    yywl::{
        BLOB_REF_OP_DELETE, BLOB_REF_OP_PUT, BlobChunkRef, BlobManifestDelta, WalTail, canonical_blob_refs_bytes, committed_tail_lsn,
        committed_transactions, parse_wal, parse_wal_recover, scan_wal, wal_frame_offsets,
    },
};
use database_storage::local::{BlobStore, Database, JournalMode, Snapshot, snapshot_from_main_bytes, snapshot_to_main_bytes, wal_path};
use database_storage::local_io::FilePager;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("local-compat-{}-{}", std::process::id(), label));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn temp_db(label: &str) -> PathBuf {
    temp_dir(label).join("main.ydb")
}

fn cleanup(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

fn snapshot(records: &[(&str, &[u8])]) -> Snapshot {
    Snapshot { metadata: Default::default(), records: records.iter().map(|(k, v)| ((*k).to_string(), v.to_vec())).collect() }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        }
        else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// 递归删除目录里的 `-shm` 镜像，模拟「只备份了主文件与 WAL」的宿主。
fn strip_shm(dir: &Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.to_string_lossy().ends_with("-shm") {
            std::fs::remove_file(path).unwrap();
        }
    }
}

// --------------------------------------------------------------------------------
// 备份 / 复制
// --------------------------------------------------------------------------------

#[test]
fn a_checkpointed_backup_reopens_with_identical_content() {
    let path = temp_db("backup-checkpointed");
    let source_snapshot;
    let source_id;
    {
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
        db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
        db.checkpoint().unwrap();
        source_snapshot = db.snapshot().unwrap();
        source_id = db.database_id();
        assert!(!wal_path(&path).exists(), "完成的 checkpoint 不留 WAL 边车");
    }
    let backup_dir = temp_dir("backup-checkpointed-copy");
    let backup = backup_dir.join("copy.ydb");
    std::fs::copy(&path, &backup).unwrap();

    let mut reopened = Database::open(&backup, JournalMode::Wal).unwrap();
    assert_eq!(reopened.snapshot().unwrap(), source_snapshot, "备份重开必须读出同一快照");
    assert_eq!(reopened.database_id(), source_id, "备份是有意的身份克隆：宿主缓存把它认作同一库的内容");
    // 备份可继续接单，且不再依赖原文件。
    reopened.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two"), ("gamma", b"three")]), &[]).unwrap();
    drop(reopened);
    let mut again = Database::open(&backup, JournalMode::Wal).unwrap();
    assert_eq!(again.snapshot().unwrap().records.get("gamma").map(Vec::as_slice), Some(b"three".as_slice()));
    // 原文件不受备份侧写入影响。
    let mut original = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(original.snapshot().unwrap(), source_snapshot);
    cleanup(&path);
    let _ = std::fs::remove_dir_all(backup_dir);
}

#[test]
fn a_wal_carrying_backup_replays_to_the_same_snapshot() {
    let path = temp_db("backup-wal");
    let expected;
    {
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
        db.checkpoint().unwrap();
        db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
        expected = db.snapshot().unwrap();
        assert!(wal_path(&path).exists(), "第二个提交只存在于 WAL 后缀");
    }
    // 整体复制目录（含 -wal），再刻意删掉 -shm：镜像必须可重建，不参与备份合同。
    let backup_dir = temp_dir("backup-wal-copy");
    copy_tree(path.parent().unwrap(), &backup_dir);
    strip_shm(&backup_dir);
    let backup = backup_dir.join("main.ydb");

    let mut reopened = Database::open(&backup, JournalMode::Wal).unwrap();
    assert_eq!(reopened.snapshot().unwrap(), expected, "主文件 + WAL 后缀的复制体必须恢复出等价快照");
    let report = reopened.recover().unwrap();
    assert_eq!(report.committed_transactions, 1, "复制体里未折叠的提交只有一笔");
    // 复制体继续接单后与源文件分叉，互不影响。
    reopened.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two"), ("gamma", b"three")]), &[]).unwrap();
    drop(reopened);
    let mut original = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(original.snapshot().unwrap(), expected, "源文件读不到复制体的写入");
    cleanup(&path);
    let _ = std::fs::remove_dir_all(backup_dir);
}

#[test]
fn rendered_main_bytes_read_back_equal_to_the_on_disk_file() {
    let path = temp_db("render-bytes");
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    let state = snapshot(&[("alpha", b"one"), ("beta", b"two")]);
    db.commit(&state, &[]).unwrap();
    db.checkpoint().unwrap();
    let loaded = db.snapshot().unwrap();
    let database_id = db.database_id();
    drop(db);

    // 磁盘镜像直接读出。
    assert_eq!(snapshot_from_main_bytes(&std::fs::read(&path).unwrap()).unwrap(), loaded);
    // 内存渲染的镜像读出等价，并且 page0 身份/布局字节与磁盘文件一致。
    let rendered = snapshot_to_main_bytes(&loaded, database_id, 0x01).unwrap();
    assert_eq!(snapshot_from_main_bytes(&rendered).unwrap(), loaded);
    let disk_header = parse_page0(&std::fs::read(&path).unwrap()).unwrap();
    let rendered_header = parse_page0(&rendered).unwrap();
    assert_eq!(rendered_header.slot.database_id, disk_header.slot.database_id);
    // 行为钉死（报告项）：`snapshot_to_main_bytes` 的第三参数名叫 `page_size`，
    // 实际写进的是 header 的 `storage_layout` 字节，页大小恒为 4096（log2=12）。
    assert_eq!(rendered_header.slot.storage_layout, 0x01);
    assert_eq!(rendered_header.slot.page_size_log2, 12);
    cleanup(&path);
}

// --------------------------------------------------------------------------------
// WAL 恢复等价矩阵（checkpoint 崩溃窗口用 FilePager 的注入点走真实文件）
// --------------------------------------------------------------------------------

#[test]
fn crash_before_checkpoint_header_commit_is_replayable() {
    let dir = temp_dir("crash-before-header");
    let path = dir.join("main.ydb");
    {
        let mut pager = FilePager::open(&path, true).unwrap();
        pager.put_kv(b"alpha", b"one").unwrap();
        pager.put_kv(b"beta", b"two").unwrap();
        // 数据页已落盘、page0 的 checkpoint 槽未提交、WAL 完整：崩溃窗口 (a)。
        pager.simulate_checkpoint_crash_before_header_commit().unwrap();
    }
    assert!(wal_path(&path).exists(), "窗口 (a) 的 WAL 还在");
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    let recovered = db.snapshot().unwrap();
    assert_eq!(recovered.records.get("alpha").map(Vec::as_slice), Some(b"one".as_slice()));
    assert_eq!(recovered.records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()), "未折叠进 page0 的提交必须从 WAL 重放回来");
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two"), ("gamma", b"three")]), &[]).unwrap();
    drop(db);
    let mut again = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(again.snapshot().unwrap().records.get("gamma").map(Vec::as_slice), Some(b"three".as_slice()));
    cleanup(&path);
}

#[test]
fn crash_after_checkpoint_header_commit_skips_folded_frames() {
    let dir = temp_dir("crash-after-header");
    let path = dir.join("main.ydb");
    let journal_len;
    {
        let mut pager = FilePager::open(&path, true).unwrap();
        pager.put_kv(b"alpha", b"one").unwrap();
        pager.put_kv(b"beta", b"two").unwrap();
        // 页与 page0 checkpoint 槽都已落盘、WAL 尚未截断：崩溃窗口 (b)。
        pager.simulate_checkpoint_crash_after_header_commit().unwrap();
        journal_len = std::fs::metadata(wal_path(&path)).unwrap().len();
    }
    assert!(journal_len > WAL_HEADER_ONLY, "窗口 (b) 的 WAL 帧留在盘上");
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    let report = db.recover().unwrap();
    assert_eq!(report.frames_after_checkpoint, 0, "checkpoint LSN 以下的帧已折叠，不得二次重放");
    let snap = db.snapshot().unwrap();
    assert_eq!(snap.records.get("alpha").map(Vec::as_slice), Some(b"one".as_slice()));
    assert_eq!(snap.records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));
    // 重放跳过不等于数据丢失：主文件本身已含两页。
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two"), ("gamma", b"three")]), &[]).unwrap();
    drop(db);
    let mut again = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(again.snapshot().unwrap().records.get("gamma").map(Vec::as_slice), Some(b"three".as_slice()));
    cleanup(&path);
}

const WAL_HEADER_ONLY: u64 = 37;

#[test]
fn corrupt_inactive_header_slot_survives_reopen() {
    let dir = temp_dir("crash-corrupt-inactive");
    let path = dir.join("main.ydb");
    {
        let mut pager = FilePager::open(&path, true).unwrap();
        pager.put_kv(b"alpha", b"one").unwrap();
        // 新槽写坏校验和、旧槽完好：崩溃窗口 (c)。
        pager.simulate_checkpoint_crash_corrupt_inactive_header().unwrap();
    }
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(db.snapshot().unwrap().records.get("alpha").map(Vec::as_slice), Some(b"one".as_slice()), "撕裂的新槽回退到完好的旧槽");
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
    // checkpoint 会改写非活动槽：坏字节被完整新槽覆盖后两槽都合法。
    db.checkpoint().unwrap();
    let page0 = std::fs::read(&path).unwrap();
    let header = parse_page0(&page0).unwrap();
    // bootstrap=1；被撕裂的 2 号槽从未生效；本次 checkpoint 写入新的 2 号槽并胜出。
    assert_eq!(header.slot.generation, 2);
    drop(db);
    let mut again = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(again.snapshot().unwrap().records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));
    cleanup(&path);
}

#[test]
fn three_commits_recover_the_last_transaction_and_count() {
    let path = temp_db("multi-commit");
    {
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
        db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
        db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two"), ("gamma", b"three")]), &[]).unwrap();
    }
    let bytes = std::fs::read(wal_path(&path)).unwrap();
    let wal = parse_wal(&bytes).unwrap();
    assert_eq!(committed_transactions(&wal), 3);
    let tail = committed_tail_lsn(&wal);
    assert!(tail > 0);
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    let recovered = db.snapshot().unwrap();
    assert_eq!(recovered.records.get("gamma").map(Vec::as_slice), Some(b"three".as_slice()));
    let report = db.recover().unwrap();
    assert_eq!(report.committed_transactions, 3);
    assert_eq!(report.committed_lsn, tail);
    cleanup(&path);
}

#[test]
fn torn_commit_after_blob_refs_drops_the_open_transaction() {
    let path = temp_db("torn-after-refs");
    let first;
    {
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
        first = db.snapshot().unwrap();
        let delta = BlobManifestDelta {
            manifest_key: "objects/doc.bin".to_string(),
            op: BLOB_REF_OP_PUT,
            chunks: vec![BlobChunkRef { chunk_hash: [0xC3; 32], chunk_len: 8, logical_offset: 0 }],
        };
        db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[delta]).unwrap();
    }
    // 把第二笔的提交帧切掉一半：页镜像与 BlobRefs 帧完整，回执不完整。
    let journal = wal_path(&path);
    let bytes = std::fs::read(&journal).unwrap();
    let offsets = wal_frame_offsets(&bytes).unwrap();
    let wal = parse_wal(&bytes).unwrap();
    let last_commit = wal.frames.iter().rposition(|frame| frame.frame_type == 0x04).unwrap();
    std::fs::write(&journal, &bytes[..offsets[last_commit] + 18]).unwrap();

    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    let recovered = db.snapshot().unwrap();
    assert_eq!(recovered, first, "没有提交回执的事务（含其 BlobRefs）必须整笔丢弃");
    // open 内的恢复负责截尾：73 字节的提交帧只剩 18，落盘长度回到帧起点。
    assert_eq!(std::fs::metadata(&journal).unwrap().len(), offsets[last_commit] as u64, "open 截掉 55 字节断裂尾");
    let report = db.recover().unwrap();
    assert_eq!(report.dropped_torn_bytes, 0, "二次恢复不再多删一字节");
    assert_eq!(report.committed_transactions, 1);
    // 截断后的 WAL 只剩完整前缀，可继续接单。
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
    drop(db);
    let mut again = Database::open(&path, JournalMode::Wal).unwrap();
    assert_eq!(again.snapshot().unwrap().records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));
    cleanup(&path);
}

// --------------------------------------------------------------------------------
// .yydx：BlobRefs 帧体布局钉死 + 内容寻址对象的可移植往返
// --------------------------------------------------------------------------------

/// formats 只有 `encode_blob_refs_body`，没有解码入口。这里按编码侧注释手写
/// 解码，把 v0 §8.3 的字节合同钉死：txid(8) delta_count(4)，每条 delta =
/// key_len(u16) op(u8) [PUT: chunk_count(u32) + 每条 (len u32, hash 32, offset u64)] key 字节。
fn decode_blob_refs_body(body: &[u8]) -> (u64, Vec<BlobManifestDelta>) {
    let txid = u64::from_le_bytes(body[0..8].try_into().unwrap());
    let count = u32::from_le_bytes(body[8..12].try_into().unwrap()) as usize;
    let mut cursor = 12usize;
    let mut deltas = Vec::with_capacity(count);
    for _ in 0..count {
        let key_len = u16::from_le_bytes(body[cursor..cursor + 2].try_into().unwrap()) as usize;
        cursor += 2;
        let op = body[cursor];
        cursor += 1;
        let mut chunks = Vec::new();
        if op == BLOB_REF_OP_PUT {
            let chunk_count = u32::from_le_bytes(body[cursor..cursor + 4].try_into().unwrap()) as usize;
            cursor += 4;
            for _ in 0..chunk_count {
                let chunk_len = u32::from_le_bytes(body[cursor..cursor + 4].try_into().unwrap());
                cursor += 4;
                let chunk_hash: [u8; 32] = body[cursor..cursor + 32].try_into().unwrap();
                cursor += 32;
                let logical_offset = u64::from_le_bytes(body[cursor..cursor + 8].try_into().unwrap());
                cursor += 8;
                chunks.push(BlobChunkRef { chunk_hash, chunk_len, logical_offset });
            }
        }
        let manifest_key = String::from_utf8(body[cursor..cursor + key_len].to_vec()).unwrap();
        cursor += key_len;
        deltas.push(BlobManifestDelta { manifest_key, op, chunks });
    }
    assert_eq!(cursor, body.len(), "解码必须恰好吃干净帧体");
    (txid, deltas)
}

#[test]
fn blob_refs_frame_body_decodes_back_to_the_delta() {
    let path = temp_db("blob-refs-frame");
    let deltas = vec![
        BlobManifestDelta {
            manifest_key: "objects/zeta.bin".to_string(),
            op: BLOB_REF_OP_PUT,
            chunks: vec![
                BlobChunkRef { chunk_hash: [0xA1; 32], chunk_len: 1024, logical_offset: 0 },
                BlobChunkRef { chunk_hash: [0xB2; 32], chunk_len: 512, logical_offset: 1024 },
            ],
        },
        BlobManifestDelta { manifest_key: "objects/alpha.bin".to_string(), op: BLOB_REF_OP_DELETE, chunks: Vec::new() },
    ];
    {
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        db.commit(&snapshot(&[("alpha", b"one")]), &deltas).unwrap();
    }
    let bytes = std::fs::read(wal_path(&path)).unwrap();
    let wal = parse_wal(&bytes).unwrap();
    let refs = wal.frames.iter().find(|frame| frame.frame_type == 0x03).expect("commit publishes a BlobRefs frame");
    let (txid, decoded) = decode_blob_refs_body(&refs.body);
    assert_eq!(txid, 1, "第一笔事务的 txid 是 1");
    assert_eq!(decoded, deltas, "帧体往返必须原样还原 PUT/DELETE 与 chunk 顺序");
    // 行为钉死：`encode_blob_refs_body` 保留调用方顺序，`canonical_blob_refs_bytes`
    // 按 manifest_key 排序——同一逻辑 delta 存在两种合法帧字节，摘要只认规范形。
    let canonical = canonical_blob_refs_bytes(&deltas);
    let flipped = {
        let mut flipped = deltas.clone();
        flipped.reverse();
        flipped
    };
    assert_eq!(canonical, canonical_blob_refs_bytes(&flipped), "规范形与输入顺序无关");
    assert_ne!(&refs.body[12..], canonical.as_slice(), "帧体本身不是规范形（PUT 在前）");
    // 提交帧携带 32 字节摘要（覆盖页镜像 + 规范形 delta），乱序 delta 的规范摘要相同。
    let commit = wal.frames.iter().find(|frame| frame.frame_type == 0x04).unwrap();
    assert_eq!(commit.body.len(), 56);
    assert!(!commit.body[24..56].iter().all(|byte| *byte == 0), "摘要段必须已填充");
    assert_eq!(database_formats::yy::yywl::commit_digest(&[], &flipped), database_formats::yy::yywl::commit_digest(&[], &deltas), "乱序 delta 的规范摘要相同");
    cleanup(&path);
}

#[test]
fn yydx_content_addressed_objects_survive_a_directory_copy() {
    let dir = temp_dir("blob-store");
    let store = BlobStore::open(dir.join("app-objects")).unwrap();
    let payload = b"yydx single-file object payload".to_vec();
    let hash_hex = blob_chunk_hash(&payload).iter().map(|byte| format!("{byte:02x}")).collect::<String>();

    store.put(&hash_hex, &payload).unwrap();
    // 幂等：同内容重复写不报错、不改字节。
    let file = store.path_for_hash(&hash_hex);
    let on_disk = std::fs::read(&file).unwrap();
    store.put(&hash_hex, &payload).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), on_disk);
    assert_eq!(store.read(&hash_hex, payload.len() as u64).unwrap(), payload);
    let chunk = store.chunk_ref(&hash_hex).unwrap();
    assert_eq!(chunk.chunk_hash, blob_chunk_hash(&payload));
    assert_eq!(chunk.chunk_len as usize, payload.len());
    assert_eq!(chunk.logical_offset, 0, "BlobStore 段恒以 0 偏移写入");
    assert_eq!(store.list().unwrap(), vec![(hash_hex.clone(), payload.len() as u64)]);

    // 复制到另一根目录：内容寻址段必须脱离原路径可读（备份/迁移合同）。
    let copied_root = dir.join("copied-objects");
    copy_tree(&dir.join("app-objects"), &copied_root);
    let copied = BlobStore::open(&copied_root).unwrap();
    assert_eq!(copied.read(&hash_hex, payload.len() as u64).unwrap(), payload);
    let (header, bytes) = parse_blob_chunk(&std::fs::read(copied.path_for_hash(&hash_hex)).unwrap()).unwrap();
    assert_eq!(header.chunk_hash, blob_chunk_hash(&payload));
    assert_eq!(bytes, payload);

    // 篡改段内容：读侧哈希把关。
    let mut tampered = on_disk.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    std::fs::write(copied.path_for_hash(&hash_hex), &tampered).unwrap();
    assert!(copied.read(&hash_hex, payload.len() as u64).is_err(), "位翻转必须报对象损坏");
    // 同名不同内容：put 检出哈希碰撞并拒绝覆盖。
    std::fs::write(store.path_for_hash(&hash_hex), b"foreign bytes").unwrap();
    assert!(store.put(&hash_hex, &payload).is_err(), "内容寻址段不允许被不同字节顶替");
    store.remove(&hash_hex).unwrap();
    assert!(store.read(&hash_hex, payload.len() as u64).is_err());
    cleanup(&dir.join("main.ydb"));
}

#[test]
fn a_restored_wal_prefix_matches_the_live_scan() {
    // 「当前写入器产出」→「按规范实现的读侧」在真实文件上的等价：Database 写的
    // WAL 与手写 scan 对同一份字节的判定必须一致（正常、断裂、损坏三态）。
    let path = temp_db("live-vs-scan");
    let mut db = Database::open(&path, JournalMode::Wal).unwrap();
    db.commit(&snapshot(&[("alpha", b"one")]), &[]).unwrap();
    db.commit(&snapshot(&[("alpha", b"one"), ("beta", b"two")]), &[]).unwrap();
    let journal = wal_path(&path);
    let bytes = std::fs::read(&journal).unwrap();

    let scan = scan_wal(&bytes).unwrap();
    assert_eq!(scan.tail, WalTail::Clean);
    assert_eq!(scan.valid_len, bytes.len());
    let wal = parse_wal_recover(&bytes).unwrap();
    assert_eq!(wal.frames.len(), scan.frames.len());
    assert_eq!(committed_transactions(&wal), 2);

    // 断裂态：截到第二笔提交帧中部。
    let offsets = wal_frame_offsets(&bytes).unwrap();
    let last_commit = wal.frames.iter().rposition(|frame| frame.frame_type == 0x04).unwrap();
    let torn = bytes[..offsets[last_commit] + 16].to_vec();
    let scan = scan_wal(&torn).unwrap();
    assert!(matches!(scan.tail, WalTail::Torn { required: Some(73), .. }), "提交帧声明 65+8=73 字节");
    assert_eq!(scan.valid_len, offsets[last_commit]);
    assert_eq!(parse_wal_recover(&torn).unwrap().frames.len(), scan.frames.len());
    // 损坏态：完整帧内翻一位，恢复读不得当作断裂。
    let mut damaged = bytes.clone();
    damaged[offsets[1] + 20] ^= 0xFF;
    assert!(parse_wal_recover(&damaged).is_err());
    cleanup(&path);
}
