//! Keccak-f[1600] 海绵结构：SHA3-256 / SHA3-512 与 SHAKE128 / SHAKE256。
//!
//! 遵循 FIPS 202，不依赖外部摘要实现。

const ROUND_CONSTANTS: [u64; 24] = [
    0x0000_0000_0000_0001,
    0x0000_0000_0000_8082,
    0x8000_0000_0000_808a,
    0x8000_0000_8000_8000,
    0x0000_0000_0000_808b,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8009,
    0x0000_0000_0000_008a,
    0x0000_0000_0000_0088,
    0x0000_0000_8000_8009,
    0x0000_0000_8000_000a,
    0x0000_0000_8000_808b,
    0x8000_0000_0000_008b,
    0x8000_0000_0000_8089,
    0x8000_0000_0000_8003,
    0x8000_0000_0000_8002,
    0x8000_0000_0000_0080,
    0x0000_0000_0000_800a,
    0x8000_0000_8000_000a,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8080,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8008,
];

const RHO: [u32; 25] = [
    0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56, 14,
];

fn keccak_f(state: &mut [u64; 25]) {
    for &round_constant in &ROUND_CONSTANTS {
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = state[x] ^ state[x + 5] ^ state[x + 10] ^ state[x + 15] ^ state[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                state[x + 5 * y] ^= d;
            }
        }
        let mut b = [0u64; 25];
        for x in 0..5 {
            for y in 0..5 {
                let index = x + 5 * y;
                b[y + 5 * ((2 * x + 3 * y) % 5)] = state[index].rotate_left(RHO[index]);
            }
        }
        for y in 0..5 {
            for x in 0..5 {
                let index = x + 5 * y;
                state[index] = b[index] ^ ((!b[(x + 1) % 5 + 5 * y]) & b[(x + 2) % 5 + 5 * y]);
            }
        }
        state[0] ^= round_constant;
    }
}

fn xor_block(state: &mut [u64; 25], block: &[u8]) {
    for (index, chunk) in block.chunks_exact(8).enumerate() {
        let mut lane = [0u8; 8];
        lane.copy_from_slice(chunk);
        state[index] ^= u64::from_le_bytes(lane);
    }
}

fn sponge(rate: usize, input: &[u8], domain: u8, output_len: usize) -> Vec<u8> {
    let mut state = [0u64; 25];
    let mut chunks = input.chunks_exact(rate);
    for chunk in &mut chunks {
        xor_block(&mut state, chunk);
        keccak_f(&mut state);
    }
    let remainder = chunks.remainder();
    let mut block = [0u8; 200];
    block[..remainder.len()].copy_from_slice(remainder);
    block[remainder.len()] = domain;
    block[rate - 1] ^= 0x80;
    xor_block(&mut state, &block[..rate]);
    keccak_f(&mut state);

    let mut out = Vec::with_capacity(output_len + rate);
    loop {
        for &lane in state.iter().take(rate / 8) {
            out.extend_from_slice(&lane.to_le_bytes());
        }
        if out.len() >= output_len {
            break;
        }
        keccak_f(&mut state);
    }
    out.truncate(output_len);
    out
}

/// 计算 SHA3-256 摘要。
pub fn sha3_256(data: &[u8]) -> [u8; 32] {
    let digest = sponge(136, data, 0x06, 32);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// 计算 SHA3-512 摘要。
pub fn sha3_512(data: &[u8]) -> [u8; 64] {
    let digest = sponge(72, data, 0x06, 64);
    let mut out = [0u8; 64];
    out.copy_from_slice(&digest);
    out
}

/// 计算 SHAKE128 可扩展输出。
pub fn shake128(data: &[u8], output_len: usize) -> Vec<u8> {
    sponge(168, data, 0x1F, output_len)
}

/// 计算 SHAKE256 可扩展输出。
pub fn shake256(data: &[u8], output_len: usize) -> Vec<u8> {
    sponge(136, data, 0x1F, output_len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_encode;

    #[test]
    fn sha3_256_matches_fips_202_examples() {
        assert_eq!(hex_encode(&sha3_256(b"")), "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a");
        assert_eq!(hex_encode(&sha3_256(b"abc")), "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532");
    }

    #[test]
    fn sha3_512_matches_fips_202_example() {
        assert_eq!(
            hex_encode(&sha3_512(b"abc")),
            "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0"
        );
    }

    #[test]
    fn shake_matches_reference_outputs() {
        assert_eq!(hex_encode(&shake128(b"abc", 32)), "5881092dd818bf5cf8a3ddb793fbcba74097d5c526a6d35f97b83351940f2cc8");
        assert_eq!(
            hex_encode(&shake256(b"abc", 64)),
            "483366601360a8771c6863080cc4114d8db44530f8f1e1ee4f94ea37e78b5739d5a15bef186a5386c75744c0527e1faa9f8726e462a12a4feb06bd8801e751e4"
        );
    }
}
