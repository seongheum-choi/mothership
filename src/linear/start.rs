//! Starting a session's turn: record the session, settle its repository and mode, then run
//! the prompt, or hold it with the replies that follow until the session can start.

use super::{
    Linear,
    routing::{Blocked, IssueLookup},
};
use crate::{
    session::{Registry, choice},
    shared::SessionRec,
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::sync::Arc;

impl Linear {
    /// Records session `sid` on `issue`, settles its repository and mode, then hands `prompt`
    /// to its turns, or holds it until the session can start.
    pub(super) async fn start_or_hold(
        &self,
        turns: &Arc<Registry<Self>>,
        sid: &str,
        issue: &Value,
        prompt: String,
        request: Option<&str>,
    ) {
        let field = |k: &str| issue[k].as_str().unwrap_or_default().to_string();
        let opening = self.store.upsert_session(sid, |rec| {
            let fresh = rec.issue_id.is_empty();
            if fresh {
                *rec = SessionRec {
                    issue_id: field("id"),
                    identifier: field("identifier"),
                    title: field("title"),
                    url: field("url"),
                    mode_pending: true,
                    ..std::mem::take(rec)
                };
            }
            // A session opened for a pull request is recorded before its first prompt comes here.
            let opening = fresh || (rec.pull_request.is_some() && rec.prompted_at == 0);
            rec.prompted_at = crate::store::now_secs();
            rec.closed = false;
            opening
        });
        let mut lookup = IssueLookup::new(issue["id"].as_str().unwrap_or_default());
        let directives = choice::record(&self.store, sid, request.unwrap_or_default());
        // A refused directive comes back corrected in a new reply, so keeping the refused one
        // too would give the agent the request twice. The opening prompt is kept all the same:
        // Linear's issue context comes only with it.
        let keep = opening || directives.is_ok();
        let ready = match directives.map_err(Blocked::Stuck) {
            Ok(()) => match self
                .choose_repo(&self.live.repos(), sid, issue, request, &mut lookup)
                .await
            {
                Ok(()) => {
                    let modes = crate::config::modes::dir(&self.settings.home);
                    self.choose_mode(&modes, sid, &mut lookup).await
                }
                blocked => blocked,
            },
            blocked => blocked,
        };
        if let Err(blocked) = ready {
            if keep {
                (self.store).update_session(sid, |rec| hold(&mut rec.pending_prompt, prompt));
            }
            let content = match blocked {
                Blocked::Ask(question) => {
                    tracing::info!("[{sid}] waiting: {question}");
                    json!({ "type": "elicitation", "body": question })
                }
                Blocked::Stuck(problem) => {
                    tracing::warn!("[{sid}] cannot start: {problem}");
                    json!({ "type": "error", "body": problem })
                }
            };
            self.activity(sid, content, false).await;
            return;
        }
        let pending = (self.store)
            .update_session(sid, |rec| rec.pending_prompt.take())
            .flatten();
        let prompt = match pending {
            Some(first) => format!("{first}\n\n{prompt}"),
            None => prompt,
        };
        turns.submit(sid, prompt, ());
    }

    /// Runs every prompt held while the instance drained for a restart.
    pub fn release(&self, turns: &Arc<Registry<Self>>) {
        let held =
            (self.store).update_sessions(|sid, rec| Some((sid.to_string(), rec.held.take()?)));
        for (sid, prompt) in held {
            tracing::info!("[{sid}] running the prompt held for the restart");
            turns.submit(&sid, prompt, ());
        }
    }

    /// At startup: warns of what is not set up yet; once installed, pins the workspace of the
    /// stored token and runs the prompts held for the restart that started this process.
    /// `base_url` is where the install starts.
    pub async fn start(&self, turns: &Arc<Registry<Self>>, base_url: &str) -> Result<()> {
        if self.api.required_workspace().is_none() {
            tracing::warn!(
                "LINEAR_WORKSPACE is not set: whichever workspace installs the app first is pinned"
            );
        }
        if self.store.linear_tokens().access_token.is_empty() {
            tracing::warn!(
                "no Linear token yet: open {base_url}/oauth/authorize; webhooks are refused until \
                 then"
            );
            return Ok(());
        }
        (self.api.pin_current().await).context("pinning the Linear workspace")?;
        self.release(turns);
        Ok(())
    }
}

/// Adds `prompt` to what a session that cannot start yet keeps for its first turn: Linear's
/// issue context, then every reply in order, including those that did not settle anything,
/// except replies whose directives were refused.
pub(super) fn hold(pending: &mut Option<String>, prompt: String) {
    *pending = Some(match pending.take() {
        Some(held) => format!("{held}\n\n{prompt}"),
        None => prompt,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_replies_are_kept_in_order() {
        let mut pending = None;
        hold(&mut pending, "context of SH-4".into());
        hold(&mut pending, "it is the login page".into());
        hold(&mut pending, "[repo=nope]".into());
        assert_eq!(
            pending.as_deref(),
            Some("context of SH-4\n\nit is the login page\n\n[repo=nope]")
        );
    }
}
