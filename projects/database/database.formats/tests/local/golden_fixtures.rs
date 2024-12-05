//! WP4 金样字节夹具：把 `YDPG` 页头 / `YYWL` WAL / `YYBB` blob / `YYSH` shm 的
//! 当前字节布局固化为 `tests/fixtures/*.bin`。
//!
//! 双轨合同：
//! 1. 本文件的 builder 从字段值重建字节，并与已提交夹具**逐字节相等**——任何
//!    布局漂移（字段偏移、校验和范围、magic、长度语义）都会在这里变红，除非
//!    维护者显式以 `BOOST_FORMATS_GOLDEN_REGENERATE=1` 重生成夹具并在 diff 中
//!    可见。
//! 2. 解析器吃同一夹具必须得到预期的结构值——防止「编码器与夹具一起改错」。
//!
//! 夹具是防格式漂移的哨兵，不是测试输入的唯一来源：旧格式变体的读路径矩阵
//! 见 `legacy_read_matrix.rs`（它通过 `build_fixture` 与本文件共享同一构造真相）。

use std::path::{Path, PathBuf};

use database_formats::yy::{
    yydb::{
        PAGE_MAGIC, PAGE_SIZE, PAGE_TYPE_INTERNAL, PAGE_TYPE_LEAF, SLOT_BYTES, SLOT_KIND_A, SLOT_KIND_B, TREE_CATALOG, TREE_RECORD,
        crc32c::crc32c, encode_page, parse_page0, parse_page0_checked,
    },
    yydx::{BLOB_CHUNK_KIND_DATA, BLOB_HEADER_BYTES, BLOB_MAGIC, blob_chunk_hash, blob_payload_hash, encode_blob_chunk, parse_blob_chunk},
    yywl::{
        WAL_HEADER_BYTES, WAL_MAGIC, WAL_RECORD_HEADER_BYTES, BLOB_REF_OP_PUT, BlobChunkRef, BlobManifestDelta, WalTail, committed_tail_lsn,
        committed_transactions, encode_blob_refs_body, parse_wal, parse_wal_recover, scan_wal,
    },
    yysm::{SHM_BYTES, SHM_MAGIC, ShmBlock, encode_shm, parse_shm},
};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures")
}

/// 双轨哨兵：默认断言 builder 输出与已提交夹具逐字节相等；
/// `BOOST_FORMATS_GOLDEN_REGENERATE=1` 时重写夹具（布局变更必须显式走这条路）。
fn check_fixture(name: &str, bytes: &[u8]) {
    assert!(bytes.len() < 64 * 1024, "fixture {name} must stay a small file");
    let path = fixtures_dir().join(name);
    if std::env::var("BOOST_FORMATS_GOLDEN_REGENERATE").is_ok() {
        std::fs::create_dir_all(path.parent().expect("fixture has a parent")).expect("create fixtures dir");
        std::fs::write(&path, bytes).expect("write fixture");
    }
    let stored = std::fs::read(&path)
        .unwrap_or_else(|error| panic!("fixture {name} missing ({error}); run `BOOST_FORMATS_GOLDEN_REGENERATE=1 cargo test -p database-formats --test local` once to freeze it"));
    assert_eq!(stored.as_slice(), bytes, "fixture {name} drifted from the current encoder output");
}

/// 金样数据库身份（可读 ASCII，避免与真实库身份混淆）。
const DATABASE_ID: [u8; 16] = *b"YDB-GOLDEN-00001";

const GENERATION_A: u64 = 3;
const GENERATION_B: u64 = 2;
const CHECKPOINT_LSN: u64 = 42;
/// 七个 root 槽（catalog / record / primary / secondary / expiry / quota / manifest）。
const ROOTS: [u32; 7] = [2, 5, 3, 4, 6, 7, 8];

// --------------------------------------------------------------------------------
// page0 builder（与 `header.rs` 的读偏移一一对应，独立重拼）
// --------------------------------------------------------------------------------

