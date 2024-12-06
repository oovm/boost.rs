//! WP4 旧读取器兼容矩阵与独立最小读器。
//!
//! 两件事：
//! 1. **独立最小读器**（`minireader`）：只依赖 `database-formats` 公开的布局常量
//!    与 `crc32c`，按规范文档偏移手写解码，不调用任何 `parse_*` 入口。当前写入
//!    器的产物喂给它，必须与 formats 解析器得到同样的结构——证明读侧合同只由
//!    字节布局构成，不依赖写侧内部状态。
//! 2. **历史变体矩阵**：`format_version` 既有取值、`frame_type` v0 集合、页头
//!    generation 语义、长度边界、槽位仲裁——每个接受/拒绝行为都在此钉死。
//!    WP4 收紧落地后，本文件同时是「解析器接受集」的合同：未声明的 page_type /
//!    frame_type / blob chunk_kind、非零 shm 版本、shm 尾部 padding 一律显式
//!    拒绝；`tree_id` 与页头 generation 保持透明（未批准收紧）。

use std::path::Path;

use database_formats::yy::{
    yydb::{
        PAGE_FORMAT_VERSION, PAGE_MAGIC, PAGE_PAYLOAD_LEN, PAGE_SIZE, PAGE_TYPE_INTERNAL, PAGE_TYPE_LEAF, SLOT_BYTES, SLOT_KIND_A, SLOT_KIND_B,
        TREE_RECORD, crc32c::crc32c, encode_empty_page0, encode_page, parse_page0, parse_page0_checked,
    },
    yydx::{BLOB_HEADER_BYTES, BLOB_MAGIC, blob_chunk_hash, blob_payload_hash, encode_blob_chunk, parse_blob_chunk},
    yywl::{
        MAX_WAL_RECORD_BYTES, WAL_HEADER_BYTES, WAL_MAGIC, WAL_RECORD_HEADER_BYTES, WalRecordError, WalTail, committed_tail_lsn,
        committed_transactions, parse_frame, parse_header, parse_wal, parse_wal_recover, scan_wal, wal_frame_offsets,
    },
    yysm::{SHM_BYTES, SHM_MAGIC, parse_shm},
};

/// 读取已提交夹具；与 `golden_fixtures` 并行首跑时夹具可能尚未落盘，回退到
/// 同一 builder 现场重建（两者字节相等性正是 `golden_fixtures` 的断言）。
fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => crate::golden_fixtures::build_fixture(name).unwrap_or_else(|| panic!("unknown fixture {name}")),
    }
}

// --------------------------------------------------------------------------------
// 独立最小读器：只按规范偏移手解，禁止调用 formats 的 parse_* 结构入口
// --------------------------------------------------------------------------------

mod minireader {
    use database_formats::yy::{
        yydb::{PAGE_MAGIC, PAGE_SIZE, SLOT_BYTES, crc32c::crc32c},
        yydx::{BLOB_HEADER_BYTES, BLOB_MAGIC},
        yywl::{WAL_HEADER_BYTES, WAL_MAGIC, WAL_RECORD_HEADER_BYTES},
        yysm::{SHM_BYTES, SHM_MAGIC},
    };

    pub struct Slot {
        pub slot_kind: u8,
        pub generation: u64,
        pub checkpoint_lsn: u64,
        pub database_id: [u8; 16],
        pub storage_layout: u8,
        pub page_size_log2: u8,
        pub format_version: u32,
        pub roots: [u32; 7],
    }

    pub struct Page {
        pub page_type: u8,
        pub page_id: u32,
        pub page_generation: u64,
        pub payload_len: u16,
        pub tree_id: u8,
        pub payload: Vec<u8>,
    }

    pub struct WalHeader {
        pub database_id: [u8; 16],
        pub base_checkpoint_lsn: u64,
        pub format_version: u32,
    }

    pub struct Frame {
        pub frame_type: u8,
        pub frame_lsn: u64,
        pub body: Vec<u8>,
    }

    pub struct Blob {
        pub chunk_kind: u8,
        pub chunk_hash: [u8; 32],
        pub logical_offset: u64,
        pub chunk_len: u32,
        pub payload_hash: [u8; 32],
        pub payload: Vec<u8>,
    }

    pub struct Shm {
        pub format_version: u32,
        pub writer_epoch: u64,
        pub active_readers: u32,
        pub wal_tail_lsn: u64,
        pub wal_file_bytes: u64,
    }

    fn le64(bytes: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
    }

