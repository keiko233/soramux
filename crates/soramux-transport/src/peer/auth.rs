//! Signed peer identity headers (docs/architecture/multi-cluster-mesh.md#transport-security).
//!
//! Every request one daemon sends to another carries:
//!
//! | Header              | Value                                                   |
//! | :------------------ | :------------------------------------------------------ |
//! | `x-soramux-peer-id` | the sender's cluster id                                 |
//! | `x-soramux-peer-ts` | sender wall clock, Unix milliseconds                    |
//! | `x-soramux-peer-sig`| base64url Ed25519 signature over the canonical request |
//!
//! The canonical request binds the method, path + query, the `x-cluster-id` routing header, the
//! peer id and the timestamp. A receiver accepts it only inside a ±60 s replay window, only with
//! the key it registered for that peer id, and only when that key also authenticated the mTLS
//! connection. Client-supplied `x-soramux-peer-*` headers are always stripped by gateways
//! ([`strip_peer_headers`]) before a daemon inserts its own.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Uri};

use super::identity::{PeerIdentity, PeerPublicKey};

/// Sender cluster id header.
pub const PEER_ID_HEADER: &str = "x-soramux-peer-id";
/// Sender timestamp header (Unix ms).
pub const PEER_TS_HEADER: &str = "x-soramux-peer-ts";
/// Signature header.
pub const PEER_SIG_HEADER: &str = "x-soramux-peer-sig";
/// Prefix shared by every peer identity header.
pub const PEER_HEADER_PREFIX: &str = "x-soramux-peer-";
/// Routing header covered by the signature.
pub const CLUSTER_ID_HEADER: &str = "x-cluster-id";
/// Maximum accepted clock difference between signer and verifier.
pub const PEER_REPLAY_WINDOW_MS: i64 = 60_000;

/// Domain separator of the canonical request.
const SIGNATURE_DOMAIN: &str = "soramux-peer-v1";

/// Why a peer identity header set was rejected. Messages never echo header values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PeerAuthError {
    /// No peer identity headers at all.
    #[error("peer identity headers are missing")]
    Missing,
    /// Some but not all headers, duplicates, or unparsable values.
    #[error("peer identity headers are malformed: {0}")]
    Malformed(&'static str),
    /// The timestamp is outside the replay window.
    #[error("peer request timestamp is outside the {PEER_REPLAY_WINDOW_MS} ms replay window")]
    Expired,
    /// The signature does not verify with the peer's registered key.
    #[error("peer request signature is invalid")]
    BadSignature,
}

/// The parsed (not yet verified) identity headers of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedPeerHeaders {
    /// Claimed sender cluster id.
    pub peer_id: String,
    /// Claimed signing time (Unix ms).
    pub timestamp_ms: i64,
    signature: Vec<u8>,
}

/// The canonical byte string a peer signs.
fn canonical(
    method: &Method,
    uri: &Uri,
    cluster_header: &str,
    peer_id: &str,
    timestamp_ms: i64,
) -> Vec<u8> {
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    format!("{SIGNATURE_DOMAIN}\n{method}\n{path}\n{cluster_header}\n{peer_id}\n{timestamp_ms}")
        .into_bytes()
}

/// The single `x-cluster-id` value of `headers` (empty when absent or not ASCII).
#[must_use]
pub fn cluster_header(headers: &HeaderMap) -> &str {
    headers
        .get(CLUSTER_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

/// Removes every `x-soramux-peer-*` header (client-supplied identity must never pass a gateway).
pub fn strip_peer_headers(headers: &mut HeaderMap) {
    let spoofable: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with(PEER_HEADER_PREFIX))
        .cloned()
        .collect();
    for name in spoofable {
        headers.remove(name);
    }
}

/// Strips any existing peer headers, then signs the request as `peer_id`.
///
/// The `x-cluster-id` header must already hold its final value.
pub fn sign_request(
    identity: &PeerIdentity,
    peer_id: &str,
    method: &Method,
    uri: &Uri,
    headers: &mut HeaderMap,
    now_ms: i64,
) {
    strip_peer_headers(headers);
    let message = canonical(method, uri, cluster_header(headers), peer_id, now_ms);
    let signature = URL_SAFE_NO_PAD.encode(identity.sign(&message));
    for (name, value) in [
        (PEER_ID_HEADER, peer_id.to_owned()),
        (PEER_TS_HEADER, now_ms.to_string()),
        (PEER_SIG_HEADER, signature),
    ] {
        // Cluster ids are `[A-Za-z0-9._:-]`, timestamps digits, signatures base64url: always
        // valid header values. A failure would only drop the header and fail verification.
        if let Ok(value) = HeaderValue::try_from(value) {
            headers.insert(HeaderName::from_static(name), value);
        }
    }
}

fn single<'a>(
    headers: &'a HeaderMap,
    name: &'static str,
) -> Result<Option<&'a str>, PeerAuthError> {
    let mut values = headers.get_all(name).iter();
    let (first, extra) = (values.next(), values.next());
    if extra.is_some() {
        return Err(PeerAuthError::Malformed("duplicate peer identity header"));
    }
    first
        .map(|v| {
            v.to_str()
                .map_err(|_| PeerAuthError::Malformed("non-ASCII peer identity header"))
        })
        .transpose()
}

