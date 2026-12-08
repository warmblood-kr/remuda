//! Public routing metadata for a paired Browser profile.

use std::net::SocketAddr;

/// Gateway route acknowledged by a standby and returned by the pinned issuer.
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorGateway {
    pub address: SocketAddr,
    pub public_key: [u8; 32],
    pub expires_at: u64,
    #[serde(default)]
    pub terminal_input: bool,
    #[serde(default)]
    pub documents: bool,
}

/// Persisted routing metadata contains no client private key.
pub struct PairedProfile {
    pub address: SocketAddr,
    pub issuer: String,
    pub issuer_key: [u8; 32],
    pub standby: Option<OperatorGateway>,
    pub standby_fingerprint: Option<String>,
}
