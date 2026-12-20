//! Boost 自有 UUID 类型。

#![warn(missing_docs)]

use std::{
    fmt::{self, Debug, Display, Formatter},
    time::{SystemTime, UNIX_EPOCH},
};

/// UUID 解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// 128 位 UUID（大端字节序）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Uuid([u8; 16]);

impl Uuid {
    /// 全零 UUID。
    pub const fn nil() -> Self {
        Self([0u8; 16])
    }

    /// 从 16 字节构造。
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// 从切片构造，长度必须为 16。
    pub fn from_slice(bytes: &[u8]) -> Result<Self, Error> {
        let array: [u8; 16] = bytes.try_into().map_err(|_| Error::new("invalid UUID length"))?;
        Ok(Self(array))
    }

    /// 底层 16 字节视图。
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// 是否为全零 UUID。
    pub fn is_nil(&self) -> bool {
        self.0 == [0u8; 16]
    }

    /// 版本号（高 4 位，RFC 4122/9562）。
    pub fn get_version_num(&self) -> usize {
        usize::from(self.0[6] >> 4)
    }

    /// 解析干格式、带连字符、花括号或 `urn:uuid:` 前缀的 UUID 文本。
    pub fn parse_str(text: &str) -> Result<Self, Error> {
        let mut trimmed = text.trim();
        if let Some(rest) = trimmed.strip_prefix("urn:uuid:") {
            trimmed = rest;
        }
        let trimmed = trimmed.strip_prefix('{').and_then(|rest| rest.strip_suffix('}')).unwrap_or(trimmed);
        let mut hex = [0u8; 32];
        let mut count = 0usize;
        for byte in trimmed.bytes() {
            if byte == b'-' {
                continue;
            }
            let nibble = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err(Error::new("invalid UUID character")),
            };
            if count >= 32 {
                return Err(Error::new("invalid UUID length"));
            }
            hex[count] = nibble;
            count += 1;
        }
        if count != 32 {
            return Err(Error::new("invalid UUID length"));
        }
        let mut bytes = [0u8; 16];
        for index in 0..16 {
            bytes[index] = (hex[index * 2] << 4) | hex[index * 2 + 1];
        }
        Ok(Self(bytes))
    }

    /// 生成随机 UUID v4。
    pub fn new_v4() -> Self {
        let mut bytes = [0u8; 16];
        fill_random(&mut bytes);
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Self(bytes)
    }

    /// 生成按时间排序的 UUID v7（RFC 9562）。
    pub fn now_v7() -> Self {
        let millis = SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_millis() as u64).unwrap_or(0);
        let mut bytes = [0u8; 16];
        fill_random(&mut bytes);
        bytes[0..6].copy_from_slice(&millis.to_be_bytes()[2..8]);
        bytes[6] = (bytes[6] & 0x0f) | 0x70;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Self(bytes)
    }

    /// 连字符格式视图。
    pub const fn hyphenated(&self) -> Hyphenated {
        Hyphenated(*self)
    }
}

/// 连字符格式 UUID 展示包装。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hyphenated(Uuid);

impl Display for Hyphenated {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.0, f)
    }
}

fn fill_random(bytes: &mut [u8]) {
    let mut secure = boost_random::Secure::system();
    secure.fill(bytes).expect("host entropy unavailable for UUID generation");
}

impl Display for Uuid {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let bytes = &self.0;
        write!(
            f,
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3],
            bytes[4],
            bytes[5],
            bytes[6],
            bytes[7],
            bytes[8],
            bytes[9],
            bytes[10],
            bytes[11],
            bytes[12],
            bytes[13],
            bytes[14],
            bytes[15]
        )
    }
}

impl Debug for Uuid {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(self, f)
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Uuid {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Uuid {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse_str(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "data-model")]
impl data_model::ToData for Uuid {
    fn to_data(&self) -> data_model::DataValue {
        data_model::DataValue::String(self.to_string())
    }
}

#[cfg(feature = "data-model")]
impl data_model::FromData for Uuid {
    fn from_data(value: &data_model::DataValue) -> Result<Self, data_model::DataError> {
        let text = value.as_str().ok_or_else(|| {
            data_model::DataError::new(format!("expected string for uuid, found {}", value.kind()))
        })?;
        Self::parse_str(text).map_err(|error| data_model::DataError::new(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_formats_and_formats_hyphenated() {
        let text = "018f4c2a-7b3d-7c5e-9a10-0123456789ab";
        let parsed = Uuid::parse_str(text).expect("parse");
        assert_eq!(parsed.to_string(), text);
        assert_eq!(parsed.get_version_num(), 7);
        assert_eq!(Uuid::parse_str("018f4c2a7b3d7c5e9a100123456789ab").expect("simple"), parsed);
        assert_eq!(Uuid::parse_str(&format!("{{{text}}}")).expect("braced"), parsed);
        assert_eq!(Uuid::parse_str(&format!("urn:uuid:{text}")).expect("urn"), parsed);
        assert_eq!(parsed.hyphenated().to_string(), text);
        assert!(Uuid::parse_str("not-a-uuid").is_err());
        assert!(Uuid::nil().is_nil());
    }

    #[test]
    fn generates_v4_and_v7() {
        let v4 = Uuid::new_v4();
        assert_eq!(v4.get_version_num(), 4);
        assert_eq!(v4.as_bytes()[8] & 0xc0, 0x80);
        let v7 = Uuid::now_v7();
        assert_eq!(v7.get_version_num(), 7);
        assert!(!v7.is_nil());
    }
}
