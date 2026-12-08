//! The HTTP router, and the state each surface's routes get of the instance.

use super::{App, status};
use axum::{Router, routing::get};
use std::sync::Arc;

impl App {
    pub fn router(self: &Arc<Self>) -> Router {
        let mut router = Router::new()
            .route("/status", get(status::status))
            .merge(crate::linear::routes());
        if self.zulip.is_some() {
            router = router.merge(crate::zulip::routes());
        }
        if self.github.is_some() {
            router = router.merge(crate::github::routes());
        }
        if let Some(hook) = self.gerrit_hook() {
            router = router.merge(crate::gerrit::routes(hook));
        }
        router.with_state(self.clone())
    }

    /// What Gerrit's routes get, when Gerrit is on.
    fn gerrit_hook(self: &Arc<Self>) -> Option<crate::gerrit::Hook> {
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
