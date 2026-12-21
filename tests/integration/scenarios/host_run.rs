//! Host runs: what a session asks for in `MOTHERSHIP_RUNS`, run outside its sandbox.

use crate::{
    fake::{EGRESS_PROBE, HOLD, HOST_COMMAND, HOST_GIT, HOST_RUN, RELEASE},
    harness::{Ctx, Harness, Setup, eventually, eventually_within, exited, git},
    scenarios::{Scenario, argv, body, created, flag, issue, prompted, scenarios, stop, thoughts},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

pub const ALL: &[(&str, Scenario)] = scenarios![
    host_run_answers_a_codex_request,
    host_run_reaches_only_allowed_domains,
    host_run_dies_with_the_turn,
    host_run_runs_a_repository_command,
    host_run_rebases_onto_a_changed_claude_dir,
];

/// How long to wait for what a host run does: a turn's start, the watcher's poll of up to a
/// second and two more starts of this test binary, which under load outlast the usual 15s.
const HOST_RUN_PATIENCE: Duration = Duration::from_secs(30);

/// With `<home>/allowed-domains` there, a host run connects only to localhost and goes out
/// through mothership's egress proxy, which lets it reach a host on the list and refuses one
/// that is not, saying why. Without the file, a run gets neither.
async fn host_run_reaches_only_allowed_domains(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let allowed = h.mock.url.replace("http://127.0.0.1", "localhost");
    std::fs::write(
        h.dir.join(EGRESS_PROBE),
        format!("{allowed}\nblocked.invalid:443\n"),
    )?;
    for (n, listed) in [(31, false), (32, true)] {
        if listed {
            std::fs::write(h.home.join(".mothership/allowed-domains"), "localhost\n")?;
        }
        let issue = issue(n, "Review it.");
        h.mock.add_issue(&issue);
        let session = format!("s{n}");
        let prompt = format!("check {HOST_RUN}");
        ensure!(h.linear(created(&session, &issue, &prompt)).await? == 200);
        h.activity_within(HOST_RUN_PATIENCE, &session, "response", 1)
            .await?;
    }

    let sandbox = h.calls("sandbox-exec");
    let probe = h.calls("egress");
    ensure!(
        sandbox.len() == 2 && probe.len() == 2,
        "{sandbox:#?} {probe:#?}"
    );
    let rule = "(deny network-outbound (remote ip \"*:*\"))";
    let restricted = |i: usize| {
        sandbox[i]["profile"]
            .as_str()
            .is_some_and(|p| p.contains(rule))
    };
    ensure!(!restricted(0) && restricted(1), "{sandbox:#?}");
    ensure!(probe[0]["proxy"].is_null(), "{probe:#?}");
    let results = &probe[1]["results"];
    ensure!(
        results[&allowed]
            .as_str()
            .is_some_and(|r| r.starts_with("HTTP/1.1 200 Connection Established | HTTP/1.1 "))
            && results["blocked.invalid:443"]
                .as_str()
                .is_some_and(|r| r.contains("blocked.invalid is not on the allow list")),
        "{probe:#?}"
    );
    Ok(())
}

/// A Codex run the agent asks for in `MOTHERSHIP_RUNS` runs under `HOST_SANDBOX` with a profile
/// made from the session's rules, Codex's own sandbox off, in the worktree; the answer lands
/// next to the request, and its start and end show up as thoughts.
async fn host_run_answers_a_codex_request(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let issue = issue(30, "Review it.");
    h.mock.add_issue(&issue);
    let prompt = format!("check {HOST_RUN}");
    ensure!(h.linear(created("s30", &issue, &prompt)).await? == 200);
    let response = h
        .activity_within(HOST_RUN_PATIENCE, "s30", "response", 1)
        .await?;
    let worktree = h.home.join(".mothership/worktrees/SH-30");
    let answer: Value = body(&response)
        .strip_prefix("Host: ")
        .and_then(|a| serde_json::from_str(a).ok())
        .with_context(|| format!("{response}"))?;
    ensure!(
        answer == json!({"result": {"findings": [], "cwd": worktree}}),
        "{answer}"
    );

    let sandbox = h.calls("sandbox-exec");
    ensure!(sandbox.len() == 1, "{sandbox:#?}");
    let profile = sandbox[0]["profile"].as_str().unwrap_or_default();
    let subpath = |p: &Path| format!("(subpath \"{}\")", p.display());
    ensure!(
        profile.contains("(deny file-read* ")
            && profile.contains(&format!("(allow file-write* {}", subpath(&worktree)))
            && profile.contains(&subpath(&h.home.join(".codex/sessions")))
            && !profile.contains(&subpath(&h.home.join(".codex")))
            && profile.contains("(deny signal)")
            && profile.contains(&subpath(&h.home.join(".mothership/progress/s30"))),
        "{profile}"
    );
    let codex = h.calls("codex");
    ensure!(codex.len() == 1, "{codex:#?}");
    let args: Vec<String> = serde_json::from_value(codex[0]["args"].clone())?;
    for expected in [
        "--sandbox",
        "danger-full-access",
        "--output-schema",
        "model_reasoning_effort=\"high\"",
        worktree.to_str().unwrap_or_default(),
    ] {
        ensure!(
            args.iter().any(|a| a == expected),
            "{expected} not in {args:#?}"
        );
    }
    ensure!(
        codex[0]["prompt"]
            .as_str()
            .is_some_and(|p| p.contains(&prompt)),
        "{codex:#?}"
    );
    eventually("run thoughts", || {
        let t = thoughts(&h, "s30");
        (t.contains(&"Codex run r1 started".to_string())
            && t.contains(&"Codex run r1 finished".to_string()))
        .then_some(())
    })
    .await
}

/// Stopping the session kills a Codex run it asked for along with the agent.
async fn host_run_dies_with_the_turn(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let issue = issue(31, "Review it slowly.");
    h.mock.add_issue(&issue);
    let prompt = format!("check {HOST_RUN} {HOLD} {RELEASE}");
    ensure!(h.linear(created("s31", &issue, &prompt)).await? == 200);
    let codex = eventually_within(HOST_RUN_PATIENCE, "codex run", || {
        h.calls("codex").into_iter().next()
    })
    .await?;
    ensure!(h.linear(stop("s31", &issue)).await? == 200);
    let response = h.activity("s31", "response", 1).await?;
    ensure!(body(&response) == "Stopped.", "{response}");
    exited(codex["pid"].as_u64().unwrap_or_default()).await
}

fn commit_settings(dir: &Path, text: &str) -> Result<()> {
    std::fs::create_dir_all(dir.join(".claude"))?;
    std::fs::write(dir.join(".claude/settings.json"), text)?;
    git(dir, &["add", "."])?;
    git(dir, &["commit", "-qm", text])?;
    Ok(())
}

/// A skill kept outside `.claude` and linked into it, as `team-alean/alean` has it.
fn link_skill(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir.join(".agents/skills/x"))?;
    std::fs::write(dir.join(".agents/skills/x/SKILL.md"), "x")?;
    std::fs::create_dir_all(dir.join(".claude/skills"))?;
    std::os::unix::fs::symlink("../../.agents/skills/x", dir.join(".claude/skills/x"))?;
    Ok(())
}

