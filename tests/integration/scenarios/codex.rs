//! The Codex runner: turns on Codex, Claude Code's usage limit moving them there, and the
//! `[runner=…]` directive.

use crate::{
    fake::{CLAUDE_LIMIT, CODEX_RELEASE, CODEX_SCRIPT, EGRESS_PROBE, HOLD, RELEASE},
    harness::{Ctx, Harness, Setup, eventually},
    scenarios::{
        Scenario, argv, body, created, flag, issue, mentioned, prompted, scenarios, thoughts,
    },
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::path::{Path, PathBuf};

pub const ALL: &[(&str, Scenario)] = scenarios![
    codex_runner_answers_with_thoughts_and_a_response,
    codex_runner_resumes_the_thread_with_a_prompt_from_mid_turn,
    codex_runner_refuses_without_a_host_sandbox,
    codex_runner_reaches_only_allowed_domains,
    claude_usage_limit_tries_another_account_first,
    claude_usage_limit_moves_turns_to_codex_until_it_resets,
    runner_directive_keeps_the_session_on_codex,
    runner_directive_keeps_the_session_on_claude_at_the_limit,
];

/// What the fake codex plays back: reasoning, a progress message, a command and the answer.
const CODEX_TURN: &str = r#"{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"Looking into it."}}
{"type":"item.completed","item":{"id":"progress","type":"agent_message","text":"Checking the worktree."}}
{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"ls","aggregated_output":"","exit_code":null,"status":"in_progress"}}
{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"ls","aggregated_output":"","exit_code":0,"status":"completed"}}
{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"Done: {prompt}"}}
{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":0,"output_tokens":5,"reasoning_output_tokens":2}}
"#;

/// An instance whose `.env` says `AGENT_RUNNER=codex`, with the fake codex's script in place.
async fn codex_harness(ctx: &Ctx) -> Result<Harness> {
    let h = Harness::start(ctx, Setup::default()).await?;
    std::fs::write(h.dir.join(CODEX_SCRIPT), CODEX_TURN)?;
    std::fs::write(h.home.join(".mothership/.env"), "AGENT_RUNNER=codex\n")?;
    Ok(h)
}

/// With `AGENT_RUNNER=codex` in `.env`, a turn runs `codex exec --json` in the worktree with the
/// prompt on stdin; its reasoning becomes a thought, its command an action and its last message
/// the response. It runs under `HOST_SANDBOX` with the session's read rules and a run's
/// environment. `/status` names the runner.
async fn codex_runner_answers_with_thoughts_and_a_response(ctx: Ctx) -> Result<()> {
    let h = codex_harness(&ctx).await?;
    // A home entry no session may read.
    std::fs::create_dir_all(h.home.join("notes"))?;
    let status = h.status().await?;
    ensure!(
        status["runner"] == "codex" && status["missing_bins"] == json!([]),
        "{status}"
    );
    let issue = issue(40, "Fix it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s40", &issue, "context of SH-40")).await? == 200);

    let response = h.activity("s40", "response", 1).await?;
    ensure!(body(&response) == "Done: context of SH-40", "{response}");
    let thoughts = thoughts(&h, "s40");
    ensure!(
        thoughts.contains(&"Looking into it.".into())
            && thoughts.contains(&"Checking the worktree.".into()),
        "{thoughts:?}"
    );
    ensure!(
        h.activities("s40")
            .iter()
            .any(|a| a["type"] == "action" && a["action"] == "Bash" && a["parameter"] == "ls"),
        "command shown as an action"
    );
    let call = h.prompt_with("context of SH-40").await?;
    ensure!(
        call["tool"] == "codex" && call["resume"].is_null(),
        "{call}"
    );
    ensure!(h.calls("claude").is_empty(), "{:?}", h.calls("claude"));
    let args = argv(&call);
    let cwd = h.home.join(".mothership/worktrees/SH-40");
    ensure!(
        args[..2] == ["exec", "--json"] && args.last().is_some_and(|a| a == "-"),
        "{args:#?}"
    );
    ensure!(
        flag(&args, "--cd")? == cwd.display().to_string(),
        "{args:#?}"
    );
    // Only a run's environment, none of mothership's own, and a `TMPDIR` of the session's.
    let env: Vec<String> = serde_json::from_value(call["env"].clone())?;
    ensure!(
        env.contains(&"FAKE_LOG".into()) && !env.contains(&"LINEAR_CLIENT_SECRET".into()),
        "{env:?}"
    );
    let tmp = PathBuf::from(call["tmpdir"].as_str().unwrap_or_default());
    ensure!(
        tmp.parent() == Some(h.home.join(".mothership/session-tmp").as_path()),
        "{call}"
    );
    // Codex runs under `HOST_SANDBOX` with the session's read rules, its own sandbox off.
    ensure!(
        flag(&args, "--sandbox")? == "danger-full-access",
        "{args:#?}"
    );
    let sandbox = h.calls("sandbox-exec");
    ensure!(
        sandbox.len() == 1
            && sandbox[0]["program"] == h.dir.join("bin/codex").display().to_string(),
        "{sandbox:#?}"
    );
    let profile = sandbox[0]["profile"].as_str().unwrap_or_default();
    let subpath = |p: &Path| format!("(subpath \"{}\")", p.display());
    ensure!(
        profile
            .lines()
            .any(|l| l.starts_with("(deny file-read* ")
                && l.contains(&subpath(&h.home.join("notes"))))
            && !profile.contains(&subpath(&h.home.join(".codex")))
            && profile.contains(&subpath(&h.home.join(".codex/sessions")))
            && profile.contains(&format!("(allow file-write* {}", subpath(&cwd)))
            && profile.contains(&subpath(&tmp)),
        "{profile}"
    );
    ensure!(
        args.iter()
            .any(|a| a.starts_with("developer_instructions=") && a.contains("SH-40")),
        "{args:#?}"
    );
    ensure!(
        !args.contains(&"-m".to_string()),
        "the Claude default model is not passed to Codex: {args:#?}"
    );
    let sessions = h.sessions()?;
    ensure!(
        sessions["s40"]["agent_sessions"] == json!({"codex": format!("thread-{}", call["pid"])}),
        "{sessions}"
    );
    Ok(())
}

