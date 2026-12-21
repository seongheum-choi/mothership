//! What a Linear session's agent may do: its sandbox, its progress file and the mode its issue's
//! labels pick.

use crate::{
    fake::{PROGRESS, PROGRESS_LINE},
    harness::{Ctx, Harness, Setup, eventually},
    scenarios::{
        Scenario, argv, body, created, flag, issue, labelled, prompted, scenarios, thoughts,
    },
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const ALL: &[(&str, Scenario)] = scenarios![
    linear_agent_is_launched_in_the_sandbox,
    linear_progress_from_bash_becomes_a_thought,
    linear_mode_from_labels_shapes_the_agent,
    linear_mode_conflict_or_broken_file_holds_the_turn,
];

/// The deny rules of the `--settings` the agent was started with.
fn deny_rules(args: &[String]) -> Result<Vec<String>> {
    let settings: Value = serde_json::from_str(flag(args, "--settings")?)?;
    serde_json::from_value(settings["permissions"]["deny"].clone())
        .with_context(|| format!("settings without deny rules: {settings}"))
}

/// The sandbox's rule for a directory or a file, as Claude Code spells absolute paths.
fn deny_dir(path: &Path) -> String {
    format!("Read(/{}/**)", path.display())
}

/// The path a `Read(…)` or `Edit(…)` rule covers, from either of the spellings above.
fn rule_path(rule: &str) -> &Path {
    let inner = rule
        .split_once('(')
        .map_or(rule, |(_, rest)| rest.trim_end_matches(')'));
    let path = inner.trim_prefix('/');
    Path::new(path.trim_suffix("/**"))
}

fn deny_file(path: &Path) -> String {
    format!("Read(/{})", path.display())
}

/// The rule that keeps every file-editing tool out of a directory or a file.
fn deny_edit_dir(path: &Path) -> String {
    format!("Edit(/{}/**)", path.display())
}

fn deny_edit_file(path: &Path) -> String {
    format!("Edit(/{})", path.display())
}

/// Without a mode, the agent bypasses permission prompts on the configured models, and its
/// settings deny reading everything in `HOME` but the worktree and the main clone, deny
/// editing everything in `MOTHERSHIP_HOME` but the worktree, and run Bash in Claude Code's
/// OS sandbox.
async fn linear_agent_is_launched_in_the_sandbox(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let state = h.home.join(".mothership");
    // The instance's tokens and secrets: neither the Read tool nor Bash, which the sandbox
    // holds to the same rules, may read it.
    std::fs::write(state.join(".env"), "# GH_TOKEN=...\n")?;
    // Agents run with only plugin hooks allowed; the user's settings' hooks come back as one.
    let stop = json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true"}]}]}});
    std::fs::create_dir_all(h.home.join(".claude"))?;
    std::fs::write(h.home.join(".claude/settings.json"), stop.to_string())?;
    let issue = issue(10, "Fix it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s10", &issue, "context of SH-10")).await? == 200);
    h.activity("s10", "response", 1).await?;

    let call = h.prompt_with("context of SH-10").await?;
    // Temporary files go to the session's own directory, with a name of a fixed length that
    // keeps the sandbox's sockets under `sun_path`; no other session may read or write it.
    let tmp = PathBuf::from(call["tmpdir"].as_str().unwrap_or_default());
    let name = tmp.file_name().unwrap_or_default().to_string_lossy();
    ensure!(
        tmp.is_dir()
            && tmp.parent() == Some(state.join("session-tmp").as_path())
            && name.len() == 16
            && name.chars().all(|c| c.is_ascii_hexdigit())
            && call["claude_tmpdir"] == call["tmpdir"],
        "{call}"
    );
    let args = argv(&call);
    // `HOME` holds `.claude`, `.mothership` and `src/app`; the worktree is `.mothership/worktrees/SH-10`.
    // `host-runs/` holds runs' private directories and `codex/` sessions' parts of Codex's
    // home, which no session may read or write.
    let mut deny = vec![
        deny_dir(&h.home.join(".claude")),
        deny_file(&state.join(".env")),
        deny_dir(&state.join("codex")),
        deny_dir(&state.join("host-runs")),
        deny_dir(&state.join("mcp")),
        deny_dir(&state.join("settings-hooks")),
        deny_file(&state.join("state.json")),
    ];
    deny.push(deny_edit_file(&state.join(".env")));
    // The control socket is there where this sandbox let mothership make it.
    let socket = state.join("cli.sock");
    if socket.exists() {
        deny.insert(2, deny_file(&socket));
        deny.push(deny_edit_file(&socket));
    }
    deny.push(deny_edit_dir(&state.join("codex")));
    deny.push(deny_edit_dir(&state.join("host-runs")));
    deny.push(deny_edit_dir(&state.join("mcp")));
    // `repos/` and `worktrees/` hold the empty `.env` that stops dotenv searches; it stays
    // readable, and like the rest of the state, not editable.
    deny.push(deny_edit_dir(&state.join("repos")));
    deny.push(deny_edit_dir(&state.join("settings-hooks")));
    deny.push(deny_edit_file(&state.join("state.json")));
    deny.push(deny_edit_file(&state.join("worktrees/.env")));
    // The clone's `.git` stays editable for git's own writes, but for its config and hooks.
    let clone_git = h.home.join("src/app/.git");
    deny.push(deny_edit_file(&clone_git.join("config")));
    deny.push(deny_edit_dir(&clone_git.join("hooks")));
    let settings = json!({
        "permissions": {"deny": deny},
        "sandbox": {
            "enabled": true,
            "allowUnsandboxedCommands": false,
            "failIfUnavailable": true,
            "filesystem": {"allowWrite": [state.join("progress/s10"), tmp]},
            "network": {"allowLocalBinding": true, "allowMachLookup": ["com.apple.trustd.agent"]},
            "credentials": {"envVars": [{"name": "CLAUDE_CODE_OAUTH_TOKEN", "mode": "deny"}]},
        },
    });
    let system_prompt = flag(&args, "--append-system-prompt")?;
    ensure!(
        system_prompt
            .starts_with("You are mothership, a Linear agent, working on issue SH-10 \"Issue 10\""),
        "{system_prompt}"
    );
    let mcp_config = state.join("mcp/s10.json").display().to_string();
    let hooks_plugin = state.join("settings-hooks/s10");
    let hooks: Value =
        serde_json::from_slice(&std::fs::read(hooks_plugin.join("hooks/hooks.json"))?)?;
    ensure!(hooks == stop, "{hooks}");
    let hooks_plugin = hooks_plugin.display().to_string();
    let expected = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-mode",
        "bypassPermissions",
        "--strict-mcp-config",
        "--managed-settings",
        r#"{"strictPluginOnlyCustomization":["hooks"]}"#,
        "--model",
        "opus",
        "--fallback-model",
        "sonnet",
        "--settings",
        &settings.to_string(),
        "--append-system-prompt",
        system_prompt,
        "--mcp-config",
        &mcp_config,
        "--plugin-dir",
        &hooks_plugin,
    ];
    ensure!(args == expected, "argv {args:#?}\nexpected {expected:#?}");
    Ok(())
}