/// A reset to the branch as pushed drops a local commit and keeps the linked skill.
async fn check_reset(
    worktree: &Path,
    request: impl AsyncFnOnce(usize, Value) -> Result<Value>,
) -> Result<()> {
    git(worktree, &["push", "-q", "origin", "upper"])?;
    git(worktree, &["commit", "--allow-empty", "-qm", "extra"])?;
    let answer = request(10, json!({"kind":"git","op":"reset"})).await?;
    ensure!(answer["result"].is_string(), "{answer}");
    ensure!(git(worktree, &["log", "-1", "--format=%s"])? == "upper");
    let link = std::fs::read_link(worktree.join(".claude/skills/x"))?;
    ensure!(link == Path::new("../../.agents/skills/x"), "{link:?}");
    ensure!(std::fs::read_to_string(worktree.join(".claude/skills/x/SKILL.md"))? == "x");
    Ok(())
}

async fn check_git_runs(h: &Harness, rebase: &Value) -> Result<()> {
    // A fetch under the session's own rules, then the local run that alone may write `.claude`.
    let sandbox = h.calls("sandbox-exec");
    ensure!(sandbox.len() == 2, "{sandbox:#?}");
    let first = sandbox[0]["profile"].as_str().unwrap_or_default();
    ensure!(!first.contains("/.claude\""), "{first}");
    ensure!(sandbox[1]["program"] == "/usr/bin/env", "{sandbox:#?}");
    let second = sandbox[1]["profile"].as_str().unwrap_or_default();
    ensure!(second.ends_with("(deny process-fork)\n"), "{second}");
    let prompt = format!("{HOST_GIT}{rebase}");
    let args = argv(&h.prompt_with(&prompt).await?);
    let system_prompt = flag(&args, "--append-system-prompt")?;
    ensure!(
        system_prompt.contains("`{\"kind\": \"git\", \"op\": \"rebase\"}`"),
        "{system_prompt}"
    );
    ensure!(system_prompt.contains("update_refs") && system_prompt.contains("switch"));
    Ok(())
}

