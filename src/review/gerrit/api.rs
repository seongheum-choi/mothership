//! Gerrit's REST API as the agent's account: the changes the poll reads, and the review an event
//! or a polled message announced.

use super::{
    event::{Account, Event},
    reply::TAG,
};
use crate::config::GerritConfig;
use anyhow::{Context, Result, bail};
use serde_json::Value;

/// An inline or patch set level comment of a review.
#[derive(Debug, PartialEq)]
pub(super) struct Comment {
    pub(super) id: String,
    /// The file, or `/PATCHSET_LEVEL` and `/COMMIT_MSG`.
    pub(super) path: String,
    pub(super) line: Option<u64>,
    pub(super) patch_set: u64,
    pub(super) message: String,
}

/// A review's comments, and the change message it claims, when it is found.
#[derive(Debug, PartialEq)]
pub(super) struct Review {
    /// `<change>/<message id>` and when it was written (Unix seconds).
    pub(super) claim: Option<(String, u64)>,
    pub(super) comments: Vec<Comment>,
}

/// `GET <GERRIT_URL>/a/<path>?<query>`, with Gerrit's `)]}'` guard line taken off the JSON.
async fn get(
    http: &reqwest::Client,
    cfg: &GerritConfig,
    path: &str,
    query: &[(&str, &str)],
) -> Result<Value> {
    let res = http
        .get(format!("{}/a/{path}", cfg.url))
        .query(query)
        .basic_auth(&cfg.username, Some(&cfg.http_password))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?;
    let status = res.status();
    let text = res.text().await.with_context(|| format!("GET {path}"))?;
    if !status.is_success() {
        bail!("GET {path}: {status}: {}", text.trim());
    }
    let json = text.trim_prefix(")]}'");
    serde_json::from_str(json).with_context(|| format!("GET {path}: not JSON"))
}

/// The changes the agent's account or the upload account owns that were updated within the last
/// `age` seconds, with their messages and their authors' emails (`ChangeInfo`s).
pub(super) async fn own_changes(
    http: &reqwest::Client,
    cfg: &GerritConfig,
    age: u64,
) -> Result<Value> {
    // shortcut: one page (Gerrit's query limit, newest first), ignoring `_more_changes`; page
    // with `S=` if one poll interval ever sees that many changes updated.
    let q = owned(cfg.uploader.as_ref().map(|u| u.username.as_str()), age);
    let query = [
        ("q", q.as_str()),
        ("o", "MESSAGES"),
        ("o", "DETAILED_ACCOUNTS"),
    ];
    get(http, cfg, "changes/", &query).await
}

fn owned(uploader: Option<&str>, age: u64) -> String {
    match uploader {
        Some(name) => format!("(owner:self OR owner:{name}) -age:{age}s"),
        None => format!("owner:self -age:{age}s"),
    }
}

/// The review `event` announced, or `None` when it is the agent's own.
pub(super) async fn review(
    http: &reqwest::Client,
    cfg: &GerritConfig,
    event: &Event,
) -> Result<Option<Review>> {
    let messages = get(
        http,
        cfg,
        &format!("changes/{}/messages", event.number),
        &[],
    )
    .await?;
    let comments = get(
        http,
        cfg,
        &format!("changes/{}/comments", event.number),
        &[],
    )
    .await?;
    Ok(select(&messages, &comments, event))
}

/// Finds the event's change message among `messages` (`ChangeMessageInfo`s): the one with its
/// id, or for an event, which names none, the author's newest with the event's text. The
/// review's comments are the author's in `comments` (path to
/// `CommentInfo`s) written when it was: Gerrit stamps a review's message and comments with one
/// time, kept to the second in the message. Without such a message, the event's text stands
/// alone rather than borrow another review's comments.
fn select(messages: &Value, comments: &Value, event: &Event) -> Option<Review> {
    let second = |v: &Value| s(v).get(..19).unwrap_or_default().to_string();
    let message = messages
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| match &event.id {
            Some(id) => s(&m["id"]) == id,
            None => {
                Account::of(&m["author"]).same(&event.author)
                    && s(&m["message"]).trim() == event.message.trim()
            }
        })
        .max_by_key(|m| s(&m["date"]));
    let Some(message) = message else {
        return Some(Review {
            claim: None,
            comments: Vec::new(),
        });
    };
    if message["tag"] == TAG {
        return None;
    }
    let claim = format!("{}/{}", event.number, s(&message["id"]));
    let claim = Some((claim, timestamp(s(&message["date"])).unwrap_or_default()));
    let written = second(&message["date"]);
    let mut found = Vec::new();
    for (path, list) in comments.as_object().into_iter().flatten() {
        for c in list.as_array().into_iter().flatten() {
            if second(&c["updated"]) == written
                && c["tag"] != TAG
                && Account::of(&c["author"]).same(&event.author)
            {
                found.push(Comment {
                    id: s(&c["id"]).to_string(),
                    path: path.clone(),
                    line: c["line"].as_u64(),
                    patch_set: c["patch_set"].as_u64().unwrap_or(event.patch_set),
                    message: s(&c["message"]).trim().to_string(),
                });
            }
        }
    }
    Some(Review {
        claim,
        comments: found,
    })
}

