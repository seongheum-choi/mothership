//! Whether a Linear webhook is let in: its signature, its age and its workspace, and whether
//! the user who called the agent is trusted.

use super::{Api, Linear, api::pin::admits};
use crate::config::trusts;
use axum::http::StatusCode;
use serde_json::Value;

/// The payload, when `Linear-Signature` is hex(HMAC-SHA256(secret, raw body)) and its
/// `webhookTimestamp` is within a minute of `now_ms`. A missing one is treated as a replay.
fn verify(secret: &str, body: &[u8], signature: &str, now_ms: u64) -> Option<Value> {
    if !crate::shared::signature::hmac_sha256_hex_matches(secret, body, signature) {
        return None;
    }
    let payload: Value = serde_json::from_slice(body).ok()?;
    let ts = payload["webhookTimestamp"].as_u64()?;
    (now_ms.abs_diff(ts) <= 60_000).then_some(payload)
}

impl Api {
    /// The payload of a webhook signed with the app's secret within the last minute (see
    /// [`verify`]) and sent for the pinned workspace; otherwise the status that refuses it.
    fn admit(&self, body: &[u8], signature: &str, now_ms: u64) -> Result<Value, StatusCode> {
        let Some(payload) = verify(&self.cfg.webhook_secret, body, signature, now_ms) else {
            return Err(StatusCode::UNAUTHORIZED);
        };
        let event = payload["type"].as_str().unwrap_or_default();
        let org = payload["organizationId"].as_str();
        let pinned = self.workspace.id();
        if !admits(pinned.as_deref(), org) {
            tracing::warn!(
                "refused Linear webhook {event} from organization {} (pinned: {})",
                org.unwrap_or("none"),
                pinned.as_deref().unwrap_or("none")
            );
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(payload)
    }

    /// Whether `LINEAR_TRUSTED_USERS` lists `caller`, or lists no one.
    pub(super) fn trusts(&self, caller: &[Option<&str>]) -> bool {
        trusts(&self.cfg.trusted_users, caller)
    }
}

impl Linear {
    /// See [`Api::admit`].
    pub(super) fn admit(
        &self,
        body: &[u8],
        signature: &str,
        now_ms: u64,
    ) -> Result<Value, StatusCode> {
        self.api.admit(body, signature, now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature() {
        let body = br#"{"webhookTimestamp":1000000}"#;
        // python3 -c 'import hmac,hashlib;print(hmac.new(b"s",b"{\"webhookTimestamp\":1000000}",hashlib.sha256).hexdigest())'
        let sig = "2645a623818ff5efc2f7f75075285d3e6f4ef1825d34f77912c56416571211b4";
        assert!(verify("s", body, sig, 1_030_000).is_some());
        assert!(
            verify("s", body, sig, 1_070_000).is_none(),
            "stale timestamp"
        );
        assert!(verify("t", body, sig, 1_030_000).is_none(), "wrong secret");
        assert!(verify("s", body, "zz", 1_030_000).is_none(), "not hex");
    }
}