fn build_header_slot(kind: u8, generation: u64, checkpoint_lsn: u64, database_id: [u8; 16], storage_layout: u8, format_version: u32, roots: [u32; 7]) -> Vec<u8> {
    let mut slot = vec![0_u8; SLOT_BYTES];
    slot[0..5].copy_from_slice(PAGE_MAGIC);
    slot[5] = kind;
    slot[6..14].copy_from_slice(&generation.to_le_bytes());
    slot[14..22].copy_from_slice(&checkpoint_lsn.to_le_bytes());
    slot[22..38].copy_from_slice(&database_id);
    slot[38] = storage_layout;
    slot[39] = 12;
    slot[40..44].copy_from_slice(&format_version.to_le_bytes());
    for (index, root) in roots.iter().enumerate() {
        let at = 44 + index * 4;
        slot[at..at + 4].copy_from_slice(&root.to_le_bytes());
    }
    let checksum = crc32c(&slot[..2044]);
    slot[2044..2048].copy_from_slice(&checksum.to_le_bytes());
    slot
}

fn build_page0(slot_a: &[u8], slot_b: &[u8]) -> Vec<u8> {
    let mut page = Vec::with_capacity(PAGE_SIZE);
    page.extend_from_slice(slot_a);
    page.extend_from_slice(slot_b);
    assert_eq!(page.len(), PAGE_SIZE);
    page
}

fn golden_page0_a() -> Vec<u8> {
    build_page0(
        &build_header_slot(SLOT_KIND_A, GENERATION_A, CHECKPOINT_LSN, DATABASE_ID, 0x01, 1, ROOTS),
        &build_header_slot(SLOT_KIND_B, GENERATION_B, CHECKPOINT_LSN - 1, DATABASE_ID, 0x01, 1, ROOTS),
    )
}

fn golden_page0_b() -> Vec<u8> {
    build_page0(
        &build_header_slot(SLOT_KIND_A, GENERATION_B, CHECKPOINT_LSN - 1, DATABASE_ID, 0x01, 1, ROOTS),
        &build_header_slot(SLOT_KIND_B, GENERATION_A, CHECKPOINT_LSN, DATABASE_ID, 0x01, 1, ROOTS),
    )
}

fn golden_page0_v0() -> Vec<u8> {
    build_page0(
        &build_header_slot(SLOT_KIND_A, GENERATION_A, CHECKPOINT_LSN, DATABASE_ID, 0x01, 0, ROOTS),
        &build_header_slot(SLOT_KIND_B, GENERATION_B, CHECKPOINT_LSN - 1, DATABASE_ID, 0x01, 0, ROOTS),
    )
}

#[test]
fn page0_active_slot_a_golden() {
    let page = golden_page0_a();
    check_fixture("page0_active_a.bin", &page);

    let header = parse_page0_checked(&page).expect("golden page0 must parse under the checked reader");
    assert_eq!(header.slot.slot_kind, SLOT_KIND_A, "更高 generation 的槽必须胜出");
    assert_eq!(header.slot.generation, GENERATION_A);
    assert_eq!(header.slot.checkpoint_lsn, CHECKPOINT_LSN);
    assert_eq!(header.slot.database_id, DATABASE_ID);
    assert_eq!(header.slot.storage_layout, 0x01);
    assert_eq!(header.slot.page_size_log2, 12);
    assert_eq!(header.slot.format_version, 1);
    assert_eq!(
        [
            header.slot.catalog_root,
            header.slot.record_root,
            header.slot.primary_index_root,
            header.slot.secondary_index_root,
            header.slot.expiry_index_root,
            header.slot.quota_index_root,
            header.slot.manifest_root
        ],
        ROOTS
    );
    assert_eq!(page.len(), PAGE_SIZE);
}

#[test]
fn page0_active_slot_b_golden() {
    let page = golden_page0_b();
    check_fixture("page0_active_b.bin", &page);

    let header = parse_page0(&page).expect("golden slot-B page0 must parse");
    assert_eq!(header.slot.slot_kind, SLOT_KIND_B);
    assert_eq!(header.slot.generation, GENERATION_A);
    assert_eq!(header.slot.checkpoint_lsn, CHECKPOINT_LSN);
}

#[test]
fn page0_retired_format_v0_golden() {
    // 退役 revision 0 的合法字节：布局与 v1 完全相同，只有 format_version 字段不同。
    // `parse_page0` 宽容读出、`parse_page0_checked` 显式拒绝——两侧行为都由夹具钉死。
    let page = golden_page0_v0();
    check_fixture("page0_format_v0_retired.bin", &page);

    let lenient = parse_page0(&page).expect("the lenient reader must still decode the retired bytes");
    assert_eq!(lenient.slot.format_version, 0);
    let error = parse_page0_checked(&page).expect_err("the checked reader must refuse the retired revision");
    assert!(matches!(error, database_types::Error::Unsupported(_)), "retired revision must report Unsupported: {error}");
}

