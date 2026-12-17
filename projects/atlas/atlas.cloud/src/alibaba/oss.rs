//! 阿里云 OSS（对象存储）：V1 签名（`OSS AccessKeyId:Signature`）与 PUT / GET / HEAD / DELETE Object。
//!
//! 签名公式：`StringToSign = METHOD\nContent-MD5\nContent-Type\nDate\nCanonicalizedOSSHeaders + CanonicalizedResource`，
//! `CanonicalizedResource = /<bucket>/<key>`，`Signature = Base64(HMAC-SHA1(AccessKeySecret, StringToSign))`。
//! 本模块只发送 `Date` 头，不附加自定义 OSS 头，因此 `CanonicalizedOSSHeaders` 为空。

use std::fmt::{Display, Formatter};

use boost_crypto::{encoding::base64_encode, mac::hmac_sha1};
use boost_net::{
    Url,
    http::{Headers, HttpTransport, Method, Request, Transport},
};

use super::{CloudError, CloudOutcome, Credentials, RequestId, http_date, now_seconds, percent_encode};

/// 默认的 Content-Type（上传对象时写入并参与签名）。
pub const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";

/// OSS 对象的描述。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OssObject {
    /// 响应体；PUT / HEAD / DELETE 恒为空。
    pub body: Vec<u8>,
    /// `Content-Type` 头。
    pub content_type: Option<String>,
    /// `Content-Length` 头。
    pub content_length: Option<u64>,
    /// `ETag` 头，已去掉外层引号。
    pub etag: Option<String>,
}

/// OSS 单次调用结果。
pub type OssOutcome = CloudOutcome<OssObject>;

/// OSS 客户端。
///
/// 桶名按调用传入，AccessKey 与地域端点（例如 `oss-cn-hangzhou.aliyuncs.com`）在构造时固定；
/// 访问域名形如 `<bucket>.<endpoint>`。
pub struct Client {
    credentials: Credentials,
    endpoint: String,
    transport: Box<dyn Transport + Send + Sync>,
}

impl Client {
    /// 用凭证与地域端点构造客户端。
    pub fn new(credentials: Credentials, endpoint: impl Into<String>) -> Self {
        Self { credentials, endpoint: endpoint.into(), transport: Box::new(HttpTransport::new()) }
    }

    /// 替换底层传输。
    pub fn with_transport(mut self, transport: Box<dyn Transport + Send + Sync>) -> Self {
        self.transport = transport;
        self
    }

    /// 计算 V1 签名（Base64）。
    ///
    /// 纯函数：只依赖入参与凭证，不读时钟、不联网。
    pub fn signature(&self, method: &str, content_type: &str, date: &str, bucket: &str, key: &str) -> String {
        let resource = format!("/{bucket}/{}", key.trim_start_matches('/'));
        let string_to_sign = format!("{}\n\n{content_type}\n{date}\n{resource}", method.to_ascii_uppercase());
        base64_encode(
            &hmac_sha1(self.credentials.access_key_secret().as_bytes(), string_to_sign.as_bytes())
                .expect("HMAC 接受任意长度密钥"),
        )
    }

    /// 组装完整的 `Authorization` 头。
    pub fn authorization(&self, method: &str, content_type: &str, date: &str, bucket: &str, key: &str) -> String {
        format!(
            "OSS {}:{}",
            self.credentials.access_key_id(),
            self.signature(method, content_type, date, bucket, key)
        )
    }

    /// 上传（覆盖写）一个对象。
    pub fn put_object(&self, bucket: &str, key: &str, body: &[u8]) -> Result<OssOutcome, CloudError> {
        self.execute(bucket, Method::Put, key, body, DEFAULT_CONTENT_TYPE)
    }

    /// 读取一个对象的内容。
    pub fn get_object(&self, bucket: &str, key: &str) -> Result<OssOutcome, CloudError> {
        self.execute(bucket, Method::Get, key, &[], "")
    }

    /// 读取对象元数据，不下载内容。
    pub fn head_object(&self, bucket: &str, key: &str) -> Result<OssOutcome, CloudError> {
        self.execute(bucket, Method::Head, key, &[], "")
    }

    /// 删除一个对象。
    pub fn delete_object(&self, bucket: &str, key: &str) -> Result<OssOutcome, CloudError> {
        self.execute(bucket, Method::Delete, key, &[], "")
    }

    fn execute(
        &self,
        bucket: &str,
        method: Method,
        key: &str,
        body: &[u8],
        content_type: &str,
    ) -> Result<OssOutcome, CloudError> {
        let date = http_date(now_seconds());
        let authorization = self.authorization(method.as_str(), content_type, &date, bucket, key);
        let url = Url::parse(&format!("https://{}{}", self.host(bucket), object_path(key)))
            .map_err(|error| CloudError::Transport(error.to_string()))?;
        let mut request = Request::new(method, url)
            .with_header("authorization", authorization)
            .with_header("date", date)
            .with_body(body.to_vec());
        if !content_type.is_empty() {
            request.set_header("content-type", content_type);
        }
        let response = self.transport.send(&request).map_err(crate::error::map_transport_error)?;
        interpret_response(response.status, &response.headers, &response.body)
    }

    /// 访问域名。
    fn host(&self, bucket: &str) -> String {
        format!("{bucket}.{}", self.endpoint)
    }
}

impl Display for Client {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "OSS({})", self.endpoint)
    }
}

/// 把一次 HTTP 响应映射为 OSS 结果。
///
/// 请求 ID 取 `x-oss-request-id` 头；非 2xx 归为明确拒绝，`code` 由状态派生为 `HTTP_<status>`；
/// 2xx 缺少请求 ID 时返回 [`CloudError::Decode`]，不伪造成功。
pub fn interpret_response(status: u16, headers: &Headers, body: &[u8]) -> Result<OssOutcome, CloudError> {
    let request_id = headers.get("x-oss-request-id").filter(|value| !value.is_empty()).map(RequestId::new);
    if !(200..300).contains(&status) {
        return Ok(CloudOutcome::Rejected { code: format!("HTTP_{status}"), message: crate::error::body_snippet(body), request_id });
    }
    let Some(request_id) = request_id else {
        return Err(CloudError::Decode("OSS 响应缺少 x-oss-request-id，无法归属".to_string()));
    };
    let object = OssObject {
        body: body.to_vec(),
        content_type: headers.get("content-type").map(ToString::to_string),
        content_length: headers.get("content-length").and_then(|value| value.parse::<u64>().ok()),
        etag: headers.get("etag").map(|value| value.trim_matches('"').to_string()),
    };
    Ok(CloudOutcome::Succeeded { value: object, request_id })
}

/// 对象键 → 请求行 URI 路径，保留 `/` 分隔，其余字节百分号编码。
fn object_path(key: &str) -> String {
    let mut path = String::with_capacity(key.len() + 1);
    path.push('/');
    for segment in key.trim_start_matches('/').split('/') {
        if segment.is_empty() {
            continue;
        }
        if path.len() > 1 {
            path.push('/');
        }
        path.push_str(&percent_encode(segment));
    }
    path
}
