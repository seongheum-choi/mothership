//! Sessions Linear opens on a pull request in its review, which carry no issue: recorded on the
//! issue the pull request belongs to, like a session a GitHub mention opens, and continued from
//! that record. One that cannot be, or whose pull request a session already owns, is answered
//! with the reason.

use super::{
    Linear, ReviewSessions, create::pull_request_rec, start::start_turn, webhook::unhandled,
};
use crate::{
    github::GitHub,
    session::Registry,
    sessions::{self, Found},
    store::Store,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// Starts the session `sid` that Linear's `created` event `p` opened on a pull request, in a
/// worktree on its head branch. The issue's state is left alone: the work is the pull request's.
pub(super) async fn open(
    linear: &Arc<Registry<Linear>>,
    github: Option<&GitHub>,
    sid: &str,
    p: &Value,
) {
    let context = p["promptContext"].as_str().unwrap_or_default();
    let found = match github {
        Some(github) => {
            github
                .review_session(
                    &ReviewSessions::new(linear),
                    &linear.instance().store,
                    context,
                )
                .await
        }
        None => Err(
            "This session has no Linear issue, and without GitHub set up here I cannot find the \
             one its pull request belongs to, so I did not start."
                .into(),
        ),
    };
    let found = match found {
        Ok(found) => found,
        Err(reason) => return unhandled(&linear.surface.api, sid, &reason).await,
    };
    let (url, branch) = (found.pull_request.url.clone(), found.branch.clone());
    let identifier = found.issue["identifier"].as_str().unwrap_or_default();
    let refused = {
        // Held from the owner check to the record, so a GitHub mention opening a session for
        // the same pull request meanwhile cannot make it two. Not held while answering: the
        // `created` webhooks and mentions waiting on it should not wait for Linear too.
        let _guard = linear.surface.opening.lock().await;
        // A second delivery of this `created` may have passed `opened_here` before the first
        // recorded the session; it would find the session as the pull request's owner.
        if linear.instance().store.read(|s| {
            s.sessions
                .get(sid)
                .is_some_and(|r| r.pull_request.is_some())
        }) {
            tracing::info!("[{sid}] linear created: already started by another delivery");
            return;
        }
        let names: Vec<&str> = found.names.iter().map(String::as_str).collect();
        let repos = linear.instance().repos();
        let owner = sessions::for_pull_request(
            &linear.instance().store,
            &repos,
            &found.pull_request,
            &branch,
            &names,
        )
        .await;
        if let Some(Found::Open(owner)) = owner {
            // A second session would need the owner's worktree, and take its GitHub feedback.
            let on = linear.instance().store.read(|s| {
                s.sessions
                    .get(&owner)
                    .map_or_default(|r| format!("{} ({})", r.identifier, r.url))
            });
            Some(format!(
                "{url} already has a session, on {on}: it works on `{branch}` and gets the pull \
                 request's GitHub feedback. Continue there, so the work stays in one session."
            ))
        } else {
            let rec =
                pull_request_rec(&found.issue, found.repo, branch.clone(), found.pull_request);
            linear
                .instance()
                .store
                .update(|s| s.sessions.insert(sid.to_string(), rec));
            None
        }
    };
    if let Some(reason) = refused {
        return unhandled(&linear.surface.api, sid, &reason).await;
    }
    tracing::info!("[{sid}] linear created on {url}: issue {identifier}, head {branch}");
    let prompt = format!(
        "{context}\n\nThis session was opened in Linear on pull request {url} of {identifier}; \
         your worktree is on its head branch `{branch}`."
    );
    let request = p["agentSession"]["comment"]["body"].as_str();
    start_turn(linear, sid, &found.issue, prompt, request).await;
}

/// The issue a session without one in its webhook was recorded on, with the fields
/// [`start_turn`] reads.
pub(super) fn recorded_issue(store: &Store, sid: &str) -> Option<Value> {
    store.read(|s| {
        let rec = s.sessions.get(sid).filter(|r| !r.issue_id.is_empty())?;
        Some(json!({
            "id": rec.issue_id,
            "identifier": rec.identifier,
            "title": rec.title,
            "url": rec.url,
        }))
    })
}
