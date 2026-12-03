//! Gerrit review: agents push changes and answer review comments on Gerrit with the account in
//! `GERRIT_USERNAME`, through git and the `gerrit-reply` wrapper. Reviews come back through
//! `POST /gerrit-webhook` as `comment-added` events and continue the Linear session of the
//! issue whose key is the change's topic.
//!
//! Review text reaches an agent that runs without permission prompts, so only requests with the
//! webhook token are read, only reviews by `GERRIT_TRUSTED_EMAILS` are heard, only when they
//! mention the agent, and only on changes of this instance's git repositories.

mod api;
mod event;
mod project;
mod prompt;
mod reply;
mod route;

use crate::{app::App, config::GerritConfig, repos::Repo, review::intake::Budget};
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
        if cfg.webhook_token.is_some() {
            gerrit.set_repos(cfg, repos);
        }
        Ok(gerrit)
    }

    fn projects(&self) -> Arc<Projects> {
        self.projects.read().expect("projects poisoned").clone()
    }

    /// Finds the projects again for a reloaded repository list.
    pub fn set_repos(&self, cfg: &GerritConfig, repos: &[Repo]) {
        let projects = Projects::resolve(repos, &cfg.url);
        if projects.is_empty() {
            tracing::warn!(
                "gerrit feedback: no repository has an origin on {}",
                cfg.url
            );
        } else {
            tracing::info!("gerrit feedback accepted for {}", projects.list());
        }
        *self.projects.write().expect("projects poisoned") = Arc::new(projects);
    }
}

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/gerrit-webhook", post(webhook))
}

async fn webhook(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> StatusCode {
    let (Some(cfg), Some(gerrit)) = (&app.cfg.gerrit, &app.gerrit) else {
        return StatusCode::NOT_FOUND;
    };
    let Some(token) = &cfg.webhook_token else {
        return StatusCode::NOT_FOUND;
    };
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !crate::signature::constant_time_eq(given.as_bytes(), token.as_bytes()) {
        return StatusCode::UNAUTHORIZED;
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(event) = Event::parse(&payload) else {
        return StatusCode::OK;
    };
    app.refresh();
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
    tokio::spawn(route::handle(app.clone(), event));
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
            webhook_token: Some("token".into()),
            trusted_emails: vec!["Alice@Example.com".into()],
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
