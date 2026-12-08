//! Sessions Linear opens on a pull request in its review, which carry no issue: started on the
//! issue the pull request belongs to, or answered with why not.

use crate::{
    github_scenarios::pr_comment,
    harness::{Ctx, Harness, Setup, git},
    mock::ORG,
    scenarios::{Scenario, body, issue},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

macro_rules! scenarios {
    ($($name:ident),* $(,)?) => {
        &[$((stringify!($name), (|ctx| Box::pin($name(ctx))) as Scenario)),*]
    };
}

pub const ALL: &[(&str, Scenario)] = scenarios![
    linear_review_session_works_on_the_pull_request_head,
    linear_review_session_without_an_issue_is_answered,
    linear_review_session_on_an_owned_pull_request_is_answered,
    linear_session_event_not_handled_is_answered,
];

/// Linear's prompt context for a session on pull request `number` of `o/r`.
fn review_context(number: u64, head: &str) -> String {
    format!(
        "<pull-request-context id=\"pr-{number}\" number=\"{number}\">\
         <url>https://github.com/o/r/pull/{number}</url><owner>o</owner><name>r</name>\
         <source-branch>{head}</source-branch><target-branch>main</target-branch>\
         </pull-request-context>\nResolve the pull request merge conflicts"
    )
}

/// Linear's `created` event for a session opened on a pull request: no issue.
fn created_on_review(sid: &str, context: &str) -> Value {
    json!({
        "type": "AgentSessionEvent", "action": "created", "organizationId": ORG,
        "agentSession": {"id": sid, "issue": null, "issueId": null, "pullRequestId": "pr-9"},
        "promptContext": context,
    })
}

fn prompted_on_review(sid: &str, text: &str) -> Value {
    json!({
        "type": "AgentSessionEvent", "action": "prompted", "organizationId": ORG,
        "agentSession": {"id": sid, "issue": null, "pullRequestId": "pr-9"},
        "agentActivity": {"content": {"body": text}},
    })
}

fn github_setup(head: &str) -> Setup {
    Setup {
        github: true,
        env: vec![("FAKE_GH_HEAD_REF", head.to_string())],
        ..Setup::default()
    }
}

/// A session opened on a pull request whose branch names an issue works in a worktree of its
/// own on the head branch, without moving the issue; its replies and the pull request's GitHub
/// feedback continue it.
async fn linear_review_session_works_on_the_pull_request_head(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, github_setup("alice/sh-8-2")).await?;
    let issue = issue(8, "Ship it.");
    h.mock.add_issue(&issue);
    let context = review_context(9, "alice/sh-8-2");
    ensure!(h.linear(created_on_review("r9", &context)).await? == 200);
    h.activity("r9", "response", 1).await?;
    let call = h
        .prompt_with("Resolve the pull request merge conflicts")
        .await?;
    let prompt = call["prompt"].as_str().context("prompt")?;
    ensure!(
        prompt.contains("opened in Linear on pull request https://github.com/o/r/pull/9 of SH-8"),
        "{prompt}"
    );
    let cwd = Path::new(call["cwd"].as_str().context("cwd")?);
    ensure!(cwd.ends_with("SH-8-pr9"), "{}", cwd.display());
    ensure!(git(cwd, &["branch", "--show-current"])?.trim() == "alice/sh-8-2");
    ensure!(h.mock.read(|r| r.issue_updates.is_empty()), "issue moved");
    ensure!(
        h.mock.read(|r| r.opened_sessions.is_empty()),
        "opened another"
    );

    ensure!(h.linear(created_on_review("r9", &context)).await? == 200);
    h.logged("[r9] linear created: opened by mothership, already started")
        .await?;
    ensure!(h.mock.read(|r| r.issue_updates.is_empty()), "issue moved");

    ensure!(h.linear(prompted_on_review("r9", "hello?")).await? == 200);
    h.activity("r9", "response", 2).await?;
    h.prompt_with("hello?").await?;

    let comment = pr_comment(9, "alice/sh-8-2", "", 91, "@acme-bot and this");
    ensure!(
        h.github("pull_request_review_comment", "d-91", &comment)
            .await?
            == 200
    );
    h.activity("r9", "response", 3).await?;
    ensure!(
        h.mock.read(|r| r.opened_sessions.is_empty()),
        "opened another"
    );
    Ok(())
}

/// A session opened on a pull request that no issue is found for, and its replies, start nothing
/// and are answered with why, in the log and on Linear.
async fn linear_review_session_without_an_issue_is_answered(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, github_setup("feature/login")).await?;
    let context = review_context(9, "feature/login");
    ensure!(h.linear(created_on_review("r9", &context)).await? == 200);
    let error = h.activity("r9", "error", 1).await?;
    ensure!(
        body(&error).starts_with(
            "I couldn't find the Linear issue for https://github.com/o/r/pull/9, so I did not start."
        ),
        "{error}"
    );
    h.logged("[r9] not started: I couldn't find the Linear issue")
        .await?;

    ensure!(h.linear(prompted_on_review("r9", "hello?")).await? == 200);
    let error = h.activity("r9", "error", 2).await?;
    ensure!(body(&error).contains("never started"), "{error}");
    ensure!(h.prompts_with("hello?").is_empty());
    ensure!(h.prompts_with("merge conflicts").is_empty());
    Ok(())
}

/// A session opened on a pull request that a GitHub mention's session already owns starts
/// nothing and names that session; the pull request's feedback still goes there.
async fn linear_review_session_on_an_owned_pull_request_is_answered(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, github_setup("alice/sh-8-2")).await?;
    let issue = issue(8, "Ship it.");
    h.mock.add_issue(&issue);
    let event = "pull_request_review_comment";
    let mention = pr_comment(9, "alice/sh-8-2", "", 91, "@acme-bot first");
    ensure!(h.github(event, "d-91", &mention).await? == 200);
    h.activity("opened-1", "response", 1).await?;

    let context = review_context(9, "alice/sh-8-2");
    ensure!(h.linear(created_on_review("r9", &context)).await? == 200);
    let error = h.activity("r9", "error", 1).await?;
    ensure!(
        body(&error).starts_with(
            "https://github.com/o/r/pull/9 already has a session, on SH-8 \
             (https://linear.app/acme/issue/SH-8)"
        ),
        "{error}"
    );
    h.logged("[r9] not started: https://github.com/o/r/pull/9 already has a session")
        .await?;
    ensure!(h.prompts_with("merge conflicts").is_empty());
    ensure!(h.sessions()?.get("r9").is_none(), "recorded r9");

    let again = pr_comment(9, "alice/sh-8-2", "", 92, "@acme-bot second");
    ensure!(h.github(event, "d-92", &again).await? == 200);
    h.activity("opened-1", "response", 2).await?;
    Ok(())
}

/// An agent session event of an action mothership does not handle is logged and answered.
async fn linear_session_event_not_handled_is_answered(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let event = json!({
        "type": "AgentSessionEvent", "action": "dismissed", "organizationId": ORG,
        "agentSession": {"id": "s1", "issue": issue(1, "")},
    });
    ensure!(h.linear(event).await? == 200);
    let error = h.activity("s1", "error", 1).await?;
    ensure!(
        body(&error) == "I don't handle agent session events of action \"dismissed\".",
        "{error}"
    );
    h.logged("[s1] not started: I don't handle agent session events")
        .await?;
    Ok(())
}
