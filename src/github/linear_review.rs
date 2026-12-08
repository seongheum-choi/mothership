//! A Linear agent session opened on a pull request in Linear's review, which carries no issue:
//! the pull request its prompt context names, its head branch, and the Linear issue it belongs
//! to, found as for a GitHub mention.

use super::{
    GitHub,
    feedback::Head,
    open::{find_issue, repo_for},
};
use crate::{
    linear::ReviewSessions,
    store::{PullRequestRef, Store},
};
use serde_json::Value;

/// What a session opened on a pull request works on.
pub struct ReviewSession {
    /// The issue as [`crate::linear::Linear::issue_by_key`] returns it.
    pub issue: Value,
    /// Repository name in `repos.json`.
    pub repo: String,
    /// The pull request's head branch, which the session's worktree checks out.
    pub branch: String,
    pub pull_request: PullRequestRef,
    /// The repositories whose origin the pull request is in, where a session may already own it.
    pub names: Vec<String>,
}

impl GitHub {
    /// The pull request Linear's `context` names and the issue it belongs to, or why the
    /// session cannot work on it, as the answer for the requester. `sessions` looks the issue
    /// up; `store` has the other sessions of the issue, whose repository the new one shares.
    pub async fn review_session(
        &self,
        sessions: &ReviewSessions,
        store: &Store,
        context: &str,
    ) -> Result<ReviewSession, String> {
        let pr = pull_request_in(context).ok_or(
            "This session has no Linear issue, and I couldn't find a GitHub pull request in its \
             context, so I did not start.",
        )?;
        let url = &pr.url;
        let origins = self.origins();
        let names = origins.names(&pr.repo);
        if names.is_empty() {
            return Err(format!(
                "{url} is not in one of my repositories, so I did not start."
            ));
        }
        let path = format!("repos/{}/pulls/{}", pr.repo, pr.number);
        let view = self
            .gh(&pr.repo, &["api", &path])
            .await
            .and_then(|out| serde_json::from_slice::<Value>(&out).map_err(anyhow::Error::from));
        let view = view.map_err(|e| {
            tracing::warn!("github {url}: looking up the pull request failed: {e:#}");
            format!("I couldn't look up {url} on GitHub, so I did not start. Try again later.")
        })?;
        let Some(head) = Head::of(&view).filter(|h| h.same_repo(&pr.repo)) else {
            return Err(format!(
                "The head branch of {url} is not in {}, so I did not start.",
                pr.repo
            ));
        };
        let body = view["body"].as_str().unwrap_or_default();
        let Some(issue) = find_issue(sessions, url, body, &head.branch).await else {
            return Err(format!(
                "I couldn't find the Linear issue for {url}, so I did not start. Link the issue \
                 in the description (`https://linear.app/<workspace>/issue/<KEY-123>`) or name \
                 the branch after it (`<key-123>-…`), then start a new session."
            ));
        };
        let repo = repo_for(store, issue["id"].as_str().unwrap_or_default(), &names);
        Ok(ReviewSession {
            issue,
            repo,
            branch: head.branch,
            pull_request: pr,
            names: names.iter().map(ToString::to_string).collect(),
        })
    }
}

/// The first GitHub pull request URL in the `<pull-request-context>` block of Linear's prompt
/// context. Outside it, a URL may be one the issue text or a comment mentions.
fn pull_request_in(context: &str) -> Option<PullRequestRef> {
    const HOST: &str = "https://github.com/";
    let start = context.find("<pull-request-context")?;
    let block = &context[start..];
    let from = block
        .find("</pull-request-context>")
        .map_or(block, |end| &block[..end]);
    let name_ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    from.match_indices(HOST).find_map(|(i, _)| {
        // `xhttps://github.com/…` is some other text, not a URL.
        let before = from[..i].chars().next_back();
        if before.is_some_and(|c| !c.is_whitespace() && c != '>' && c != '"') {
            return None;
        }
        let mut parts = from[i + HOST.len()..].splitn(4, '/');
        let (owner, name) = (parts.next()?, parts.next()?);
        if !name_ok(owner) || !name_ok(name) || parts.next()? != "pull" {
            return None;
        }
        let rest = parts.next()?;
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let number = rest[..digits].parse().ok()?;
        let repo = format!("{owner}/{name}");
        Some(PullRequestRef {
            url: format!("https://github.com/{repo}/pull/{number}"),
            repo,
            number,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `inner` in a `<pull-request-context>` block, after issue text that names another one.
    fn block(inner: &str) -> String {
        format!(
            "<issue>see https://github.com/o/other/pull/1</issue>\n\
             <pull-request-context id=\"x\" number=\"7\">{inner}</pull-request-context>\n\
             <comment>and https://github.com/o/later/pull/2</comment>"
        )
    }

    #[test]
    fn the_pull_request_comes_from_its_context_block() {
        let context = block(
            "<url>https://github.com/acme/app.js/pull/7#discussion_r1</url>\
             <source-branch>alice/sh-8</source-branch>",
        );
        let pr = pull_request_in(&context).expect("a pull request");
        for inner in [
            "https://github.com/o/r/pull/3",
            "PR: https://github.com/o/r/pull/3",
            "<url href=\"https://github.com/o/r/pull/3\"/>",
        ] {
            let pr = pull_request_in(&block(inner)).expect(inner);
            assert_eq!((pr.repo.as_str(), pr.number), ("o/r", 3), "{inner}");
        }
        assert_eq!(
            (pr.repo.as_str(), pr.number, pr.url.as_str()),
            ("acme/app.js", 7, "https://github.com/acme/app.js/pull/7")
        );
    }

    #[test]
    fn what_is_not_a_pull_request_url_in_the_block_is_skipped() {
        assert!(
            pull_request_in("<issue>https://github.com/o/r/pull/7</issue>").is_none(),
            "no block"
        );
        for inner in [
            "",
            "https://github.com/o/r/issues/7",
            "https://github.com/o/r/pull/",
            "https://github.com/o/r",
            "https://github.com/<o>/r/pull/7",
            "https://notgithub.com/o/r/pull/7",
            "xhttps://github.com/o/r/pull/7",
            "github.com/o/r/pull/7",
        ] {
            assert!(pull_request_in(&block(inner)).is_none(), "{inner}");
        }
    }
}
