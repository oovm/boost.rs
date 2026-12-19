//! RSA 公钥运算：PKCS#1 v1.5 / PSS 验签与 OAEP(SHA-1) 加密。
//!
//! 数学运算使用本工作区的 `boost-math` 任意精度整数，DER/PEM 解析使用
//! `data-binary-asn1`，摘要复用本 crate 的自有 SHA-1/SHA-2 实现。私钥生成与
//! 随机化签名仍归上层；OAEP 加密的随机种子逐次取自 `boost-random` 宿主熵，
//! 失败按 [`CryptoError::Entropy`] 传回，不返回密文。

use crate::{CryptoError, Result, entropy::fill_host, hash};
use boost_math::numeric::bigint::BigInteger;
use data_binary_asn1::{Reader, Tag, oids};

/// OAEP 使用的摘要长度（SHA-1）。
const OAEP_HASH_LEN: usize = 20;

/// SHA-256 PKCS#1 v1.5 `DigestInfo` DER 前缀（含 OCTET STRING 头）。
const PKCS1_SHA256_PREFIX: &[u8] = &[
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20,
];
/// SHA-384 PKCS#1 v1.5 `DigestInfo` DER 前缀（含 OCTET STRING 头）。
const PKCS1_SHA384_PREFIX: &[u8] = &[
    0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00, 0x04, 0x30,
];

/// 本模块支持的摘要算法。
#[derive(Clone, Copy)]
enum HashAlg {
    /// SHA-1。
    Sha1,
    /// SHA-256。
    Sha256,
    /// SHA-384。
    Sha384,
}

impl HashAlg {
    /// 计算消息摘要。
    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha1 => hash::sha1(data).to_vec(),
            Self::Sha256 => hash::sha256(data).to_vec(),
            Self::Sha384 => hash::sha384(data).to_vec(),
        }
    }

    /// 摘要长度。
    fn len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
            Self::Sha384 => 48,
        }
    }

    /// RFC 8017 MGF1 掩码生成。
    fn mgf1(self, seed: &[u8], length: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(length + self.len());
        let mut counter: u32 = 0;
        while out.len() < length {
            let mut input = Vec::with_capacity(seed.len() + 4);
            input.extend_from_slice(seed);
            input.extend_from_slice(&counter.to_be_bytes());
            out.extend_from_slice(&self.digest(&input));
            counter = counter.wrapping_add(1);
        }
        out.truncate(length);
        out
    }
}

/// RSA 公钥。
#[derive(Clone)]
pub struct PublicKey {
    modulus: BigInteger,
    exponent: BigInteger,
}

impl PublicKey {
    /// 从 SubjectPublicKeyInfo DER 解析公钥。
    pub fn from_spki_der(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        let spki = reader.expect(Tag::SEQUENCE).map_err(|_| CryptoError::InvalidInput)?;
        if !reader.is_empty() {
            return Err(CryptoError::InvalidInput);
        }
        let mut body = spki.reader();
        let algorithm = body.expect(Tag::SEQUENCE).map_err(|_| CryptoError::InvalidInput)?;
        let mut algorithm_reader = algorithm.reader();
        if algorithm_reader.expect_oid().map_err(|_| CryptoError::InvalidInput)? != oids::rsa_encryption() {
            return Err(CryptoError::InvalidInput);
        }
        algorithm_reader.expect_null().map_err(|_| CryptoError::InvalidInput)?;
        if !algorithm_reader.is_empty() {
            return Err(CryptoError::InvalidInput);
        }
        let bit = body.expect_bitstring().map_err(|_| CryptoError::InvalidInput)?;
        if bit.unused_bits != 0 || !body.is_empty() {
            return Err(CryptoError::InvalidInput);
        }
        let mut inner = Reader::new(bit.bytes);
        let sequence = inner.expect(Tag::SEQUENCE).map_err(|_| CryptoError::InvalidInput)?;
        if !inner.is_empty() {
            return Err(CryptoError::InvalidInput);
        }
        let mut key_reader = sequence.reader();
        let modulus_bytes = key_reader.expect_integer_bytes().map_err(|_| CryptoError::InvalidInput)?;
        let exponent = key_reader.expect_u64().map_err(|_| CryptoError::InvalidInput)?;
        if !key_reader.is_empty() || modulus_bytes.is_empty() {
            return Err(CryptoError::InvalidInput);
        }
        let modulus = BigInteger::from_bytes_be(modulus_bytes);
        let exponent = BigInteger::from(exponent);
        if modulus.is_zero() || exponent <= BigInteger::from(1u64) {
            return Err(CryptoError::InvalidInput);
        }
        Ok(Self { modulus, exponent })
    }