    fn le32(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    fn le16(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
    }

    fn read_slot(bytes: &[u8], offset: usize) -> Option<Slot> {
        let slot = &bytes[offset..offset + SLOT_BYTES];
        if &slot[0..5] != PAGE_MAGIC {
            return None;
        }
        if le32(slot, 2044) != crc32c(&slot[..2044]) {
            return None;
        }
        Some(Slot {
            slot_kind: slot[5],
            generation: le64(slot, 6),
            checkpoint_lsn: le64(slot, 14),
            database_id: slot[22..38].try_into().unwrap(),
            storage_layout: slot[38],
            page_size_log2: slot[39],
            format_version: le32(slot, 40),
            roots: [le32(slot, 44), le32(slot, 48), le32(slot, 52), le32(slot, 56), le32(slot, 60), le32(slot, 64), le32(slot, 68)],
        })
    }

    /// 双槽仲裁：generation 高者胜，平局比 checkpoint_lsn（大于等于取 A）。
    pub fn read_page0(bytes: &[u8]) -> Result<Slot, &'static str> {
        if bytes.len() != PAGE_SIZE {
            return Err("page0 wrong size");
        }
        let a = read_slot(bytes, 0);
        let b = read_slot(bytes, SLOT_BYTES);
        match (a, b) {
            (Some(a), Some(b)) => {
                Ok(if a.generation > b.generation || (a.generation == b.generation && a.checkpoint_lsn >= b.checkpoint_lsn) { a } else { b })
            }
            (Some(a), None) | (None, Some(a)) => Ok(a),
            (None, None) => Err("no valid header slot"),
        }
    }

    pub fn read_data_page(bytes: &[u8]) -> Result<Page, &'static str> {
        if bytes.len() != PAGE_SIZE {
            return Err("page wrong size");
        }
        if le32(bytes, 4092) != crc32c(&bytes[..4092]) {
            return Err("page checksum mismatch");
        }
        let payload_len = le16(bytes, 13);
        // 收紧后的合同：page_type 只认 0x10/0x11，payload_len 不得超过窗口。
        if ![0x10, 0x11].contains(&bytes[0]) {
            return Err("page type invalid");
        }
        if payload_len as usize > super::PAGE_PAYLOAD_LEN {
            return Err("page payload length invalid");
        }
        Ok(Page {
            page_type: bytes[0],
            page_id: le32(bytes, 1),
            page_generation: le64(bytes, 5),
            payload_len,
            tree_id: bytes[15],
            payload: bytes[16..16 + payload_len as usize].to_vec(),
        })
    }

    /// 严格完整 WAL 读：断裂尾部视为错误（与 `parse_wal` 同语义）。
    pub fn read_wal(bytes: &[u8]) -> Result<(WalHeader, Vec<Frame>), &'static str> {
        if bytes.len() < WAL_HEADER_BYTES {
            return Err("wal header truncated");
        }
        if &bytes[0..5] != WAL_MAGIC {
            return Err("wal magic mismatch");
        }
        if le32(bytes, 33) != crc32c(&bytes[..33]) {
            return Err("wal header checksum mismatch");
        }
        let header = WalHeader {
            database_id: bytes[5..21].try_into().unwrap(),
            base_checkpoint_lsn: le64(bytes, 21),
            format_version: le32(bytes, 29),
        };
        if header.format_version != 0 {
            return Err("wal format version unsupported");
        }
        let mut offset = WAL_HEADER_BYTES;
        let mut frames = Vec::new();
        while offset < bytes.len() {
            if bytes.len() - offset < WAL_RECORD_HEADER_BYTES {
                return Err("wal record truncated");
            }
            // 收紧后的合同：v0 只定义 0x01..=0x04，未知类型是损坏不是可跳过帧。
            if !(0x01..=0x04).contains(&bytes[offset]) {
                return Err("wal frame type unknown");
            }
            let declared = le32(bytes, offset + 9) as usize;
            if !(9..=super::MAX_WAL_RECORD_BYTES).contains(&declared) {
                return Err("wal record length out of range");
            }
            let body_len = declared - 9;
            let body_end = offset + WAL_RECORD_HEADER_BYTES + body_len;
            if bytes.len() < body_end + 4 {
                return Err("wal record truncated");
            }
            if le32(bytes, body_end) != crc32c(&bytes[offset..body_end]) {
                return Err("wal record checksum mismatch");
            }
            frames.push(Frame { frame_type: bytes[offset], frame_lsn: le64(bytes, offset + 1), body: bytes[offset + 13..body_end].to_vec() });
            offset = body_end + 4;
        }
        Ok((header, frames))
    }

    pub fn read_blob(bytes: &[u8]) -> Result<Blob, &'static str> {
        if bytes.len() < BLOB_HEADER_BYTES {
            return Err("blob header truncated");
        }
        if &bytes[0..5] != BLOB_MAGIC {
            return Err("blob magic mismatch");
        }
        // 收紧后的合同：kind 不参与哈希，未知值必须在头解析处拒绝。
        if bytes[5] != 0x01 {
            return Err("blob chunk kind unsupported");
        }
        let chunk_len = le32(bytes, 46) as usize;
        if bytes.len() != BLOB_HEADER_BYTES + chunk_len {
            return Err("blob file length mismatch");
        }
        let payload = bytes[BLOB_HEADER_BYTES..].to_vec();
        Ok(Blob {
            chunk_kind: bytes[5],
            chunk_hash: bytes[6..38].try_into().unwrap(),
            logical_offset: le64(bytes, 38),
            chunk_len: le32(bytes, 46),
            payload_hash: bytes[50..82].try_into().unwrap(),
            payload,
        })
    }

    pub fn read_shm(bytes: &[u8]) -> Result<Shm, &'static str> {
        // 收紧后的合同：长度必须恰为 4096（尾部 padding 是损坏），版本只认 0，
        // 判定顺序与 WAL 头一致：magic → checksum → version。
        if bytes.len() != SHM_BYTES {
            return Err("shm wrong size");
        }
        if &bytes[0..5] != SHM_MAGIC {
            return Err("shm magic mismatch");
        }
        if le32(bytes, 4092) != crc32c(&bytes[..4092]) {
            return Err("shm checksum mismatch");
        }
        if le32(bytes, 5) != 0 {
            return Err("shm format version unsupported");
        }
        Ok(Shm {
            format_version: le32(bytes, 5),
            writer_epoch: le64(bytes, 9),
            active_readers: le32(bytes, 17),
            wal_tail_lsn: le64(bytes, 21),
            wal_file_bytes: le64(bytes, 29),
        })
    }
}

