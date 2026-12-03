//! The OAuth tokens `state.json` keeps: Linear's and the GitHub App user's.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
}

/// What `state.json` keeps of the GitHub App login. Expiry times are Unix seconds; `None` never
/// expires (an app with token expiration turned off).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct UserTokens {
    pub access_token: String,
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub refresh_token: String,
}
