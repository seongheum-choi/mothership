//! Linear sessions: a delegation or mention starting a turn, prompts and stop signals reaching
//! it, and the webhook's signature and the workspace's token.

use crate::{
    fake::{HANG, RELEASE},
    harness::{Ctx, Harness, Setup, eventually, exited, git, tool_exited},
    mock,
    scenarios::{
        Scenario, body, created, held_session, issue, main_clone, mentioned, prompted, scenarios,
        stop,
    },
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

pub const ALL: &[(&str, Scenario)] = scenarios![
    linear_session_gets_a_response,
    linear_session_links_the_pull_requests_it_mentions,
    linear_mention_leaves_the_issue_state_alone,
    linear_refuses_other_workspaces_and_bad_signatures,
    linear_token_is_refreshed_at_startup,
    linear_mcp_outlives_a_token_refresh,
    linear_prompt_joins_the_running_turn,
    linear_stop_kills_the_agent,
    linear_agent_that_never_starts_is_stopped,
    missing_claude_bin_shows_before_a_turn,
    claude_bin_is_found_where_the_launch_looks,
];

/// Delegation starts a turn in the issue's worktree, on Linear's branch name, moves the issue
/// to started, and posts the agent's progress and result as activities.
async fn linear_session_gets_a_response(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let issue = issue(1, "Fix the thing.");
    h.mock.add_issue(&issue);
    ensure!(
        h.linear(created("s1", &issue, "<issue>SH-1</issue>"))
            .await?
            == 200
    );

    let response = h.activity("s1", "response", 1).await?;
    ensure!(body(&response) == "Done: <issue>SH-1</issue>", "{response}");
    // The service log says what each turn ran and how it ended, by session and issue.
    h.logged("[s1] turn on SH-1: claude opus in ").await?;
    h.logged("[s1] turn answered after ").await?;
    let thoughts: Vec<String> = h
        .activities("s1")
        .iter()
        .filter(|a| a["type"] == "thought")
        .map(|a| body(a).to_string())
        .collect();
    ensure!(
        thoughts
            .iter()
            .any(|t| t == "Working in `app` (the only configured repository).")
            && thoughts.iter().any(|t| t == "Working on it…")
            && thoughts.iter().any(|t| t == "Looking into it."),
        "{thoughts:?}"
    );
    ensure!(
        h.activities("s1")
            .iter()
            .any(|a| a["type"] == "action" && a["action"] == "Bash"),
        "tool call shown as an action"
    );

    let call = h.prompt_with("<issue>SH-1</issue>").await?;
    let cwd = Path::new(call["cwd"].as_str().context("cwd")?);
    ensure!(
        cwd == h.home.join(".mothership/worktrees/SH-1"),
        "{}",
        cwd.display()
    );
    ensure!(git(cwd, &["symbolic-ref", "--short", "HEAD"])? == "alice/sh-1");
    ensure!(main_clone(cwd)? == h.home.join("src/app").display().to_string());
    ensure!(call["surface"] == "linear" && call["resume"].is_null());

    let update = eventually("issueUpdate", || {
        h.mock.read(|r| r.issue_updates.first().cloned())
    })
    .await?;
    ensure!(
        update == json!({"id": "issue-1", "stateId": "state-started"}),
        "{update}"
    );

    // The next prompt resumes the Claude session the first turn started.
    ensure!(h.linear(prompted("s1", &issue, "And the tests?")).await? == 200);
    let second = h.prompt_with("And the tests?").await?;
    ensure!(
        second["resume"] == format!("fake-{}", call["pid"]),
        "{second}"
    );
    h.activity("s1", "response", 2).await?;
    let updates = h.mock.read(|r| r.issue_updates.clone());
    ensure!(updates.len() == 1, "moved once: {updates:?}");
    ensure!(
        h.mock.read(|r| r.session_updates.is_empty()),
        "no pull request was mentioned, so no external URL update"
    );
    Ok(())
}

/// A pull request URL in a turn's response is added to the session's external URLs once,
/// without fragment or query; mentioning it again in a later turn adds nothing.
async fn linear_session_links_the_pull_requests_it_mentions(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let issue = issue(2, "Open a PR.");
    h.mock.add_issue(&issue);
    // The fake agent answers `Done: <prompt>`, so the prompt puts the URL in the response.
    let context = "Opened https://github.com/acme/app/pull/7#discussion_r1";
    ensure!(h.linear(created("s2", &issue, context)).await? == 200);
    h.activity("s2", "response", 1).await?;
    let update = eventually("agentSessionUpdate", || {
        h.mock.read(|r| r.session_updates.first().cloned())
    })
    .await?;
    let link = json!({"label": "acme/app#7", "url": "https://github.com/acme/app/pull/7"});
    ensure!(
        update == json!({"id": "s2", "input": {"addedExternalUrls": [link]}}),
        "{update}"
    );
    let recorded = eventually("the recorded pull request", || {
        let sessions = h.sessions().ok()?;
        (sessions["s2"]["pull_requests"] == json!([link["url"]])).then_some(())
    })
    .await;
    ensure!(recorded.is_ok(), "{:?}", h.sessions());

    let again = "Still https://github.com/acme/app/pull/7?tab=files";
    ensure!(h.linear(prompted("s2", &issue, again)).await? == 200);
    h.activity("s2", "response", 2).await?;
    let updates = h.mock.read(|r| r.session_updates.clone());
    ensure!(updates.len() == 1, "added once: {updates:?}");
    Ok(())
}

/// A mention may be just a question, so its issue stays where it is; a delegation in the same
/// workspace still moves its own.
async fn linear_mention_leaves_the_issue_state_alone(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let asked = issue(11, "What does this do?");
    h.mock.add_issue(&asked);
    let mention = mentioned(
        "s11",
        &asked,
        "@mothership what does this do?",
        "context of SH-11",
    );
    ensure!(h.linear(mention).await? == 200);
    let response = h.activity("s11", "response", 1).await?;
    ensure!(body(&response) == "Done: context of SH-11", "{response}");

    // Its move, if any, would race this one; waiting for this one gives it time to show.
    let delegated = issue(12, "Do it.");
    h.mock.add_issue(&delegated);
    ensure!(
        h.linear(created("s12", &delegated, "context of SH-12"))
            .await?
            == 200
    );
    h.activity("s12", "response", 1).await?;
    eventually("issueUpdate", || {
        h.mock.read(|r| r.issue_updates.first().cloned())
    })
    .await?;
    let updates = h.mock.read(|r| r.issue_updates.clone());
    ensure!(
        updates == [json!({"id": "issue-12", "stateId": "state-started"})],
        "{updates:?}"
    );
    Ok(())
}

/// Webhooks from another workspace get 403; bad, missing or stale signatures get 401.
async fn linear_refuses_other_workspaces_and_bad_signatures(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let issue = issue(2, "x");
    let mut foreign = created("s2", &issue, "foreign");
    foreign["organizationId"] = json!("org-2");
    ensure!(h.linear(foreign).await? == 403);

    let mut payload = created("s2", &issue, "unsigned");
    payload["webhookTimestamp"] = json!(1);
    let body = payload.to_string().into_bytes();
    let stale = crate::harness::sign(crate::harness::LINEAR_SECRET, &body);
    for signature in ["", "zz", &"0".repeat(64), &stale] {
        let status = h
            .post(
                "/linear-webhook",
                &[("linear-signature", signature)],
                body.clone(),
            )
            .await?;
        ensure!(status == 401, "signature {signature:?} got {status}");
    }
    ensure!(h.mock.read(|r| r.activities.is_empty()));
    ensure!(h.calls("claude").is_empty());
    Ok(())
}

/// A stored token Linear rejects is refreshed through `LINEAR_API_URL` before the workspace
/// is pinned, and the new pair is saved.
async fn linear_token_is_refreshed_at_startup(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        token: mock::EXPIRED_TOKEN,
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    let grants = h.mock.read(|r| r.token_grants.clone());
    ensure!(grants.len() == 1, "{grants:?}");
    ensure!(grants[0]["grant_type"] == "refresh_token" && grants[0]["refresh_token"] == "refresh");
    let state: Value =
        serde_json::from_slice(&std::fs::read(h.home.join(".mothership/state.json"))?)?;
    ensure!(
        state["linear"]["access_token"] == mock::FRESH_TOKEN,
        "{state}"
    );
    Ok(())
}

/// A turn's MCP config points at mothership, not at a Linear token: when the token the turn
/// started with expires, the next MCP request is refreshed and reaches Linear with the new one.
async fn linear_mcp_outlives_a_token_refresh(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let issue = issue(1, "Fix the thing.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s1", &issue, "go")).await? == 200);
    h.activity("s1", "response", 1).await?;

    let config: Value =
        serde_json::from_slice(&std::fs::read(h.home.join(".mothership/mcp/s1.json"))?)?;
    let server = &config["mcpServers"]["linear"];
    let url = server["url"].as_str().context("MCP url")?;
    let auth = server["headers"]["Authorization"]
        .as_str()
        .context("MCP authorization")?;
    ensure!(!config.to_string().contains("Bearer token"), "{config}");

    let http = reqwest::Client::new();
    let refused = http.post(url).body("{}").send().await?;
    ensure!(
        refused.status() == 401,
        "without the secret: {}",
        refused.status()
    );
    ensure!(h.mock.read(|r| r.mcp_tokens.is_empty()));

    let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    let answer = http
        .post(url)
        .header("authorization", auth)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(request)
        .send()
        .await?;
    ensure!(answer.status() == 200, "{}", answer.status());
    ensure!(answer.headers()["mcp-session-id"] == "mcp-1");
    ensure!(answer.headers()["content-type"] == "text/event-stream");
    let body = answer.text().await?;
    ensure!(
        body == format!("event: message\ndata: {request}\n\n"),
        "{body}"
    );
    let tokens = h.mock.read(|r| r.mcp_tokens.clone());
    ensure!(tokens == ["token", mock::FRESH_TOKEN], "{tokens:?}");
    let grants = h.mock.read(|r| r.token_grants.len());
    ensure!(grants == 1, "{grants} token grants");
    Ok(())
}