fn check_updated_refs(answer: &Value) -> Result<()> {
    let result = answer["result"].as_str().context("a git result")?;
    let report =
        "Updated the following refs with --update-refs:\n\trefs/heads/lower\n\trefs/heads/side\n";
    ensure!(result.starts_with(report), "{answer}");
    ensure!(result.matches(report).count() == 1, "{answer}");
    Ok(())
}

/// A `git` rebase brings in the `.claude/` the default branch changed, which neither the agent's
/// sandbox nor any other run may write, and the system prompt says how to ask for one. A link
/// in `.claude` to a skill elsewhere in the worktree comes along through every operation.
async fn host_run_rebases_onto_a_changed_claude_dir(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let upstream = h.home.join("upstream");
    git(&h.home, &["init", "-q", "-b", "main", "upstream"])?;
    link_skill(&upstream)?;
    commit_settings(&upstream, "v1")?;
    let clone = h.home.join("src/app");
    git(
        &clone,
        &["remote", "set-url", "origin", &upstream.to_string_lossy()],
    )?;
    // The rebase commits as whoever the clone's own config names.
    git(&clone, &["config", "user.name", "Test"])?;
    git(&clone, &["config", "user.email", "test@example.com"])?;
    let issue = issue(33, "Restack it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s33", &issue, "Start.")).await? == 200);
    h.activity("s33", "response", 1).await?;

    let worktree = h.home.join(".mothership/worktrees/SH-33");
    std::fs::write(worktree.join("work.txt"), "work")?;
    git(&worktree, &["add", "work.txt"])?;
    git(&worktree, &["commit", "-qm", "work"])?;
    commit_settings(&upstream, "v2")?;
    let request = async |n, args: Value| -> Result<Value> {
        let prompt = format!("{HOST_GIT}{args}");
        ensure!(h.linear(prompted("s33", &issue, &prompt)).await? == 200);
        let response = h
            .activity_within(HOST_RUN_PATIENCE, "s33", "response", n)
            .await?;
        Ok(serde_json::from_str(
            body(&response)
                .strip_prefix("Host: ")
                .context("a host answer")?,
        )?)
    };
    let rebase = json!({"kind":"git","op":"rebase"});
    let answer = request(2, rebase.clone()).await?;
    ensure!(answer["result"].is_string(), "{answer}");
    ensure!(std::fs::read_to_string(worktree.join(".claude/settings.json"))? == "v2");
    let log = git(&worktree, &["log", "--format=%s"])?;
    ensure!(log == "work\nv2\nv1", "{log}");
    check_git_runs(&h, &rebase).await?;
    git(&upstream, &["branch", "old", "HEAD~1"])?;
    git(&upstream, &["switch", "-c", "lower"])?;
    git(&upstream, &["commit", "--allow-empty", "-qm", "lower"])?;
    git(&upstream, &["switch", "main"])?;
    for (n, args) in [
        (3, json!({"kind":"git","op":"switch","branch":"old"})),
        (4, json!({"kind":"git","op":"rebase","base":"old"})),
    ] {
        let answer = request(n, args).await?;
        ensure!(
            answer["error"]
                .as_str()
                .unwrap_or_default()
                .contains("refused"),
            "{answer}"
        );
    }
    let answer = request(5, json!({"kind":"git","op":"rebase","base":"lower"})).await?;
    ensure!(answer["result"].is_string(), "{answer}");
    ensure!(git(&worktree, &["log", "--format=%s"])? == "work\nlower\nv2\nv1");
    // The pushed layer now has the new default settings. Switching must install them.
    commit_settings(&upstream, "v3")?;
    git(&upstream, &["branch", "-f", "lower", "main"])?;
    git(&upstream, &["switch", "lower"])?;
    git(&upstream, &["commit", "--allow-empty", "-qm", "lower"])?;
    git(&upstream, &["switch", "main"])?;
    let switch = json!({"kind":"git","op":"switch","branch":"lower"});
    let answer = request(6, switch.clone()).await?;
    ensure!(answer["result"].is_string(), "{answer}");
    ensure!(git(&worktree, &["branch", "--show-current"])? == "lower");
    ensure!(std::fs::read_to_string(worktree.join(".claude/settings.json"))? == "v3");
    git(
        &worktree,
        &["commit", "--amend", "--allow-empty", "-qm", "amended"],
    )?;
    git(&worktree, &["switch", "-c", "upper"])?;
    git(&worktree, &["commit", "--allow-empty", "-qm", "upper"])?;
    let answer = request(7, switch).await?;
    ensure!(answer["result"].is_string(), "{answer}");
    ensure!(git(&worktree, &["log", "-1", "--format=%s"])? == "amended");
    git(&worktree, &["switch", "upper"])?;
    git(&worktree, &["branch", "side", "lower"])?;
    commit_settings(&upstream, "v4")?;
    let answer = request(8, json!({"kind":"git","op":"rebase","update_refs":true})).await?;
    check_updated_refs(&answer)?;
    ensure!(git(&worktree, &["log", "--format=%s"])? == "upper\namended\nv4\nv3\nv2\nv1");
    ensure!(git(&worktree, &["rev-parse", "lower"])? == git(&worktree, &["rev-parse", "HEAD^"])?);
    // A safe pushed branch cannot authorize a local branch with different settings.
    git(&upstream, &["branch", "other"])?;
    git(&worktree, &["branch", "other", "HEAD~3"])?;
    let answer = request(9, json!({"kind":"git","op":"switch","branch":"other"})).await?;
    ensure!(
        answer["error"]
            .as_str()
            .is_some_and(|e| e.contains("local and pushed")),
        "{answer}"
    );
    ensure!(git(&worktree, &["branch", "--show-current"])? == "upper");
    check_reset(&worktree, request).await
}

