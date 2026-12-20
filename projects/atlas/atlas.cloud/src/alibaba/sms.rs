//! 阿里云短信 `SendSms`（Dysmsapi `2017-05-25`，RPC 风格 HMAC-SHA1 签名）。
//!
//! 签名串按阿里云公开的 RPC 规范组装：参数名按字典序排序并百分号编码组成规范查询串，
//! `StringToSign = "GET&%2F&" + percentEncode(规范查询串)`，密钥为 `AccessKeySecret + "&"`，
//! HMAC-SHA1 后 Base64。`Client::signature` 是纯函数，固定参数即可在不联网的情况下单测。

use std::collections::BTreeMap;

use boost_crypto::{encoding::base64_encode, mac::hmac_sha1};
use boost_net::{
    Url,
    http::{HttpTransport, Method, Request, Transport},
};
use data_model::{DataObject, DataValue};

use super::{CloudError, Credentials, RequestId, iso8601_utc, now_nanos, now_seconds, percent_encode};

/// 短信服务端点。
const ENDPOINT: &str = "https://dysmsapi.aliyuncs.com/";
/// 接口名。
const ACTION: &str = "SendSms";
/// 接口版本。
const VERSION: &str = "2017-05-25";

/// 短信模板：模板代码与命名参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    /// 模板代码，例如 `SMS_123456789`。
    pub code: String,
    /// 模板变量（名值对），序列化为 `TemplateParam` JSON 对象。
    pub params: Vec<(String, String)>,
}

impl Template {
    /// 用模板代码构造空参数模板。
    pub fn new(code: impl Into<String>) -> Self {
        Self { code: code.into(), params: Vec::new() }
    }

    /// 追加一个命名变量。
    pub fn param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.params.push((name.into(), value.into()));
        self
    }
}

/// 一条待发送的短信。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendSms {
    /// 接收号码列表。
    pub phones: Vec<String>,
    /// 已审核通过的签名名称。
    pub sign_name: String,
    /// 模板与变量。
    pub template: Template,
}

/// 单次 `SendSms` 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmsOutcome {
    /// 服务端受理成功。
    Sent {
        /// 回执 ID `BizId`。
        biz_id: String,
        /// 厂商请求 ID。
        request_id: RequestId,
    },
    /// 服务端明确拒绝。
    Rejected {
        /// 厂商错误码。
        code: String,
        /// 厂商错误描述。
        message: String,
        /// 厂商请求 ID；网关类错误可能没有。
        request_id: Option<RequestId>,
    },
    /// 请求已送达但结果无法判定，调用方不得自动重试。
    Indeterminate {
        /// 无法判定的原因。
        reason: String,
        /// 厂商请求 ID；传输阶段失败时通常没有。
        request_id: Option<RequestId>,
    },
}

/// 短信客户端。
///
/// 默认单次发送，不内建重试。凭证与地域在构造时固定。
pub struct Client {
    credentials: Credentials,
    region: String,
    transport: Box<dyn Transport + Send + Sync>,
}

impl Client {
    /// 用凭证与地域构造客户端。
    pub fn new(credentials: Credentials, region: impl Into<String>) -> Self {
        Self { credentials, region: region.into(), transport: Box::new(HttpTransport::new()) }
    }

    /// 替换底层传输。
    pub fn with_transport(mut self, transport: Box<dyn Transport + Send + Sync>) -> Self {
        self.transport = transport;
        self
    }

    /// 计算 RPC 风格签名。
    ///
    /// 纯函数：只依赖传入参数与凭证，不读时钟、不联网；参数按名排序。
    pub fn signature(&self, params: &BTreeMap<String, String>) -> String {
        let canonical = canonical_query(params);
        let string_to_sign = format!("GET&%2F&{}", percent_encode(&canonical));
        let key = format!("{}&", self.credentials.access_key_secret());
        base64_encode(&hmac_sha1(key.as_bytes(), string_to_sign.as_bytes()).expect("HMAC 接受任意长度密钥"))
    }