// --------------------------------------------------------------------------------
// 数据页 builder（slotted 载荷手工拼装，钉死前缀压缩与目录布局）
// --------------------------------------------------------------------------------

/// 叶页载荷：2 个 cell，第二个与前一个共享 `user/` 前缀（tree_id+key_kind 之外 5 字节）。
fn build_leaf_payload() -> Vec<u8> {
    let key_alpha: Vec<u8> = [vec![TREE_RECORD, 0x02], b"user/alpha".to_vec()].concat();
    let key_beta_suffix: &[u8] = b"beta";
    let mut payload = Vec::new();
    // 目录：slot_count + free_start，然后每 cell 一个 (offset, len)。
    let cell0_len = 5 + key_alpha.len() + 3;
    let cell1_len = 5 + key_beta_suffix.len() + 3;
    let directory_end = 4 + 2 * 4;
    let free_start = directory_end + cell0_len + cell1_len;
    payload.extend_from_slice(&2_u16.to_le_bytes());
    payload.extend_from_slice(&(free_start as u16).to_le_bytes());
    payload.extend_from_slice(&(directory_end as u16).to_le_bytes());
    payload.extend_from_slice(&(cell0_len as u16).to_le_bytes());
    payload.extend_from_slice(&((directory_end + cell0_len) as u16).to_le_bytes());
    payload.extend_from_slice(&(cell1_len as u16).to_le_bytes());
    // cell0：无前缀共享，全键。
    payload.push(0);
    payload.extend_from_slice(&(key_alpha.len() as u16).to_le_bytes());
    payload.extend_from_slice(&3_u16.to_le_bytes());
    payload.extend_from_slice(&key_alpha);
    payload.extend_from_slice(b"one");
    // cell1：与前一键共享 2 + 5 = 7 字节，只存后缀 `beta`。
    payload.push(7);
    payload.extend_from_slice(&(key_beta_suffix.len() as u16).to_le_bytes());
    payload.extend_from_slice(&3_u16.to_le_bytes());
    payload.extend_from_slice(key_beta_suffix);
    payload.extend_from_slice(b"two");
    assert_eq!(payload.len(), free_start);
    payload
}

fn golden_leaf_page() -> Vec<u8> {
    encode_page(PAGE_TYPE_LEAF, 5, 7, TREE_RECORD, &build_leaf_payload()).expect("encode golden leaf")
}

fn golden_internal_page() -> Vec<u8> {
    let sep_m: Vec<u8> = [vec![TREE_RECORD, 0x02], b"m".to_vec()].concat();
    let sep_z: Vec<u8> = [vec![TREE_RECORD, 0x02], b"z".to_vec()].concat();
    let mut payload = Vec::new();
    payload.extend_from_slice(&2_u16.to_le_bytes());
    payload.extend_from_slice(&(sep_m.len() as u16).to_le_bytes());
    payload.extend_from_slice(&3_u32.to_le_bytes());
    payload.extend_from_slice(&sep_m);
    payload.extend_from_slice(&(sep_z.len() as u16).to_le_bytes());
    payload.extend_from_slice(&4_u32.to_le_bytes());
    payload.extend_from_slice(&sep_z);
    encode_page(PAGE_TYPE_INTERNAL, 2, 1, TREE_RECORD, &payload).expect("encode golden internal")
}

fn golden_catalog_page() -> Vec<u8> {
    encode_page(PAGE_TYPE_LEAF, 1, 1, TREE_CATALOG, &build_leaf_payload()).expect("encode catalog leaf")
}