// --------------------------------------------------------------------------------
// 往返等价：夹具 / 当前写入器产物 → 独立读器 == formats 解析器
// --------------------------------------------------------------------------------

fn slot_tuple(slot: &minireader::Slot) -> (u8, u64, u64, [u8; 16], u8, u8, u32, [u32; 7]) {
    (slot.slot_kind, slot.generation, slot.checkpoint_lsn, slot.database_id, slot.storage_layout, slot.page_size_log2, slot.format_version, slot.roots)
}

#[test]
fn fixtures_round_trip_through_the_independent_reader() {
    for name in ["page0_active_a.bin", "page0_active_b.bin", "page0_format_v0_retired.bin"] {
        let bytes = fixture(name);
        let mini = minireader::read_page0(&bytes).unwrap_or_else(|error| panic!("{name}: {error}"));
        let parsed = parse_page0(&bytes).unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let s = &parsed.slot;
        assert_eq!(
            slot_tuple(&mini),
            (s.slot_kind, s.generation, s.checkpoint_lsn, s.database_id, s.storage_layout, s.page_size_log2, s.format_version, [
                s.catalog_root, s.record_root, s.primary_index_root, s.secondary_index_root, s.expiry_index_root, s.quota_index_root, s.manifest_root
            ]),
            "{name}: 独立读器与解析器分歧"
        );
    }

    for name in ["page_leaf_record.bin", "page_internal_record.bin", "page_leaf_catalog.bin"] {
        let bytes = fixture(name);
        let mini = minireader::read_data_page(&bytes).unwrap_or_else(|error| panic!("{name}: {error}"));
        let header = database_formats::yy::yydb::PageHeader::parse(&bytes).unwrap();
        assert_eq!((mini.page_type, mini.page_id, mini.page_generation, mini.payload_len, mini.tree_id), (header.page_type, header.page_id, header.page_generation, header.payload_len, header.tree_id));
        assert_eq!(mini.payload, header.payload(&bytes).unwrap());
    }

    let wal = fixture("wal_committed.bin");
    let (mini_header, mini_frames) = minireader::read_wal(&wal).expect("fixture WAL must read");
    let parsed = parse_wal(&wal).unwrap();
    assert_eq!((mini_header.database_id, mini_header.base_checkpoint_lsn, mini_header.format_version), (parsed.header.database_id, parsed.header.base_checkpoint_lsn, parsed.header.format_version));
    assert_eq!(mini_frames.len(), parsed.frames.len());
    for (mini, frame) in mini_frames.iter().zip(&parsed.frames) {
        assert_eq!((mini.frame_type, mini.frame_lsn, &mini.body), (frame.frame_type, frame.frame_lsn, &frame.body));
    }

    let blob = fixture("yydx_blob_chunk.bin");
    let mini = minireader::read_blob(&blob).unwrap();
    let (header, payload) = parse_blob_chunk(&blob).unwrap();
    assert_eq!((mini.chunk_kind, mini.chunk_hash, mini.logical_offset, mini.chunk_len, mini.payload_hash, mini.payload), (header.chunk_kind, header.chunk_hash, header.logical_offset, header.chunk_len, header.payload_hash, payload));

    let shm = fixture("yysm_shm_block.bin");
    let parsed = parse_shm(&shm).unwrap();
    let mini = minireader::read_shm(&shm).unwrap();
    assert_eq!(
        (mini.format_version, mini.writer_epoch, mini.active_readers, mini.wal_tail_lsn, mini.wal_file_bytes),
        (parsed.format_version, parsed.writer_epoch, parsed.active_readers, parsed.wal_tail_lsn, parsed.wal_file_bytes)
    );
}