/// A prompt that arrives mid-turn goes to the running agent instead of a new one.
async fn linear_prompt_joins_the_running_turn(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let (issue, pid, _) = held_session(&h, "s5", 5).await?;
    let more = format!("one more thing {RELEASE}");
    ensure!(h.linear(prompted("s5", &issue, &more)).await? == 200);

    let response = h.activity("s5", "response", 1).await?;
    ensure!(body(&response) == format!("Done: {more}"), "{response}");
    let noted = h.activities("s5");
    ensure!(
        noted
            .iter()
            .any(|a| body(a) == "Got it, adding that to the current work."),
        "{noted:?}"
    );
    let pids: Vec<_> = h.calls("claude").iter().map(|c| c["pid"].clone()).collect();
    ensure!(
        pids == [json!(pid), json!(pid)],
        "one agent took both: {pids:?}"
    );
    Ok(())
}

/// Linear's stop signal kills the running agent and the tool it runs, and says so.
async fn linear_stop_kills_the_agent(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let (issue, pid, tool) = held_session(&h, "s6", 6).await?;
    ensure!(h.linear(stop("s6", &issue)).await? == 200);
    let response = h.activity("s6", "response", 1).await?;
    ensure!(body(&response) == "Stopped.", "{response}");
    h.logged("[s6] turn stopped after ").await?;
    exited(pid).await?;
    tool_exited(tool).await
}

