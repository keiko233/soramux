//! Multi-cluster federation transport (docs/architecture/multi-cluster-mesh.md).
//!
//! - [`PeerIdentity`] / [`PeerPublicKey`]: the daemon's persisted Ed25519 identity, its
//!   fingerprint (a valid `ClusterId`) and its self-signed X.509 certificate.
//! - [`PeerListener`]: the opt-in HTTPS listener (`--peer-listen`) with mandatory TLS 1.3 mTLS;
//!   requests are tagged [`crate::TransportKind::PeerFederation`] + [`PeerTlsIdentity`].
//! - [`PeerClient`]: pinned-key HTTP/2 client (ConnectRPC unary + streaming) and WebSocket
//!   dialer (`/ws/pty`), signing every request with `x-soramux-peer-*` headers ([`auth`]).
//!
//! Nothing here is opened unless federation is configured, so the default daemon keeps zero
//! TCP ports.

pub mod auth;
mod client;
mod identity;
mod listener;
mod tls;

pub use auth::{
    PEER_HEADER_PREFIX, PEER_ID_HEADER, PEER_REPLAY_WINDOW_MS, PEER_SIG_HEADER, PEER_TS_HEADER,
    PeerAuthError, SignedPeerHeaders, sign_request, strip_peer_headers,
};
pub use client::{PeerBody, PeerClient, PeerWebSocket, validate_peer_endpoint};
pub use identity::{FINGERPRINT_PREFIX, PEER_IDENTITY_FILE, PeerIdentity, PeerPublicKey};
pub use listener::PeerListener;
pub use tls::PeerTlsIdentity;