#[test]
fn leaf_page_golden() {
    let payload = build_leaf_payload();
    let page = golden_leaf_page();
    check_fixture("page_leaf_record.bin", &page);

    let header = database_formats::yy::yydb::PageHeader::parse(&page).expect("golden leaf header must parse");
    assert_eq!(header.page_type, PAGE_TYPE_LEAF);
    assert_eq!(header.page_id, 5);
    assert_eq!(header.page_generation, 7);
    assert_eq!(header.payload_len as usize, payload.len());
    assert_eq!(header.tree_id, TREE_RECORD);
    assert_eq!(&page[16..16 + payload.len()], payload.as_slice(), "载荷必须从偏移 16 开始");
    assert_eq!(&page[PAGE_SIZE - 4..], &crc32c(&page[..PAGE_SIZE - 4]).to_le_bytes(), "校验和覆盖 [..4092]");

    let leaf = database_formats::yy::yydb::LeafPage::decode(5, &page).expect("golden leaf must decode");
    let cells = leaf.cells();
    assert_eq!(cells.len(), 2);
    assert_eq!(cells[0].key.encoded, b"user/alpha");
    assert_eq!(cells[0].value, b"one");
    assert_eq!(cells[1].key.encoded, b"user/beta");
    assert_eq!(cells[1].value, b"two");
    // 编码器对同一结构必须产出与夹具相同的字节（无未初始化间隙、无排序自由度）。
    assert_eq!(leaf.encode().expect("re-encode"), page);
}

#[test]
fn internal_page_golden() {
    let page = golden_internal_page();
    check_fixture("page_internal_record.bin", &page);

    let internal = database_formats::yy::yydb::InternalPage::decode(2, &page).expect("golden internal must decode");
    assert_eq!(internal.tree_id, TREE_RECORD);
    assert_eq!(internal.entries.len(), 2);
    assert_eq!(internal.entries[0].separator.encoded, b"m");
    assert_eq!(internal.entries[0].child_page_id, 3);
    assert_eq!(internal.entries[1].child_page_id, 4);
    assert_eq!(internal.encode().expect("re-encode"), page);
}

#[test]
fn catalog_tree_page_golden() {
    // 同一页格式必须能承载不同 tree_id：目录树页与记录树页只差 header 的 tree_id 字节。
    let page = golden_catalog_page();
    check_fixture("page_leaf_catalog.bin", &page);
    let header = database_formats::yy::yydb::PageHeader::parse(&page).unwrap();
    assert_eq!(header.tree_id, TREE_CATALOG);
}

// --------------------------------------------------------------------------------
// WAL builder（帧长度字段 = kind+lsn+body，校验和覆盖帧头到 body 末尾）
// --------------------------------------------------------------------------------

fn build_wal_header(database_id: [u8; 16], base_checkpoint_lsn: u64, format_version: u32) -> Vec<u8> {
    let mut header = Vec::with_capacity(WAL_HEADER_BYTES);
    header.extend_from_slice(WAL_MAGIC);
    header.extend_from_slice(&database_id);
    header.extend_from_slice(&base_checkpoint_lsn.to_le_bytes());
    header.extend_from_slice(&format_version.to_le_bytes());
    header.extend_from_slice(&crc32c(&header).to_le_bytes());
    header
}

fn build_wal_frame(frame_type: u8, frame_lsn: u64, body: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(WAL_RECORD_HEADER_BYTES + body.len() + 4);
    frame.push(frame_type);
    frame.extend_from_slice(&frame_lsn.to_le_bytes());
    frame.extend_from_slice(&((9 + body.len()) as u32).to_le_bytes());
    frame.extend_from_slice(body);
    frame.extend_from_slice(&crc32c(&frame).to_le_bytes());
    frame
}

const TXID: u64 = 7;
const LSN_BEGIN: u64 = 43;
const LSN_PAGE: u64 = 44;
const LSN_REFS: u64 = 45;
const LSN_COMMIT: u64 = 46;

fn sample_delta() -> BlobManifestDelta {
    BlobManifestDelta {
        manifest_key: "objects/doc.bin".to_string(),
        op: BLOB_REF_OP_PUT,
        chunks: vec![
            BlobChunkRef { chunk_hash: [0xA1; 32], chunk_len: 1024, logical_offset: 0 },
            BlobChunkRef { chunk_hash: [0xB2; 32], chunk_len: 512, logical_offset: 1024 },
        ],
    }
}

