//! COS / OSS 对象列举与删除：请求形状、签名参数与 XML 解析。

use std::sync::{Arc, Mutex};

use atlas_cloud::{
    alibaba::{
        Credentials as AlibabaCredentials,
        oss::{Client as OssClient, OssListing},
    },
    tencent::{
        CloudError, CloudOutcome, Credentials, Region,
        cos::{Client as CosClient, CosListing},
    },
};
use boost_net::{
    Url,
    http::{Headers, Request, Response, Transport},
};

#[derive(Debug, Clone)]
struct Recorded {
    method: String,
    url: String,
    authorization: String,
}

struct MockTransport {
    response: Response,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl Transport for MockTransport {
    fn send(&self, request: &Request) -> Result<Response, boost_net::NetError> {
        self.requests.lock().expect("lock requests").push(Recorded {
            method: request.method.as_str().to_owned(),
            url: request.url.to_string(),
            authorization: request.headers.get("authorization").unwrap_or("").to_owned(),
        });
        Ok(self.response.clone())
    }
}

fn mock_response(status: u16, headers: &[(&str, &str)], body: &str) -> Response {
    let mut collected = Headers::new();
    for (name, value) in headers {
        collected.set(*name, *value);
    }
    Response {
        url: Url::parse("https://example.test/").expect("url"),
        status,
        headers: collected,
        body: body.as_bytes().to_vec(),
        redirects: Vec::new(),
    }
}

fn cos_client(response: Response) -> (CosClient, Arc<Mutex<Vec<Recorded>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let transport = MockTransport { response, requests: Arc::clone(&requests) };
    let client = CosClient::new(
        Credentials::new("AKIDEXAMPLEEXAMPLEEXAMPLE", "SECRETKEYEXAMPLEEXAMPLE"),
        Region::ap_guangzhou(),
        "1250000000",
    )
    .with_transport(Box::new(transport));
    (client, requests)
}

fn oss_client(response: Response) -> (OssClient, Arc<Mutex<Vec<Recorded>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let transport = MockTransport { response, requests: Arc::clone(&requests) };
    let client = OssClient::new(
        AlibabaCredentials::new("test-access-key-id", "test-access-key-secret"),
        "oss-cn-hangzhou.aliyuncs.com",
    )
    .with_transport(Box::new(transport));
    (client, requests)
}

#[test]
fn cos_list_objects_signs_query_and_parses_listing() {
    let body = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult>
  <Name>uploads-1250000000</Name>
  <IsTruncated>false</IsTruncated>
  <Contents><Key>docs/a.txt</Key><Size>12</Size><ETag>"etag-a"</ETag></Contents>
  <Contents><Key>docs/b&amp;c.txt</Key><Size>34</Size><ETag>"etag-b"</ETag></Contents>
</ListBucketResult>"#;
    let response = mock_response(200, &[("x-cos-request-id", "req-cos-1")], body);
    let (client, requests) = cos_client(response);
    let outcome = client.list_objects("uploads", "docs/").expect("list");
    let CloudOutcome::Succeeded { value: CosListing { objects, truncated, next_token }, request_id } = outcome else {
        panic!("expected success, got {outcome:?}");
    };
    assert_eq!(request_id.as_str(), "req-cos-1");
    assert!(!truncated);
    assert!(next_token.is_none());
    assert_eq!(objects.len(), 2);
    assert_eq!(objects[0].key, "docs/a.txt");
    assert_eq!(objects[0].size, 12);
    assert_eq!(objects[0].etag.as_deref(), Some("etag-a"));
    assert_eq!(objects[1].key, "docs/b&c.txt");

    let recorded = requests.lock().expect("lock requests").clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, "GET");
    assert!(recorded[0].url.contains("/?list-type=2&prefix=docs%2F"), "{}", recorded[0].url);
    assert!(recorded[0].authorization.contains("q-url-param-list=list-type;prefix"), "{}", recorded[0].authorization);
    assert!(recorded[0].authorization.contains("q-signature="), "{}", recorded[0].authorization);
}

