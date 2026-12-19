//! ML-KEM-768（FIPS 203）纯 Rust 实现。
//!
//! 提供基于 64 字节种子的确定性密钥生成、确定性封装与解封装；封装密钥解析执行
//! FIPS 203 §7.2 的长度与模数往返检查。随机性由调用方提供，本模块不直接读取宿主熵。

use crate::{CryptoError, Result, sha3};
use core::fmt::{self, Debug, Formatter};
use core::sync::atomic::{Ordering, compiler_fence};

const Q: i32 = 3329;
const Q64: i64 = 3329;
const K: usize = 3;
const ETA1: usize = 2;
const ETA2: usize = 2;
const DU: usize = 10;
const DV: usize = 4;

/// ML-KEM-768 封装密钥长度。
pub const EK_LEN: usize = 1184;
/// ML-KEM-768 密文长度。
pub const CT_LEN: usize = 1088;
/// ML-KEM-768 解封装密钥的扩展字节长度。
pub const DK_LEN: usize = 2400;

type Poly = [i32; 256];
type Vector = [Poly; K];

const fn bitrev7(mut value: usize) -> usize {
    let mut out = 0usize;
    let mut index = 0;
    while index < 7 {
        out = (out << 1) | (value & 1);
        value >>= 1;
        index += 1;
    }
    out
}

const fn pow_mod_17(exponent: usize) -> i32 {
    let mut base = 17i64;
    let mut result = 1i64;
    let mut exp = exponent;
    while exp > 0 {
        if exp & 1 == 1 {
            result = result * base % Q64;
        }
        base = base * base % Q64;
        exp >>= 1;
    }
    result as i32
}

const fn build_zetas() -> [i32; 128] {
    let mut zetas = [0i32; 128];
    let mut index = 0;
    while index < 128 {
        zetas[index] = pow_mod_17(bitrev7(index));
        index += 1;
    }
    zetas
}

const fn build_gammas() -> [i32; 128] {
    let mut gammas = [0i32; 128];
    let mut index = 0;
    while index < 128 {
        gammas[index] = pow_mod_17(2 * bitrev7(index) + 1);
        index += 1;
    }
    gammas
}

const ZETAS: [i32; 128] = build_zetas();
const GAMMAS: [i32; 128] = build_gammas();

fn mod_q(value: i64) -> i32 {
    let reduced = (value % Q64) as i32;
    if reduced < 0 { reduced + Q } else { reduced }
}

fn add_poly(left: &Poly, right: &Poly) -> Poly {
    let mut out = [0i32; 256];
    for index in 0..256 {
        out[index] = mod_q(left[index] as i64 + right[index] as i64);
    }
    out
}

fn sub_poly(left: &Poly, right: &Poly) -> Poly {
    let mut out = [0i32; 256];
    for index in 0..256 {
        out[index] = mod_q(left[index] as i64 - right[index] as i64);
    }
    out
}

fn ntt(poly: &mut Poly) {
    let mut index = 1usize;
    let mut len = 128usize;
    while len >= 2 {
        let mut start = 0usize;
        while start < 256 {
            let zeta = ZETAS[index] as i64;
            index += 1;
            for offset in start..start + len {
                let t = mod_q(zeta * poly[offset + len] as i64);
                let a = poly[offset];
                poly[offset] = mod_q(a as i64 + t as i64);
                poly[offset + len] = mod_q(a as i64 - t as i64);
            }
            start += 2 * len;
        }
        len >>= 1;
    }
}

fn inv_ntt(poly: &mut Poly) {
    let mut index = 127usize;
    let mut len = 2usize;
    while len <= 128 {
        let mut start = 0usize;
        while start < 256 {
            let zeta = ZETAS[index] as i64;
            index = index.wrapping_sub(1);
            for offset in start..start + len {
                let t = poly[offset];
                let other = poly[offset + len];
                poly[offset] = mod_q(t as i64 + other as i64);
                poly[offset + len] = mod_q(zeta * (other - t) as i64);
            }
            start += 2 * len;
        }
        len <<= 1;
    }
    for coefficient in poly.iter_mut() {
        *coefficient = mod_q(*coefficient as i64 * 3303);
    }
}

