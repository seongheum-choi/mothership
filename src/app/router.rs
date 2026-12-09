//! The HTTP router, and the state each surface's routes get of the instance.

use super::{App, status};
use axum::{Router, routing::get};
use std::sync::Arc;

impl App {
    pub fn router(self: &Arc<Self>) -> Router {
        let mut router = Router::new()
            .route("/status", get(status::status))
            .merge(crate::linear::routes(Arc::clone(&self.linear.surface.api)));
        if let Some(hook) = self.zulip_hook() {
            router = router.merge(crate::zulip::routes(hook));
        }
        if let Some(hook) = self.github_hook() {
            router = router.merge(crate::github::routes(hook));
        }
        if let Some(hook) = self.gerrit_hook() {
            router = router.merge(crate::gerrit::routes(hook));
        }
        router.with_state(self.clone())
    }

    /// What Zulip's routes get, when Zulip is on.
    fn zulip_hook(self: &Arc<Self>) -> Option<crate::zulip::Hook> {
        let zulip = Arc::clone(self.zulip.as_ref()?);
        let (app, registry) = (Arc::clone(self), Arc::clone(&zulip));
        let refresh = Arc::clone(self);
        Some(crate::zulip::Hook {
            zulip,
            store: Arc::clone(&self.store),
            refresh: Box::new(move || refresh.refresh()),
            submit: Box::new(move |key, text, ticket| registry.submit(&app, key, text, ticket)),
        })
    }

    /// What GitHub's routes get, when GitHub feedback is on. Copied once, like Gerrit's.
    fn github_hook(self: &Arc<Self>) -> Option<crate::github::Hook> {
        let (cfg, github) = (self.cfg.github.as_ref()?, self.github.as_ref()?);
        let app = Arc::clone(self);
        Some(crate::github::Hook {
            cfg: cfg.clone(),
            github: Arc::clone(github),
            live: Arc::clone(&self.live),
            store: Arc::clone(&self.store),
            sessions: crate::linear::ReviewSessions::new(self),
            refresh: Box::new(move || app.refresh()),
        })
    }

    /// What Gerrit's routes get, when Gerrit is on.
    fn gerrit_hook(self: &Arc<Self>) -> Option<crate::gerrit::Hook> {
        // Copied once: equal to reading them per request only because neither changes after
        // `App::new`.
        let (cfg, gerrit) = (self.cfg.gerrit.as_ref()?, self.gerrit.as_ref()?);
        let app = Arc::clone(self);
        Some(crate::gerrit::Hook {
            cfg: cfg.clone(),
            gerrit: Arc::clone(gerrit),
            http: self.http.clone(),
            store: Arc::clone(&self.store),
            sessions: crate::linear::ReviewSessions::new(self),
            refresh: Box::new(move || app.refresh()),
        })
    }
}