/// A command the repository names in `repos.json` runs in the worktree when the session asks,
/// under the session's profile, and the session's system prompt lists it.
async fn host_run_runs_a_repository_command(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    std::fs::write(
        h.home.join(".mothership/repos.json"),
        json!([{
            "name": "app",
            "path": h.home.join("src/app"),
            "commands": {"setup": "echo made > made.txt && echo set up && echo warned >&2"},
        }])
        .to_string(),
    )?;
    let issue = issue(32, "Set it up.");
    h.mock.add_issue(&issue);
    let prompt = format!("prepare {HOST_COMMAND}");
    ensure!(h.linear(created("s32", &issue, &prompt)).await? == 200);
    let response = h
        .activity_within(HOST_RUN_PATIENCE, "s32", "response", 1)
        .await?;
    let answer: Value = serde_json::from_str(
        body(&response)
            .strip_prefix("Host: ")
            .context("a host answer")?,
    )?;
    let result = answer["result"].as_str().context("a result")?;
    let log = result
        .strip_prefix("set up\nwarned\n\nWhole output: ")
        .context(format!("{result:?}"))?;
    ensure!(log.starts_with(&*h.home.to_string_lossy()), "{log}");
    ensure!(std::fs::read_to_string(log)? == "set up\nwarned\n");
    let worktree = h.home.join(".mothership/worktrees/SH-32");
    ensure!(std::fs::read_to_string(worktree.join("made.txt"))? == "made\n");
    let sandbox = h.calls("sandbox-exec");
    ensure!(
        sandbox.len() == 1 && sandbox[0]["program"] == "/bin/sh",
        "{sandbox:#?}"
    );
    let args = argv(&h.prompt_with(&prompt).await?);
    let system_prompt = flag(&args, "--append-system-prompt")?;
    ensure!(
        system_prompt
            .contains("- `setup`: `echo made > made.txt && echo set up && echo warned >&2`"),
        "{system_prompt}"
    );
    Ok(())
}