/// 完整事务：begin → page image → blob refs → commit。
fn build_wal_committed(leaf_page: &[u8]) -> Vec<u8> {
    let delta = sample_delta();
    let mut bytes = build_wal_header(DATABASE_ID, CHECKPOINT_LSN, 0);
    bytes.extend_from_slice(&build_wal_frame(0x01, LSN_BEGIN, &TXID.to_le_bytes()));
    let mut image_body = Vec::with_capacity(20 + PAGE_SIZE);
    image_body.extend_from_slice(&TXID.to_le_bytes());
    image_body.extend_from_slice(&5_u32.to_le_bytes());
    image_body.extend_from_slice(&1_u64.to_le_bytes());
    image_body.extend_from_slice(leaf_page);
    bytes.extend_from_slice(&build_wal_frame(0x02, LSN_PAGE, &image_body));
    let refs_body = encode_blob_refs_body(TXID, &[delta.clone()]).expect("encode blob refs");
    bytes.extend_from_slice(&build_wal_frame(0x03, LSN_REFS, &refs_body));
    let digest = database_formats::yy::yywl::commit_digest(&[(5, leaf_page.to_vec())], &[delta]);
    let mut commit_body = Vec::with_capacity(56);
    commit_body.extend_from_slice(&TXID.to_le_bytes());
    commit_body.extend_from_slice(&LSN_COMMIT.to_le_bytes());
    commit_body.extend_from_slice(&1_u32.to_le_bytes());
    commit_body.extend_from_slice(&1_u32.to_le_bytes());
    commit_body.extend_from_slice(&digest);
    bytes.extend_from_slice(&build_wal_frame(0x04, LSN_COMMIT, &commit_body));
    bytes
}

/// 提交帧 73 字节（13 头 + 56 体 + 4 尾），断裂点保留帧头加体前 5 字节。
const COMMIT_FRAME_BYTES: usize = WAL_RECORD_HEADER_BYTES + 56 + 4;
const TORN_KEEP_BYTES: usize = WAL_RECORD_HEADER_BYTES + 5;

fn golden_wal_committed() -> Vec<u8> {
    build_wal_committed(&golden_leaf_page())
}

fn golden_wal_torn() -> Vec<u8> {
    let complete = golden_wal_committed();
    let commit_start = complete.len() - COMMIT_FRAME_BYTES;
    complete[..commit_start + TORN_KEEP_BYTES].to_vec()
}

#[test]
fn wal_committed_golden() {
    let bytes = golden_wal_committed();
    check_fixture("wal_committed.bin", &bytes);

    let wal = parse_wal(&bytes).expect("golden WAL must parse as complete");
    assert_eq!(wal.header.database_id, DATABASE_ID);
    assert_eq!(wal.header.base_checkpoint_lsn, CHECKPOINT_LSN);
    assert_eq!(wal.header.format_version, 0);
    let types: Vec<u8> = wal.frames.iter().map(|frame| frame.frame_type).collect();
    assert_eq!(types, vec![0x01, 0x02, 0x03, 0x04]);
    let lsns: Vec<u64> = wal.frames.iter().map(|frame| frame.frame_lsn).collect();
    assert_eq!(lsns, vec![LSN_BEGIN, LSN_PAGE, LSN_REFS, LSN_COMMIT]);
    assert_eq!(committed_tail_lsn(&wal), LSN_COMMIT);
    assert_eq!(committed_transactions(&wal), 1);
    // 帧体字段偏移：page image body = txid(8) + page_id(4) + 保留 u64(8) + 4096 镜像。
    let image = &wal.frames[1].body;
    assert_eq!(&image[0..8], &TXID.to_le_bytes());
    assert_eq!(&image[8..12], &5_u32.to_le_bytes());
    assert_eq!(&image[20..], golden_leaf_page().as_slice());
    // commit body = txid + commit_lsn + page_count + delta_count + 32 字节 digest。
    let commit = &wal.frames[3].body;
    assert_eq!(commit.len(), 56);
    assert_eq!(&commit[8..16], &LSN_COMMIT.to_le_bytes());
    assert_eq!(&commit[16..20], &1_u32.to_le_bytes());
    assert_eq!(&commit[20..24], &1_u32.to_le_bytes());
}

#[test]
fn wal_torn_tail_golden() {
    let complete = golden_wal_committed();
    let commit_start = complete.len() - COMMIT_FRAME_BYTES;
    let torn = golden_wal_torn();
    check_fixture("wal_torn_tail.bin", &torn);

    let scan = scan_wal(&torn).expect("a torn tail is a classified scan, not an error");
    assert_eq!(scan.frames.len(), 3);
    assert_eq!(scan.valid_len, commit_start);
    assert_eq!(scan.tail, WalTail::Torn { offset: commit_start, available: TORN_KEEP_BYTES, required: Some(COMMIT_FRAME_BYTES as usize) });
    assert!(parse_wal(&torn).is_err(), "完整读必须拒绝断裂尾部");
    let recovered = parse_wal_recover(&torn).expect("恢复读必须接受断裂前缀");
    assert_eq!(recovered.frames.len(), 3);
    assert_eq!(committed_tail_lsn(&recovered), 0, "被截断的提交帧不得计入已提交");
}

