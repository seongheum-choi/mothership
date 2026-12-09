//! Zulip conversations through an outgoing-webhook bot: an @mention in a channel or a
//! direct message starts or continues a conversation, one per topic (or DM group).

mod api;
mod conversation;
mod surface;

use crate::{
    config::{Config, Live, ZulipConfig, trusts},
    session::{Registry, choice},
    signature,
    store::Store,
};
use api::{Client, Destination};
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use conversation::{conversation, strip_mention, topic_context};
use serde_json::{Value, json};
use std::{fmt::Write as _, path::PathBuf, sync::Arc};

const RECEIVED: &str = "eyes";
const ANSWERED: &str = "check";
const CONTEXT_MESSAGES: u32 = 50;

/// The Zulip surface: its settings and the HTTP client it posts with, and what its turns read
/// of the instance's settings and state.
pub struct Zulip {
    cfg: ZulipConfig,
    http: reqwest::Client,
    /// `<home>/zulip-workspaces`, where each conversation's scratch directory is.
    workspaces: PathBuf,
    agent_name: String,
    /// `CHAT_PERMISSION_MODE`, the permission mode chat turns run in.
    permission_mode: String,
    /// The repositories chat may read, as last reloaded.
    live: Arc<Live>,
    store: Arc<Store>,
}

impl Zulip {
    pub fn new(
        cfg: ZulipConfig,
        http: reqwest::Client,
        instance: &Config,
        live: Arc<Live>,
        store: Arc<Store>,
    ) -> Self {
        Self {
            cfg,
            http,
            workspaces: instance.home.join("zulip-workspaces"),
            agent_name: instance.agent_name.clone(),
            permission_mode: instance.agent.chat_permission_mode.clone(),
            live,
            store,
        }
    }

    fn client(&self) -> Client<'_> {
        Client {
            http: &self.http,
            cfg: &self.cfg,
        }
    }
}

/// What a Zulip message reaches of the instance; the composition root (`app/`) builds it.
pub struct Hook {
    pub zulip: Arc<Registry<Zulip>>,
    /// The conversations, for their title, cursor and directives.
    pub store: Arc<Store>,
    /// Picks up changes to the repository list before a message is routed.
    pub refresh: Box<dyn Fn() + Send + Sync>,
    pub submit: Submit,
}

/// Hands a prompt to its conversation's worker ([`Registry::submit`]), which still takes the
/// whole instance for the turns it starts.
pub type Submit = Box<dyn Fn(&str, String, Ticket) + Send + Sync>;

pub struct Ticket {
    message_id: u64,
    dest: Destination,
}

pub fn routes<S: Clone + Send + Sync + 'static>(hook: Hook) -> Router<S> {
    Router::new()
        .route("/zulip-webhook", post(webhook))
        .with_state(Arc::new(hook))
}

async fn webhook(State(hook): State<Arc<Hook>>, Json(p): Json<Value>) -> (StatusCode, Json<Value>) {
    let ok = (
        StatusCode::OK,
        Json(json!({ "response_not_required": true })),
    );
    let cfg = &hook.zulip.surface.cfg;
    let token = p["token"].as_str().unwrap_or_default();
    if !signature::constant_time_eq(token.as_bytes(), cfg.webhook_token.as_bytes()) {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    let trigger = p["trigger"].as_str().unwrap_or_default();
    if !matches!(trigger, "mention" | "direct_message" | "private_message")
        || p["message"]["id"].as_u64().is_none()
    {
        return ok;
    }
    tokio::spawn(handle(hook, p));
    ok
}

async fn handle(hook: Arc<Hook>, p: Value) {
    (hook.refresh)();
    let message = &p["message"];
    let Some(message_id) = message["id"].as_u64() else {
        return;
    };
    let (key, dest, location) = conversation(message);
    tracing::info!("[{key}] zulip message {message_id}");
    let client = hook.zulip.surface.client();
    if !trusts(
        &client.cfg.trusted_emails,
        &[message["sender_email"].as_str()],
    ) {
        tracing::warn!(
            "[{key}] refused a message from Zulip user {}: not a trusted sender",
            message["sender_id"]
        );
        let reply = "This agent only works for its owner.";
        if let Err(e) = client.post_message(&dest, reply).await {
            tracing::warn!("[{key}] zulip refusal failed: {e:#}");
        }
        return;
    }
    if let Err(e) = client.react(message_id, RECEIVED, true).await {
        tracing::warn!("[{key}] zulip reaction failed: {e:#}");
    }

    let mut prompt = String::new();
    if let Destination::Stream { topic, .. } = &dest
        && let Some(channel) = message["display_recipient"].as_str()
    {
        let cursor = hook
            .store
            .read(|s| s.sessions.get(&key).and_then(|r| r.cursor));
        match client
            .topic_messages(channel, topic, CONTEXT_MESSAGES)
            .await
        {
            Ok(messages) => prompt.push_str(&topic_context(
                &messages,
                message_id,
                cursor,
                &client.cfg.bot_email,
            )),
            Err(e) => tracing::warn!("[{key}] zulip topic context failed: {e:#}"),
        }
    }
    let text = strip_mention(
        p["data"]
            .as_str()
            .or(message["content"].as_str())
            .unwrap_or_default(),
    );
    let _ = write!(
        prompt,
        "From {} ({}):\n{text}",
        message["sender_full_name"].as_str().unwrap_or_default(),
        message["sender_email"].as_str().unwrap_or_default(),
    );
    hook.store.update(|s| {
        let rec = s.sessions.entry(key.clone()).or_default();
        rec.title = location;
        rec.cursor = Some(message_id);
    });
    if let Err(problem) = choice::record(&hook.store, &key, text) {
        tracing::warn!("[{key}] {problem}");
        let refused = async {
            client.post_message(&dest, &problem).await?;
            client.react(message_id, RECEIVED, false).await
        };
        if let Err(e) = refused.await {
            tracing::warn!("[{key}] zulip refusal failed: {e:#}");
        }
        return;
    }
    (hook.submit)(&key, prompt, Ticket { message_id, dest });
}
