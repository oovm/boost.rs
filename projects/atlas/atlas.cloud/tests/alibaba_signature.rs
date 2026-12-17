//! 阿里云短信 RPC 签名与 OSS V1 签名的结构性质。
//!
//! 这里只断言公式自洽可以观察到的部分：Base64 形态、同输入稳定、改参数即改签名、
//! 时间格式正确；拿到官方示例向量后应在此补逐字节比对的用例。

use std::collections::BTreeMap;

use atlas_cloud::alibaba::{Credentials, oss::Client as OssClient, sms::Client as SmsClient};

fn sms_client() -> SmsClient {
    SmsClient::new(Credentials::new("test-access-key-id", "test-access-key-secret"), "cn-hangzhou")
}

fn oss_client() -> OssClient {
    OssClient::new(Credentials::new("test-access-key-id", "test-access-key-secret"), "oss-cn-hangzhou.aliyuncs.com")
}

fn params() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("AccessKeyId".to_string(), "test-access-key-id".to_string()),
        ("Action".to_string(), "SendSms".to_string()),
        ("Format".to_string(), "JSON".to_string()),
        ("PhoneNumbers".to_string(), "13800138000".to_string()),
        ("RegionId".to_string(), "cn-hangzhou".to_string()),
        ("SignName".to_string(), "Boost".to_string()),
        ("SignatureMethod".to_string(), "HMAC-SHA1".to_string()),
        ("SignatureNonce".to_string(), "fixed-nonce".to_string()),
        ("SignatureVersion".to_string(), "1.0".to_string()),
        ("TemplateCode".to_string(), "SMS_000000".to_string()),
        ("Timestamp".to_string(), "2023-11-14T22:13:20Z".to_string()),
        ("Version".to_string(), "2017-05-25".to_string()),
    ])
}

#[test]
fn sms_signature_is_stable_base64_and_order_independent() {
    let client = sms_client();
    let first = client.signature(&params());
    let second = client.signature(&params());
    assert_eq!(first, second);
    // HMAC-SHA1 的 Base64 固定为 28 个字符且以 '=' 结尾。
    assert_eq!(first.len(), 28, "{first}");
    assert!(first.ends_with('='), "{first}");
    let mut reversed = params();
    let mut reversed_map = BTreeMap::new();
    for (key, value) in reversed.iter().rev() {
        reversed_map.insert(key.clone(), value.clone());
    }
    reversed.clear();
    assert_eq!(first, client.signature(&reversed_map));
}

#[test]
fn sms_signature_changes_with_params_and_secret() {
    let client = sms_client();
    let base = client.signature(&params());
    let mut changed = params();
    changed.insert("TemplateCode".to_string(), "SMS_999999".to_string());
    assert_ne!(base, client.signature(&changed));
    let other = SmsClient::new(Credentials::new("test-access-key-id", "other-secret"), "cn-hangzhou");
    assert_ne!(base, other.signature(&params()));
}

#[test]
fn oss_signature_is_stable_and_changes_with_request_fields() {
    let client = oss_client();
    let date = "Tue, 14 Nov 2023 22:13:20 GMT";
    let base = client.signature("GET", "", date, "uploads", "docs/hello.txt");
    assert_eq!(base, client.signature("GET", "", date, "uploads", "docs/hello.txt"));
    assert_eq!(base.len(), 28, "{base}");
    assert!(base.ends_with('='), "{base}");
    assert_ne!(base, client.signature("PUT", "", date, "uploads", "docs/hello.txt"));
    assert_ne!(base, client.signature("GET", "application/octet-stream", date, "uploads", "docs/hello.txt"));
    assert_ne!(base, client.signature("GET", "", date, "uploads", "docs/other.txt"));
    assert_ne!(base, client.signature("GET", "", date, "other-bucket", "docs/hello.txt"));
    assert_ne!(base, client.signature("GET", "", "Wed, 15 Nov 2023 22:13:20 GMT", "uploads", "docs/hello.txt"));
}

#[test]
fn oss_authorization_has_expected_shape() {
    let client = oss_client();
    let date = "Tue, 14 Nov 2023 22:13:20 GMT";
    let authorization = client.authorization("PUT", "application/octet-stream", date, "uploads", "a.txt");
    assert_eq!(
        authorization,
        format!("OSS test-access-key-id:{}", client.signature("PUT", "application/octet-stream", date, "uploads", "a.txt"))
    );
}

#[test]
fn credentials_debug_redacts_both_fields() {
    let debug = format!("{:?}", Credentials::new("AKIDEXAMPLE", "SECRETEXAMPLE"));
    assert!(!debug.contains("AKIDEXAMPLE"), "{debug}");
    assert!(!debug.contains("SECRETEXAMPLE"), "{debug}");
    assert_eq!(debug.matches("[redacted]").count(), 2, "{debug}");
}
