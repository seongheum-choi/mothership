//! Starting a session's turn: record the session, settle its repository and mode, then run
//! the prompt, or hold it with the replies that follow until the session can start.

use super::{
    Linear,
    routing::{Blocked, IssueLookup},
};
use crate::{
    session::{Registry, choice},
    store::SessionRec,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) async fn start_turn(
    linear: &Arc<Registry<Linear>>,
    sid: &str,
    issue: &Value,
    prompt: String,
    request: Option<&str>,
) {
    let field = |k: &str| issue[k].as_str().unwrap_or_default().to_string();
    let opening = linear.instance().store.update(|s| {
        let rec = s.sessions.entry(sid.to_string()).or_default();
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
    let surface = &linear.surface;
    let mut lookup = IssueLookup::new(issue["id"].as_str().unwrap_or_default());
    let directives = choice::record(&linear.instance().store, sid, request.unwrap_or_default());
    // A refused directive comes back corrected in a new reply, so keeping the refused one too
    // would give the agent the request twice. The opening prompt is kept all the same: Linear's
    // issue context comes only with it.
    let keep = opening || directives.is_ok();
    let ready = match directives.map_err(Blocked::Stuck) {
        Ok(()) => match surface
            .choose_repo(&linear.instance().repos(), sid, issue, request, &mut lookup)
            .await
        {
            Ok(()) => {
                let modes = crate::modes::dir(&linear.instance().cfg.home);
                surface.choose_mode(&modes, sid, &mut lookup).await
            }
            blocked => blocked,
        },
        blocked => blocked,
    };
    if let Err(blocked) = ready {
        if keep {
            linear.instance().store.update(|s| {
                if let Some(rec) = s.sessions.get_mut(sid) {
                    hold(&mut rec.pending_prompt, prompt);
                }
            });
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
        surface.api.activity(sid, content, false).await;
        return;
    }
    let pending = linear.instance().store.update(|s| {
        s.sessions
            .get_mut(sid)
            .and_then(|rec| rec.pending_prompt.take())
    });
    let prompt = match pending {
        Some(first) => format!("{first}\n\n{prompt}"),
        None => prompt,
    };
    linear.submit(sid, prompt, ());
}

/// Runs every prompt held while the instance drained for a restart.
pub fn release(linear: &Arc<Registry<Linear>>) {
    let held: Vec<(String, String)> = linear.instance().store.update(|s| {
        s.sessions
            .iter_mut()
            .filter_map(|(sid, rec)| Some((sid.clone(), rec.held.take()?)))
            .collect()
    });
    for (sid, prompt) in held {
        tracing::info!("[{sid}] running the prompt held for the restart");
        linear.submit(&sid, prompt, ());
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