fn mul_ntt(left: &Poly, right: &Poly) -> Poly {
    let mut out = [0i32; 256];
    for index in 0..128 {
        let a0 = left[2 * index] as i64;
        let a1 = left[2 * index + 1] as i64;
        let b0 = right[2 * index] as i64;
        let b1 = right[2 * index + 1] as i64;
        let gamma = GAMMAS[index] as i64;
        out[2 * index] = mod_q(a0 * b0 + (a1 * b1 % Q64) * gamma);
        out[2 * index + 1] = mod_q(a0 * b1 + a1 * b0);
    }
    out
}

fn sample_ntt(rho: &[u8; 32], column: u8, row: u8) -> Poly {
    let mut input = [0u8; 34];
    input[..32].copy_from_slice(rho);
    input[32] = column;
    input[33] = row;
    let mut out = [0i32; 256];
    let mut count = 0usize;
    let mut output_len = 840usize;
    while count < 256 {
        let stream = sha3::shake128(&input, output_len);
        for chunk in stream.chunks_exact(3) {
            let first = i32::from(chunk[0]) | ((i32::from(chunk[1]) & 0x0f) << 8);
            let second = (i32::from(chunk[1]) >> 4) | (i32::from(chunk[2]) << 4);
            if first < Q {
                out[count] = first;
                count += 1;
                if count == 256 {
                    break;
                }
            }
            if second < Q {
                out[count] = second;
                count += 1;
                if count == 256 {
                    break;
                }
            }
        }
        output_len += 840;
    }
    out
}

fn prf(sigma: &[u8; 32], nonce: u8, eta: usize) -> Vec<u8> {
    let mut input = [0u8; 33];
    input[..32].copy_from_slice(sigma);
    input[32] = nonce;
    sha3::shake256(&input, 64 * eta)
}

fn sample_cbd(bytes: &[u8], eta: usize) -> Poly {
    let mut out = [0i32; 256];
    for (index, coefficient) in out.iter_mut().enumerate() {
        let mut positive = 0i64;
        let mut negative = 0i64;
        for bit in 0..eta {
            let bit_index = index * 2 * eta + bit;
            positive += ((bytes[bit_index / 8] >> (bit_index % 8)) & 1) as i64;
            let other = bit_index + eta;
            negative += ((bytes[other / 8] >> (other % 8)) & 1) as i64;
        }
        *coefficient = mod_q(positive - negative);
    }
    out
}

fn sample_vector(sigma: &[u8; 32], start_nonce: u8, eta: usize) -> Vector {
    let mut vector = [[0i32; 256]; K];
    for (index, poly) in vector.iter_mut().enumerate() {
        *poly = sample_cbd(&prf(sigma, start_nonce + index as u8, eta), eta);
    }
    vector
}

fn compress_coefficient(value: i32, bits: usize) -> i32 {
    let scaled = (i64::from(value) << bits) + (Q64 / 2);
    ((scaled / Q64) as i32) & ((1 << bits) - 1)
}

fn decompress_coefficient(value: i32, bits: usize) -> i32 {
    ((i64::from(value) * Q64 + (1i64 << (bits - 1))) >> bits) as i32
}

fn compress_poly(poly: &Poly, bits: usize) -> Poly {
    let mut out = [0i32; 256];
    for index in 0..256 {
        out[index] = compress_coefficient(poly[index], bits);
    }
    out
}

fn decompress_poly(poly: &Poly, bits: usize) -> Poly {
    let mut out = [0i32; 256];
    for index in 0..256 {
        out[index] = decompress_coefficient(poly[index], bits);
    }
    out
}

