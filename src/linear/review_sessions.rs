//! The Linear sessions as review feedback reaches them: prompting one, stopping its turn and
//! telling it why, and nothing else of the instance.

use crate::{app::App, sessions};
use serde_json::Value;
use std::sync::Arc;

/// What GitHub and Gerrit feedback may do to the Linear session that owns its change. It keeps
/// the instance only because starting a turn and posting an activity still take it.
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
}