#[test]
fn fresh_writer_output_matches_the_independent_reader() {
    // 不借夹具，直接吃当前写入器今日产物：等价性必须对新字节同样成立。
    let page0 = encode_empty_page0(*b"FRESH-WRITER-001", 0x01);
    let mini = minireader::read_page0(&page0).unwrap();
    let parsed = parse_page0_checked(&page0).unwrap();
    assert_eq!(mini.generation, parsed.slot.generation);
    assert_eq!(mini.database_id, parsed.slot.database_id);
    assert_eq!(mini.format_version, PAGE_FORMAT_VERSION);

    let payload: Vec<u8> = (0..300).map(|i| (i % 251) as u8).collect();
    let page = encode_page(PAGE_TYPE_LEAF, 9, u64::MAX, TREE_RECORD, &payload).unwrap();
    let mini = minireader::read_data_page(&page).unwrap();
    assert_eq!(mini.page_generation, u64::MAX, "generation 是透明 u64，最大哨兵值不得被截断");
    assert_eq!(mini.payload, payload);

    let blob = encode_blob_chunk(b"", 0);
    let mini = minireader::read_blob(&blob).unwrap();
    assert_eq!(mini.chunk_len, 0);
    assert!(mini.payload.is_empty());
    let (header, payload_back) = parse_blob_chunk(&blob).unwrap();
    assert_eq!(header.chunk_hash, blob_chunk_hash(b""));
    assert_eq!(header.payload_hash, blob_payload_hash(b""));
    assert!(payload_back.is_empty());
}

// --------------------------------------------------------------------------------
// 历史变体 / 边界矩阵
// --------------------------------------------------------------------------------

fn slot_with(kind: u8, format_version: u32, generation: u64, checkpoint_lsn: u64) -> Vec<u8> {
    let mut slot = vec![0_u8; SLOT_BYTES];
    slot[0..5].copy_from_slice(PAGE_MAGIC);
    slot[5] = kind;
    slot[6..14].copy_from_slice(&generation.to_le_bytes());
    slot[14..22].copy_from_slice(&checkpoint_lsn.to_le_bytes());
    slot[22..38].copy_from_slice(b"MATRIX-DBID-0001");
    slot[38] = 0x01;
    slot[39] = 12;
    slot[40..44].copy_from_slice(&format_version.to_le_bytes());
    let checksum = crc32c(&slot[..2044]);
    slot[2044..2048].copy_from_slice(&checksum.to_le_bytes());
    slot
}

fn page0_with(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut page = Vec::with_capacity(PAGE_SIZE);
    page.extend_from_slice(a);
    page.extend_from_slice(b);
    page
}

#[test]
fn page0_format_version_matrix() {
    // 既有取值：0 = 已退役（宽容读出、显式拒绝），1 = 当前。未来值同样拒绝。
    for (version, lenient_ok, checked_ok) in [(0_u32, true, false), (1, true, true), (2, true, false), (u32::MAX, true, false)] {
        let page = page0_with(&slot_with(SLOT_KIND_A, version, 1, 0), &slot_with(SLOT_KIND_B, version, 0, 0));
        assert_eq!(parse_page0(&page).is_ok(), lenient_ok, "lenient reader for version {version}");
        let checked = parse_page0_checked(&page);
        assert_eq!(checked.is_ok(), checked_ok, "checked reader for version {version}");
        if !checked_ok {
            assert!(matches!(checked, Err(database_types::Error::Unsupported(_))), "retired/future versions must report Unsupported: {checked:?}");
        }
    }
}