fn byte_encode(poly: &Poly, bits: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; 32 * bits];
    let mask = (1u32 << bits) - 1;
    for (index, &coefficient) in poly.iter().enumerate() {
        let value = (coefficient as u32) & mask;
        let base = index * bits;
        for bit in 0..bits {
            if (value >> bit) & 1 != 0 {
                let position = base + bit;
                bytes[position / 8] |= 1 << (position % 8);
            }
        }
    }
    bytes
}

fn byte_decode(bytes: &[u8], bits: usize) -> Poly {
    let mut poly = [0i32; 256];
    let mask = (1u32 << bits) - 1;
    for (index, coefficient) in poly.iter_mut().enumerate() {
        let base = index * bits;
        let mut value = 0u32;
        for bit in 0..bits {
            let position = base + bit;
            if (bytes[position / 8] >> (position % 8)) & 1 != 0 {
                value |= 1 << bit;
            }
        }
        if bits == 12 {
            *coefficient = (value % Q as u32) as i32;
        }
        else {
            *coefficient = (value & mask) as i32;
        }
    }
    poly
}

fn encode_vector(vector: &Vector, bits: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(K * 32 * bits);
    for poly in vector {
        bytes.extend_from_slice(&byte_encode(poly, bits));
    }
    bytes
}

fn decode_vector(bytes: &[u8], bits: usize) -> Vector {
    let width = 32 * bits;
    let mut vector = [[0i32; 256]; K];
    for (index, poly) in vector.iter_mut().enumerate() {
        *poly = byte_decode(&bytes[index * width..(index + 1) * width], bits);
    }
    vector
}

fn kpke_keygen(seed_d: &[u8; 32]) -> (Vector, [u8; EK_LEN]) {
    let mut hash_input = [0u8; 33];
    hash_input[..32].copy_from_slice(seed_d);
    hash_input[32] = K as u8;
    let expanded = sha3::sha3_512(&hash_input);
    let mut rho = [0u8; 32];
    rho.copy_from_slice(&expanded[..32]);
    let mut sigma = [0u8; 32];
    sigma.copy_from_slice(&expanded[32..]);

    let mut s_hat = sample_vector(&sigma, 0, ETA1);
    let mut e_hat = sample_vector(&sigma, K as u8, ETA1);
    for poly in &mut s_hat {
        ntt(poly);
    }
    for poly in &mut e_hat {
        ntt(poly);
    }

    let mut t_hat = [[0i32; 256]; K];
    for row in 0..K {
        let mut accumulator = [0i32; 256];
        for column in 0..K {
            let matrix_entry = sample_ntt(&rho, column as u8, row as u8);
            let product = mul_ntt(&matrix_entry, &s_hat[column]);
            for index in 0..256 {
                accumulator[index] = mod_q(accumulator[index] as i64 + product[index] as i64);
            }
        }
        t_hat[row] = add_poly(&accumulator, &e_hat[row]);
    }

    let mut ek = [0u8; EK_LEN];
    let encoded_t = encode_vector(&t_hat, 12);
    ek[..1152].copy_from_slice(&encoded_t);
    ek[1152..].copy_from_slice(&rho);
    (s_hat, ek)
}

