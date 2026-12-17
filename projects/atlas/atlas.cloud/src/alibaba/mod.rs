//! 阿里云首批服务的共享作者面：凭证、百分号编码与时间格式。
//!
//! 只承载短信与 OSS 共用的词汇：凭证、请求 ID 与结果三态。错误与结果类型复用
//! [`crate::tencent`] 的同名类型，服务语义留在 [`sms`] 与 [`oss`]。

use std::{
    fmt::{Debug, Display, Formatter},
    time::{SystemTime, UNIX_EPOCH},
};

pub mod oss;
pub mod sms;

pub use crate::tencent::{CloudError, CloudOutcome, RequestId};

/// AccessKeyId 的环境变量名。
const ACCESS_KEY_ID_ENV: &str = "ALIBABA_CLOUD_ACCESS_KEY_ID";
/// AccessKeySecret 的环境变量名。
const ACCESS_KEY_SECRET_ENV: &str = "ALIBABA_CLOUD_ACCESS_KEY_SECRET";

/// 阿里云访问凭证。
///
/// 字段私有，只能经 [`Credentials::new`] 或 [`Credentials::from_env`] 注入；手写的
/// [`Debug`] 把两段都替换成 `"[redacted]"`。
#[derive(Clone)]
pub struct Credentials {
    access_key_id: String,
    access_key_secret: String,
}

impl Credentials {
    /// 用显式凭证构造。
    pub fn new(access_key_id: impl Into<String>, access_key_secret: impl Into<String>) -> Self {
        Self { access_key_id: access_key_id.into(), access_key_secret: access_key_secret.into() }
    }

    /// 从 `ALIBABA_CLOUD_ACCESS_KEY_ID` 与 `ALIBABA_CLOUD_ACCESS_KEY_SECRET` 读取凭证。
    pub fn from_env() -> Result<Self, CloudError> {
        Ok(Self { access_key_id: read_env(ACCESS_KEY_ID_ENV)?, access_key_secret: read_env(ACCESS_KEY_SECRET_ENV)? })
    }

    /// 返回 AccessKeyId。
    pub fn access_key_id(&self) -> &str {
        &self.access_key_id
    }

    /// 返回 AccessKeySecret，只供本 crate 内部的签名计算使用。
    pub(crate) fn access_key_secret(&self) -> &str {
        &self.access_key_secret
    }
}

impl Debug for Credentials {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Credentials")
            .field("access_key_id", &"[redacted]")
            .field("access_key_secret", &"[redacted]")
            .finish()
    }
}

impl Display for Credentials {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("阿里云凭证([redacted])")
    }
}

fn read_env(name: &'static str) -> Result<String, CloudError> {
    std::env::var(name).ok().filter(|value| !value.trim().is_empty()).ok_or_else(|| CloudError::InvalidConfig(name.to_string()))
}

/// 百分号编码使用的大写十六进制字符表。
const UPPER_HEX: &[u8; 16] = b"0123456789ABCDEF";

/// RFC 3986 百分号编码：仅保留 unreserved 集合。
pub(crate) fn percent_encode(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(*byte as char),
            other => {
                encoded.push('%');
                encoded.push(UPPER_HEX[(other >> 4) as usize] as char);
                encoded.push(UPPER_HEX[(other & 0x0f) as usize] as char);
            }
        }
    }
    encoded
}

/// 当前的 Unix 秒。
pub(crate) fn now_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or_default()
}

/// 当前的 Unix 纳秒。
pub(crate) fn now_nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_nanos()).unwrap_or_default()
}

/// Unix 秒 → UTC 公历分解（Howard Hinnant 算法）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 { shifted } else { shifted - 146_096 } / 146_097;
    let doe = (shifted - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn time_parts(seconds: u64) -> (i64, u32, u32, u32, u32, u32, usize) {
    let days = (seconds / 86_400) as i64;
    let remainder = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let weekday = (days + 4).rem_euclid(7) as usize;
    let (hour, minute, second) = ((remainder / 3600) as u32, ((remainder % 3600) / 60) as u32, (remainder % 60) as u32);
    (year, month, day, hour, minute, second, weekday)
}

/// ISO 8601 UTC 时间，例如 `2023-11-14T22:13:20Z`。
pub(crate) fn iso8601_utc(seconds: u64) -> String {
    let (year, month, day, hour, minute, second, _) = time_parts(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// HTTP 日期（RFC 1123），例如 `Tue, 14 Nov 2023 22:13:20 GMT`。
pub(crate) fn http_date(seconds: u64) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (year, month, day, hour, minute, second, weekday) = time_parts(seconds);
    format!("{}, {day:02} {} {year:04} {hour:02}:{minute:02}:{second:02} GMT", WEEKDAYS[weekday], MONTHS[(month - 1) as usize])
}