/// With `<home>/allowed-domains` there, a Codex turn's profile lets it connect only to localhost,
/// and its environment points it at mothership's egress proxy, which opens a tunnel to a host on
/// the list and refuses one that is not, saying why.
async fn codex_runner_reaches_only_allowed_domains(ctx: Ctx) -> Result<()> {
    let h = codex_harness(&ctx).await?;
    std::fs::write(
        h.home.join(".mothership/allowed-domains"),
        "# the mock\nlocalhost\n",
    )?;
    let allowed = h.mock.url.replace("http://127.0.0.1", "localhost");
    std::fs::write(
        h.dir.join(EGRESS_PROBE),
        format!("{allowed}\nblocked.invalid:443\n"),
    )?;
    let issue = issue(43, "Fetch it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s43", &issue, "context of SH-43")).await? == 200);
    h.activity("s43", "response", 1).await?;

    let profile = h.calls("sandbox-exec")[0]["profile"].clone();
    ensure!(
        profile.as_str().is_some_and(|p| p.ends_with(
            "(deny network-outbound (remote ip \"*:*\"))\n\
             (allow network-outbound (remote ip \"localhost:*\"))\n"
        )),
        "{profile}"
    );
    let probe = h.calls("egress");
    ensure!(probe.len() == 1, "{probe:#?}");
    let results = &probe[0]["results"];
    ensure!(
        probe[0]["proxy"]
            .as_str()
            .is_some_and(|p| p.starts_with("http://127.0.0.1:"))
            && results[&allowed]
                .as_str()
                .is_some_and(|r| r.starts_with("HTTP/1.1 200 Connection Established | HTTP/1.1 "))
            && results["blocked.invalid:443"].as_str().is_some_and(|r| {
                r.starts_with("HTTP/1.1 403 Host Not On The Allow List | ")
                    && r.contains("blocked.invalid is not on the allow list")
            }),
        "{probe:#?}"
    );
    Ok(())
}

/// Without the `HOST_SANDBOX` file nothing could keep Codex to the session's read rules, so a
/// Codex turn fails and Codex never starts.
async fn codex_runner_refuses_without_a_host_sandbox(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        env: vec![("HOST_SANDBOX", "/nonexistent/sandbox-exec".into())],
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    std::fs::write(h.home.join(".mothership/.env"), "AGENT_RUNNER=codex\n")?;
    let issue = issue(42, "Fix it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s42", &issue, "context of SH-42")).await? == 200);
    let error = h.activity("s42", "error", 1).await?;
    ensure!(body(&error).contains("HOST_SANDBOX"), "{error}");
    ensure!(h.calls("codex").is_empty(), "{:?}", h.calls("codex"));
    Ok(())
}

