use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Hashed API key record. Plaintext is never persisted after create.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsumerApiKey {
    pub id: String,
    /// Hex-encoded SHA-256 of the plaintext key.
    pub key_hash: String,
    /// Short prefix of the plaintext key for UI display (e.g. `pgw_a1b2`).
    #[serde(default)]
    pub prefix: String,
    pub created_at: String,
    #[serde(default)]
    pub revoked_at: Option<String>,
}

impl ConsumerApiKey {
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// API consumer identity used by `key-auth` / `acl`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Consumer {
    pub username: String,
    /// Legacy shared secret. Prefer `keys` for new credentials.
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub labels: std::collections::HashMap<String, String>,
    /// Owning workspace (`None` / omitted = global).
    #[serde(default)]
    pub tenant: Option<String>,
    /// Hashed API keys (plaintext only returned once on create).
    #[serde(default)]
    pub keys: Vec<ConsumerApiKey>,
}

/// SHA-256 hex digest of an API key.
pub fn hash_api_key(plaintext: &str) -> String {
    Sha256::digest(plaintext.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Lookup token stored in the consumer key index for hashed keys.
pub fn api_key_index_token(plaintext: &str) -> String {
    format!("sha256:{}", hash_api_key(plaintext))
}

/// Generate a new plaintext API key (`pgw_<uuid>`).
pub fn generate_api_key_plaintext() -> String {
    format!("pgw_{}", uuid::Uuid::new_v4().as_simple())
}

pub fn api_key_prefix(plaintext: &str) -> String {
    plaintext.chars().take(8).collect()
}
