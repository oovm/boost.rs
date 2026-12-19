//! The ACME directory document: the server's URL table.

use data_text_json::JsonValueNode;

use super::{
    error::{AcmeError, AcmeResult},
    json,
};

/// Let's Encrypt production directory.
pub const LETS_ENCRYPT_PRODUCTION: &str = "https://acme-v02.api.letsencrypt.org/directory";
/// Let's Encrypt staging directory.
pub const LETS_ENCRYPT_STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

/// The URL table every ACME server publishes at its directory endpoint (RFC 8555 §6.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directory {
    /// `newNonce` — endpoint for fresh replay nonces.
    pub new_nonce: String,
    /// `newAccount` — account creation endpoint.
    pub new_account: String,
    /// `newOrder` — order creation endpoint.
    pub new_order: String,
    /// `revokeCert` — certificate revocation endpoint.
    pub revoke_cert: String,
    /// `keyChange`, when the server advertises one.
    pub key_change: Option<String>,
    /// The terms-of-service URL, when the server requires agreement.
    pub terms_of_service: Option<String>,
    /// Whether the server requires an external account binding.
    pub external_account_required: bool,
}

fn required<'a>(document: &'a JsonValueNode, key: &str) -> AcmeResult<&'a str> {
    document.get(key).and_then(JsonValueNode::as_str).ok_or_else(|| AcmeError::protocol(format!("directory is missing `{key}`")))
}

/// Parse the JSON directory document returned by a `GET` on the directory URL.
pub fn parse_directory(body: &[u8]) -> AcmeResult<Directory> {
    let document = json::parse(body, "directory")?;
    let meta = document.get("meta");
    let terms_of_service = meta
        .and_then(|meta| {
            meta.get("terms_of_service").and_then(JsonValueNode::as_str).or_else(|| meta.get("termsOfService").and_then(JsonValueNode::as_str))
        })
        .map(str::to_owned);
    Ok(Directory {
        new_nonce: required(&document, "newNonce")?.to_owned(),
        new_account: required(&document, "newAccount")?.to_owned(),
        new_order: required(&document, "newOrder")?.to_owned(),
        revoke_cert: required(&document, "revokeCert")?.to_owned(),
        key_change: document.get("keyChange").and_then(JsonValueNode::as_str).map(str::to_owned),
        terms_of_service,
        external_account_required: meta.and_then(|meta| meta.get("externalAccountRequired")).and_then(JsonValueNode::as_bool).unwrap_or(false),
    })
}