#[test]
fn page0_slot_arbitration_matrix() {
    // (1) generation 高者胜，与 checkpoint 无关。
    let page = page0_with(&slot_with(SLOT_KIND_A, 1, 1, 99), &slot_with(SLOT_KIND_B, 1, 2, 5));
    assert_eq!(parse_page0(&page).unwrap().slot.slot_kind, SLOT_KIND_B);
    // (2) generation 平局：checkpoint 大者胜；再平局取 A（`>=` 语义钉死）。
    let page = page0_with(&slot_with(SLOT_KIND_A, 1, 7, 3), &slot_with(SLOT_KIND_B, 1, 7, 4));
    assert_eq!(parse_page0(&page).unwrap().slot.slot_kind, SLOT_KIND_B);
    let page = page0_with(&slot_with(SLOT_KIND_A, 1, 7, 4), &slot_with(SLOT_KIND_B, 1, 7, 4));
    assert_eq!(parse_page0(&page).unwrap().slot.slot_kind, SLOT_KIND_A);
    // (3) 单槽校验和损坏：另一槽胜出，即使损坏槽 generation 更高（撕裂的新槽
    //     回退到完好的旧槽，这是双槽设计的本意）。
    let mut torn = slot_with(SLOT_KIND_A, 1, 50, 50);
    torn[6] ^= 0xFF;
    let page = page0_with(&torn, &slot_with(SLOT_KIND_B, 1, 2, 2));
    let winner = parse_page0(&page).unwrap();
    assert_eq!(winner.slot.slot_kind, SLOT_KIND_B);
    assert_eq!(winner.slot.generation, 2);
    // (4) 双槽皆损坏：显式失败，不得回退到全零页。
    let mut bad_a = slot_with(SLOT_KIND_A, 1, 1, 1);
    let mut bad_b = slot_with(SLOT_KIND_B, 1, 2, 2);
    bad_a[2044] ^= 0xFF;
    bad_b[2044] ^= 0xFF;
    assert!(parse_page0(&page0_with(&bad_a, &bad_b)).is_err());
    assert!(parse_page0(&page0_with(&[0_u8; SLOT_BYTES], &[0_u8; SLOT_BYTES])).is_err(), "全零页不是合法头");
    // (5) 短页拒绝。
    assert!(parse_page0(&page0_with(&slot_with(SLOT_KIND_A, 1, 1, 1), &slot_with(SLOT_KIND_B, 1, 1, 1))[..PAGE_SIZE - 1]).is_err());
}

#[test]
fn data_page_header_matrix() {
    // generation 语义：透明 u64，任意取值合法（0 与 MAX 都能往返）。
    for generation in [0_u64, 1, u64::MAX] {
        let page = encode_page(PAGE_TYPE_LEAF, 1, generation, TREE_RECORD, b"x").unwrap();
        let header = database_formats::yy::yydb::PageHeader::parse(&page).unwrap();
        assert_eq!(header.page_generation, generation);
    }
    // 载荷上限：PAGE_PAYLOAD_LEN 恰好合法，多一字节拒绝。
    assert!(encode_page(PAGE_TYPE_LEAF, 1, 1, TREE_RECORD, &vec![0_u8; PAGE_PAYLOAD_LEN]).is_ok());
    assert!(encode_page(PAGE_TYPE_LEAF, 1, 1, TREE_RECORD, &vec![0_u8; PAGE_PAYLOAD_LEN + 1]).is_err());
    // 撕裂位翻转：校验和必须拒绝。
    let mut page = encode_page(PAGE_TYPE_LEAF, 1, 1, TREE_RECORD, b"payload").unwrap();
    page[100] ^= 0x01;
    assert!(matches!(database_formats::yy::yydb::PageHeader::parse(&page), Err(database_types::Error::Corrupt(_))));
    // 错误尺寸：短一字节与多一字节都拒绝。
    assert!(database_formats::yy::yydb::PageHeader::parse(&page[..PAGE_SIZE - 1]).is_err());
    assert!(database_formats::yy::yydb::PageHeader::parse(&[0_u8; PAGE_SIZE + 1]).is_err());

    // 收紧后的合同（原「宽松面钉死」已按 WP4 收紧建议 1 改为显式拒绝）：
    // (a) 未声明的 page_type 被 PageHeader::parse 拒绝（写入器只产 0x10/0x11，
    //     磁盘字节合同不变，只收窄解析器接受集）。
    let odd = encode_page(0x99, 1, 1, TREE_RECORD, b"x").unwrap();
    assert!(matches!(database_formats::yy::yydb::PageHeader::parse(&odd), Err(database_types::Error::Corrupt("page type invalid"))));
    // (b) payload_len 超过 PAGE_PAYLOAD_LEN：parse 当场拒绝，不再拖到 payload()。
    let mut lying = encode_page(PAGE_TYPE_LEAF, 1, 1, TREE_RECORD, b"x").unwrap();
    lying[13..15].copy_from_slice(&((PAGE_PAYLOAD_LEN + 1) as u16).to_le_bytes());
    let checksum = crc32c(&lying[..PAGE_SIZE - 4]);
    lying[PAGE_SIZE - 4..].copy_from_slice(&checksum.to_le_bytes());
    assert!(matches!(database_formats::yy::yydb::PageHeader::parse(&lying), Err(database_types::Error::Corrupt("page payload length invalid"))));
    // (c) tree_id 仍保持透明：页头不拥有 tree_id 注册表，本轮未批准收紧。
    let odd_tree = encode_page(PAGE_TYPE_INTERNAL, 1, 1, 0x7E, b"x").unwrap();
    assert_eq!(database_formats::yy::yydb::PageHeader::parse(&odd_tree).unwrap().tree_id, 0x7E);
    assert_eq!(odd_tree[0], PAGE_TYPE_INTERNAL);
}