/// A line a shell command appends to `MOTHERSHIP_PROGRESS_FILE` shows up as a thought, and
/// Bash's sandbox may write and read the session's progress directory: it gets no deny rule.
async fn linear_progress_from_bash_becomes_a_thought(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let issue = issue(13, "Report as you go.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s13", &issue, "first turn")).await? == 200);
    h.activity("s13", "response", 1).await?;
    // The second turn's launch sees the progress directory the first one created.
    let prompt = format!("report {PROGRESS}");
    ensure!(h.linear(prompted("s13", &issue, &prompt)).await? == 200);
    h.activity("s13", "response", 2).await?;

    // Progress is read on a timer and once more after the result, so it may trail the response.
    eventually("progress thought", || {
        thoughts(&h, "s13")
            .contains(&PROGRESS_LINE.to_string())
            .then_some(())
    })
    .await?;
    let call = h.prompt_with(&prompt).await?;
    let args = argv(&call);
    let settings: Value = serde_json::from_str(flag(&args, "--settings")?)?;
    // Of the progress and temporary directories, a session may write only its own.
    let progress = h.home.join(".mothership/progress/s13");
    let tmp = PathBuf::from(call["tmpdir"].as_str().unwrap_or_default());
    let write = &settings["sandbox"]["filesystem"]["allowWrite"];
    ensure!(
        write[0] == json!(progress)
            && write[1] == json!(tmp)
            && tmp.parent() == Some(h.home.join(".mothership/session-tmp").as_path())
            && write.as_array().map(Vec::len) == Some(2),
        "{settings}"
    );
    // Compared as paths: the test's own home may sit under a `session-tmp` or a `progress`.
    let deny = deny_rules(&args)?;
    ensure!(
        !deny.iter().any(|r| {
            let denied = rule_path(r);
            [&progress, &tmp]
                .iter()
                .any(|own| own.starts_with(denied) || denied.starts_with(own))
        }),
        "own directories denied: {deny:#?}"
    );
    Ok(())
}

