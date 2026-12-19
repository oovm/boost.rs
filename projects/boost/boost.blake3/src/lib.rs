//! Boost 自有 BLAKE3 实现。

#![warn(missing_docs)]

use std::fmt::{self, Debug, Display, Formatter, Write as _};

const IV: [u32; 8] = [0x6A09_E667, 0xBB67_AE85, 0x3C6E_F372, 0xA54F_F53A, 0x510E_527F, 0x9B05_688C, 0x1F83_D9AB, 0x5BE0_CD19];
const MSG_PERMUTATION: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];
const CHUNK_START: u32 = 1;
const CHUNK_END: u32 = 2;
const PARENT: u32 = 4;
const ROOT: u32 = 8;
const BLOCK_LEN: usize = 64;
const CHUNK_LEN: usize = 1024;

/// 32 字节 BLAKE3 摘要。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hash([u8; 32]);

impl Hash {
    /// 摘要字节视图。
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 十六进制输出包装。
    pub fn to_hex(&self) -> HexOutput {
        let mut text = String::with_capacity(64);
        for byte in self.0 {
            let _ = write!(text, "{byte:02x}");
        }
        HexOutput(text)
    }
}

impl Debug for Hash {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.to_hex(), f)
    }
}

/// 小写十六进制摘要输出，支持按字符串切片访问。
pub struct HexOutput(String);

impl HexOutput {
    /// 字符串视图。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for HexOutput {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Debug for HexOutput {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Debug::fmt(&self.0, f)
    }
}