fn wal_frame(frame_type: u8, lsn: u64, body: &[u8]) -> Vec<u8> {
    let mut frame = vec![frame_type];
    frame.extend_from_slice(&lsn.to_le_bytes());
    frame.extend_from_slice(&((9 + body.len()) as u32).to_le_bytes());
    frame.extend_from_slice(body);
    frame.extend_from_slice(&crc32c(&frame).to_le_bytes());
    frame
}

fn wal_bytes(version: u32, frames: &[Vec<u8>], seal: bool) -> Vec<u8> {
    let mut header = Vec::new();
    header.extend_from_slice(WAL_MAGIC);
    header.extend_from_slice(b"MATRIX-DBID-0001");
    header.extend_from_slice(&42_u64.to_le_bytes());
    header.extend_from_slice(&version.to_le_bytes());
    let checksum = if seal { crc32c(&header) } else { crc32c(&header) ^ 0xFF };
    header.extend_from_slice(&checksum.to_le_bytes());
    let mut bytes = header;
    for frame in frames {
        bytes.extend_from_slice(frame);
    }
    bytes
}

#[test]
fn wal_header_version_matrix() {
    // 既有取值 0 接受；任何其它取值 UnsupportedVersion。
    assert!(parse_header(&wal_bytes(0, &[], true)).is_ok());
    for version in [1_u32, 2, u32::MAX] {
        let error = parse_header(&wal_bytes(version, &[], true)).expect_err("version {version} must be refused");
        assert_eq!(error, WalRecordError::UnsupportedVersion { found: version });
        assert_eq!(error.code(), "database.wal.unsupported_version");
    }
    // 校验先于版本：坏校验和的 v1 头报 checksum 而不是 version（判定顺序钉死）。
    assert_eq!(parse_header(&wal_bytes(1, &[], false)).unwrap_err(), WalRecordError::HeaderChecksumMismatch);
    assert_eq!(parse_header(&wal_bytes(0, &[], false)).unwrap_err(), WalRecordError::HeaderChecksumMismatch);
    // 短头与坏 magic。
    assert!(matches!(parse_header(b"YYWL"), Err(WalRecordError::HeaderTruncated { available: 4, required: WAL_HEADER_BYTES })));
    assert_eq!(parse_header(&[7_u8; WAL_HEADER_BYTES]).unwrap_err(), WalRecordError::MagicMismatch);
}

#[test]
fn wal_frame_type_outside_v0_is_rejected() {
    // 收紧后的合同（原「frame_type 全集放行」已按 WP4 收紧建议 2 改为显式拒绝）：
    // v0 只定义 0x01 begin / 0x02 page image / 0x03 blob refs / 0x04 commit。
    // 未知类型是损坏字节，不是可跳过的帧；replay 层的 `_ => {}` 宽容分支从此
    // 在 parse 入口之前就拿不到未知类型帧。
    for frame_type in [0x01_u8, 0x02, 0x03, 0x04] {
        let bytes = wal_bytes(0, &[wal_frame(frame_type, 1, b"x")], true);
        let wal = parse_wal(&bytes).unwrap_or_else(|error| panic!("frame_type {frame_type:#04x} must parse: {error:?}"));
        assert_eq!(wal.frames[0].frame_type, frame_type);
    }
    for frame_type in [0x00_u8, 0x05, 0x80, 0xFF] {
        let bytes = wal_bytes(0, &[wal_frame(frame_type, 1, b"x")], true);
        let error = scan_wal(&bytes).expect_err("frame_type {frame_type:#04x} must be refused");
        assert_eq!(error, WalRecordError::UnknownFrameType { offset: WAL_HEADER_BYTES, found: frame_type });
        assert_eq!(error.code(), "database.wal.unknown_frame_type");
        assert!(!error.is_torn_tail(), "未知类型不是断裂：恢复不得截尾放行");
        assert!(parse_wal(&bytes).is_err());
        assert!(parse_wal_recover(&bytes).is_err());
    }
    // 类型检查先于长度/断裂判定：类型字节完整存在时，即使帧体也断裂，也报
    // UnknownFrameType 而不是 Torn——恢复路径容忍的是「有效帧的断裂尾部」。
    let mut unknown_torn = wal_frame(0x77, 1, &[0xAA; 40]);
    unknown_torn.truncate(20);
    let bytes = wal_bytes(0, &[unknown_torn], true);
    assert!(matches!(scan_wal(&bytes), Err(WalRecordError::UnknownFrameType { found: 0x77, .. })));
    // 提交统计只认 0x04：更高的合法非提交 LSN 不会把 committed_tail_lsn 抬上去。
    let bytes = wal_bytes(0, &[wal_frame(0x04, 3, b""), wal_frame(0x02, 9, b"x")], true);
    let wal = parse_wal(&bytes).unwrap();
    assert_eq!(committed_tail_lsn(&wal), 3);
    assert_eq!(committed_transactions(&wal), 1);
}