    /// 从 PEM 文本解析公钥。
    pub fn from_pem(text: &str) -> Result<Self> {
        let base64: String = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("-----"))
            .collect::<Vec<_>>()
            .concat();
        let der = crate::encoding::base64_decode(&base64)?;
        Self::from_spki_der(&der)
    }

    /// PKCS#1 v1.5 + SHA-256 验签。
    pub fn verify_pkcs1v15_sha256(&self, message: &[u8], signature: &[u8]) -> Result<()> {
        self.verify_pkcs1v15(message, signature, HashAlg::Sha256)
    }

    /// PKCS#1 v1.5 + SHA-384 验签。
    pub fn verify_pkcs1v15_sha384(&self, message: &[u8], signature: &[u8]) -> Result<()> {
        self.verify_pkcs1v15(message, signature, HashAlg::Sha384)
    }

    /// PSS + SHA-256 验签。
    pub fn verify_pss_sha256(&self, message: &[u8], signature: &[u8]) -> Result<()> {
        self.verify_pss(message, signature, HashAlg::Sha256)
    }

    /// PSS + SHA-384 验签。
    pub fn verify_pss_sha384(&self, message: &[u8], signature: &[u8]) -> Result<()> {
        self.verify_pss(message, signature, HashAlg::Sha384)
    }

    /// RSAES-OAEP 加密，摘要与 MGF1 均用 SHA-1（与 MySQL `caching_sha2_password` 一致）。
    ///
    /// 填充由本模块构造，OAEP 种子逐次取自宿主安全熵。熵失败或明文过长都不返回密文。
    pub fn encrypt_oaep_sha1(&self, message: &[u8]) -> Result<Vec<u8>> {
        let k = self.key_size();
        let db_len = k.checked_sub(OAEP_HASH_LEN + 1).ok_or(CryptoError::InvalidInput)?;
        let max_message = db_len.checked_sub(OAEP_HASH_LEN + 1).ok_or(CryptoError::InvalidInput)?;
        if message.len() > max_message {
            return Err(CryptoError::InvalidInput);
        }

        let mut db = Vec::with_capacity(db_len);
        db.extend_from_slice(&hash::sha1(b""));
        let ps_len = db_len - message.len() - OAEP_HASH_LEN - 1;
        db.resize(db.len() + ps_len, 0);
        db.push(0x01);
        db.extend_from_slice(message);

        let mut seed = [0u8; OAEP_HASH_LEN];
        fill_host(&mut seed)?;

        let db_mask = HashAlg::Sha1.mgf1(&seed, db_len);
        let mut masked_db = db;
        for (slot, mask) in masked_db.iter_mut().zip(db_mask.iter()) {
            *slot ^= mask;
        }
        let seed_mask = HashAlg::Sha1.mgf1(&masked_db, OAEP_HASH_LEN);
        let mut masked_seed = seed;
        for (slot, mask) in masked_seed.iter_mut().zip(seed_mask.iter()) {
            *slot ^= mask;
        }

        let mut encoded = Vec::with_capacity(k);
        encoded.push(0x00);
        encoded.extend_from_slice(&masked_seed);
        encoded.extend_from_slice(&masked_db);

        let value = BigInteger::from_bytes_be(&encoded);
        let cipher = value.mod_pow(&self.exponent, &self.modulus).ok_or(CryptoError::InvalidInput)?;
        let bytes = cipher.to_bytes_be();
        if bytes.len() > k {
            return Err(CryptoError::InvalidInput);
        }
        let mut out = vec![0u8; k - bytes.len()];
        out.extend_from_slice(&bytes);
        Ok(out)
    }

    /// 模数字节长度。
    fn key_size(&self) -> usize {
        self.modulus.bit_length().div_ceil(8)
    }

    /// 将签名恢复为编码后的消息（固定长度由调用方指定）。
    fn recover_signature(&self, signature: &[u8], encoded_len: usize) -> Result<Vec<u8>> {
        if signature.len() != self.key_size() {
            return Err(CryptoError::InvalidInput);
        }
        let value = BigInteger::from_bytes_be(signature);
        if value >= self.modulus {
            return Err(CryptoError::Authentication);
        }
        let recovered = value.mod_pow(&self.exponent, &self.modulus).ok_or(CryptoError::InvalidInput)?;
        let raw = recovered.to_bytes_be();
        if raw.len() > encoded_len {
            return Err(CryptoError::Authentication);
        }
        let mut out = vec![0u8; encoded_len - raw.len()];
        out.extend_from_slice(&raw);
        Ok(out)
    }

    fn verify_pkcs1v15(&self, message: &[u8], signature: &[u8], algorithm: HashAlg) -> Result<()> {
        let k = self.key_size();
        let encoded = self.recover_signature(signature, k)?;
        if encoded.len() < 11 || encoded[0] != 0x00 || encoded[1] != 0x01 {
            return Err(CryptoError::Authentication);
        }
        let mut index = 2;
        while index < encoded.len() && encoded[index] == 0xff {
            index += 1;
        }
        if index < 10 || index >= encoded.len() || encoded[index] != 0x00 {
            return Err(CryptoError::Authentication);
        }
        let prefix = match algorithm {
            HashAlg::Sha256 => PKCS1_SHA256_PREFIX,
            HashAlg::Sha384 => PKCS1_SHA384_PREFIX,
            HashAlg::Sha1 => return Err(CryptoError::InvalidInput),
        };
        let mut expected = Vec::with_capacity(prefix.len() + algorithm.len());
        expected.extend_from_slice(prefix);
        expected.extend_from_slice(&algorithm.digest(message));
        if &encoded[index + 1..] != expected.as_slice() {
            return Err(CryptoError::Authentication);
        }
        Ok(())
    }

    fn verify_pss(&self, message: &[u8], signature: &[u8], algorithm: HashAlg) -> Result<()> {
        let modulus_bits = self.modulus.bit_length();
        let em_bits = modulus_bits.checked_sub(1).ok_or(CryptoError::InvalidInput)?;
        let em_len = em_bits.div_ceil(8);
        let encoded = self.recover_signature(signature, em_len)?;
        let hash_len = algorithm.len();
        let salt_len = hash_len;
        if em_len < hash_len + salt_len + 2 {
            return Err(CryptoError::InvalidInput);
        }
        let unused_bits = 8 * em_len - em_bits;
        if encoded[em_len - 1] != 0xbc {
            return Err(CryptoError::Authentication);
        }
        let db_len = em_len - hash_len - 1;
        let masked_db = &encoded[..db_len];
        let hash_part = &encoded[db_len..em_len - 1];
        if unused_bits > 0 && masked_db[0] >> (8 - unused_bits) != 0 {
            return Err(CryptoError::Authentication);
        }
        let db_mask = algorithm.mgf1(hash_part, db_len);
        let mut db: Vec<u8> = masked_db.iter().zip(db_mask.iter()).map(|(byte, mask)| byte ^ mask).collect();
        if unused_bits > 0 {
            db[0] &= 0xff >> unused_bits;
        }
        let ps_len = db_len - salt_len - 1;
        if db[..ps_len].iter().any(|&byte| byte != 0) || db[ps_len] != 0x01 {
            return Err(CryptoError::Authentication);
        }
        let salt = &db[db_len - salt_len..];

        let message_hash = algorithm.digest(message);
        let mut m_prime = Vec::with_capacity(8 + hash_len + salt_len);
        m_prime.extend_from_slice(&[0u8; 8]);
        m_prime.extend_from_slice(&message_hash);
        m_prime.extend_from_slice(salt);
        let expected_hash = algorithm.digest(&m_prime);
        if expected_hash.as_slice() != hash_part {
            return Err(CryptoError::Authentication);
        }
        Ok(())
    }
}