impl SignedPeerHeaders {
    /// Parses the peer identity headers of a request.
    ///
    /// # Errors
    /// [`PeerAuthError::Missing`] when none is present, [`PeerAuthError::Malformed`] for a
    /// partial, duplicated or unparsable set.
    pub fn from_headers(headers: &HeaderMap) -> Result<Self, PeerAuthError> {
        let id = single(headers, PEER_ID_HEADER)?;
        let ts = single(headers, PEER_TS_HEADER)?;
        let sig = single(headers, PEER_SIG_HEADER)?;
        let (id, ts, sig) = match (id, ts, sig) {
            (None, None, None) => return Err(PeerAuthError::Missing),
            (Some(id), Some(ts), Some(sig)) => (id, ts, sig),
            _ => return Err(PeerAuthError::Malformed("incomplete peer identity headers")),
        };
        if id.is_empty() {
            return Err(PeerAuthError::Malformed("empty peer id"));
        }
        let timestamp_ms = ts
            .parse::<i64>()
            .map_err(|_| PeerAuthError::Malformed("timestamp is not an integer"))?;
        let signature = URL_SAFE_NO_PAD
            .decode(sig)
            .map_err(|_| PeerAuthError::Malformed("signature is not base64url"))?;
        Ok(Self {
            peer_id: id.to_owned(),
            timestamp_ms,
            signature,
        })
    }

    /// Verifies the signature with `key` and the replay window against `now_ms`.
    ///
    /// # Errors
    /// [`PeerAuthError::Expired`] or [`PeerAuthError::BadSignature`].
    pub fn verify(
        &self,
        key: &PeerPublicKey,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        now_ms: i64,
    ) -> Result<(), PeerAuthError> {
        if now_ms.abs_diff(self.timestamp_ms) > PEER_REPLAY_WINDOW_MS.unsigned_abs() {
            return Err(PeerAuthError::Expired);
        }
        let message = canonical(
            method,
            uri,
            cluster_header(headers),
            &self.peer_id,
            self.timestamp_ms,
        );
        if key.verify(&message, &self.signature) {
            Ok(())
        } else {
            Err(PeerAuthError::BadSignature)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(identity: &PeerIdentity, now: i64) -> (Method, Uri, HeaderMap) {
        let method = Method::POST;
        let uri: Uri = "/soramux.v1.ClusterService/Ping".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(CLUSTER_ID_HEADER, HeaderValue::from_static("cluster-b"));
        headers.insert(PEER_ID_HEADER, HeaderValue::from_static("spoofed"));
        sign_request(identity, "cluster-a", &method, &uri, &mut headers, now);
        (method, uri, headers)
    }

    #[test]
    fn verifies_and_rejects_tampering_and_replay() {
        let a = PeerIdentity::generate().unwrap();
        let other = PeerIdentity::generate().unwrap();
        let now = 1_800_000_000_000;
        let (method, uri, headers) = signed(&a, now);
        let parsed = SignedPeerHeaders::from_headers(&headers).unwrap();
        assert_eq!(
            parsed.peer_id, "cluster-a",
            "pre-existing peer headers are replaced"
        );
        let key = a.public_key();
        assert_eq!(
            parsed.verify(&key, &method, &uri, &headers, now + 1_000),
            Ok(())
        );
        assert_eq!(
            parsed.verify(&other.public_key(), &method, &uri, &headers, now),
            Err(PeerAuthError::BadSignature)
        );
        assert_eq!(
            parsed.verify(&key, &Method::GET, &uri, &headers, now),
            Err(PeerAuthError::BadSignature)
        );
        let mut rerouted = headers.clone();
        rerouted.insert(CLUSTER_ID_HEADER, HeaderValue::from_static("cluster-c"));
        assert_eq!(
            parsed.verify(&key, &method, &uri, &rerouted, now),
            Err(PeerAuthError::BadSignature)
        );
        assert_eq!(
            parsed.verify(
                &key,
                &method,
                &uri,
                &headers,
                now + PEER_REPLAY_WINDOW_MS + 1
            ),
            Err(PeerAuthError::Expired)
        );
    }

    #[test]
    fn parsing_rejects_partial_and_duplicate_sets() {
        let mut headers = HeaderMap::new();
        assert_eq!(
            SignedPeerHeaders::from_headers(&headers),
            Err(PeerAuthError::Missing)
        );
        headers.insert(PEER_ID_HEADER, HeaderValue::from_static("a"));
        assert!(matches!(
            SignedPeerHeaders::from_headers(&headers),
            Err(PeerAuthError::Malformed(_))
        ));
        let a = PeerIdentity::generate().unwrap();
        let (_, _, mut headers) = signed(&a, 1);
        headers.append(PEER_ID_HEADER, HeaderValue::from_static("b"));
        assert!(matches!(
            SignedPeerHeaders::from_headers(&headers),
            Err(PeerAuthError::Malformed(_))
        ));
        strip_peer_headers(&mut headers);
        assert_eq!(
            SignedPeerHeaders::from_headers(&headers),
            Err(PeerAuthError::Missing)
        );
        assert_eq!(cluster_header(&headers), "cluster-b");
    }
}
