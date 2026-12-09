//! Linear webhooks: signature and workspace checks, then agent session events and issue
//! changes, handled in the background.

use super::{
    Api, Hook,
    cleanup::{issue_change, on_issue_change},
    on_pull_request,
    pin::admits,
    start::start_turn,
};
use crate::{
    config::trusts,
    session::{Outcome, Surface},
};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use std::sync::Arc;

/// The payload, when `Linear-Signature` is hex(HMAC-SHA256(secret, raw body)) and its
/// `webhookTimestamp` is within a minute of `now_ms`. A missing one is treated as a replay.
fn verify(secret: &str, body: &[u8], signature: &str, now_ms: u64) -> Option<Value> {
    if !crate::signature::hmac_sha256_hex_matches(secret, body, signature) {
        return None;
    }
    let payload: Value = serde_json::from_slice(body).ok()?;
    let ts = payload["webhookTimestamp"].as_u64()?;
    (now_ms.abs_diff(ts) <= 60_000).then_some(payload)
}

pub(super) async fn webhook(
    State(hook): State<Arc<Hook>>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let signature = headers
        .get("linear-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let api = &hook.linear.surface.api;
    let Some(payload) = verify(&api.cfg.webhook_secret, &body, signature, now_ms) else {
        return StatusCode::UNAUTHORIZED;
    };
    let event = payload["type"].as_str().unwrap_or_default();
    let org = payload["organizationId"].as_str();
    let pinned = api.pinned_id();
    if !admits(pinned.as_deref(), org) {
        tracing::warn!(
            "refused Linear webhook {event} from organization {} (pinned: {})",
            org.unwrap_or("none"),
            pinned.as_deref().unwrap_or("none")
        );
        return StatusCode::FORBIDDEN;
    }
    // Linear wants a 200 within 5 seconds; the work happens in the background.
    tokio::spawn(handle(hook, payload));
    StatusCode::OK
}

/// Runs only for webhooks `admits` let through, so issue changes in another workspace never
/// stop sessions or remove worktrees here.
async fn handle(hook: Arc<Hook>, p: Value) {
    let linear = &hook.linear;
    linear.instance().refresh();
    let api = &linear.surface.api;
    if let Some(change) = issue_change(&p) {
        on_issue_change(linear, change).await;
        return;
    }
    if p["type"] != "AgentSessionEvent" {
        return;
    }
    let Some(sid) = p["agentSession"]["id"].as_str() else {
        tracing::warn!(
            "ignored a Linear {} event without a session id",
            p["action"]
        );
        return;
    };
    // A session opened on a pull request in Linear's review has no issue; once it starts, its
    // record holds the issue the pull request belongs to.
    let issueless = p["agentSession"]["issue"].is_null();
    let recorded = issueless
        .then(|| on_pull_request::recorded_issue(&api.store, sid))
        .flatten();
    let issue = recorded.as_ref().unwrap_or(&p["agentSession"]["issue"]);
    let (prompt, request) = match p["action"].as_str() {
        Some("created") if linear.surface.opened_here(sid).await => {
            tracing::info!("[{sid}] linear created: opened by mothership, already started");
            return;
        }
        Some("prompted") if linear.surface.posted_here(&p).await => {
            tracing::info!("[{sid}] linear prompted: a reply from the CLI, already running");
            return;
        }
        Some(action @ ("created" | "prompted")) if !trusts(&api.cfg.trusted_users, &caller(&p)) => {
            refuse(api, sid, action, caller(&p)[0]).await;
            return;
        }
        // Even when recorded already: the issue's state is not this session's to move.
        Some("created") if issueless => {
            on_pull_request::open(linear, hook.find_pull_request.as_ref(), sid, &p).await;
            return;
        }
        Some("created") => {
            // A delegated session starts work on the issue. A mention may be just a question,
            // so the agent moves those issues itself when it starts work (see the prompt).
            if mention_request(&p).is_none()
                && let Some(issue_id) = issue["id"].as_str()
            {
                let (api, sid, issue_id) = (Arc::clone(api), sid.to_string(), issue_id.to_string());
                tokio::spawn(async move {
                    if let Err(e) = api.start_issue(&issue_id).await {
                        tracing::warn!("[{sid}] moving issue to started failed: {e:#}");
                    }
                });
            }
            (
                initial_prompt(&p),
                p["agentSession"]["comment"]["body"].as_str(),
            )
        }
        Some("prompted") if p["agentActivity"]["signal"] == "stop" => {
            if !linear.stop(sid, None) {
                linear
                    .surface
                    .finish(sid, Vec::new(), Outcome::Stopped(None))
                    .await;
            }
            return;
        }
        Some("prompted") if issue.is_null() => {
            let reason = "This session has no Linear issue and never started, so I can't \
                          continue it. Start a new one once its pull request links an issue.";
            unhandled(api, sid, reason).await;
            return;
        }
        Some("prompted") => {
            let body = p["agentActivity"]["content"]["body"].as_str();
            (body.unwrap_or_default().to_string(), body)
        }
        _ => {
            let reason = format!(
                "I don't handle agent session events of action {}.",
                p["action"]
            );
            unhandled(api, sid, &reason).await;
            return;
        }
    };
    tracing::info!("[{sid}] linear {} on {}", p["action"], issue["identifier"]);
    start_turn(linear, sid, issue, prompt, request).await;
}

/// Logs why the session's event starts nothing and tells the requester, so no event is dropped
/// unanswered.
pub(super) async fn unhandled(api: &Api, sid: &str, reason: &str) {
    tracing::warn!("[{sid}] not started: {reason}");
    let content = json!({ "type": "error", "body": reason });
    api.activity(sid, content, false).await;
}

/// Who called the agent, as their Linear user id and email: who delegated or mentioned it for
/// `created`, the reply's author for `prompted`. Linear leaves a session's creator unset when
/// automation or another agent started it.
fn caller(p: &Value) -> [Option<&str>; 2] {
    let (user, id) = if p["action"] == "created" {
        (
            &p["agentSession"]["creator"],
            &p["agentSession"]["creatorId"],
        )
    } else {
        (&p["agentActivity"]["user"], &p["agentActivity"]["userId"])
    };
    [user["id"].as_str().or(id.as_str()), user["email"].as_str()]
}

/// Answers someone `LINEAR_TRUSTED_USERS` does not list without starting anything, and without
/// saying who it lists. A refused reply in a running session leaves the turn running.
async fn refuse(api: &Api, sid: &str, action: &str, user: Option<&str>) {
    let user = user.unwrap_or("none");
    let body = if action == "created" {
        tracing::warn!("[{sid}] refused a session from Linear user {user}: not a trusted user");
        "This agent only works for its owner."
    } else {
        tracing::warn!("[{sid}] ignored a prompt from Linear user {user}: not a trusted user");
        "This agent only works for its owner, so it ignored that message."
    };
    let content = json!({ "type": "response", "body": body });
    api.activity(sid, content, false).await;
}

/// Linear's own `promptContext` (issue, comments, guidance) when present, else a minimal one.
fn initial_prompt(p: &Value) -> String {
    if let Some(ctx) = p["promptContext"].as_str() {
        return ctx.to_string();
    }
    let issue = &p["agentSession"]["issue"];
    let mut prompt = format!(
        "{}: {}\n\n{}",
        issue["identifier"].as_str().unwrap_or_default(),
        issue["title"].as_str().unwrap_or_default(),
        issue["description"].as_str().unwrap_or_default()
    );
    if let Some(comment) = mention_request(p) {
        prompt.push_str("\n\nRequest:\n");
        prompt.push_str(comment);
    }
    prompt
}

/// The @mention that started the session, if it was one. A delegated session also carries a
/// comment, Linear's own thread marker, which is not a request.
fn mention_request(p: &Value) -> Option<&str> {
    p["agentSession"]["comment"]["body"]
        .as_str()
        .filter(|c| !c.is_empty() && !c.contains("This thread is for an agent session"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    #[test]
    fn caller_is_the_session_creator_or_the_reply_author() {
        let created = json!({"action": "created", "agentSession": {
            "creatorId": "u1", "creator": {"id": "u1", "email": "a@x"}}});
        assert_eq!(caller(&created), [Some("u1"), Some("a@x")]);
        let by_id = json!({"action": "created", "agentSession": {"creatorId": "u1"}});
        assert_eq!(caller(&by_id), [Some("u1"), None]);
        let automation = json!({"action": "created", "agentSession": {"creator": null}});
        assert_eq!(caller(&automation), [None, None]);
        let prompted = json!({"action": "prompted",
            "agentSession": {"creator": {"id": "u1", "email": "a@x"}},
            "agentActivity": {"userId": "u2", "user": {"id": "u2", "email": "b@x"}}});
        assert_eq!(caller(&prompted), [Some("u2"), Some("b@x")]);
    }

    #[test]
    fn mention_is_told_apart_from_delegation() {
        let with = |body: &str| json!({"agentSession": {"comment": {"body": body}}});
        assert_eq!(mention_request(&with("@bot fix it")), Some("@bot fix it"));
        assert_eq!(
            mention_request(&with("This thread is for an agent session with Bot.")),
            None
        );
        assert_eq!(mention_request(&with("")), None);
        assert_eq!(mention_request(&json!({"agentSession": {}})), None);
    }

    #[test]
    fn mention_prompt_includes_request() {
        let p = json!({"agentSession":{"issue":{"identifier":"A-1","title":"T","description":"D"},"comment":{"body":"@bot fix it"}}});
        assert_eq!(initial_prompt(&p), "A-1: T\n\nD\n\nRequest:\n@bot fix it");
        let p = json!({"promptContext":"<issue/>","agentSession":{}});
        assert_eq!(initial_prompt(&p), "<issue/>");
    }
}