/// `codex exec` takes no input after its prompt, so a reply that arrives mid-turn waits for the
/// turn to end and then starts the next one, which resumes the first turn's thread.
async fn codex_runner_resumes_the_thread_with_a_prompt_from_mid_turn(ctx: Ctx) -> Result<()> {
    let h = codex_harness(&ctx).await?;
    let issue = issue(41, "Hold on.");
    h.mock.add_issue(&issue);
    let context = format!("context of SH-41 {HOLD}");
    ensure!(h.linear(created("s41", &issue, &context)).await? == 200);
    let first = h.prompt_with(&context).await?;
    ensure!(h.linear(prompted("s41", &issue, "and the tests")).await? == 200);
    // The reply is queued shortly after it is logged.
    h.logged(r#"[s41] linear "prompted""#).await?;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    ensure!(
        h.prompts_with("and the tests").is_empty(),
        "nothing reaches the running codex"
    );
    std::fs::write(h.dir.join(CODEX_RELEASE), "")?;

    let response = h.activity("s41", "response", 1).await?;
    ensure!(body(&response) == format!("Done: {context}"), "{response}");
    let second = h.prompt_with("and the tests").await?;
    let thread = format!("thread-{}", first["pid"]);
    ensure!(second["resume"] == thread, "{second}");
    ensure!(flag(&argv(&second), "resume")? == thread);
    ensure!(second["pid"] != first["pid"], "a new process");
    let response = h.activity("s41", "response", 2).await?;
    ensure!(body(&response) == "Done: and the tests", "{response}");
    ensure!(
        thoughts(&h, "s41")
            .iter()
            .all(|t| t != "Got it, adding that to the current work."),
        "not noted as joining the running turn"
    );
    Ok(())
}

/// Retry on the backup, skip the primary on the next turn, and return to it as soon as
/// its limit resets even though the backup is still limited.
async fn claude_usage_limit_tries_another_account_first(ctx: Ctx) -> Result<()> {
    let env = vec![
        (
            "CLAUDE_CODE_OAUTH_TOKENS",
            "dummy-primary, dummy-backup".into(),
        ),
        ("CLAUDE_CODE_OAUTH_TOKEN", "dummy-old".into()),
        (
            "AGENT_ENV",
            "FAKE_LOG,CLAUDE_CODE_OAUTH_TOKEN,CLAUDE_CODE_OAUTH_TOKENS".into(),
        ),
    ];
    let h = Harness::start(
        &ctx,
        Setup {
            env,
            ..Setup::default()
        },
    )
    .await?;
    std::fs::write(h.dir.join(CODEX_SCRIPT), CODEX_TURN)?;
    std::fs::write(h.dir.join(CLAUDE_LIMIT), "6,")?;
    let issue = issue(51, "Fix it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s51", &issue, "original")).await? == 200);
    h.activity("s51", "response", 1).await?;
    h.logged("new session, account #1").await?;
    let calls = h.calls("claude");
    ensure!(calls.len() == 2 && calls[0]["account"] == 1 && calls[1]["account"] == 2);
    ensure!(
        calls
            .iter()
            .all(|c| c["leaked"] == false && c["prompt"] == "original")
    );
    ensure!(calls[1]["resume"] == format!("fake-{}", calls[0]["pid"]));
    ensure!(
        thoughts(&h, "s51")
            .iter()
            .take_while(|s| *s != "Looking into it.")
            .any(|s| s.ends_with("switching to Claude account #2"))
    );
    ensure!(h.calls("codex").is_empty());
    let status = h.status().await?;
    ensure!(status["runner"] == "claude" && status["claude_limited_until"].is_null());
    let reset = status["claude_accounts"][0]["limited_until"]
        .as_u64()
        .context("primary reset")?;
    ensure!(status["claude_accounts"][1] == json!({"account": 2, "limited_until": null}));

    std::fs::write(h.dir.join(CLAUDE_LIMIT), "6,600")?;
    ensure!(h.linear(prompted("s51", &issue, "next")).await? == 200);
    h.activity("s51", "response", 2).await?;
    ensure!(h.calls("claude").len() == 3 && h.calls("claude")[2]["account"] == 2);
    h.logged(&format!("resuming fake-{}, account #2", calls[1]["pid"]))
        .await?;
    let codex = h.calls("codex");
    ensure!(codex.len() == 1 && codex[0]["prompt"] == "next");
    ensure!(
        !codex[0]["env"]
            .to_string()
            .contains("CLAUDE_CODE_OAUTH_TOKEN")
    );
    let status = h.status().await?;
    ensure!(status["runner"] == "codex" && status["claude_limited_until"] == reset);
    ensure!(
        status["claude_accounts"][1]["limited_until"]
            .as_u64()
            .is_some_and(|t| t > reset)
    );
    ensure!(!status.to_string().contains("dummy-"));
    ensure!(!std::fs::read_to_string(h.home.join(".mothership/state.json"))?.contains("dummy-"));

    std::fs::remove_file(h.dir.join(CLAUDE_LIMIT))?;
    eventually("primary reset", || {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        now.is_ok_and(|n| n.as_secs() >= reset).then_some(())
    })
    .await?;
    ensure!(h.linear(prompted("s51", &issue, "back")).await? == 200);
    h.activity("s51", "response", 3).await?;
    ensure!(h.prompt_with("back").await?["account"] == 1);
    Ok(())
}