    /// 发送一条短信，单次调用，不重试。
    pub fn send(&self, message: &SendSms) -> Result<SmsOutcome, CloudError> {
        let timestamp = now_seconds();
        let mut params = BTreeMap::new();
        params.insert("AccessKeyId".to_string(), self.credentials.access_key_id().to_string());
        params.insert("Action".to_string(), ACTION.to_string());
        params.insert("Format".to_string(), "JSON".to_string());
        params.insert("PhoneNumbers".to_string(), message.phones.join(","));
        params.insert("RegionId".to_string(), self.region.clone());
        params.insert("SignName".to_string(), message.sign_name.clone());
        params.insert("SignatureMethod".to_string(), "HMAC-SHA1".to_string());
        params.insert("SignatureNonce".to_string(), format!("{}-{}", now_nanos(), std::process::id()));
        params.insert("SignatureVersion".to_string(), "1.0".to_string());
        params.insert("TemplateCode".to_string(), message.template.code.clone());
        if !message.template.params.is_empty() {
            let mut variables = DataObject::new();
            for (name, value) in &message.template.params {
                variables.insert(name.clone(), DataValue::String(value.clone()));
            }
            let encoded = data_text_json::data::to_json_string(&DataValue::Object(variables)).expect("短信模板参数可序列化");
            params.insert("TemplateParam".to_string(), encoded);
        }
        params.insert("Timestamp".to_string(), iso8601_utc(timestamp));
        params.insert("Version".to_string(), VERSION.to_string());
        let signature = self.signature(&params);
        params.insert("Signature".to_string(), signature);
        let query = canonical_query(&params);
        let url = Url::parse(&format!("{ENDPOINT}?{query}")).map_err(|error| CloudError::Transport(error.to_string()))?;
        let request = Request::new(Method::Get, url);
        let response = self.transport.send(&request).map_err(crate::error::map_transport_error)?;
        interpret_response(response.status, &response.body)
    }
}

/// 参数按字典序（`BTreeMap` 顺序）百分号编码成查询串。
fn canonical_query(params: &BTreeMap<String, String>) -> String {
    params
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// 把一次 HTTP 响应映射为短信结果。
///
/// 规则与腾讯云一致：非 2xx 或业务码非 `OK` 归为明确拒绝；2xx 但响应不是阿里云结构归为
/// 结果未知；成功响应必须同时具备 `BizId` 与 `RequestId`，否则 [`CloudError::Decode`]。
pub fn interpret_response(status: u16, body: &[u8]) -> Result<SmsOutcome, CloudError> {
    let parsed = std::str::from_utf8(body).ok().and_then(|text| data_text_json::data::parse_data(text).ok());
    let request_id = parsed
        .as_ref()
        .and_then(|value| value.get("RequestId"))
        .and_then(DataValue::as_str)
        .filter(|value| !value.is_empty())
        .map(RequestId::new);

    if !(200..300).contains(&status) {
        let code = parsed.as_ref().and_then(|value| value.get("Code")).and_then(DataValue::as_str).unwrap_or_default();
        if !code.is_empty() {
            let message = parsed.as_ref().and_then(|value| value.get("Message")).and_then(DataValue::as_str).unwrap_or_default();
            return Ok(SmsOutcome::Rejected { code: code.to_string(), message: message.to_string(), request_id });
        }
        return Err(CloudError::Rejected {
            status,
            code: format!("HTTP_{status}"),
            message: crate::error::body_snippet(body),
            request_id,
        });
    }

    let Some(parsed) = parsed else {
        return Ok(SmsOutcome::Indeterminate {
            reason: "HTTP 2xx 但响应体不是阿里云 API 响应，无法判定是否已发送".to_string(),
            request_id: None,
        });
    };
    let code = parsed.get("Code").and_then(DataValue::as_str).unwrap_or_default();
    if code != "OK" {
        let message = parsed.get("Message").and_then(DataValue::as_str).unwrap_or_default();
        return Ok(SmsOutcome::Rejected { code: code.to_string(), message: message.to_string(), request_id });
    }
    let Some(biz_id) = parsed.get("BizId").and_then(DataValue::as_str).filter(|value| !value.is_empty()) else {
        return Err(CloudError::Decode("SendSms 成功响应缺少 BizId".to_string()));
    };
    let Some(request_id) = request_id else {
        return Err(CloudError::Decode("SendSms 成功响应缺少 RequestId".to_string()));
    };
    Ok(SmsOutcome::Sent { biz_id: biz_id.to_string(), request_id })
}