fn kpke_encrypt(ek: &[u8; EK_LEN], message: &[u8; 32], randomness: &[u8; 32]) -> [u8; CT_LEN] {
    let t_hat = decode_vector(&ek[..1152], 12);
    let mut rho = [0u8; 32];
    rho.copy_from_slice(&ek[1152..]);

    let mut r_hat = sample_vector(randomness, 0, ETA1);
    let e1 = sample_vector(randomness, K as u8, ETA2);
    let e2 = sample_cbd(&prf(randomness, (2 * K) as u8, ETA2), ETA2);
    for poly in &mut r_hat {
        ntt(poly);
    }

    let mut u = [[0i32; 256]; K];
    for row in 0..K {
        let mut accumulator = [0i32; 256];
        for column in 0..K {
            let matrix_entry = sample_ntt(&rho, row as u8, column as u8);
            let product = mul_ntt(&matrix_entry, &r_hat[column]);
            for index in 0..256 {
                accumulator[index] = mod_q(accumulator[index] as i64 + product[index] as i64);
            }
        }
        inv_ntt(&mut accumulator);
        u[row] = add_poly(&accumulator, &e1[row]);
    }

    let mut t_r = [0i32; 256];
    for column in 0..K {
        let product = mul_ntt(&t_hat[column], &r_hat[column]);
        for index in 0..256 {
            t_r[index] = mod_q(t_r[index] as i64 + product[index] as i64);
        }
    }
    inv_ntt(&mut t_r);
    let mut v = add_poly(&t_r, &e2);
    for index in 0..256 {
        let bit = (message[index / 8] >> (index % 8)) & 1;
        let mu = if bit == 1 { decompress_coefficient(1, 1) } else { 0 };
        v[index] = mod_q(v[index] as i64 + i64::from(mu));
    }

    let compressed_u: Vector = {
        let mut out = [[0i32; 256]; K];
        for row in 0..K {
            out[row] = compress_poly(&u[row], DU);
        }
        out
    };
    let compressed_v = compress_poly(&v, DV);
    let mut ciphertext = [0u8; CT_LEN];
    let c1 = encode_vector(&compressed_u, DU);
    ciphertext[..960].copy_from_slice(&c1);
    ciphertext[960..].copy_from_slice(&byte_encode(&compressed_v, DV));
    ciphertext
}

fn kpke_decrypt(s_hat: &Vector, ciphertext: &[u8; CT_LEN]) -> [u8; 32] {
    let mut u_hat = [[0i32; 256]; K];
    for row in 0..K {
        let decoded = byte_decode(&ciphertext[row * 320..(row + 1) * 320], DU);
        u_hat[row] = decompress_poly(&decoded, DU);
        ntt(&mut u_hat[row]);
    }
    let decoded_v = byte_decode(&ciphertext[960..], DV);
    let v = decompress_poly(&decoded_v, DV);

    let mut accumulator = [0i32; 256];
    for index in 0..K {
        let product = mul_ntt(&s_hat[index], &u_hat[index]);
        for coefficient in 0..256 {
            accumulator[coefficient] = mod_q(accumulator[coefficient] as i64 + product[coefficient] as i64);
        }
    }
    inv_ntt(&mut accumulator);
    let w = sub_poly(&v, &accumulator);
    let bits = compress_poly(&w, 1);
    let mut message = [0u8; 32];
    for index in 0..256 {
        if bits[index] & 1 != 0 {
            message[index / 8] |= 1 << (index % 8);
        }
    }
    message
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

/// ML-KEM-768 封装密钥。
#[derive(Clone)]
pub struct EncapsulationKey {
    bytes: [u8; EK_LEN],
}

impl EncapsulationKey {
    /// 校验并解析封装密钥字节。
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != EK_LEN {
            return Err(CryptoError::InvalidInput);
        }
        let mut key = [0u8; EK_LEN];
        key.copy_from_slice(bytes);
        let decoded = decode_vector(&key[..1152], 12);
        if encode_vector(&decoded, 12).as_slice() != &key[..1152] {
            return Err(CryptoError::InvalidInput);
        }
        Ok(Self { bytes: key })
    }

    /// 封装密钥字节视图。
    pub fn as_bytes(&self) -> &[u8; EK_LEN] {
        &self.bytes
    }

    /// 使用 32 字节随机消息执行确定性封装。
    pub fn encapsulate_deterministic(&self, message: &[u8; 32]) -> ([u8; CT_LEN], [u8; 32]) {
        let key_hash = sha3::sha3_256(&self.bytes);
        let mut input = [0u8; 64];
        input[..32].copy_from_slice(message);
        input[32..].copy_from_slice(&key_hash);
        let expanded = sha3::sha3_512(&input);
        let mut shared = [0u8; 32];
        shared.copy_from_slice(&expanded[..32]);
        let mut randomness = [0u8; 32];
        randomness.copy_from_slice(&expanded[32..]);
        let ciphertext = kpke_encrypt(&self.bytes, message, &randomness);
        (ciphertext, shared)
    }
}