#[test]
fn wal_record_length_and_torn_tail_matrix() {
    // 声明长度下界 9（空体）合法，8 越界；上界 MAX_WAL_RECORD_BYTES 内合法。
    let ok = wal_bytes(0, &[wal_frame(0x02, 1, b"")], true);
    assert_eq!(parse_wal(&ok).unwrap().frames[0].body.len(), 0);
    let mut small = wal_frame(0x02, 1, b"body");
    small[9..13].copy_from_slice(&8_u32.to_le_bytes());
    let bytes = wal_bytes(0, &[small], true);
    assert!(matches!(scan_wal(&bytes), Err(WalRecordError::RecordLengthOutOfRange { declared: 8, .. })));
    let mut huge = wal_frame(0x02, 1, b"body");
    huge[9..13].copy_from_slice(&((MAX_WAL_RECORD_BYTES + 1) as u32).to_le_bytes());
    let bytes = wal_bytes(0, &[huge], true);
    assert!(matches!(scan_wal(&bytes), Err(WalRecordError::RecordLengthOutOfRange { .. })));
    // 长度越界不是断裂尾部：is_torn_tail 必须为 false，恢复不得静默截断。
    if let Err(error) = scan_wal(&bytes) {
        assert!(!error.is_torn_tail());
        assert!(parse_wal_recover(&bytes).is_err());
    }

    // 断裂尾部两种形态：(a) 帧头完整、体不足 → required 已知；(b) 帧头本身不完整 → required 未知。
    let good = wal_frame(0x04, 1, &[0xAA; 40]);
    let full = wal_bytes(0, &[good.clone()], true);
    let torn_body = full[..full.len() - 20].to_vec();
    let scan = scan_wal(&torn_body).unwrap();
    assert_eq!(scan.frames.len(), 0);
    // 帧总长 57（13 头 + 40 体 + 4 尾），切掉末尾 20 字节后剩 37 可用。
    assert_eq!(scan.tail, WalTail::Torn { offset: WAL_HEADER_BYTES, available: 37, required: Some(57) });
    assert_eq!(scan.valid_len, WAL_HEADER_BYTES);
    let torn_header = full[..WAL_HEADER_BYTES + 5].to_vec();
    let scan = scan_wal(&torn_header).unwrap();
    assert_eq!(scan.tail, WalTail::Torn { offset: WAL_HEADER_BYTES, available: 5, required: None });
    // 完整帧 + 断裂帧：前缀保留，valid_len 精确到断裂帧起点。
    let mixed = wal_bytes(0, &[wal_frame(0x01, 1, b"a"), good[..20].to_vec()], true);
    let scan = scan_wal(&mixed).unwrap();
    assert_eq!(scan.frames.len(), 1);
    assert_eq!(scan.valid_len, WAL_HEADER_BYTES + 18);
    assert!(wal_frame_offsets(&mixed).is_err(), "偏移工具拒绝断裂尾部");
    assert_eq!(wal_frame_offsets(&full).unwrap(), vec![WAL_HEADER_BYTES]);
}