/// The issue's label picks a mode: it is announced, sets the permission mode and model, adds
/// its instructions, and adds its deny rules to the sandbox's.
async fn linear_mode_from_labels_shapes_the_agent(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let modes = h.home.join(".mothership/modes");
    std::fs::create_dir_all(&modes)?;
    std::fs::write(
        modes.join("research.md"),
        "---\nlabels: [Research]\nmodel: haiku\npermission_mode: plan\n\
         deny: [Edit, Bash(git push:*)]\n---\nAnswer; change nothing.\n",
    )?;
    std::fs::write(
        modes.join("implement.md"),
        "---\nlabels: [Implement]\nmodel: sonnet\n---\nBuild it.\n",
    )?;
    let issue = labelled(13, "Why is it slow?", &["backend", "research"]);
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s13", &issue, "context of SH-13")).await? == 200);
    h.activity("s13", "response", 1).await?;
    let thoughts = thoughts(&h, "s13");
    ensure!(
        thoughts
            .iter()
            .any(|t| t == "Mode: `research` (label `research`)."),
        "{thoughts:?}"
    );

    let args = argv(&h.prompt_with("context of SH-13").await?);
    ensure!(flag(&args, "--permission-mode")? == "plan", "{args:#?}");
    ensure!(flag(&args, "--model")? == "haiku", "{args:#?}");
    ensure!(flag(&args, "--fallback-model")? == "sonnet", "{args:#?}");
    let state = h.home.join(".mothership");
    let deny = deny_rules(&args)?;
    let mut expected = vec![
        deny_dir(&state.join("codex")),
        deny_dir(&state.join("host-runs")),
        deny_dir(&state.join("mcp")),
        deny_dir(&state.join("modes")),
        deny_dir(&state.join("settings-hooks")),
        deny_file(&state.join("state.json")),
        deny_file(&state.join(".env")),
    ];
    let socket = state.join("cli.sock");
    if socket.exists() {
        expected.insert(0, deny_file(&socket));
        expected.push(deny_edit_file(&socket));
    }
    expected.push(deny_edit_dir(&state.join("codex")));
    expected.push(deny_edit_dir(&state.join("host-runs")));
    expected.push(deny_edit_dir(&state.join("mcp")));
    expected.push(deny_edit_dir(&state.join("modes")));
    expected.push(deny_edit_dir(&state.join("repos")));
    expected.push(deny_edit_dir(&state.join("settings-hooks")));
    expected.push(deny_edit_file(&state.join("state.json")));
    expected.push(deny_edit_file(&state.join("worktrees/.env")));
    let clone_git = h.home.join("src/app/.git");
    expected.push(deny_edit_file(&clone_git.join("config")));
    expected.push(deny_edit_dir(&clone_git.join("hooks")));
    expected.extend(["Edit".to_string(), "Bash(git push:*)".to_string()]);
    ensure!(deny == expected, "deny {deny:#?}\nexpected {expected:#?}");
    let system_prompt = flag(&args, "--append-system-prompt")?;
    ensure!(
        system_prompt
            .contains("This session is in the `research` mode:\n\nAnswer; change nothing."),
        "{system_prompt}"
    );
    Ok(())
}

/// Labels that pick two modes get a question and a broken mode file an error; neither session
/// runs a turn without its mode.
async fn linear_mode_conflict_or_broken_file_holds_the_turn(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let modes = h.home.join(".mothership/modes");
    std::fs::create_dir_all(&modes)?;
    std::fs::write(modes.join("a.md"), "---\nlabels: [Alpha]\n---\nA.\n")?;
    std::fs::write(modes.join("b.md"), "---\nlabels: [Beta]\n---\nB.\n")?;
    let both = labelled(14, "Both.", &["Alpha", "Beta"]);
    h.mock.add_issue(&both);
    ensure!(h.linear(created("s14", &both, "context of SH-14")).await? == 200);
    let question = h.activity("s14", "elicitation", 1).await?;
    ensure!(
        body(&question).starts_with(
            "The issue's labels select more than one mode: `a` (label `Alpha`), `b` (label `Beta`)."
        ),
        "{question}"
    );

    std::fs::write(modes.join("c.md"), "---\nlabels: [Gamma]\n")?;
    let broken = labelled(15, "Broken.", &["Gamma"]);
    h.mock.add_issue(&broken);
    ensure!(
        h.linear(created("s15", &broken, "context of SH-15"))
            .await?
            == 200
    );
    let error = h.activity("s15", "error", 1).await?;
    ensure!(
        body(&error).starts_with("A mode file is broken:") && body(&error).contains("c.md"),
        "{error}"
    );

    let calls = h.calls("claude");
    ensure!(calls.is_empty(), "turns ran: {calls:?}");
    for sid in ["s14", "s15"] {
        let activities = h.activities(sid);
        ensure!(
            !activities.iter().any(|a| a["type"] == "response"),
            "{sid}: {activities:?}"
        );
    }
    Ok(())
}