impl Debug for EncapsulationKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncapsulationKey").field("len", &self.bytes.len()).finish()
    }
}

/// ML-KEM-768 解封装密钥。
pub struct DecapsulationKey {
    dk_pke: [u8; 1152],
    ek: [u8; EK_LEN],
    key_hash: [u8; 32],
    rejection_seed: [u8; 32],
}

impl DecapsulationKey {
    /// 由 64 字节种子生成密钥对（FIPS 203 `ML-KEM.KeyGen_internal`）。
    pub fn from_seed(seed: &[u8; 64]) -> Self {
        let mut seed_d = [0u8; 32];
        seed_d.copy_from_slice(&seed[..32]);
        let (s_hat, ek) = kpke_keygen(&seed_d);
        let encoded_s = encode_vector(&s_hat, 12);
        let mut dk_pke = [0u8; 1152];
        dk_pke.copy_from_slice(&encoded_s);
        let key_hash = sha3::sha3_256(&ek);
        let mut rejection_seed = [0u8; 32];
        rejection_seed.copy_from_slice(&seed[32..]);
        Self { dk_pke, ek, key_hash, rejection_seed }
    }

    /// 对应的封装密钥。
    pub fn encapsulation_key(&self) -> EncapsulationKey {
        EncapsulationKey { bytes: self.ek }
    }

    /// 解封装一段 1088 字节密文；长度不符返回 [`CryptoError::InvalidInput`]。
    pub fn decapsulate(&self, ciphertext: &[u8]) -> Result<[u8; 32]> {
        if ciphertext.len() != CT_LEN {
            return Err(CryptoError::InvalidInput);
        }
        let mut ct = [0u8; CT_LEN];
        ct.copy_from_slice(ciphertext);
        let s_hat = decode_vector(&self.dk_pke, 12);
        let message = kpke_decrypt(&s_hat, &ct);
        let mut input = [0u8; 64];
        input[..32].copy_from_slice(&message);
        input[32..].copy_from_slice(&self.key_hash);
        let expanded = sha3::sha3_512(&input);
        let mut candidate_key = [0u8; 32];
        candidate_key.copy_from_slice(&expanded[..32]);
        let mut randomness = [0u8; 32];
        randomness.copy_from_slice(&expanded[32..]);
        let re_encrypted = kpke_encrypt(&self.ek, &message, &randomness);
        if constant_time_eq(&ct, &re_encrypted) {
            Ok(candidate_key)
        }
        else {
            let mut seed_input = [0u8; 32 + CT_LEN];
            seed_input[..32].copy_from_slice(&self.rejection_seed);
            seed_input[32..].copy_from_slice(&ct);
            let rejected = sha3::shake256(&seed_input, 32);
            let mut shared = [0u8; 32];
            shared.copy_from_slice(&rejected);
            Ok(shared)
        }
    }
}

impl Debug for DecapsulationKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("DecapsulationKey(redacted)")
    }
}

