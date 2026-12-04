//! The workspace's single source of rustls [`CryptoProvider`]s (ADR 0013).
//!
//! Every TLS surface uses `aws-lc-rs` with hybrid post-quantum key exchange
//! (`X25519MLKEM768`, FIPS 203 ML-KEM-768 combined with X25519):
//!
//! - [`peer_crypto_provider`] for federation mTLS, whose key-exchange groups are fixed by a
//!   [`PeerPqPolicy`] (prefer hybrid PQ with an `X25519` fallback, or require it).
//! - [`webpki_crypto_provider`] for public `WebPKI` HTTPS clients (ACP Registry, quota probes),
//!   which prefers `X25519MLKEM768` but always keeps the classical groups so servers without PQ
//!   TLS keep working.
//!
//! Construct providers here instead of calling `rustls::crypto::*::default_provider()` at call
//! sites, so the key-exchange policy lives in one audited place.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::crypto::{CryptoProvider, SupportedKxGroup};

/// Federation mTLS key-exchange policy (`soramuxd --peer-pq-policy`, `SORAMUXD_PEER_PQ_POLICY`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PeerPqPolicy {
    /// Offer `[X25519MLKEM768, X25519]`: two upgraded daemons always negotiate the hybrid PQ
    /// group, while a classical-only peer can still complete the handshake (rolling upgrades).
    #[default]
    Preferred,
    /// Offer only `X25519MLKEM768`: peers that cannot negotiate hybrid ML-KEM are rejected
    /// during the TLS handshake.
    Required,
}

impl PeerPqPolicy {
    /// The configuration spelling (`preferred` / `required`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preferred => "preferred",
            Self::Required => "required",
        }
    }

    /// Key-exchange groups offered (client) / accepted (server), most preferred first.
    fn kx_groups(self) -> Vec<&'static dyn SupportedKxGroup> {
        match self {
            Self::Preferred => vec![kx_group::X25519MLKEM768, kx_group::X25519],
            Self::Required => vec![kx_group::X25519MLKEM768],
        }
    }
}

impl fmt::Display for PeerPqPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An unrecognized [`PeerPqPolicy`] spelling.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown peer PQ policy `{0}` (expected `preferred` or `required`)")]
pub struct ParsePeerPqPolicyError(String);

impl FromStr for PeerPqPolicy {
    type Err = ParsePeerPqPolicyError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "preferred" => Ok(Self::Preferred),
            "required" => Ok(Self::Required),
            _ => Err(ParsePeerPqPolicyError(value.to_owned())),
        }
    }
}

/// The `aws-lc-rs` provider for federation mTLS, restricted to `policy`'s key-exchange groups.
#[must_use]
pub fn peer_crypto_provider(policy: PeerPqPolicy) -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        kx_groups: policy.kx_groups(),
        ..aws_lc_rs::default_provider()
    })
}

/// The `aws-lc-rs` provider for public `WebPKI` HTTPS clients: `X25519MLKEM768` first, then the
/// classical `X25519`, `SECP256R1` and `SECP384R1` fallbacks (always kept for public servers).
#[must_use]
pub fn webpki_crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        kx_groups: vec![
            kx_group::X25519MLKEM768,
            kx_group::X25519,
            kx_group::SECP256R1,
            kx_group::SECP384R1,
        ],
        ..aws_lc_rs::default_provider()
    })
}

#[cfg(test)]
mod tests {
    use rustls::NamedGroup;

    use super::*;

    fn groups(provider: &CryptoProvider) -> Vec<NamedGroup> {
        provider.kx_groups.iter().map(|g| g.name()).collect()
    }

    #[test]
    fn peer_policy_groups() {
        assert_eq!(PeerPqPolicy::default(), PeerPqPolicy::Preferred);
        assert_eq!(
            groups(&peer_crypto_provider(PeerPqPolicy::Preferred)),
            [NamedGroup::X25519MLKEM768, NamedGroup::X25519]
        );
        assert_eq!(
            groups(&peer_crypto_provider(PeerPqPolicy::Required)),
            [NamedGroup::X25519MLKEM768]
        );
    }

    #[test]
    fn webpki_prefers_pq_with_classical_fallback() {
        assert_eq!(
            groups(&webpki_crypto_provider()),
            [
                NamedGroup::X25519MLKEM768,
                NamedGroup::X25519,
                NamedGroup::secp256r1,
                NamedGroup::secp384r1,
            ]
        );
    }

    #[test]
    fn policy_parses() {
        assert_eq!(
            "preferred".parse::<PeerPqPolicy>(),
            Ok(PeerPqPolicy::Preferred)
        );
        assert_eq!(
            " Required ".parse::<PeerPqPolicy>(),
            Ok(PeerPqPolicy::Required)
        );
        assert!("off".parse::<PeerPqPolicy>().is_err());
        assert_eq!(PeerPqPolicy::Required.to_string(), "required");
    }
}