// --------------------------------------------------------------------------------
// .yydx blob 与 -shm 夹具
// --------------------------------------------------------------------------------

const BLOB_PAYLOAD: &[u8] = b"yydx-golden-chunk-payload-for-content-addressing";

fn golden_blob() -> Vec<u8> {
    encode_blob_chunk(BLOB_PAYLOAD, 1024)
}

fn golden_shm_block() -> ShmBlock {
    ShmBlock { format_version: 0, writer_epoch: 9, active_readers: 2, wal_tail_lsn: LSN_COMMIT, wal_file_bytes: 4258 }
}

#[test]
fn yydx_blob_chunk_golden() {
    let bytes = golden_blob();
    check_fixture("yydx_blob_chunk.bin", &bytes);

    // 独立重拼同一头部，钉死字段偏移：magic(5) kind(1) chunk_hash(32) offset(8) len(4) payload_hash(32)。
    let mut expected = Vec::new();
    expected.extend_from_slice(BLOB_MAGIC);
    expected.push(BLOB_CHUNK_KIND_DATA);
    expected.extend_from_slice(&blob_chunk_hash(BLOB_PAYLOAD));
    expected.extend_from_slice(&1024_u64.to_le_bytes());
    expected.extend_from_slice(&(BLOB_PAYLOAD.len() as u32).to_le_bytes());
    expected.extend_from_slice(&blob_payload_hash(BLOB_PAYLOAD));
    expected.extend_from_slice(BLOB_PAYLOAD);
    assert_eq!(bytes, expected, "blob 头布局漂移");
    assert_eq!(bytes.len(), BLOB_HEADER_BYTES + BLOB_PAYLOAD.len());

    let (header, payload) = parse_blob_chunk(&bytes).expect("golden blob must parse");
    assert_eq!(header.chunk_kind, BLOB_CHUNK_KIND_DATA);
    assert_eq!(header.chunk_hash, blob_chunk_hash(BLOB_PAYLOAD));
    assert_eq!(header.logical_offset, 1024);
    assert_eq!(header.chunk_len as usize, BLOB_PAYLOAD.len());
    assert_eq!(payload, BLOB_PAYLOAD);
}

#[test]
fn shm_block_golden() {
    let block = golden_shm_block();
    let bytes = encode_shm(&block);
    check_fixture("yysm_shm_block.bin", &bytes);

    let mut expected = vec![0_u8; SHM_BYTES];
    expected[0..5].copy_from_slice(SHM_MAGIC);
    expected[5..9].copy_from_slice(&0_u32.to_le_bytes());
    expected[9..17].copy_from_slice(&9_u64.to_le_bytes());
    expected[17..21].copy_from_slice(&2_u32.to_le_bytes());
    expected[21..29].copy_from_slice(&LSN_COMMIT.to_le_bytes());
    expected[29..37].copy_from_slice(&4258_u64.to_le_bytes());
    let checksum = crc32c(&expected[..SHM_BYTES - 4]);
    expected[SHM_BYTES - 4..].copy_from_slice(&checksum.to_le_bytes());
    assert_eq!(bytes, expected, "shm 块布局漂移");

    assert_eq!(parse_shm(&bytes).expect("golden shm must parse"), block);
}

/// 按名字重建金样字节。`legacy_read_matrix` 在夹具尚未落盘的首跑用它兜底，
/// 保证两个测试文件共享同一构造真相而不是各写一份。
pub fn build_fixture(name: &str) -> Option<Vec<u8>> {
    Some(match name {
        "page0_active_a.bin" => golden_page0_a(),
        "page0_active_b.bin" => golden_page0_b(),
        "page0_format_v0_retired.bin" => golden_page0_v0(),
        "page_leaf_record.bin" => golden_leaf_page(),
        "page_internal_record.bin" => golden_internal_page(),
        "page_leaf_catalog.bin" => golden_catalog_page(),
        "wal_committed.bin" => golden_wal_committed(),
        "wal_torn_tail.bin" => golden_wal_torn(),
        "yydx_blob_chunk.bin" => golden_blob(),
        "yysm_shm_block.bin" => encode_shm(&golden_shm_block()),
        _ => return None,
    })
}