/// A Claude turn that ends on the usage limit runs again, same prompt, on Codex, and says so
/// first. Until the limit resets, the next turn runs on Codex and resumes its thread; after it,
/// the session is back on Claude Code and resumes the Claude session.
async fn claude_usage_limit_moves_turns_to_codex_until_it_resets(ctx: Ctx) -> Result<()> {
    let env = vec![
        ("AGENT_ENV", "FAKE_LOG,CLAUDE_CODE_OAUTH_TOKEN".into()),
        ("CLAUDE_CODE_OAUTH_TOKEN", "dummy-primary".into()),
    ];
    let h = Harness::start(
        &ctx,
        Setup {
            env,
            ..Setup::default()
        },
    )
    .await?;
    std::fs::write(h.dir.join(CODEX_SCRIPT), CODEX_TURN)?;
    std::fs::write(h.dir.join(CLAUDE_LIMIT), "6")?;
    // The hold below is Claude's; Codex must not honour it.
    std::fs::write(h.dir.join(CODEX_RELEASE), "")?;
    let issue = issue(50, "Fix it.");
    h.mock.add_issue(&issue);
    let context = format!("context of SH-50 {HOLD}");
    ensure!(h.linear(created("s50", &issue, &context)).await? == 200);
    h.prompt_with(&context).await?;
    // A reply that joined the turn before the limit hit goes to Codex with it.
    let more = format!("and the docs {RELEASE}");
    ensure!(h.linear(prompted("s50", &issue, &more)).await? == 200);

    let response = h.activity("s50", "response", 1).await?;
    h.logged("[s50] codex usage:").await?;
    let prompt = format!("{context}\n\n{more}");
    ensure!(body(&response) == format!("Done: {prompt}"), "{response}");
    let tried = h.calls("claude");
    ensure!(
        tried.len() == 2 && tried[0]["account"] == 1 && tried[0]["pid"] == tried[1]["pid"],
        "{tried:?}"
    );
    let codex = h.calls("codex");
    ensure!(
        codex.len() == 1 && codex[0]["prompt"] == prompt && codex[0]["resume"].is_null(),
        "both prompts on a new thread: {codex:?}"
    );
    let switched = "Claude usage limit reached → switching to Codex until ";
    ensure!(
        thoughts(&h, "s50").iter().any(|t| t.starts_with(switched)),
        "{:?}",
        thoughts(&h, "s50")
    );
    let resets_at = h.status().await?["claude_limited_until"].as_u64();
    let resets_at = resets_at.context("the limit holds after the switch")?;

    ensure!(h.linear(prompted("s50", &issue, "and the tests")).await? == 200);
    h.activity("s50", "response", 2).await?;
    let next = h.prompt_with("and the tests").await?;
    let thread = format!("thread-{}", codex[0]["pid"]);
    ensure!(
        next["tool"] == "codex" && next["resume"] == thread,
        "{next}"
    );
    ensure!(
        thoughts(&h, "s50").iter().any(
            |t| t.starts_with("Claude usage limit until ") && t.ends_with("→ running on Codex")
        ),
        "{:?}",
        thoughts(&h, "s50")
    );

    std::fs::remove_file(h.dir.join(CLAUDE_LIMIT))?;
    eventually("the limit to reset", || {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        now.is_ok_and(|n| n.as_secs() >= resets_at).then_some(())
    })
    .await?;
    ensure!(h.linear(prompted("s50", &issue, "back on claude")).await? == 200);
    h.activity("s50", "response", 3).await?;
    let back = h.prompt_with("back on claude").await?;
    ensure!(
        back["tool"] == "claude" && back["resume"] == format!("fake-{}", tried[0]["pid"]),
        "{back}"
    );
    ensure!(h.status().await?["claude_limited_until"].is_null());
    Ok(())
}