impl Drop for DecapsulationKey {
    fn drop(&mut self) {
        for buffer in [self.dk_pke.as_mut_slice(), self.ek.as_mut_slice(), self.key_hash.as_mut_slice(), self.rejection_seed.as_mut_slice()] {
            for byte in buffer {
                // SAFETY: 字节来自本类型独占的可变切片，volatile 写避免被优化消除。
                unsafe { core::ptr::write_volatile(byte, 0) };
            }
        }
        compiler_fence(Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_encode;

    const SEED: [u8; 64] = [
        0x07, 0x0a, 0x0d, 0x10, 0x13, 0x16, 0x19, 0x1c, 0x1f, 0x22, 0x25, 0x28, 0x2b, 0x2e, 0x31, 0x34, 0x37, 0x3a, 0x3d, 0x40, 0x43,
        0x46, 0x49, 0x4c, 0x4f, 0x52, 0x55, 0x58, 0x5b, 0x5e, 0x61, 0x64, 0x67, 0x6a, 0x6d, 0x70, 0x73, 0x76, 0x79, 0x7c, 0x7f, 0x82,
        0x85, 0x88, 0x8b, 0x8e, 0x91, 0x94, 0x97, 0x9a, 0x9d, 0xa0, 0xa3, 0xa6, 0xa9, 0xac, 0xaf, 0xb2, 0xb5, 0xb8, 0xbb, 0xbe, 0xc1,
        0xc4,
    ];
    const MESSAGE: [u8; 32] = [
        0x01, 0x06, 0x0b, 0x10, 0x15, 0x1a, 0x1f, 0x24, 0x29, 0x2e, 0x33, 0x38, 0x3d, 0x42, 0x47, 0x4c, 0x51, 0x56, 0x5b, 0x60, 0x65,
        0x6a, 0x6f, 0x74, 0x79, 0x7e, 0x83, 0x88, 0x8d, 0x92, 0x97, 0x9c,
    ];
    const EXPECTED_EK_HASH: &str = "45f9b89b94be41ca0e022c4daf69f40627dcbf23d652feb07f7b0dccb2ae06bb";
    const EXPECTED_CT_HASH: &str = "931b00e0adf0d2f3a6cc8524edae3711873ee03cb3effdddb1449242681777bd";
    const EXPECTED_SHARED: &str = "cb27bc709975b9788d493eacb2921b88cedfc30ba1a126f2058ceae71ef0034c";
    const EXPECTED_REJECTED: &str = "11927bc95ab87289b2b458eacade2b63db2a506c371677e477f6f72fe7ff2d36";

    #[test]
    fn keygen_and_encapsulation_match_reference_vector() {
        let key = DecapsulationKey::from_seed(&SEED);
        let ek = key.encapsulation_key();
        assert_eq!(hex_encode(&sha3::sha3_256(ek.as_bytes())), EXPECTED_EK_HASH);
        let (ciphertext, shared) = ek.encapsulate_deterministic(&MESSAGE);
        assert_eq!(hex_encode(&sha3::sha3_256(&ciphertext)), EXPECTED_CT_HASH);
        assert_eq!(hex_encode(&shared), EXPECTED_SHARED);
        let decapsulated = key.decapsulate(&ciphertext).expect("decapsulate");
        assert_eq!(hex_encode(&decapsulated), EXPECTED_SHARED);
    }

    #[test]
    fn implicit_rejection_matches_reference_vector() {
        let key = DecapsulationKey::from_seed(&SEED);
        let ek = key.encapsulation_key();
        let (ciphertext, _) = ek.encapsulate_deterministic(&MESSAGE);
        let mut tampered = ciphertext;
        tampered[0] ^= 0x01;
        let rejected = key.decapsulate(&tampered).expect("implicit rejection");
        assert_eq!(hex_encode(&rejected), EXPECTED_REJECTED);
        assert!(key.decapsulate(&tampered[..32]).is_err());
    }

    #[test]
    fn encapsulation_key_rejects_modulus_overflow() {
        let key = DecapsulationKey::from_seed(&SEED);
        let ek = key.encapsulation_key();
        let mut bytes = *ek.as_bytes();
        // 第一个 12 位系数超过 q 时，模数往返检查失败。
        bytes[0] = 0xff;
        bytes[1] |= 0x0f;
        assert!(EncapsulationKey::from_bytes(&bytes).is_err());
        assert!(EncapsulationKey::from_bytes(&bytes[..100]).is_err());
    }
}
