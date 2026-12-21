//! Which session a Gerrit review continues, and starting its turn, for the webhook and the poll
//! alike.

use super::{Hook, api, event::Event, event::mentions, prompt::prompt};
use crate::{
    review::intake,
    sessions::{self, Found},
};
use std::sync::Arc;

pub(super) async fn handle(hook: Arc<Hook>, event: Event) {
    let (cfg, gerrit) = (&hook.cfg, &hook.gerrit);
    let change = &event.url;
    let topic = &event.topic;
    let projects = gerrit.projects();
    let names = projects.names(&event.project);
    let found = (hook.store).read_sessions(|s| sessions::for_topic(s, topic, &names));
    let sid = match found {
        Some(Found::Open(sid)) => sid,
        Some(Found::Closed(sid)) => {
            tracing::info!("[{sid}] gerrit {change} on {topic}: the issue is closed, ignored");
            return;
        }
        None => {
            tracing::info!("gerrit {change} on {topic}: no session for this topic, ignored");
            return;
        }
    };
    let review = match api::review(&hook.http, cfg, &event).await {
        Ok(Some(review)) => review,
        Ok(None) => {
            tracing::debug!("[{sid}] gerrit {change}: the agent's own reply, ignored");
            return;
        }
        Err(e) => {
            tracing::warn!("[{sid}] gerrit {change}: fetching the review failed: {e:#}");
            return;
        }
    };
    // The poll claimed its message when it found it; an event claims the message it matched,
    // so the poll and the webhook never both start a turn for one review.
    if let (None, Some((key, written))) = (&event.id, &review.claim)
        && !hook.store.claim_gerrit_review(key, *written)
    {
        tracing::debug!("[{sid}] gerrit {change}: review already heard, ignored");
        return;
    }
    let comments = review.comments;
    let addressed = mentions(&event.message, &cfg.mention)
        || comments.iter().any(|c| mentions(&c.message, &cfg.mention));
    if !addressed {
        // Debug: most review traffic is not for the agent.
        tracing::debug!(
            "[{sid}] gerrit review by {} on {change}: not addressed to the agent, ignored",
            event.author.label()
        );
        return;
    }
    let ignored = format!("Gerrit reviews on topic {topic}");
    let prompt = intake::Prompt {
        source: "Gerrit",
        from: change,
        ignored: &ignored,
        text: prompt(&event, &comments),
    };
    if intake::submit(&hook.sessions, &sid, &gerrit.budget, prompt).await {
        tracing::info!(
            "[{sid}] gerrit review from {} on {change} ({} comments)",
            event.author.label(),
            comments.len()
        );
    }
}