#[test]
fn cos_delete_object_uses_delete_and_accepts_empty_body() {
    let response = mock_response(204, &[("x-cos-request-id", "req-cos-del")], "");
    let (client, requests) = cos_client(response);
    let outcome = client.delete_object("uploads", "docs/a.txt").expect("delete");
    assert!(matches!(outcome, CloudOutcome::Succeeded { .. }), "{outcome:?}");
    let recorded = requests.lock().expect("lock requests").clone();
    assert_eq!(recorded[0].method, "DELETE");
    assert!(recorded[0].url.ends_with("/docs/a.txt"), "{}", recorded[0].url);
}

#[test]
fn cos_listing_rejects_and_missing_request_id() {
    let rejected = mock_response(403, &[("x-cos-request-id", "req-cos-deny")], "<Error>denied</Error>");
    let (client, _) = cos_client(rejected);
    let outcome = client.list_objects("uploads", "").expect("list");
    match outcome {
        CloudOutcome::Rejected { code, request_id, .. } => {
            assert_eq!(code, "HTTP_403");
            assert_eq!(request_id.expect("request id").as_str(), "req-cos-deny");
        }
        other => panic!("expected rejected, got {other:?}"),
    }
    let missing = mock_response(200, &[], "<ListBucketResult></ListBucketResult>");
    let (client, _) = cos_client(missing);
    let error = client.list_objects("uploads", "").expect_err("missing request id");
    assert!(matches!(error, CloudError::Decode(_)), "{error:?}");
}

#[test]
fn oss_list_objects_parses_listing_and_marker() {
    let body = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult>
  <Name>uploads</Name>
  <IsTruncated>true</IsTruncated>
  <NextMarker>docs/b.txt</NextMarker>
  <Contents><Key>docs/a.txt</Key><Size>12</Size><ETag>"etag-a"</ETag></Contents>
  <Contents><Key>docs/b.txt</Key><Size>34</Size><ETag>"etag-b"</ETag></Contents>
</ListBucketResult>"#;
    let response = mock_response(200, &[("x-oss-request-id", "req-oss-1")], body);
    let (client, requests) = oss_client(response);
    let outcome = client.list_objects("uploads", "docs/", "").expect("list");
    let CloudOutcome::Succeeded { value: OssListing { objects, truncated, next_marker }, request_id } = outcome else {
        panic!("expected success, got {outcome:?}");
    };
    assert_eq!(request_id.as_str(), "req-oss-1");
    assert!(truncated);
    assert_eq!(next_marker.as_deref(), Some("docs/b.txt"));
    assert_eq!(objects.len(), 2);
    assert_eq!(objects[0].key, "docs/a.txt");
    assert_eq!(objects[0].etag.as_deref(), Some("etag-a"));
    assert_eq!(objects[1].size, 34);

    let recorded = requests.lock().expect("lock requests").clone();
    assert_eq!(recorded[0].method, "GET");
    assert!(recorded[0].url.contains("max-keys=1000&prefix=docs%2F"), "{}", recorded[0].url);
    assert!(recorded[0].authorization.starts_with("OSS test-access-key-id:"), "{}", recorded[0].authorization);

    let _ = client.list_objects("uploads", "docs/", "docs/b.txt").expect("list page");
    let recorded = requests.lock().expect("lock requests").clone();
    assert!(recorded[1].url.contains("marker=docs%2Fb.txt"), "{}", recorded[1].url);
}

#[test]
fn oss_listing_rejects_with_status_code() {
    let response = mock_response(404, &[], "NoSuchBucket");
    let (client, _) = oss_client(response);
    let outcome = client.list_objects("uploads", "", "").expect("list");
    match outcome {
        CloudOutcome::Rejected { code, message, request_id } => {
            assert_eq!(code, "HTTP_404");
            assert!(message.contains("NoSuchBucket"), "{message}");
            assert!(request_id.is_none());
        }
        other => panic!("expected rejected, got {other:?}"),
    }
}
