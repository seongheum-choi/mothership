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
mod settings;
mod start;
mod thread;
mod webhook;
mod worktree;

pub use api::Api;
pub use control::session_reply;
pub use create::Opening;
pub use on_pull_request::{FindPullRequest, PullRequestSession};
pub use review_sessions::ReviewSessions;
pub use settings::Settings;
pub use start::release;

use crate::{
    config::Live,
    session::{Outcome, Place, Registry, Surface, Update, choice},
};
use activity::{prefixed, thought, tool_activity};
use anyhow::Result;
use axum::{
    Router,
    routing::{any, get, post},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

pub struct Linear {
    /// GraphQL, the OAuth token and the pinned workspace; shared with the OAuth and MCP routes.
    pub api: Arc<Api>,
    /// What its turns read of the instance's settings.
    settings: Settings,
    /// The repository list sessions are routed to, as last reloaded.
    live: Arc<Live>,
    /// Held while mothership opens a session itself, until the session is recorded.
    opening: tokio::sync::Mutex<()>,
    /// Comments `mothership session reply` posted, until Linear's webhook for them comes.
    posted_replies: tokio::sync::Mutex<HashSet<String>>,
    /// Pull requests each session's running turn has mentioned so far.
    turn_prs: Mutex<HashMap<String, Vec<pr::PullRequest>>>,
}

impl Linear {
    /// The surface on `api`, with no session being opened, no reply posted and no pull
    /// request mentioned yet; its turns read `settings` and the repositories in `live`.
    pub fn new(api: Api, settings: Settings, live: Arc<Live>) -> Self {
        Self {
            api: Arc::new(api),
            settings,
            live,
            opening: tokio::sync::Mutex::default(),
            posted_replies: tokio::sync::Mutex::default(),
            turn_prs: Mutex::default(),
        }
    }
}

/// What Linear's webhook routes get; the composition root (`app/`) builds it.
pub struct Hook {
    /// The sessions, and through them the instance their turns run on.
    pub linear: Arc<Registry<Linear>>,
    /// GitHub's lookup, when it is on: a session opened on a pull request finds its issue
    /// through it.
    pub find_pull_request: Option<FindPullRequest>,
}

/// The webhook routes on `hook`, and the install and MCP proxy routes, which get only the
/// `Api`.
pub fn routes<S: Clone + Send + Sync + 'static>(hook: Hook) -> Router<S> {
    let api_routes = Router::new()
        .route("/oauth/authorize", get(oauth::authorize))
        .route("/callback", get(oauth::callback))
        .route(crate::instance::mcp::PATH, any(mcp::proxy))
        .with_state(Arc::clone(&hook.linear.surface.api));
    Router::new()
        .route("/linear-webhook", post(webhook::webhook))
        .route("/webhook", post(webhook::webhook)) // legacy path some Linear apps are configured with
        .with_state(Arc::new(hook))
        .merge(api_routes)
}

impl Surface for Linear {
    type Ticket = ();

    fn hold(&self, key: &str, text: &str) -> bool {
        (self.api.store).upsert_session(key, |rec| start::hold(&mut rec.held, text.to_string()));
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
