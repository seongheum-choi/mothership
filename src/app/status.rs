//! `/status`: whether the instance is busy or draining, its running turns, the runner and
//! model defaults in effect and the CLIs it cannot find, for callers on this machine only.

use super::App;
use crate::{session::Activity, shared::Runner};
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use std::net::SocketAddr;

/// Headers a tunnel or proxy adds to every request it forwards: ngrok, Tailscale serve and
/// Funnel, and Cloudflare all set `X-Forwarded-For`; the rest catch proxies set up otherwise.
const FORWARDED: [&str; 5] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "cf-connecting-ip",
    "tailscale-funnel-request",
];

impl App {
    /// `/status`'s answer to `peer`, a caller on this machine only.
    pub(super) fn status(
        &self,
        peer: SocketAddr,
        headers: &HeaderMap,
    ) -> Result<Json<Value>, StatusCode> {
        if !local(peer, headers) {
            return Err(StatusCode::NOT_FOUND);
        }
        // One look at `.env` and `repos.json` for the whole response; the reads below follow it.
        self.instance.refresh();
        let models = self.instance.models();
        let limits = self.instance.claude_limits();
        let until = limits
            .until()
            .filter(|_| models.runner == Runner::Claude && self.instance.codex_installed());
        Ok(Json(json!({
            "status": if self.busy() { "busy" } else { "idle" },
            // Also tells `contrib/deploy.sh` that this binary handles SIGUSR1 rather than dying of it.
            "draining": self.instance.draining(),
            "sessions": self.sessions(),
            // Set by `contrib/deploy.sh`, so a deploy can tell the new binary answers.
            "commit": option_env!("MOTHERSHIP_COMMIT"),
            "runner": if until.is_some() { Runner::Codex } else { models.runner },
            "claude_limited_until": until,
            "claude_accounts": limits.status(),
            // Read by `contrib/swap-binary.sh`, which warns after a deploy while this is not empty.
            "missing_bins": self.instance.missing_bins().into_iter().map(|(key, _)| key).collect::<Vec<_>>(),
            "model": models.model,
            "fallback_model": models.fallback_model,
            "effort": models.effort,
        })))
    }

    /// Each running turn: where it works, how long it has run, how long its agent has been quiet
    /// and the background tasks it still runs. It names no session id and no Zulip workspace, whose
    /// name is a topic or the people in a DM, in case a proxy [`local`] does not know reaches it; a
    /// Linear one is the issue identifier.
    fn sessions(&self) -> Vec<Value> {
        let now = crate::store::now_secs();
        let linear = self.linear.activities().into_iter().map(|a| ("linear", a));
        let zulip = self.zulip.iter().flat_map(|z| z.activities()).map(|a| {
            (
                "zulip",
                Activity {
                    workspace: None,
                    ..a
                },
            )
        });
        linear
            .chain(zulip)
            .map(|(surface, a)| {
                json!({
                    "surface": surface,
                    "workspace": a.workspace,
                    "turn_secs": now.saturating_sub(a.started),
                    "quiet_secs": now.saturating_sub(a.last_event),
                    "background_tasks": a.background,
                })
            })
            .collect()
    }
}

/// Whether a request comes straight from this machine. A tunnel connects from loopback too, so
/// the peer alone cannot tell; the headers it adds do.
fn local(peer: SocketAddr, headers: &HeaderMap) -> bool {
    peer.ip().to_canonical().is_loopback() && !FORWARDED.iter().any(|h| headers.contains_key(*h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(name: &'static str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert(name, "203.0.113.7".parse().unwrap());
        map
    }

    #[test]
    fn answers_loopback_without_proxy_headers() {
        let none = HeaderMap::new();
        assert!(local("127.0.0.1:5000".parse().unwrap(), &none));
        assert!(local("[::1]:5000".parse().unwrap(), &none));
        assert!(local("[::ffff:127.0.0.1]:5000".parse().unwrap(), &none));
    }

    #[test]
    fn refuses_other_hosts_and_tunnels() {
        let loopback = "127.0.0.1:5000".parse().unwrap();
        assert!(!local(
            "192.168.1.10:5000".parse().unwrap(),
            &HeaderMap::new()
        ));
        for name in FORWARDED {
            assert!(!local(loopback, &with(name)), "{name}");
        }
    }
}