impl core::ops::Deref for HexOutput {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for HexOutput {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

fn add(a: u32, b: u32) -> u32 {
    a.wrapping_add(b)
}

fn g(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, mx: u32, my: u32) {
    state[a] = add(add(state[a], state[b]), mx);
    state[d] = (state[d] ^ state[a]).rotate_right(16);
    state[c] = add(state[c], state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(12);
    state[a] = add(add(state[a], state[b]), my);
    state[d] = (state[d] ^ state[a]).rotate_right(8);
    state[c] = add(state[c], state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(7);
}

fn permute(m: &mut [u32; 16]) {
    let old = *m;
    for index in 0..16 {
        m[index] = old[MSG_PERMUTATION[index]];
    }
}

fn compress(cv: [u32; 8], block_words: [u32; 16], counter: u64, block_len: u32, flags: u32) -> [u32; 16] {
    let mut state = [
        cv[0],
        cv[1],
        cv[2],
        cv[3],
        cv[4],
        cv[5],
        cv[6],
        cv[7],
        IV[0],
        IV[1],
        IV[2],
        IV[3],
        counter as u32,
        (counter >> 32) as u32,
        block_len,
        flags,
    ];
    let mut m = block_words;
    for round in 0..7 {
        g(&mut state, 0, 4, 8, 12, m[0], m[1]);
        g(&mut state, 1, 5, 9, 13, m[2], m[3]);
        g(&mut state, 2, 6, 10, 14, m[4], m[5]);
        g(&mut state, 3, 7, 11, 15, m[6], m[7]);
        g(&mut state, 0, 5, 10, 15, m[8], m[9]);
        g(&mut state, 1, 6, 11, 12, m[10], m[11]);
        g(&mut state, 2, 7, 8, 13, m[12], m[13]);
        g(&mut state, 3, 4, 9, 14, m[14], m[15]);
        if round < 6 {
            permute(&mut m);
        }
    }
    for index in 0..8 {
        state[index] ^= state[index + 8];
        state[index + 8] ^= cv[index];
    }
    state
}

fn load_block(bytes: &[u8]) -> [u32; 16] {
    let mut padded = [0u8; BLOCK_LEN];
    padded[..bytes.len()].copy_from_slice(bytes);
    let mut words = [0u32; 16];
    for index in 0..16 {
        let start = index * 4;
        words[index] = u32::from_le_bytes([padded[start], padded[start + 1], padded[start + 2], padded[start + 3]]);
    }
    words
}

#[derive(Clone)]
struct Output {
    input_cv: [u32; 8],
    block_words: [u32; 16],
    counter: u64,
    block_len: u32,
    flags: u32,
}

impl Output {
    fn chaining_value(&self) -> [u32; 8] {
        let words = compress(self.input_cv, self.block_words, self.counter, self.block_len, self.flags);
        let mut cv = [0u32; 8];
        cv.copy_from_slice(&words[..8]);
        cv
    }

    fn root_hash(&self) -> Hash {
        let words = compress(self.input_cv, self.block_words, self.counter, self.block_len, self.flags | ROOT);
        let mut bytes = [0u8; 32];
        for (index, word) in words[..8].iter().enumerate() {
            bytes[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        Hash(bytes)
    }
}

fn chunk_output(chunk: &[u8], chunk_counter: u64) -> Output {
    let blocks = if chunk.is_empty() { 1 } else { chunk.len().div_ceil(BLOCK_LEN) };
    let mut cv = IV;
    for index in 0..blocks - 1 {
        let start = index * BLOCK_LEN;
        let block_words = load_block(&chunk[start..start + BLOCK_LEN]);
        let flags = if index == 0 { CHUNK_START } else { 0 };
        let words = compress(cv, block_words, chunk_counter, BLOCK_LEN as u32, flags);
        cv.copy_from_slice(&words[..8]);
    }
    let last_start = (blocks - 1) * BLOCK_LEN;
    let last_bytes = &chunk[last_start.min(chunk.len())..];
    let block_words = load_block(last_bytes);
    let block_len = last_bytes.len() as u32;
    let flags = CHUNK_END | if blocks == 1 { CHUNK_START } else { 0 };
    Output { input_cv: cv, block_words, counter: chunk_counter, block_len, flags }
}

fn parent_output(left: [u32; 8], right: [u32; 8]) -> Output {
    let mut block_words = [0u32; 16];
    block_words[..8].copy_from_slice(&left);
    block_words[8..].copy_from_slice(&right);
    Output { input_cv: IV, block_words, counter: 0, block_len: BLOCK_LEN as u32, flags: PARENT }
}

/// 增量 BLAKE3 哈希器。
#[derive(Clone, Default)]
pub struct Hasher {
    chunk: Vec<u8>,
    cv_stack: Vec<[u32; 8]>,
    chunks_added: u64,
}

impl Hasher {
    /// 创建空哈希器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加输入字节。
    pub fn update(&mut self, input: impl AsRef<[u8]>) -> &mut Self {
        let mut input = input.as_ref();
        while !input.is_empty() {
            if self.chunk.len() == CHUNK_LEN {
                self.push_chunk();
            }
            let space = CHUNK_LEN - self.chunk.len();
            let take = space.min(input.len());
            self.chunk.extend_from_slice(&input[..take]);
            input = &input[take..];
        }
        self
    }

    /// 完成并输出 32 字节摘要。
    pub fn finalize(&self) -> Hash {
        let mut output = chunk_output(&self.chunk, self.chunks_added);
        let mut stack = self.cv_stack.clone();
        while let Some(left) = stack.pop() {
            output = parent_output(left, output.chaining_value());
        }
        output.root_hash()
    }

    fn push_chunk(&mut self) {
        let cv = chunk_output(&self.chunk, self.chunks_added).chaining_value();
        self.chunk.clear();
        let mut total = self.chunks_added + 1;
        let mut new_cv = cv;
        while total & 1 == 0 {
            let left = self.cv_stack.pop().expect("BLAKE3 tree stack has a left sibling");
            new_cv = parent_output(left, new_cv).chaining_value();
            total >>= 1;
        }
        self.cv_stack.push(new_cv);
        self.chunks_added += 1;
    }
}

/// 一次性计算 BLAKE3 摘要。
pub fn hash(input: impl AsRef<[u8]>) -> Hash {
    let mut hasher = Hasher::new();
    hasher.update(input);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|index| (index % 251) as u8).collect()
    }

    #[test]
    fn matches_reference_vectors() {
        let vectors = [
            (0usize, "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"),
            (1, "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213"),
            (64, "4eed7141ea4a5cd4b788606bd23f46e212af9cacebacdc7d1f4c6dc7f2511b98"),
            (1024, "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7"),
            (1025, "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444"),
            (2048, "e776b6028c7cd22a4d0ba182a8bf62205d2ef576467e838ed6f2529b85fba24a"),
            (3072, "b98cb0ff3623be03326b373de6b9095218513e64f1ee2edd2525c7ad1e5cffd2"),
            (5000, "ee78d92070de3df1c57c37002abf0a6b1a6589acdeef4d8ffac7cf3d9e8f2836"),
            (102400, "bc3e3d41a1146b069abffad3c0d44860cf664390afce4d9661f7902e7943e085"),
        ];
        for (len, expected) in vectors {
            assert_eq!(hash(pattern(len)).to_hex().to_string(), expected, "len {len}");
        }
    }

    #[test]
    fn streaming_update_matches_one_shot() {
        let data = pattern(3000);
        let mut hasher = Hasher::new();
        let mut offset = 0;
        for piece in [1usize, 31, 65, 1023, 200] {
            let end = (offset + piece).min(data.len());
            hasher.update(&data[offset..end]);
            offset = end;
        }
        hasher.update(&data[offset..]);
        assert_eq!(hasher.finalize().to_hex().to_string(), "5fade288bf27444bee55ba2babb98c3c922c1e84c2e445e7d1f6da24756f5060");
    }
}