/// A Gerrit timestamp (`2026-11-07 10:05:00.000000000`, in UTC) as Unix seconds.
pub(super) fn timestamp(date: &str) -> Option<u64> {
    let field = |range: std::ops::Range<usize>| date.get(range)?.parse::<i64>().ok();
    let (y, m, d) = (field(0..4)?, field(5..7)?, field(8..10)?);
    let (h, min, sec) = (field(11..13)?, field(14..16)?, field(17..19)?);
    // Days from 1970-01-01 to the date in the proleptic Gregorian calendar, after Howard
    // Hinnant's `days_from_civil`, with years starting in March.
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + min * 60 + sec).ok()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::gerrit::tests::event;
    use serde_json::json;

    #[test]
    fn picks_the_comments_written_with_the_review() {
        let event = event();
        let alice = json!({"_account_id": 1, "name": "Alice", "email": "alice@example.com"});
        let other = json!({"_account_id": 2, "email": "other@example.com"});
        let messages = json!([
            {"id": "m1", "author": alice, "date": "2026-11-07 10:00:00.000000000", "message": "Patch Set 1:\n\n(1 comment)"},
            {"id": "m2", "author": alice, "date": "2026-11-07 10:05:00.000000000", "message": event.message},
            {"id": "m3", "author": alice, "date": "2026-11-07 10:06:00.000000000", "message": "Patch Set 2: Code-Review+1"},
            {"id": "m4", "author": other, "date": "2026-11-07 10:05:00.000000000", "message": event.message},
        ]);
        let comment = |id: &str, author: &Value, updated: &str, line: Option<u64>| json!({"id": id, "author": author, "updated": updated, "line": line, "patch_set": 2, "message": format!(" {id} text ")});
        let comments = json!({
            "src/lib.rs": [
                comment("old", &alice, "2026-11-07 10:00:00.000000000", Some(1)),
                comment("new", &alice, "2026-11-07 10:05:00.123000000", Some(3)),
                comment("theirs", &other, "2026-11-07 10:05:00.000000000", Some(3)),
            ],
            "/PATCHSET_LEVEL": [comment("top", &alice, "2026-11-07 10:05:00.000000000", None)],
        });
        let review = select(&messages, &comments, &event).expect("not the agent's own");
        let when = timestamp("2026-11-07 10:05:00.000000000");
        assert_eq!(review.claim, Some(("12/m2".into(), when.expect("a date"))));
        let found = review.comments;
        let ids: Vec<&str> = found.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            ["top", "new"],
            "the exact message wins over a newer one"
        );
        assert_eq!(
            found[1],
            Comment {
                id: "new".into(),
                path: "src/lib.rs".into(),
                line: Some(3),
                patch_set: 2,
                message: "new text".into(),
            }
        );
        let polled = Event {
            id: Some("m3".into()),
            ..event
        };
        let review = select(&messages, &comments, &polled).expect("not the agent's own");
        assert_eq!(review.claim.map(|(key, _)| key).as_deref(), Some("12/m3"));
        assert!(review.comments.is_empty(), "m3 wrote no comments");
    }

    #[test]
    fn lists_the_upload_accounts_changes_too() {
        assert_eq!(owned(None, 60), "owner:self -age:60s");
        assert_eq!(
            owned(Some("alice"), 60),
            "(owner:self OR owner:alice) -age:60s"
        );
    }

    #[test]
    fn gerrit_timestamps_are_utc_seconds() {
        assert_eq!(timestamp("1970-01-01 00:00:00.000000000"), Some(0));
        assert_eq!(timestamp("2000-03-01 00:00:01"), Some(951_868_801));
        assert_eq!(timestamp("2024-02-29 23:59:59.5"), Some(1_709_251_199));
        assert_eq!(
            timestamp("2026-11-07 10:05:00.000000000"),
            Some(1_794_045_900)
        );
        assert_eq!(timestamp("1969-12-31 23:59:59"), None);
        assert_eq!(timestamp("2026-11-07"), None);
    }

    #[test]
    fn the_agents_own_review_is_dropped() {
        let event = event();
        let author = json!({"email": "alice@example.com"});
        let tagged = json!([{"author": author, "date": "2026-11-07 10:05:00.000000000", "message": event.message, "tag": TAG}]);
        assert_eq!(select(&tagged, &json!({}), &event), None);
        let alone = Some(Review {
            claim: None,
            comments: Vec::new(),
        });
        let none = json!([{"author": {"email": "x@example.com"}, "date": "d", "message": "m"}]);
        assert_eq!(
            select(&none, &json!({}), &event),
            alone,
            "no message by the author: the event's text alone"
        );
        let other = json!([{"author": author, "date": "2026-11-07 10:06:00.000000000", "message": "Patch Set 3: Code-Review+1"}]);
        let comments = json!({"src/lib.rs": [
            {"id": "c9", "author": author, "updated": "2026-11-07 10:06:00.000000000", "message": "other review"},
        ]});
        assert_eq!(
            select(&other, &comments, &event).map(|r| r.comments),
            Some(Vec::new()),
            "another review's message lends it no comments"
        );
    }
}
