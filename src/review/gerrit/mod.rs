//! Gerrit review: agents push changes and answer review comments on Gerrit with the account in
//! `GERRIT_USERNAME`, pushing with the one in `GERRIT_UPLOAD_USERNAME` when set, through git and the `gerrit-reply` wrapper. Reviews come back by polling
//! the agent's changes over REST (`poll.rs`) and, with its token, through
//! `POST /gerrit-webhook` as `comment-added` events, and continue the Linear session of the
//! issue whose key is the change's topic.
//!
//! Review text reaches an agent that runs without permission prompts, so only webhook requests
//! with its token are read, only reviews by `GERRIT_TRUSTED_EMAILS` are heard, only when they
//! mention the agent, and only on changes of this instance's git repositories.

mod api;
mod event;
#[cfg(test)]
mod git_test;
pub mod poll;
mod project;
mod prompt;
pub mod proxy;
mod receive;
mod reply;
mod route;
mod target;

use crate::{
    config::{GerritConfig, repos::Repo},
    linear::ReviewSessions,
    review::intake::Budget,
    store::Store,
};
use anyhow::Result;
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use event::Event;
use project::Projects;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

pub struct Gerrit {
    /// Holds `gerrit-reply`; put first on agents' `PATH`.
    pub bin_dir: PathBuf,
    /// The Gerrit projects of the git repositories; reviews on any other are ignored.
    projects: RwLock<Arc<Projects>>,
    budget: Mutex<Budget>,
}

impl Gerrit {
    /// Installs `<home>/gerrit-reply/gerrit-reply` and finds the repositories' projects.
    pub fn new(cfg: &GerritConfig, repos: &[Repo], home: &Path) -> Result<Self> {
        let gerrit = Self {
            bin_dir: reply::install(home)?,
            projects: RwLock::default(),
            budget: Mutex::default(),
        };
        if cfg.hears_reviews() {
            gerrit.set_repos(&cfg.url, repos);
        }
        Ok(gerrit)
    }

    fn projects(&self) -> Arc<Projects> {
        self.projects.read().expect("projects poisoned").clone()
    }

    /// Finds the projects again for a reloaded repository list.
    /// `url` is `GERRIT_URL`.
    pub fn set_repos(&self, url: &str, repos: &[Repo]) {
        let projects = Projects::resolve(repos, url);
        if projects.is_empty() {
            tracing::warn!("gerrit feedback: no repository has an origin on {url}");
        } else {
            tracing::info!("gerrit feedback accepted for {}", projects.list());
        }
        *self.projects.write().expect("projects poisoned") = Arc::new(projects);
    }
}

/// What a Gerrit review reaches of the instance; the composition root (`app/`) builds it.
pub struct Hook {
    pub cfg: GerritConfig,
    pub gerrit: Arc<Gerrit>,
    pub http: reqwest::Client,
    /// The sessions, for the one a topic continues.
    pub store: Arc<Store>,
    pub sessions: ReviewSessions,
    /// Picks up changes to the repository list before a review is routed.
    pub refresh: Box<dyn Fn() + Send + Sync>,
}

pub fn routes<S: Clone + Send + Sync + 'static>(hook: Arc<Hook>) -> Router<S> {
    Router::new()
        .route("/gerrit-webhook", post(webhook))
        .with_state(hook)
}

async fn webhook(State(hook): State<Arc<Hook>>, headers: HeaderMap, body: Bytes) -> StatusCode {
    let (cfg, gerrit) = (&hook.cfg, &hook.gerrit);
    let Some(token) = &cfg.webhook_token else {
        return StatusCode::NOT_FOUND;
    };
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !crate::shared::signature::constant_time_eq(given.as_bytes(), token.as_bytes()) {
        return StatusCode::UNAUTHORIZED;
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(event) = Event::parse(&payload) else {
        return StatusCode::OK;
    };
    (hook.refresh)();
    let watched = !gerrit.projects().names(&event.project).is_empty();
    if let Err(reason) = event.screen(watched, cfg) {
        // Who and where only: the text is untrusted and may be long.
        tracing::debug!(
            "gerrit review by {} on {}: {reason}, ignored",
            event.author.label(),
            event.url
        );
        return StatusCode::OK;
    }
    // The REST calls and the turn happen in the background; the hook need not wait for them.
    tokio::spawn(route::handle(Arc::clone(&hook), event));
    StatusCode::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn cfg() -> GerritConfig {
        GerritConfig {
            url: "https://gerrit.example.com".into(),
            username: "acme-bot".into(),
            http_password: "secret".into(),
            uploader: None,
            webhook_token: Some("token".into()),
            trusted_emails: vec!["Alice@Example.com".into()],
            poll_interval: std::time::Duration::from_secs(60),
            mention: "acme-bot".into(),
        }
    }

    /// A `comment-added` event by Alice on change 12, patch set 2, topic `SH-8`.
    pub(super) fn comment_added() -> Value {
        serde_json::json!({
            "type": "comment-added",
            "change": {
                "project": "team/app", "branch": "main", "topic": "SH-8", "number": 12,
                "url": "https://gerrit.example.com/c/team/app/+/12", "status": "NEW",
            },
            "patchSet": {"number": 2, "revision": "abc"},
            "author": {"name": "Alice", "email": "alice@example.com", "username": "alice"},
            "comment": "Patch Set 2: Code-Review-1\n\n(1 comment)",
            "eventCreatedOn": 1_700_000_000,
        })
    }

    pub(super) fn event() -> Event {
        Event::parse(&comment_added()).expect("comment-added parses")
    }
}
