//! The Linear sessions as review feedback reaches them: prompting one, stopping its turn and
//! telling it why, or opening one for a pull request on its issue. It holds the Linear surface
//! and its `Registry`; its methods are all review gets of them.

use super::Opening;
use crate::linear::Linear;
use crate::{session::Registry, sessions};
use anyhow::Result;
use serde_json::Value;
use std::sync::Arc;

/// What GitHub and Gerrit feedback may do to the Linear session that owns its change, or, for
/// a pull request no session owns, to its issue.
#[derive(Clone)]
pub struct ReviewSessions {
    linear: Arc<Linear>,
    turns: Arc<Registry<Linear>>,
}

impl ReviewSessions {
    /// What review may do to the sessions of `linear`, whose turns `turns` runs.
    pub fn new(linear: &Arc<Linear>, turns: &Arc<Registry<Linear>>) -> Self {
        Self {
            linear: Arc::clone(linear),
            turns: Arc::clone(turns),
        }
    }

    /// Records that review prompted session `sid`, and hands it `text`.
    pub fn prompt(&self, sid: &str, text: String) {
        self.linear.mark_prompted(sid);
        self.turns.submit(sid, text, ());
    }

    /// Stops `sid`'s running turn, if it has one.
    pub fn stop(&self, sid: &str) {
        self.turns.stop(sid, None);
    }

    /// Posts `content` on session `sid` as a lasting activity.
    pub async fn activity(&self, sid: &str, content: Value) {
        self.linear.activity(sid, content, false).await;
    }

    /// The issue with key `key`, if Linear knows it.
    pub async fn issue_by_key(&self, key: &str) -> Result<Option<Value>> {
        self.linear.issue_by_key(key).await
    }

    /// Opens a session for a pull request on its issue; the new session's id.
    pub async fn open_for_pull_request(&self, opening: Opening<'_>) -> Result<String> {
        self.linear
            .open_for_pull_request(&self.turns, opening)
            .await
    }
}

impl Linear {
    /// Records that review just prompted session `sid`, so it wins over older sessions on its
    /// branch.
    fn mark_prompted(&self, sid: &str) {
        sessions::mark_prompted(&self.store, sid);
    }
}