/// An agent that announces no session within `AGENT_START_TIMEOUT` is killed with the tool it
/// runs, and the session gets an error that points at the README's macOS privacy section.
async fn linear_agent_that_never_starts_is_stopped(ctx: Ctx) -> Result<()> {
    let env = vec![("AGENT_START_TIMEOUT", "1".into()), (HANG, "1".into())];
    let h = Harness::start(
        &ctx,
        Setup {
            env,
            ..Setup::default()
        },
    )
    .await?;
    let issue = issue(23, "Hang.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s23", &issue, "context of SH-23")).await? == 200);

    let error = h.activity("s23", "error", 1).await?;
    ensure!(
        body(&error).starts_with("The agent did not start within 1s")
            && body(&error).contains("#agent-does-not-start-macos-privacy-prompts"),
        "{error}"
    );
    let call = h
        .calls("claude")
        .first()
        .cloned()
        .context("fake agent call")?;
    exited(call["pid"].as_u64().context("fake agent pid")?).await?;
    tool_exited(call["tool_pid"].as_u64().context("fake tool pid")?).await
}

/// A `CLAUDE_BIN` that names no file is logged at startup and shown on `/status`, and a turn
/// that fails on it says which setting to fix. A missing `CODEX_BIN` is not reported while Codex
/// is not the default runner.
async fn missing_claude_bin_shows_before_a_turn(ctx: Ctx) -> Result<()> {
    let env = vec![
        ("CLAUDE_BIN", "/nonexistent/claude".into()),
        ("CODEX_BIN", "/nonexistent/codex".into()),
    ];
    let h = Harness::start(
        &ctx,
        Setup {
            env,
            ..Setup::default()
        },
    )
    .await?;
    let status = h.status().await?;
    ensure!(status["missing_bins"] == json!(["CLAUDE_BIN"]), "{status}");
    h.logged(r#"CLAUDE_BIN "/nonexistent/claude" is neither a file"#)
        .await?;

    let issue = issue(24, "Fix it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s24", &issue, "context of SH-24")).await? == 200);
    let error = h.activity("s24", "error", 1).await?;
    ensure!(
        body(&error).contains("spawning /nonexistent/claude (CLAUDE_BIN in mothership's .env)"),
        "{error}"
    );
    Ok(())
}

/// A bare `CLAUDE_BIN` is looked for on the `PATH` the agent gets, the reply wrappers' directory
/// in front of `AGENT_ENV`'s, and the turn runs the copy found there.
async fn claude_bin_is_found_where_the_launch_looks(ctx: Ctx) -> Result<()> {
    let env = vec![
        ("CLAUDE_BIN", "claude".into()),
        ("AGENT_ENV", "FAKE_LOG,PATH".into()),
    ];
    let h = Harness::start(
        &ctx,
        Setup {
            github: true,
            env,
            ..Setup::default()
        },
    )
    .await?;
    let ahead = h.home.join(".mothership/gh-reply/claude");
    std::os::unix::fs::symlink(std::env::current_exe()?, &ahead)?;
    let status = h.status().await?;
    ensure!(status["missing_bins"] == json!([]), "{status}");

    let issue = issue(25, "Fix it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s25", &issue, "context of SH-25")).await? == 200);
    h.activity("s25", "response", 1).await?;
    let call = h.prompt_with("context of SH-25").await?;
    ensure!(call["argv0"] == ahead.display().to_string(), "{call}");
    Ok(())
}
