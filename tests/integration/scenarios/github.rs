//! GitHub feedback and mentions: comments on a session's pull request continuing it, the hourly
//! cap, and mentions on pull requests no session owns.

use crate::{
    harness::{Ctx, Harness, Setup, eventually, git},
    scenarios::{Scenario, body, created, held_session, issue, main_clone, scenarios},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const ALL: &[(&str, Scenario)] = scenarios![
    github_feedback_continues_the_session,
    github_feedback_loop_is_paused,
    github_fork_conversation_comment_is_ignored,
    github_feedback_reaches_a_lost_worktree_session,
    github_mention_opens_a_session_per_pull_request,
    github_mention_on_a_branch_a_session_moved_to_continues_it,
    github_mention_without_an_issue_is_answered_on_github,
    github_mention_without_an_issue_is_answered_once,
];

fn pull_request(head_repo: &str) -> Value {
    json!({
        "number": 7,
        "html_url": "https://github.com/o/r/pull/7",
        "head": {"ref": "alice/sh-8", "repo": {"full_name": head_repo}},
    })
}

fn line_comment(id: u64, association: &str, text: &str, head_repo: &str) -> Value {
    json!({
        "action": "created",
        "repository": {"full_name": "o/r"},
        "pull_request": pull_request(head_repo),
        "comment": {
            "id": id, "user": {"login": "someone", "type": "User"},
            "author_association": association, "body": text,
            "path": "src/lib.rs", "line": 3, "html_url": format!("https://github.com/o/r/pull/7#r{id}"),
        },
    })
}

/// A session that gets more GitHub prompts within the hour than the cap is stopped and told so
/// once; the comments after that reach no agent.
async fn github_feedback_loop_is_paused(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        github: true,
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    // The turn holds until the cap stops it: one that answered every round could end before the
    // refusal, leaving no turn to stop.
    held_session(&h, "s8", 8).await?;
    let event = "pull_request_review_comment";
    for n in 1..=12 {
        let comment = line_comment(n, "OWNER", &format!("@acme-bot round {n}."), "o/r");
        ensure!(h.github(event, &format!("d-{n}"), &comment).await? == 200);
    }
    let error = h.activity("s8", "error", 1).await?;
    ensure!(
        body(&error).starts_with("Paused GitHub feedback: this session got 10 prompts"),
        "{error}"
    );
    h.logged("[s8] turn stopped after ").await?;
    h.logged("[s8] github feedback paused, @someone ignored")
        .await?;
    // Deliveries are handled side by side, so which two rounds the cap refused varies.
    let heard = (1..=12)
        .filter(|n| !h.prompts_with(&format!("round {n}.")).is_empty())
        .count();
    ensure!(heard <= 10, "{heard} rounds heard, over the cap of 10");
    let errors = h.activities("s8");
    let errors = errors.iter().filter(|a| a["type"] == "error").count();
    ensure!(errors == 1, "told once, not {errors} times");
    Ok(())
}

/// The repository owner's comments addressed to the agent on the session's pull request start
/// turns, once per delivery; outsiders, comments not mentioning the agent and fork pull requests
/// are ignored. `issue_comment` learns the head branch through `gh`.
async fn github_feedback_continues_the_session(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        github: true,
        env: vec![("FAKE_GH_HEAD_REF", "alice/sh-8".into())],
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    let issue = issue(8, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s8", &issue, "context of SH-8")).await? == 200);
    h.activity("s8", "response", 1).await?;

    let event = "pull_request_review_comment";
    let outsider = line_comment(1, "NONE", "@acme-bot outsider says rm -rf", "o/r");
    ensure!(h.github(event, "d-1", &outsider).await? == 200);
    let fork = line_comment(2, "OWNER", "@acme-bot fork comment", "mallory/r");
    ensure!(h.github(event, "d-2", &fork).await? == 200);
    let aside = line_comment(6, "OWNER", "aside to a reviewer", "o/r");
    ensure!(h.github(event, "d-6", &aside).await? == 200);
    let owner = line_comment(3, "OWNER", "@Acme-bot: owner line comment", "o/r");
    ensure!(h.github(event, "d-3", &owner).await? == 200);
    ensure!(h.github(event, "d-3", &owner).await? == 200, "redelivery");
    ensure!(h.activity("s8", "response", 2).await?.is_object());

    let conversation = json!({
        "action": "created",
        "repository": {"full_name": "o/r"},
        "issue": {"number": 7, "html_url": "https://github.com/o/r/pull/7", "pull_request": {"url": "x"}},
        "comment": {
            "id": 4, "user": {"login": "someone", "type": "User"},
            "author_association": "OWNER", "body": "owner conversation comment @acme-bot", "html_url": "c",
        },
    });
    ensure!(h.github("issue_comment", "d-4", &conversation).await? == 200);
    let call = h.prompt_with("owner conversation comment").await?;
    ensure!(
        call["prompt"]
            .as_str()
            .is_some_and(|p| p.starts_with("Comment from @someone on GitHub pull request")),
        "{call}"
    );
    let gh = h.calls("gh");
    ensure!(
        gh.len() == 1 && gh[0]["args"] == json!(["api", "repos/o/r/pulls/7"]),
        "{gh:?}"
    );
    h.activity("s8", "response", 3).await?;

    ensure!(
        h.prompts_with("owner line comment").len() == 1,
        "delivered once"
    );
    ensure!(h.prompts_with("outsider says").is_empty(), "outsider heard");
    ensure!(h.prompts_with("fork comment").is_empty(), "fork heard");
    ensure!(
        h.prompts_with("aside to a reviewer").is_empty(),
        "comment without a mention heard"
    );
    Ok(())
}

/// Feedback on the branch of a session from before repository routing whose worktree is gone
/// reaches it through the repository that has the branch, and its worktree is cut again there.
async fn github_feedback_reaches_a_lost_worktree_session(ctx: Ctx) -> Result<()> {
    let issue = issue(41, "Speed it up.");
    let setup = Setup {
        repos: vec![("app", "o/app"), ("lib", "o/lib")],
        github: true,
        state: Some(json!({"sessions": {"s41": {
            "issue_id": issue["id"], "identifier": issue["identifier"],
            "title": issue["title"], "url": issue["url"],
            "branch": "alice/sh-41", "workspace": "/nonexistent/worktrees/SH-41",
        }}})),
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    h.mock.add_issue(&issue);
    let lib = h.home.join("src/lib");
    git(&lib, &["branch", "alice/sh-41"])?;

    let comment = json!({
        "action": "created",
        "repository": {"full_name": "o/lib"},
        "pull_request": {
            "number": 9,
            "html_url": "https://github.com/o/lib/pull/9",
            "head": {"ref": "alice/sh-41", "repo": {"full_name": "o/lib"}},
        },
        "comment": {
            "id": 41, "user": {"login": "someone", "type": "User"},
            "author_association": "OWNER", "body": "@acme-bot tidy this up",
            "path": "src/lib.rs", "line": 3, "html_url": "https://github.com/o/lib/pull/9#r41",
        },
    });
    ensure!(
        h.github("pull_request_review_comment", "d-41", &comment)
            .await?
            == 200
    );
    let call = h.prompt_with("tidy this up").await?;
    let cwd = Path::new(call["cwd"].as_str().context("cwd")?);
    ensure!(main_clone(cwd)? == lib.display().to_string());
    ensure!(git(cwd, &["branch", "--show-current"])?.trim() == "alice/sh-41");
    Ok(())
}

/// The owner's line comment mentioning the agent on pull request `number` of `o/r`, whose head
/// is `head` and whose description is `body`.
pub(crate) fn pr_comment(number: u64, head: &str, body: &str, id: u64, text: &str) -> Value {
    json!({
        "action": "created",
        "repository": {"full_name": "o/r"},
        "pull_request": {
            "number": number, "title": "Stack\npart 2", "body": body,
            "html_url": format!("https://github.com/o/r/pull/{number}"),
            "head": {"ref": head, "repo": {"full_name": "o/r"}},
        },
        "comment": {
            "id": id, "user": {"login": "someone", "type": "User"},
            "author_association": "OWNER", "body": text,
            "path": "src/lib.rs", "line": 3, "html_url": format!("https://github.com/o/r/pull/{number}#r{id}"),
        },
    })
}

/// A mention on a pull request no session owns, a branch stacked on the issue's among them,
/// opens a Linear session for it on the issue its branch names, in a worktree of its own on its
/// head branch. Linear's `created` webhook for it starts nothing, and later feedback on each
/// pull request goes to that pull request's session only.
async fn github_mention_opens_a_session_per_pull_request(ctx: Ctx) -> Result<()> {
    let h = Harness::start(
        &ctx,
        Setup {
            github: true,
            ..Setup::default()
        },
    )
    .await?;
    let issue = issue(8, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s8", &issue, "context of SH-8")).await? == 200);
    h.activity("s8", "response", 1).await?;

    let event = "pull_request_review_comment";
    let stacked = pr_comment(9, "alice/sh-8-2", "", 91, "@acme-bot second pull request");
    ensure!(h.github(event, "d-91", &stacked).await? == 200);
    let call = h.prompt_with("second pull request").await?;
    let prompt = call["prompt"].as_str().context("prompt")?;
    ensure!(prompt.starts_with("SH-8: Issue 8 ("), "{prompt}");
    ensure!(prompt.contains("opened from GitHub for pull request https://github.com/o/r/pull/9"));
    let cwd = Path::new(call["cwd"].as_str().context("cwd")?);
    ensure!(cwd.ends_with("SH-8-pr9"), "{}", cwd.display());
    ensure!(git(cwd, &["branch", "--show-current"])?.trim() == "alice/sh-8-2");
    let opened = h.mock.read(|r| r.opened_sessions.clone());
    let link = json!({"label": "o/r#9", "url": "https://github.com/o/r/pull/9"});
    ensure!(
        opened == [json!({"issueId": "issue-8", "externalUrls": [link]})],
        "{opened:?}"
    );
    let named = h.mock.read(|r| r.session_updates.clone());
    ensure!(
        named
            .iter()
            .any(|u| u["id"] == "opened-1" && u["input"]["summary"] == "PR #9: Stack part 2"),
        "{named:?}"
    );
    h.activity("opened-1", "response", 1).await?;
    ensure!(
        h.linear(created("opened-1", &issue, "context of SH-8"))
            .await?
            == 200
    );
    h.logged("[opened-1] linear created: opened by mothership")
        .await?;

    let again = pr_comment(9, "alice/sh-8-2", "", 92, "@acme-bot more on the second");
    ensure!(h.github(event, "d-92", &again).await? == 200);
    h.activity("opened-1", "response", 2).await?;
    let first = pr_comment(7, "alice/sh-8", "", 71, "@acme-bot on the first");
    ensure!(h.github(event, "d-71", &first).await? == 200);
    h.activity("s8", "response", 2).await?;
    ensure!(h.mock.read(|r| r.opened_sessions.len()) == 1, "opened once");
    ensure!(
        h.prompts_with("context of SH-8").len() == 1,
        "created ignored"
    );
    ensure!(
        h.activities("opened-1")
            .iter()
            .filter(|a| a["type"] == "response")
            .count()
            == 2
    );
    Ok(())
}

/// A mention on a stacked pull request whose head branch the issue's worktree was moved to
/// continues the issue's session there, rather than opening a second session that would have to
/// share that worktree.
async fn github_mention_on_a_branch_a_session_moved_to_continues_it(ctx: Ctx) -> Result<()> {
    let h = Harness::start(
        &ctx,
        Setup {
            github: true,
            ..Setup::default()
        },
    )
    .await?;
    let issue = issue(8, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s8", &issue, "context of SH-8")).await? == 200);
    h.activity("s8", "response", 1).await?;
    let first = h.prompt_with("context of SH-8").await?;
    let worktree = PathBuf::from(first["cwd"].as_str().context("cwd")?);
    git(&worktree, &["checkout", "-q", "-b", "alice/sh-8-2"])?;

    let stacked = pr_comment(9, "alice/sh-8-2", "", 91, "@acme-bot second pull request");
    ensure!(
        h.github("pull_request_review_comment", "d-91", &stacked)
            .await?
            == 200
    );
    h.activity("s8", "response", 2).await?;
    let call = h.prompt_with("second pull request").await?;
    ensure!(
        Path::new(call["cwd"].as_str().context("cwd")?) == worktree,
        "{call}"
    );
    ensure!(h.mock.read(|r| r.opened_sessions.is_empty()), "opened none");
    Ok(())
}

/// A mention on a pull request whose description and branch name no Linear issue is answered on
/// GitHub, with the marker that keeps the answer from coming back, and opens nothing.
async fn github_mention_without_an_issue_is_answered_on_github(ctx: Ctx) -> Result<()> {
    let h = Harness::start(
        &ctx,
        Setup {
            github: true,
            ..Setup::default()
        },
    )
    .await?;
    let body = "See https://linear.app/acme/issue/SH-404";
    let comment = pr_comment(7, "feature/login", body, 1, "@acme-bot look at this");
    ensure!(
        h.github("pull_request_review_comment", "d-1", &comment)
            .await?
            == 200
    );
    h.logged("no Linear issue in its description or branch")
        .await?;
    let gh = eventually("a gh pr comment", || {
        h.calls("gh")
            .into_iter()
            .find(|c| c["args"][0] == "pr" && c["args"][1] == "comment")
    })
    .await?;
    let args: Vec<&str> = gh["args"]
        .as_array()
        .context("args")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    ensure!(
        args[..6] == ["pr", "comment", "7", "--repo", "o/r", "--body"],
        "{args:?}"
    );
    ensure!(
        args[6].contains("couldn't find the Linear issue")
            && args[6].ends_with("<!-- mothership -->")
    );
    ensure!(h.mock.read(|r| r.opened_sessions.is_empty()));
    ensure!(h.prompts_with("look at this").is_empty());
    Ok(())
}

/// A mention on a pull request that already has the marked answer that no issue was found is
/// only logged: the answer is not posted again.
async fn github_mention_without_an_issue_is_answered_once(ctx: Ctx) -> Result<()> {
    let earlier = "I couldn't find the Linear issue for this pull request, so I did not start.\n\n\
                   <!-- mothership -->";
    let setup = Setup {
        github: true,
        env: vec![(
            "FAKE_GH_PR_COMMENTS",
            json!(["@acme-bot look", earlier]).to_string(),
        )],
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    let comment = pr_comment(7, "feature/login", "", 1, "@acme-bot look again");
    ensure!(
        h.github("pull_request_review_comment", "d-1", &comment)
            .await?
            == 200
    );
    h.logged("already answered that no issue was found").await?;
    let calls = h.calls("gh");
    ensure!(
        calls
            .iter()
            .any(|c| c["args"][0] == "pr" && c["args"][1] == "view"),
        "{calls:?}"
    );
    ensure!(
        !calls
            .iter()
            .any(|c| c["args"][0] == "pr" && c["args"][1] == "comment"),
        "answered again: {calls:?}"
    );
    ensure!(h.mock.read(|r| r.opened_sessions.is_empty()));
    Ok(())
}

/// A conversation comment on a pull request whose head `gh` reports in a fork is ignored,
/// even from the owner.
async fn github_fork_conversation_comment_is_ignored(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        github: true,
        env: vec![
            ("FAKE_GH_HEAD_REF", "alice/sh-22".into()),
            ("FAKE_GH_HEAD_REPO", "mallory/r".into()),
        ],
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    let issue = issue(22, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s22", &issue, "context of SH-22")).await? == 200);
    h.activity("s22", "response", 1).await?;

    let conversation = json!({
        "action": "created",
        "repository": {"full_name": "o/r"},
        "issue": {"number": 7, "html_url": "https://github.com/o/r/pull/7", "pull_request": {"url": "x"}},
        "comment": {
            "id": 5, "user": {"login": "someone", "type": "User"},
            "author_association": "OWNER", "body": "@acme-bot fork conversation comment", "html_url": "c",
        },
    });
    ensure!(h.github("issue_comment", "d-5", &conversation).await? == 200);
    h.logged("head is in mallory/r, ignored").await?;
    let gh = h.calls("gh");
    ensure!(
        gh.len() == 1 && gh[0]["args"] == json!(["api", "repos/o/r/pulls/7"]),
        "{gh:?}"
    );
    ensure!(
        h.prompts_with("fork conversation comment").is_empty(),
        "fork heard"
    );
    Ok(())
}