/// `[runner=codex]` on an instance that runs Claude Code moves the session to Codex, its first
/// thought says so, and the next turn stays there and resumes the thread.
async fn runner_directive_keeps_the_session_on_codex(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    std::fs::write(h.dir.join(CODEX_SCRIPT), CODEX_TURN)?;
    let issue = issue(60, "Fix it.");
    h.mock.add_issue(&issue);
    let comment = "@mothership [runner=codex] take a look";
    ensure!(
        h.linear(mentioned("s60", &issue, comment, "context of SH-60"))
            .await?
            == 200
    );
    h.activity("s60", "response", 1).await?;
    let first = h.prompt_with("context of SH-60").await?;
    ensure!(first["tool"] == "codex", "{first}");
    let said = thoughts(&h, "s60");
    ensure!(
        said.iter()
            .any(|t| t.starts_with("Runner: codex (from your message), model: opus")),
        "{said:?}"
    );

    ensure!(h.linear(prompted("s60", &issue, "and the tests")).await? == 200);
    h.activity("s60", "response", 2).await?;
    let next = h.prompt_with("and the tests").await?;
    let thread = format!("thread-{}", first["pid"]);
    ensure!(
        next["tool"] == "codex" && next["resume"] == thread,
        "{next}"
    );
    ensure!(h.calls("claude").is_empty(), "{:?}", h.calls("claude"));
    ensure!(
        h.status().await?["runner"] == "claude",
        "the instance default"
    );
    Ok(())
}

/// A session `[runner=claude]` pins that hits Claude Code's usage limit fails with the reason
/// instead of moving to Codex, and its next turn tries Claude Code again while the limit lasts.
async fn runner_directive_keeps_the_session_on_claude_at_the_limit(ctx: Ctx) -> Result<()> {
    let env = vec![(
        "CLAUDE_CODE_OAUTH_TOKENS",
        "dummy-primary,dummy-backup".into(),
    )];
    let h = Harness::start(
        &ctx,
        Setup {
            env,
            ..Setup::default()
        },
    )
    .await?;
    std::fs::write(h.dir.join(CODEX_SCRIPT), CODEX_TURN)?;
    std::fs::write(h.dir.join(CLAUDE_LIMIT), "600,600")?;
    let issue = issue(61, "Fix it.");
    h.mock.add_issue(&issue);
    let comment = "@mothership [runner=claude] take a look";
    ensure!(
        h.linear(mentioned("s61", &issue, comment, "context of SH-61"))
            .await?
            == 200
    );
    let error = h.activity("s61", "error", 1).await?;
    let tried = h.calls("claude");
    ensure!(tried.len() == 2 && tried[0]["account"] == 1 && tried[1]["account"] == 2);
    ensure!(
        body(&error).starts_with("You've hit your session limit")
            && body(&error).contains("pinned to Claude Code with `[runner=claude]`"),
        "{error}"
    );
    ensure!(h.status().await?["claude_limited_until"].is_u64());

    ensure!(h.linear(prompted("s61", &issue, "try again")).await? == 200);
    h.activity("s61", "error", 2).await?;
    let again = h.prompt_with("try again").await?;
    ensure!(again["tool"] == "claude", "{again}");
    ensure!(h.calls("codex").is_empty(), "{:?}", h.calls("codex"));
    ensure!(
        thoughts(&h, "s61")
            .iter()
            .all(|t| !t.contains("switching to Codex") && !t.contains("running on Codex")),
        "{:?}",
        thoughts(&h, "s61")
    );
    Ok(())
}
