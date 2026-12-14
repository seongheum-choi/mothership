//! Sessions Linear opens on a pull request in its review, which carry no issue: recorded on the
//! issue the pull request belongs to, like a session a GitHub mention opens, and continued from
//! that record. One that cannot be, or whose pull request a session already owns, is answered
//! with the reason.

use super::create::pull_request_rec;
use crate::linear::{Linear, activity::unhandled};
use crate::{
    session::Registry,
    sessions::{self, Found},
    shared::PullRequestRef,
};
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, sync::Arc};

/// What a session opened on a pull request works on.
pub struct PullRequestSession {
    /// The issue as [`super::ReviewSessions::issue_by_key`] returns it.
    pub issue: Value,
    /// Repository name in `repos.json`.
    pub repo: String,
    /// The pull request's head branch, which the session's worktree checks out.
    pub branch: String,
    pub pull_request: PullRequestRef,
    /// The repositories whose origin the pull request is in, where a session may already own it.
    pub names: Vec<String>,
}

/// GitHub's answer to what a session Linear opened on a pull request works on, from the
/// session's prompt context, or why it cannot be worked on, as the answer for the requester.
/// The composition root supplies it when GitHub is on.
pub type FindPullRequest = Box<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<PullRequestSession, String>> + Send>>
        + Send
        + Sync,
>;

impl Linear {
    /// Starts the session `sid` that Linear's `created` event `p` opened on a pull request, in a
    /// worktree on its head branch. The issue's state is left alone: the work is the pull request's.
    pub(in crate::linear) async fn open_on_pull_request(
        &self,
        turns: &Arc<Registry<Self>>,
        find: Option<&FindPullRequest>,
        sid: &str,
        p: &Value,
    ) {
        let context = p["promptContext"].as_str().unwrap_or_default();
        let found = match find {
            Some(find) => find(context.to_string()).await,
            None => Err(
                "This session has no Linear issue, and without GitHub set up here I cannot find the \
                 one its pull request belongs to, so I did not start."
                    .into(),
            ),
        };
        let found = match found {
            Ok(found) => found,
            Err(reason) => return unhandled(&self.api, sid, &reason).await,
        };
        let (url, branch) = (found.pull_request.url.clone(), found.branch.clone());
        let identifier = found.issue["identifier"].as_str().unwrap_or_default();
        let refused = {
            // Held from the owner check to the record, so a GitHub mention opening a session for
            // the same pull request meanwhile cannot make it two. Not held while answering: the
            // `created` webhooks and mentions waiting on it should not wait for Linear too.
            let _guard = self.opening.lock().await;
            // A second delivery of this `created` may have passed `opened_here` before the first
            // recorded the session; it would find the session as the pull request's owner.
            if (self.store.session(sid)).is_some_and(|r| r.pull_request.is_some()) {
                tracing::info!("[{sid}] linear created: already started by another delivery");
                return;
            }
            let names: Vec<&str> = found.names.iter().map(String::as_str).collect();
            let repos = self.live.repos();
            let owner = sessions::for_pull_request(
                &self.store,
                &repos,
                &found.pull_request,
                &branch,
                &names,
            )
            .await;
            if let Some(Found::Open(owner)) = owner {
                // A second session would need the owner's worktree, and take its GitHub feedback.
                let on = (self.store.session(&owner))
                    .map_or_default(|r| format!("{} ({})", r.identifier, r.url));
                Some(format!(
                    "{url} already has a session, on {on}: it works on `{branch}` and gets the pull \
                     request's GitHub feedback. Continue there, so the work stays in one session."
                ))
            } else {
                let rec =
                    pull_request_rec(&found.issue, found.repo, branch.clone(), found.pull_request);
                self.store.insert_session(sid, rec);
                None
            }
        };
        if let Some(reason) = refused {
            return unhandled(&self.api, sid, &reason).await;
        }
        tracing::info!("[{sid}] linear created on {url}: issue {identifier}, head {branch}");
        let prompt = format!(
            "{context}\n\nThis session was opened in Linear on pull request {url} of {identifier}; \
             your worktree is on its head branch `{branch}`."
        );
        let request = p["agentSession"]["comment"]["body"].as_str();
        self.start_or_hold(turns, sid, &found.issue, prompt, request)
            .await;
    }

    /// The issue a session without one in its webhook was recorded on, with the fields
    /// [`Linear::start_or_hold`] reads.
    pub(in crate::linear) fn recorded_issue(&self, sid: &str) -> Option<Value> {
        let rec = self.store.session(sid).filter(|r| !r.issue_id.is_empty())?;
        Some(json!({
            "id": rec.issue_id,
            "identifier": rec.identifier,
            "title": rec.title,
            "url": rec.url,
        }))
    }
}
