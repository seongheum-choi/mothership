//! The HTTP router, and the state each surface's routes get of the instance.

use super::App;
use axum::{
    Router,
    extract::{ConnectInfo, State},
    http::HeaderMap,
    routing::get,
};
use std::sync::Arc;

impl App {
    pub fn router(self: &Arc<Self>) -> Router {
        let mut router =
            Router::new()
                .route(
                    "/status",
                    get(|State(app): State<Arc<Self>>, ConnectInfo(peer), headers: HeaderMap| async move {
                        app.status(peer, &headers)
                    }),
                )
                .merge(crate::linear::routes(crate::linear::Hook {
                    linear: Arc::clone(&self.linear_surface),
                    turns: Arc::clone(&self.linear),
                    instance: Arc::clone(&self.instance),
                    find_pull_request: self.find_pull_request(),
                }));
        if let Some(hook) = self.zulip_hook() {
            router = router.merge(crate::zulip::routes(hook));
        }
        if let Some(hook) = self.github_hook() {
            router = router.merge(crate::review::github::routes(hook));
        }
        if let Some(hook) = self.gerrit_hook().map(Arc::new) {
            // The poll lives as long as the routes, which are built once.
            crate::review::gerrit::poll::start(Arc::clone(&hook));
            router = router.merge(crate::review::gerrit::routes(hook));
        }
        router.with_state(self.clone())
    }

    /// GitHub's lookup of a pull request a Linear session was opened on, when GitHub is on.
    fn find_pull_request(&self) -> Option<crate::linear::FindPullRequest> {
        let github = Arc::clone(self.github.as_ref()?);
        let sessions = self.review_sessions();
        let store = Arc::clone(&self.store);
        Some(Box::new(move |context| {
            let (github, sessions, store) = (github.clone(), sessions.clone(), store.clone());
            Box::pin(async move { github.review_session(&sessions, &store, &context).await })
        }))
    }

    /// What review feedback may do to the Linear sessions.
    fn review_sessions(&self) -> crate::linear::ReviewSessions {
        crate::linear::ReviewSessions::new(&self.linear_surface, &self.linear)
    }

    /// What Zulip's routes get, when Zulip is on.
    fn zulip_hook(&self) -> Option<crate::zulip::Hook> {
        Some(crate::zulip::Hook {
            surface: Arc::clone(self.zulip_surface.as_ref()?),
            zulip: Arc::clone(self.zulip.as_ref()?),
            store: Arc::clone(&self.store),
            refresh: self.refresh(),
        })
    }

    /// What GitHub's routes get, when GitHub feedback is on. Copied once, like Gerrit's.
    fn github_hook(self: &Arc<Self>) -> Option<crate::review::github::Hook> {
        let (cfg, github) = (self.cfg.github.as_ref()?, self.github.as_ref()?);
        Some(crate::review::github::Hook {
            cfg: cfg.clone(),
            github: Arc::clone(github),
            live: Arc::clone(&self.live),
            store: Arc::clone(&self.store),
            sessions: self.review_sessions(),
            refresh: self.refresh(),
        })
    }

    /// What Gerrit's routes get, when Gerrit is on.
    fn gerrit_hook(self: &Arc<Self>) -> Option<crate::review::gerrit::Hook> {
        // Copied once: equal to reading them per request only because neither changes after
        // `App::new`.
        let (cfg, gerrit) = (self.cfg.gerrit.as_ref()?, self.gerrit.as_ref()?);
        Some(crate::review::gerrit::Hook {
            cfg: cfg.clone(),
            gerrit: Arc::clone(gerrit),
            http: self.http.clone(),
            store: Arc::clone(&self.store),
            sessions: self.review_sessions(),
            refresh: self.refresh(),
        })
    }

    /// [`crate::instance::Instance::refresh`], for a surface's routes to call before routing.
    fn refresh(&self) -> Box<dyn Fn() + Send + Sync> {
        let instance = Arc::clone(&self.instance);
        Box::new(move || instance.refresh())
    }
}
