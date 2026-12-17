//! What `mothership session` asks of the Linear surface: each agent session of an issue with
//! its turn and last report, and a follow-up posted to the newest session that runs as
//! the session's next turn.

use super::{Linear, activity::thought, api::thread::root_comment};
use crate::{
    session::{Activity, Registry},
    shared::SessionRec,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{fmt::Write as _, sync::Arc};

impl Linear {
    /// Each agent session of `issue`, newest first: its Linear status, what mothership runs for
    /// it (from `turns`, the Linear registry), and its last report.
    pub async fn session_status(&self, turns: &Registry<Self>, issue: &str) -> Result<String> {
        let found = self.api.issue_sessions(issue).await?;
        let mut out = format!(
            "{} {}: {} agent session(s), newest first\n",
            found.issue["identifier"].as_str().unwrap_or(issue),
            found.issue["title"],
            found.sessions.len()
        );
        let now = crate::store::now_secs();
        let mut target_found = false;
        for session in &found.sessions {
            let sid = session["id"].as_str().unwrap_or_default();
            let rec = self.store.session(sid);
            let turn = turn_state(rec.as_ref(), turns.running(sid), turns.activity(sid), now);
            let _ = write!(
                out,
                "\nsession {sid}\n  linear: {}, created {}\n  mothership: {turn}\n",
                session["status"].as_str().unwrap_or("unknown"),
                session["createdAt"].as_str().unwrap_or("unknown"),
            );
            if rec.is_none() {
                out.push_str("  reply: unavailable on this instance\n");
            } else if target_found {
                out.push_str("  reply: targets a newer session\n");
            } else {
                target_found = true;
                let _ = writeln!(out, "  reply: {}", reply_route(root_comment(session)));
            }
            match self.api.last_report(sid).await? {
                Some(report) => {
                    let _ = writeln!(out, "  last {} at {}:", report.kind, report.at);
                    for line in report.body.lines() {
                        let _ = writeln!(out, "    {line}");
                    }
                }
                None => out.push_str("  no report yet\n"),
            }
        }
        Ok(out)
    }
}

impl Linear {
    /// Records the reply in the newest session of this instance and submits it there.
    pub async fn session_reply(
        &self,
        turns: &Arc<Registry<Self>>,
        issue: &str,
        body: &str,
        dry_run: bool,
    ) -> Result<String> {
        if body.trim().is_empty() {
            bail!("the reply is empty; nothing was sent");
        }
        let found = self.api.issue_sessions(issue).await?;
        let (session, rec) = found
            .sessions
            .iter()
            .find_map(|session| {
                let sid = session["id"].as_str()?;
                let rec = self.store.session(sid)?;
                Some((session, rec))
            })
            .with_context(|| format!("{issue} has no agent session of this instance"))?;
        let sid = session["id"].as_str().unwrap_or_default();
        let root = root_comment(session);
        let target = format!("session {sid} on {}, {}", rec.identifier, reply_route(root));
        if dry_run {
            return Ok(format!("would reply in {target}; nothing was sent\n"));
        }
        let receipt = if let Some(root) = root {
            let issue_id = found.issue["id"].as_str().unwrap_or(&rec.issue_id);
            // Hold the lock until the webhook can identify our comment and skip it.
            let mut posted = self.posted_replies.lock().await;
            let comment = self.api.reply_in_thread(issue_id, root, body).await?;
            posted.insert(comment.clone());
            format!(" (comment {comment})")
        } else {
            // Only Linear can create user prompts. A thought records the input without
            // opening another thread or replacing the session's last report.
            let content = thought(&format!("CLI reply\n\n{body}"));
            self.api.post_activity(sid, content, false).await.with_context(|| {
                format!("could not record the reply in session {sid}; check session status before retrying")
            })?;
            String::new()
        };
        tracing::info!("[{sid}] reply from the CLI{receipt}");
        self.start_or_hold(turns, sid, &issue_of(&rec), body.to_string(), Some(body))
            .await;
        Ok(format!("replied in {target}{receipt}\n"))
    }
}

impl Linear {
    /// Whether a `prompted` webhook is for a reply this instance posted itself and already
    /// runs. Forgets the reply, since Linear sends one webhook per comment.
    pub(super) async fn posted_here(&self, p: &Value) -> bool {
        let activity = &p["agentActivity"];
        let Some(comment) = activity["sourceCommentId"]
            .as_str()
            .or_else(|| activity["sourceComment"]["id"].as_str())
        else {
            return false;
        };
        self.posted_replies.lock().await.remove(comment)
    }
}

fn reply_route(root: Option<&str>) -> String {
    match root {
        Some(id) => format!("under comment {id}"),
        None => "as a session activity (no comment thread)".into(),
    }
}

/// The issue fields a session's turn starts from, as a webhook would carry them.
fn issue_of(rec: &SessionRec) -> Value {
    json!({
        "id": rec.issue_id,
        "identifier": rec.identifier,
        "title": rec.title,
        "url": rec.url,
    })
}

/// What mothership is doing for a session: its turn, a prompt it holds, or nothing.
fn turn_state(rec: Option<&SessionRec>, running: bool, turn: Option<Activity>, now: u64) -> String {
    let Some(rec) = rec else {
        return "not a session of this instance".into();
    };
    match (running, turn) {
        (true, Some(turn)) if turn.waiting => format!(
            "waiting on {} background task(s), {}s into the turn",
            turn.background,
            now.saturating_sub(turn.started)
        ),
        (true, Some(turn)) => format!(
            "running for {}s, quiet for {}s, {} background task(s)",
            now.saturating_sub(turn.started),
            now.saturating_sub(turn.last_event),
            turn.background
        ),
        (true, None) => "starting a turn".into(),
        (false, _) if rec.held.is_some() => "idle, a prompt held for the restart".into(),
        (false, _) if rec.mode_pending || rec.pending_prompt.is_some() => {
            "idle, input blocked until its repository or mode is settled".into()
        }
        (false, _) if rec.closed => "idle, the issue is closed".into(),
        (false, _) => "idle".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(waiting: bool) -> Activity {
        Activity {
            workspace: None,
            started: 100,
            last_event: 150,
            background: 2,
            waiting,
        }
    }

    #[test]
    fn says_what_mothership_does_for_the_session() {
        let rec = SessionRec::default();
        assert_eq!(
            turn_state(None, false, None, 0),
            "not a session of this instance"
        );
        assert_eq!(
            turn_state(Some(&rec), true, Some(turn(false)), 160),
            "running for 60s, quiet for 10s, 2 background task(s)"
        );
        assert_eq!(
            turn_state(Some(&rec), true, Some(turn(true)), 160),
            "waiting on 2 background task(s), 60s into the turn"
        );
        assert_eq!(turn_state(Some(&rec), true, None, 0), "starting a turn");
        assert_eq!(turn_state(Some(&rec), false, None, 0), "idle");
    }

    #[test]
    fn says_why_an_idle_session_does_not_run() {
        let held = SessionRec {
            held: Some("go".into()),
            ..SessionRec::default()
        };
        assert!(turn_state(Some(&held), false, None, 0).contains("held for the restart"));
        let blocked = SessionRec {
            mode_pending: true,
            ..SessionRec::default()
        };
        assert!(turn_state(Some(&blocked), false, None, 0).contains("input blocked"));
        let closed = SessionRec {
            closed: true,
            ..SessionRec::default()
        };
        assert_eq!(
            turn_state(Some(&closed), false, None, 0),
            "idle, the issue is closed"
        );
    }
}
