//! base64url, JWK thumbprints, and ES256 JWS construction for ACME requests.

use boost_crypto::{ecdsa::p256::SigningKey, encoding::base64url_encode, hash::sha256};

use super::{
    error::{AcmeError, AcmeResult},
    json,
};

/// base64url without padding, as required by RFC 8555 §6.3.
pub fn b64url(bytes: &[u8]) -> String {
    base64url_encode(bytes)
}

/// The SHA-256 JWK thumbprint of an already canonical JWK string (RFC 8555 §8.1, RFC 7638).
pub fn jwk_thumbprint(canonical_jwk: &str) -> String {
    b64url(&sha256(canonical_jwk.as_bytes()))
}

/// The ES256 account key used for JWS signatures and dns-01 key authorizations.
///
/// The key stores its scalar so it stays cheap to clone across retries and
/// bounded polling loops; the signing key object is derived per signature.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountKey {
    scalar: [u8; 32],
}

impl core::fmt::Debug for AccountKey {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.debug_struct("AccountKey").field("thumbprint", &self.thumbprint()).finish()
    }
}

impl AccountKey {
    /// Generate a fresh P-256 account key from the host CSPRNG.
    pub fn generate() -> AcmeResult<Self> {
        SigningKey::generate()
            .map(|signing| Self { scalar: signing.to_bytes() })
            .map_err(|error| AcmeError::invalid_argument(error.to_string()))
    }

    /// Adopt an existing P-256 scalar (32 big-endian bytes).
    pub fn from_bytes(bytes: &[u8]) -> AcmeResult<Self> {
        SigningKey::from_bytes(bytes)
            .map(|signing| Self { scalar: signing.to_bytes() })
            .map_err(|error| AcmeError::invalid_argument(error.to_string()))
    }

    /// Export the P-256 scalar (32 big-endian bytes) for product-side key storage.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.scalar
    }

    fn signing_key(&self) -> SigningKey {
        SigningKey::from_bytes(&self.scalar).expect("a validated scalar stays valid")
    }

    /// The JWK object with only the required members `crv`, `kty`, `x`, `y`.
    fn jwk_json(&self) -> String {
        let point = self.signing_key().verifying_key().to_sec1_bytes();
        json::json_object(&[
            ("crv", json::json_string("P-256")),
            ("kty", json::json_string("EC")),
            ("x", json::json_string(&b64url(&point[1..33]))),
            ("y", json::json_string(&b64url(&point[33..65]))),
        ])
    }

    /// The canonical JWK used for the thumbprint: required members only, lexicographic order.
    pub fn canonical_jwk(&self) -> String {
        self.jwk_json()
    }

    /// The account key fingerprint: `base64url(SHA-256(canonical JWK))`.
    pub fn thumbprint(&self) -> String {
        jwk_thumbprint(&self.canonical_jwk())
    }

    /// The key authorization string `token '.' thumbprint` for one challenge token.
    pub fn key_authorization(&self, token: &str) -> String {
        format!("{token}.{}", self.thumbprint())
    }
}

/// How a JWS identifies the ACME account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountRef {
    /// Self-certify with the embedded JWK, used before the account exists.
    Jwk,
    /// Reference the created account by its URL.
    Kid(String),
}

/// Build the flattened JWS JSON document for one ACME request.
///
/// `payload_json` is the raw JSON body, or the empty string for a POST-as-GET.
pub fn build_jws(key: &AccountKey, account: &AccountRef, url: &str, nonce: &str, payload_json: &str) -> AcmeResult<String> {
    let mut protected_members = alloc::vec![("alg", json::json_string("ES256")), ("aud", json::json_string(url)),];
    match account {
        AccountRef::Jwk => protected_members.push(("jwk", key.jwk_json())),
        AccountRef::Kid(kid) => protected_members.push(("kid", json::json_string(kid))),
    }
    protected_members.push(("nonce", json::json_string(nonce)));
    protected_members.push(("url", json::json_string(url)));

    let protected = b64url(json::json_object(&protected_members).as_bytes());
    let payload = b64url(payload_json.as_bytes());
    let signature = key.signing_key().sign_fixed(format!("{protected}.{payload}").as_bytes());

    Ok(json::json_object(&[
        ("payload", json::json_string(&payload)),
        ("protected", json::json_string(&protected)),
        ("signature", json::json_string(&b64url(&signature))),
    ]))
}
