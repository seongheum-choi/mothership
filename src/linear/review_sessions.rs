//! The Linear sessions as review feedback reaches them: prompting one, stopping its turn and
//! telling it why, or opening one for a pull request on its issue, and nothing else of the
//! instance.

use super::Opening;
use crate::{app::App, sessions};
use anyhow::Result;
use serde_json::Value;
use std::sync::Arc;

/// What GitHub and Gerrit feedback may do to the Linear session that owns its change, or, for
/// a pull request no session owns, to its issue. It keeps the instance only because starting a
/// turn and the Linear surface's methods still take it.
#[derive(Clone)]
pub struct ReviewSessions(Arc<App>);

impl ReviewSessions {
    pub fn new(app: &Arc<App>) -> Self {
        Self(Arc::clone(app))
    }

    /// Records that review prompted session `sid`, and hands it `text`.
    pub fn prompt(&self, sid: &str, text: String) {
        let app = &self.0;
        sessions::mark_prompted(&app.store, sid);
        app.linear.submit(app, sid, text, ());
    }

    /// Stops `sid`'s running turn, if it has one.
    pub fn stop(&self, sid: &str) {
        self.0.linear.stop(sid, None);
    }

    /// Posts `content` on session `sid` as a lasting activity.
    pub async fn activity(&self, sid: &str, content: Value) {
        let app = &self.0;
        app.linear.surface.activity(app, sid, content, false).await;
    }

    /// The issue with key `key`, if Linear knows it.
    pub async fn issue_by_key(&self, key: &str) -> Result<Option<Value>> {
        let app = &self.0;
        app.linear.surface.issue_by_key(app, key).await
    }

    /// Opens a session for a pull request on its issue; the new session's id.
    pub async fn open_for_pull_request(&self, opening: Opening<'_>) -> Result<String> {
        let app = &self.0;
        app.linear.surface.open_for_pull_request(app, opening).await
    }
}
