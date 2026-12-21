//! Gerrit reviews read by polling REST as the agent's account, so hearing them needs no hook on
//! the server, public URL or shared secret: each change message on the agent's own changes that
//! is newer than the last poll goes the way the webhook's events go.

use super::{Hook, api, event::Event, route};
use crate::store::now_secs;
use serde_json::Value;
use std::{sync::Arc, time::Duration};

/// How long before the newest message seen a poll still reads: a message may be indexed a
/// moment after a newer one on another change. Claims keep each message to one turn.
const SLACK: u64 = 60;
/// How much further back than the last poll the changes listed reach, covering a Gerrit clock
/// behind this machine's.
const MARGIN: u64 = 3600;
/// The longest wait between polls while Gerrit fails, in poll intervals.
const MAX_BACKOFF: u32 = 16;

/// Polls now and every `GERRIT_POLL_SECONDS` after, backing off while Gerrit fails, when review
/// feedback is on.
pub fn start(hook: Arc<Hook>) {
    if !hook.cfg.hears_reviews() {
        return;
    }
    let interval = hook.cfg.poll_interval;
    tracing::info!("gerrit: polling reviews every {}s", interval.as_secs());
    tokio::spawn(async move {
        let mut wait = interval;
        loop {
            match poll(&hook).await {
                Ok(()) => wait = interval,
                Err(e) => {
                    wait = backoff(wait, interval);
                    tracing::warn!(
                        "gerrit poll failed: {e:#}; trying again in {}s",
                        wait.as_secs()
                    );
                }
            }
            tokio::time::sleep(wait).await;
        }
    });
}

fn backoff(wait: Duration, interval: Duration) -> Duration {
    (wait * 2).min(interval * MAX_BACKOFF)
}

async fn poll(hook: &Arc<Hook>) -> anyhow::Result<()> {
    let polled = hook.store.gerrit_polled();
    let age = polled.map_or(MARGIN, |at| now_secs().saturating_sub(at) + MARGIN);
    let changes = api::own_changes(&hook.http, &hook.cfg, age).await?;
    let found = written_since(&changes, polled.map_or(0, |at| at.saturating_sub(SLACK)));
    let newest = (found.iter().map(|f| f.written).chain(polled).max()).unwrap_or_else(now_secs);
    let keep = newest.saturating_sub(SLACK);
    if polled.is_none() {
        // The first poll hears nothing: what is on Gerrit already came before mothership listened.
        for f in found.iter().filter(|f| f.written >= keep) {
            hook.store.claim_gerrit_review(&f.key, f.written);
        }
        hook.store.set_gerrit_polled(newest, keep);
        return Ok(());
    }
    (hook.refresh)();
    let projects = hook.gerrit.projects();
    for f in found {
        if !hook.store.claim_gerrit_review(&f.key, f.written) {
            continue;
        }
        let Some(event) = Event::of_message(&hook.cfg.url, f.change, f.message) else {
            continue;
        };
        let watched = !projects.names(&event.project).is_empty();
        if let Err(reason) = event.screen(watched, &hook.cfg) {
            // Who and where only, as for the webhook.
            tracing::debug!(
                "gerrit review by {} on {}: {reason}, ignored",
                event.author.label(),
                event.url
            );
            continue;
        }
        route::handle(Arc::clone(hook), event).await;
    }
    hook.store.set_gerrit_polled(newest, keep);
    Ok(())
}

/// A change message the poll read.
#[derive(Debug)]
struct Found<'a> {
    change: &'a Value,
    message: &'a Value,
    /// `<change>/<message id>`, what claims it.
    key: String,
    /// Unix seconds.
    written: u64,
}

/// The messages of `changes` (`ChangeInfo`s) written at `since` or later, oldest first.
fn written_since(changes: &Value, since: u64) -> Vec<Found<'_>> {
    let mut found = Vec::new();
    for change in changes.as_array().into_iter().flatten() {
        let number = change["_number"].as_u64().unwrap_or_default();
        for message in change["messages"].as_array().into_iter().flatten() {
            let Some(written) = message["date"].as_str().and_then(api::timestamp) else {
                continue;
            };
            let id = message["id"].as_str().unwrap_or_default();
            if written >= since && !id.is_empty() {
                let key = format!("{number}/{id}");
                found.push(Found {
                    change,
                    message,
                    key,
                    written,
                });
            }
        }
    }
    found.sort_by_key(|f| f.written);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_messages_since_the_last_poll_oldest_first() {
        let changes = json!([
            {"_number": 12, "messages": [
                {"id": "a", "date": "2026-11-07 10:00:00.000000000"},
                {"id": "c", "date": "2026-11-07 10:02:00.000000000"},
                {"id": "", "date": "2026-11-07 10:03:00.000000000"},
                {"id": "d", "date": "not a date"},
            ]},
            {"_number": 13, "messages": [{"id": "b", "date": "2026-11-07 10:01:00.000000000"}]},
        ]);
        let since = api::timestamp("2026-11-07 10:01:00").expect("a date");
        let keys: Vec<String> = (written_since(&changes, since).into_iter())
            .map(|f| f.key)
            .collect();
        assert_eq!(keys, ["13/b", "12/c"]);
        assert!(written_since(&json!({}), 0).is_empty());
    }

    #[test]
    fn backs_off_up_to_a_limit() {
        let interval = Duration::from_secs(60);
        assert_eq!(backoff(interval, interval), Duration::from_secs(120));
        let longest = interval * MAX_BACKOFF;
        assert_eq!(backoff(longest / 2 + interval, interval), longest);
    }
}
