//! Linear agent sessions: each issue the agent is delegated or mentioned on gets a worktree,
//! and the agent's work shows up as agent activities in the session.

mod activity;
mod api;
mod cleanup;
mod control;
mod create;
mod issue;
mod launch;
mod mcp;
mod oauth;
mod on_pull_request;
mod pin;
mod pr;
mod prerouting;
mod review_sessions;
mod routing;
mod start;
mod thread;
mod webhook;
mod worktree;

pub use api::Api;
pub use create::Opening;
pub use mcp::config as mcp_config;
pub use review_sessions::ReviewSessions;
pub use start::release;

use crate::{
    app::App,
    config::{Config, Live},
    session::{Outcome, Place, Surface, Update, choice},
};
use activity::{prefixed, thought, tool_activity};
use anyhow::Result;
use axum::{
    Router,
    routing::{any, get, post},
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub struct Linear {
    /// GraphQL, the OAuth token and the pinned workspace; shared with the OAuth and MCP routes.
    pub api: Arc<Api>,
    /// The instance's settings: its home, agent name, prompts, review and host runs.
    cfg: Arc<Config>,
    /// The repository list sessions are routed to, as last reloaded.
    live: Arc<Live>,
    /// The reply wrappers' directories, which the agent must be able to read.
    bin_dirs: Vec<PathBuf>,
    /// Held while mothership opens a session itself, until the session is recorded.
    opening: tokio::sync::Mutex<()>,
    /// Comments `mothership session reply` posted, until Linear's webhook for them comes.
    posted_replies: tokio::sync::Mutex<HashSet<String>>,
    /// Pull requests each session's running turn has mentioned so far.
    turn_prs: Mutex<HashMap<String, Vec<pr::PullRequest>>>,
}

impl Linear {
    /// The surface on `api`, with no session being opened, no reply posted and no pull
    /// request mentioned yet; its turns read `cfg` and `live` and may read `bin_dirs`.
    pub fn new(api: Api, cfg: Arc<Config>, live: Arc<Live>, bin_dirs: Vec<PathBuf>) -> Self {
        Self {
            api: Arc::new(api),
            cfg,
            live,
            bin_dirs,
            opening: tokio::sync::Mutex::default(),
            posted_replies: tokio::sync::Mutex::default(),
            turn_prs: Mutex::default(),
        }
    }
}

/// The webhook routes, which still take the instance, and the install and MCP proxy routes,
/// which get only `api`.
pub fn routes(api: Arc<Api>) -> Router<Arc<App>> {
    let api_routes = Router::new()
        .route("/oauth/authorize", get(oauth::authorize))
        .route("/callback", get(oauth::callback))
        .route(mcp::PATH, any(mcp::proxy))
        .with_state(api);
    Router::new()
        .route("/linear-webhook", post(webhook::webhook))
        .route("/webhook", post(webhook::webhook)) // legacy path some Linear apps are configured with
        .merge(api_routes)
}

impl Surface for Linear {
    type Ticket = ();

    fn hold(&self, key: &str, text: &str) -> bool {
        self.api.store.update(|s| {
            let rec = s.sessions.entry(key.to_string()).or_default();
            start::hold(&mut rec.held, text.to_string());
        });
        true
    }

    async fn place(&self, key: &str) -> Result<Place> {
        self.turn_place(key).await
    }

    async fn update(&self, key: &str, update: Update) {
        let (content, ephemeral) = match update {
            Update::Waiting(wait) => return self.show_wait(key, &wait).await,
            Update::Working => {
                self.start_turn(key);
                (thought("Working on it…"), true)
            }
            Update::Noted => (thought("Got it, adding that to the current work."), true),
            Update::Thought { text, nested } => {
                self.note_pull_requests(key, &text);
                (thought(&prefixed(&text, nested)), false)
            }
            Update::Progress(line) => (thought(&line), false),
            Update::Tool {
                name,
                input,
                nested,
            } => tool_activity(&prefixed(&name, nested), &input),
        };
        self.api.activity(key, content, ephemeral).await;
    }

    async fn finish(&self, key: &str, _tickets: Vec<()>, outcome: Outcome) {
        choice::settle(&self.api.store, key, &outcome);
        self.api
            .activity(key, activity::outcome(&outcome), false)
            .await;
        self.register_pull_requests(key, &outcome).await;
    }
}
