use serde::{Deserialize, Serialize};

/// API consumer identity used by `key-auth` / `acl`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Consumer {
    pub username: String,
    /// Shared secret / API key presented by the client.
    pub api_key: String,
    #[serde(default)]
    pub labels: std::collections::HashMap<String, String>,
    /// Owning workspace (`None` / omitted = global).
    #[serde(default)]
    pub tenant: Option<String>,
}