#[test]
fn wal_lsn_ordering_matrix() {
    // scan 强制严格递增；孤立 parse_frame 无上下文、不做比较（现状钉死）。
    let ascending = wal_bytes(0, &[wal_frame(0x01, 1, b"a"), wal_frame(0x04, 2, b"")], true);
    assert_eq!(parse_wal(&ascending).unwrap().frames.len(), 2);
    for (previous, found) in [(2_u64, 2), (5, 4)] {
        let bytes = wal_bytes(0, &[wal_frame(0x01, previous, b"a"), wal_frame(0x04, found, b"")], true);
        let error = scan_wal(&bytes).expect_err("lsn {found} after {previous} must fail");
        // 第一帧 wal_frame(_,_,b"a") 共 13 + 1 + 4 = 18 字节。
        assert_eq!(error, WalRecordError::RecordLsnOutOfOrder { offset: WAL_HEADER_BYTES + 18, previous, found });
        // 同一字节流单独 parse_frame 第二帧：没有前驱上下文，照常通过。
        let (frame, _) = parse_frame(&bytes, WAL_HEADER_BYTES + 18).unwrap();
        assert_eq!(frame.frame_lsn, found);
    }
    // 损坏帧（非断裂）：恢复读同样拒绝，只有断裂尾部可截。
    let mut damaged = wal_bytes(0, &[wal_frame(0x01, 1, b"abcdef")], true);
    let flip = damaged.len() - 6;
    damaged[flip] ^= 0xFF;
    assert!(parse_wal_recover(&damaged).is_err());
    assert!(matches!(scan_wal(&damaged), Err(WalRecordError::RecordChecksumMismatch { .. })));
}

#[test]
fn blob_chunk_matrix() {
    let valid = encode_blob_chunk(b"payload", 0);
    // 收紧后的合同（原「未知 kind 放行」已按 WP4 收紧建议 3 改为显式拒绝）：
    // kind 字节不参与任何哈希，v0 只定义 0x01，未知值必须在头解析处拦下。
    let mut odd_kind = valid.clone();
    odd_kind[5] = 0x02;
    assert!(matches!(database_formats::yy::yydx::parse_blob_header(&odd_kind), Err(database_types::Error::Corrupt("blob chunk kind unsupported"))));
    assert!(matches!(parse_blob_chunk(&odd_kind), Err(database_types::Error::Corrupt("blob chunk kind unsupported"))));
    // 尾部多余字节：长度合同是精确相等，不是「至少」。
    let mut extra = valid.clone();
    extra.push(0);
    assert!(parse_blob_chunk(&extra).is_err());
    // 头声明长度与文件长度不符（截掉载荷）。
    assert!(parse_blob_chunk(&valid[..valid.len() - 3]).is_err());
    // 载荷位翻转：payload_hash 先于 chunk_hash 报错（校验顺序钉死）。
    let mut tampered = valid.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    assert!(matches!(parse_blob_chunk(&tampered), Err(database_types::Error::Corrupt("blob payload_hash mismatch"))));
    // 空载荷合法（0 字节对象也是内容寻址的合法成员）。
    let empty = encode_blob_chunk(b"", 0);
    assert!(parse_blob_chunk(&empty).unwrap().1.is_empty());
    // 短头拒绝。
    assert!(parse_blob_chunk(&valid[..BLOB_HEADER_BYTES - 1]).is_err());
}

#[test]
fn shm_block_matrix() {
    // 收紧后的合同（原「version 不校验、尾部 padding 忽略」已按 WP4 收紧建议 3
    // 改为显式拒绝）：长度必须恰为 4096；版本只认 0；判定顺序与 WAL 头一致——
    // magic → checksum → version。
    let block = database_formats::yy::yysm::encode_shm(&database_formats::yy::yysm::ShmBlock {
        format_version: 0,
        writer_epoch: 1,
        active_readers: 2,
        wal_tail_lsn: 3,
        wal_file_bytes: 4,
    });
    assert_eq!(parse_shm(&block).unwrap().active_readers, 2);
    let mut future = block.clone();
    future[5..9].copy_from_slice(&1_u32.to_le_bytes());
    let checksum = crc32c(&future[..SHM_BYTES - 4]);
    future[SHM_BYTES - 4..].copy_from_slice(&checksum.to_le_bytes());
    assert!(matches!(parse_shm(&future), Err(database_types::Error::Unsupported("shm format version unsupported"))));
    // 坏校验和 + 未知版本同时存在时报 checksum：字节先于声明可信。
    future[SHM_BYTES - 4] ^= 0xFF;
    assert!(matches!(parse_shm(&future), Err(database_types::Error::Corrupt("shm checksum mismatch"))));
    // 尾部 padding 与短块都是尺寸违规。
    let mut padded = block.clone();
    padded.push(0);
    assert!(matches!(parse_shm(&padded), Err(database_types::Error::Corrupt("shm wrong size"))));
    assert!(matches!(parse_shm(&block[..SHM_BYTES - 1]), Err(database_types::Error::Corrupt("shm wrong size"))));
    // 校验和与 magic 仍然把关。
    let mut broken = block.clone();
    broken[10] ^= 0xFF;
    assert!(parse_shm(&broken).is_err());
    assert!(parse_shm(b"nope").is_err());
}
