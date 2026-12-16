//! 标准 base64：文档里的二进制（纹理字节）用文本存，不能写成数字数组。
//!
//! 只做标准字母表与 `=` 填充，不做 URL 变体、不忽略空白：写错一个字符就报
//! 错并指出位置，而不是悄悄解出半段字节。

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// 编码成标准 base64 文本，带 `=` 填充。
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = chunk.get(1).copied().map_or(0, u32::from);
        let third = chunk.get(2).copied().map_or(0, u32::from);
        let packed = (first << 16) | (second << 8) | third;
        text.push(char::from(ALPHABET[(packed >> 18) as usize & 0x3f]));
        text.push(char::from(ALPHABET[(packed >> 12) as usize & 0x3f]));
        text.push(if chunk.len() > 1 { char::from(ALPHABET[(packed >> 6) as usize & 0x3f]) } else { '=' });
        text.push(if chunk.len() > 2 { char::from(ALPHABET[packed as usize & 0x3f]) } else { '=' });
    }
    text
}

/// 解一段标准 base64；长度不是四的倍数、出现字母表外的字符或填充位置不对都报错。
///
/// # Errors
/// 长度不是四的倍数、字符不在字母表内、`=` 出现在非末组，或末组填充不合法。
pub fn decode(text: &str) -> Result<Vec<u8>, String> {
    let raw = text.as_bytes();
    if raw.len() % 4 != 0 {
        return Err(format!("base64 length {} is not a multiple of four", raw.len()));
    }
    let mut out = Vec::with_capacity(raw.len() / 4 * 3);
    for (index, chunk) in raw.chunks(4).enumerate() {
        let last = index + 1 == raw.len() / 4;
        let mut values = [0u32; 4];
        let mut padding = 0usize;
        for (slot, byte) in chunk.iter().enumerate() {
            if *byte == b'=' {
                // Padding is only allowed at the end of the last group.
                if !last || slot < 2 || slot + 1 - padding < 2 {
                    return Err(format!("base64 padding at byte {}", index * 4 + slot));
                }
                padding += 1;
                values[slot] = 0;
                continue;
            }
            if padding > 0 {
                return Err(format!("base64 data after padding at byte {}", index * 4 + slot));
            }
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                other => return Err(format!("base64 byte {} is not in the alphabet: {other}", index * 4 + slot)),
            };
            values[slot] = u32::from(value);
        }
        if padding > 2 {
            return Err(format!("base64 group {index} has too much padding"));
        }
        let packed = (values[0] << 18) | (values[1] << 12) | (values[2] << 6) | values[3];
        out.push((packed >> 16) as u8);
        if padding < 2 {
            out.push((packed >> 8) as u8);
        }
        if padding == 0 {
            out.push(packed as u8);
        }
    }
    Ok(out)
}

/// 让 `Vec<u8>` 字段在 JSON 里以 base64 文本出现。
pub mod bytes {
    use serde::Deserialize;
    use serde::de::Error as _;
    use serde::{Deserializer, Serializer};

    /// 写出 base64 文本。
    ///
    /// # Errors
    /// 序列化器拒绝了字符串。
    pub fn serialize<S: Serializer>(value: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&super::encode(value))
    }

    /// 读入 base64 文本；解不开就报错，不猜。
    ///
    /// # Errors
    /// 字符串不是标准 base64。
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        super::decode(&text).map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tail_length_round_trips() {
        for length in 0..=8 {
            let bytes: Vec<u8> = (0..length).map(|index| (index * 37) as u8).collect();
            let text = encode(&bytes);
            assert_eq!(text.len() % 4, 0);
            assert_eq!(decode(&text).expect("a round trip"), bytes, "length {length}");
        }
        assert_eq!(encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(decode("Zm9vYmFy").expect("a decode"), b"foobar");
        assert_eq!(encode(b"fo"), "Zm8=");
        assert_eq!(decode("Zm8=").expect("a decode"), b"fo");
    }

    #[test]
    fn a_bad_text_is_refused_instead_of_half_decoded() {
        assert!(decode("Zm9vYmF").expect_err("not a multiple of four").contains("multiple of four"));
        assert!(decode("Zm9v!mFy").expect_err("not in the alphabet").contains("alphabet"));
        assert!(decode("Z===").expect_err("too much padding").contains("padding"));
        assert!(decode("ZQ==ZA==").expect_err("padding before the end").contains("padding"));
        assert!(decode("=AAA").expect_err("padding first").contains("padding"));
    }
}
