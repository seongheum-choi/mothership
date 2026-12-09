//! The Linear sessions as review feedback reaches them: prompting one, stopping its turn and
//! telling it why, or opening one for a pull request on its issue. It holds the Linear
//! `Registry`, which reaches the whole `Instance`; its methods are all review gets of it.

use super::{Linear, Opening};
use crate::{session::Registry, sessions};
use anyhow::Result;
use serde_json::Value;
use std::sync::Arc;

/// What GitHub and Gerrit feedback may do to the Linear session that owns its change, or, for
/// a pull request no session owns, to its issue.
#[derive(Clone)]
pub struct ReviewSessions(Arc<Registry<Linear>>);

impl ReviewSessions {
    pub fn new(linear: &Arc<Registry<Linear>>) -> Self {
        Self(Arc::clone(linear))
    }

    /// Records that review prompted session `sid`, and hands it `text`.
    pub fn prompt(&self, sid: &str, text: String) {
        let linear = &self.0;
        sessions::mark_prompted(&linear.instance().store, sid);
        linear.submit(sid, text, ());
    }

    /// Stops `sid`'s running turn, if it has one.
    pub fn stop(&self, sid: &str) {
        self.0.stop(sid, None);
    }

    /// Posts `content` on session `sid` as a lasting activity.
    pub async fn activity(&self, sid: &str, content: Value) {
        let linear = &self.0;
        linear.surface.api.activity(sid, content, false).await;
    }

    /// The issue with key `key`, if Linear knows it.
    pub async fn issue_by_key(&self, key: &str) -> Result<Option<Value>> {
        let linear = &self.0;
        linear.surface.issue_by_key(key).await
    }

    /// Opens a session for a pull request on its issue; the new session's id.
    pub async fn open_for_pull_request(&self, opening: Opening<'_>) -> Result<String> {
        let linear = &self.0;
        linear.surface.open_for_pull_request(linear, opening).await
    }
}
