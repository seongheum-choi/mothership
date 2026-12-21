//! The Gerrit scenarios: pushing for review, answering on Gerrit, and review feedback reaching
//! the session.

use crate::{
    fake::{HOLD, HOST_COMMAND, RELEASE},
    gerrit::GerritMock,
    harness::{Ctx, GERRIT_TOKEN, GERRIT_TRUSTED, Harness, Setup, Skipped, eventually},
    scenarios::{Scenario, argv, created, flag, issue, prompted, scenarios},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::AsyncWriteExt;

pub const ALL: &[(&str, Scenario)] = scenarios![
    gerrit_sessions_push_for_review_and_reply,
    gerrit_password_stays_out_of_codex,
    gerrit_access_requires_an_allowed_host,
    gerrit_review_continues_the_session_of_its_topic,
    gerrit_repository_commands_get_the_turn_grant,
    gerrit_reviews_are_polled_once_across_a_restart,
    gerrit_webhook_and_poll_hear_a_review_once,
];

/// The repository's `origin`: a Gerrit project on the mock's host, over SSH as pilots clone it.
const ORIGIN: &str = "ssh://acme-bot@127.0.0.1:29418/team/app";

/// Runs the installed `gerrit-reply` with `args` and `body` on stdin, in the environment an
/// agent gets for this mock; returns its exit code. Async: the mock it calls runs on this
/// runtime, which may have a single worker.
async fn gerrit_reply(h: &Harness, args: &[&str], body: &str) -> Result<i32> {
    let agent = h.prompt_with("context of SH-30").await?;
    let script = h.home.join(".mothership/gerrit-reply/gerrit-reply");
    let mut child = tokio::process::Command::new(script)
        .args(args)
        .env("no_proxy", "*")
        .env(
            "MOTHERSHIP_GERRIT_PROXY",
            agent["proxy"].as_str().context("proxy")?,
        )
        .env(
            "MOTHERSHIP_GERRIT_TOKEN",
            agent["grant"].as_str().context("grant")?,
        )
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let written = (child.stdin.take().context("piped stdin")?)
        .write_all(body.as_bytes())
        .await;
    // A usage error exits before reading stdin; the exit code is what the scenario checks.
    if let Err(e) = written
        && e.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(e.into());
    }
    Ok(child.wait().await?.code().unwrap_or(-1))
}

fn installed(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(tool).is_file()))
}

async fn check_proxy(call: &Value) -> Result<()> {
    ensure!(
        call["gerrit_leak"] == false,
        "agent inherited a Gerrit password"
    );
    let proxy = call["proxy"].as_str().context("proxy")?;
    let grant = call["grant"].as_str().context("grant")?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let lookup = format!("{proxy}/commit/{}", "a".repeat(40));
    ensure!(
        client
            .get(&lookup)
            .bearer_auth("wrong")
            .send()
            .await?
            .status()
            == 401
    );
    ensure!(
        client
            .get(&lookup)
            .bearer_auth(grant)
            .send()
            .await?
            .text()
            .await?
            .contains("_number")
    );
    ensure!(
        client
            .get(format!("{proxy}/a/accounts/self"))
            .bearer_auth(grant)
            .send()
            .await?
            .status()
            == 403
    );
    ensure!(
        client
            .get(format!(
                "{proxy}/git/other/info/refs?service=git-upload-pack"
            ))
            .bearer_auth(grant)
            .send()
            .await?
            .status()
            == 403
    );
    Ok(())
}

async fn gerrit_access_requires_an_allowed_host(ctx: Ctx) -> Result<()> {
    let h = Harness::start(
        &ctx,
        Setup {
            gerrit: true,
            repos: vec![("app", ORIGIN)],
            ..Setup::default()
        },
    )
    .await?;
    std::fs::write(
        h.home.join(".mothership/allowed-domains"),
        "other.example\n",
    )?;
    let issue = issue(33, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s33", &issue, "context of SH-33")).await? == 200);
    let call = h.prompt_with("context of SH-33").await?;
    ensure!(call["grant"].is_null() && call["proxy"].is_null());
    Ok(())
}

async fn gerrit_password_stays_out_of_codex(ctx: Ctx) -> Result<()> {
    let h = Harness::start(
        &ctx,
        Setup {
            gerrit: true,
            repos: vec![("app", ORIGIN)],
            env: vec![("AGENT_ENV", "FAKE_LOG,GERRIT_HTTP_PASSWORD".into())],
            ..Setup::default()
        },
    )
    .await?;
    std::fs::write(h.home.join(".mothership/.env"), "AGENT_RUNNER=codex\n")?;
    let issue = issue(32, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s32", &issue, "context of SH-32")).await? == 200);
    let call = h.prompt_with("context of SH-32").await?;
    ensure!(call["tool"] == "codex" && call["gerrit_leak"] == false);
    ensure!(
        call["env"]
            .as_array()
            .context("Codex environment")?
            .iter()
            .any(|key| key == "MOTHERSHIP_GERRIT_TOKEN")
    );
    Ok(())
}

/// A command of a repository reviewing in Gerrit gets the issue key, the base branch and the
/// turn's Gerrit grant, so it can push for review, but never the password. A reload that points a
/// Gerrit repository's sessions at a GitHub origin keeps the repositories they had.
async fn gerrit_repository_commands_get_the_turn_grant(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        gerrit: true,
        repos: vec![("app", ORIGIN), ("web", "o/web")],
        env: vec![("AGENT_ENV", "FAKE_LOG,GERRIT_HTTP_PASSWORD".into())],
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    let repos = |web: Value| {
        json!([
            {"name": "app", "path": h.home.join("src/app"), "review_backend": "gerrit",
             "commands": {"setup": "env > env.txt"}},
            web,
        ])
        .to_string()
    };
    let web = h.home.join("src/web");
    std::fs::write(
        h.home.join(".mothership/repos.json"),
        repos(json!({"name": "web", "path": web})),
    )?;
    let first = issue(34, "Push it [repo=app]");
    h.mock.add_issue(&first);
    let prompt = format!("push {HOST_COMMAND}");
    ensure!(h.linear(created("s34", &first, &prompt)).await? == 200);
    h.activity_within(Duration::from_secs(30), "s34", "response", 1)
        .await?;
    let env = std::fs::read_to_string(h.home.join(".mothership/worktrees/SH-34/env.txt"))?;
    for line in ["MOTHERSHIP_ISSUE=SH-34", "MOTHERSHIP_BASE=main"] {
        ensure!(env.lines().any(|l| l == line), "{line} in {env}");
    }
    ensure!(env.contains("MOTHERSHIP_GERRIT_TOKEN=") && env.contains(".insteadOf"));
    ensure!(
        !env.contains("GERRIT_HTTP_PASSWORD") && !env.contains(crate::gerrit::HTTP_PASSWORD),
        "{env}"
    );

    std::fs::write(
        h.home.join(".mothership/repos.json"),
        repos(json!({"name": "web", "path": web, "review_backend": "gerrit"})),
    )?;
    let other = issue(35, "Again [repo=app]");
    h.mock.add_issue(&other);
    ensure!(h.linear(created("s35", &other, "context of SH-35")).await? == 200);
    h.logged(r#"repo "web" reviews in Gerrit, but the origin of"#)
        .await?;
    h.logged("; keeping the current repositories").await
}

/// With `REVIEW_BACKEND=gerrit`, sessions are told to push to `refs/for/` with the issue key as
/// topic. `gerrit-reply` answers a comment in its thread, resolving it, starts a new unresolved
/// comment on a line with `--new`, or answers the patch set, all tagged so mothership can tell
/// them from feedback; an empty reply or a wrong call posts nothing.
async fn gerrit_sessions_push_for_review_and_reply(ctx: Ctx) -> Result<()> {
    if !installed("jq") || !installed("curl") {
        return Err(Skipped("gerrit-reply needs jq and curl").into());
    }
    let setup = Setup {
        gerrit: true,
        repos: vec![("app", ORIGIN)],
        env: vec![
            ("REVIEW_BACKEND", "gerrit".into()),
            ("AGENT_ENV", "FAKE_LOG,GERRIT_HTTP_PASSWORD".into()),
        ],
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    std::fs::write(h.home.join(".mothership/allowed-domains"), "127.0.0.1\n")?;
    let issue = issue(30, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(
        h.linear(created("s30", &issue, &format!("context of SH-30 {HOLD}")))
            .await?
            == 200
    );
    let call = h.prompt_with("context of SH-30").await?;
    check_proxy(&call).await?;
    let args = argv(&call);
    #[cfg(target_os = "linux")]
    {
        let settings: Value = serde_json::from_str(flag(&args, "--settings")?)?;
        ensure!(
            settings["sandbox"]["network"]["allowedDomains"] == json!(["127.0.0.1", "127.0.0.2"])
        );
    }
    let system_prompt = flag(&args, "--append-system-prompt")?;
    ensure!(
        system_prompt.contains("HEAD:refs/for/<base>%topic=<issue key>"),
        "{system_prompt}"
    );
    ensure!(Path::new(&h.home.join(".mothership/gerrit-reply/gerrit-reply")).is_file());

    let quoted = "Done \"quoted\" and\n`code`.";
    ensure!(gerrit_reply(&h, &["12", "2", "c1", "src/a b.rs", "3"], quoted).await? == 0);
    ensure!(gerrit_reply(&h, &["12", "current"], "Thanks.").await? == 0);
    ensure!(gerrit_reply(&h, &["12", "2", "c2", "/PATCHSET_LEVEL"], "Done.").await? == 0);
    ensure!(gerrit_reply(&h, &["12", "2", "--new", "src/a.rs", "7"], "Why?").await? == 0);
    ensure!(
        gerrit_reply(&h, &["12", "current"], " \n").await? == 2,
        "empty"
    );
    for args in [
        &["12"][..],
        &["12", "2", "c1"],
        &["12", "2", "c1", "src/a.rs", "3", "x"],
        &["12", "2", "--new", "src/a.rs"],
        &["12", "2", "--new", "src/a.rs", "seven"],
        &["12", "2", "--new", "src/a.rs", ""],
    ] {
        ensure!(
            gerrit_reply(&h, args, "Why?").await? == 2,
            "usage: {args:?}"
        );
    }
    ensure!(gerrit_reply(&h, &["99", "current"], "Other project").await? == 1);
    let reviews = h
        .gerrit
        .as_ref()
        .context("gerrit is on")?
        .read(|r| r.reviews.clone());
    let want = [
        (
            "12".to_string(),
            "2".to_string(),
            json!({"tag": "mothership", "comments": {"src/a b.rs": [
                {"in_reply_to": "c1", "message": quoted, "unresolved": false, "line": 3},
            ]}}),
        ),
        (
            "12".to_string(),
            "current".to_string(),
            json!({"tag": "mothership", "message": "Thanks."}),
        ),
        (
            "12".to_string(),
            "2".to_string(),
            json!({"tag": "mothership", "comments": {"/PATCHSET_LEVEL": [
                {"in_reply_to": "c2", "message": "Done.", "unresolved": false},
            ]}}),
        ),
        (
            "12".to_string(),
            "2".to_string(),
            json!({"tag": "mothership", "comments": {"src/a.rs": [
                {"line": 7, "message": "Why?", "unresolved": true},
            ]}}),
        ),
    ];
    ensure!(reviews == want, "{reviews:#?}");
    ensure!(h.linear(prompted("s30", &issue, RELEASE)).await? == 200);
    Ok(())
}

/// A `comment-added` event on change `number` of `team/app`.
fn comment_added(url: &str, number: u64, topic: &str, email: &str, message: &str) -> Value {
    json!({
        "type": "comment-added",
        "change": {
            "project": "team/app", "branch": "main", "topic": topic, "number": number,
            "url": format!("{url}/c/team/app/+/{number}"), "status": "NEW",
        },
        "patchSet": {"number": 2, "revision": "abc"},
        "author": {"name": "Alice", "email": email, "username": "alice"},
        "comment": message,
        "eventCreatedOn": 1_700_000_000,
    })
}

/// A review by `email` on patch set 2: its message, and comments by path.
fn review(
    email: &str,
    message: &str,
    comments: &[(&str, &str, Option<u64>, &str)],
) -> (Value, Value) {
    let author = json!({"_account_id": 1, "name": "Alice", "email": email});
    let date = "2026-11-07 10:05:00.000000000";
    let messages = json!([{"id": "m1", "author": author, "date": date, "message": message, "_revision_number": 2}]);
    let mut by_path = serde_json::Map::new();
    for (id, path, line, text) in comments {
        let list = by_path.entry(*path).or_insert_with(|| json!([]));
        list.as_array_mut().expect("a list").push(json!({
            "id": id, "author": author, "updated": date, "line": line, "patch_set": 2,
            "message": text, "unresolved": true,
        }));
    }
    (messages, Value::Object(by_path))
}

/// A trusted reviewer's comments that mention the agent reach the session of the issue whose
/// key is the change's topic, with the command that answers each one, and the change the
/// session mentions is linked on it. A wrong token is refused;
/// untrusted authors, reviews that do not mention the agent and other topics are ignored.
async fn gerrit_review_continues_the_session_of_its_topic(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        repos: vec![("app", ORIGIN)],
        gerrit: true,
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    h.logged("gerrit feedback accepted for team/app").await?;
    let gerrit = h.gerrit.as_ref().context("gerrit is on")?;
    let url = gerrit.url.clone();
    let issue = issue(31, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s31", &issue, "context of SH-31")).await? == 200);
    h.activity("s31", "response", 1).await?;

    let message = "Patch Set 2:\n\n(2 comments)";
    let (messages, comments) = review(
        GERRIT_TRUSTED,
        message,
        &[
            ("c1", "src/lib.rs", Some(3), "@acme-bot rename this"),
            ("c2", "/PATCHSET_LEVEL", None, "Looks close."),
        ],
    );
    gerrit.set_review(12, messages, comments);
    let aside_message = "Patch Set 2:\n\n(1 comment)";
    let (messages, comments) = review(
        GERRIT_TRUSTED,
        aside_message,
        &[("c3", "src/lib.rs", Some(1), "aside to a reviewer")],
    );
    gerrit.set_review(13, messages, comments);

    let event = comment_added(&url, 12, "SH-31", GERRIT_TRUSTED, message);
    ensure!(h.gerrit_event("wrong", &event).await? == 401);
    let outsider = comment_added(&url, 12, "SH-31", "mallory@example.com", message);
    ensure!(h.gerrit_event(GERRIT_TOKEN, &outsider).await? == 200);
    let other_topic = comment_added(&url, 12, "SH-99", GERRIT_TRUSTED, message);
    ensure!(h.gerrit_event(GERRIT_TOKEN, &other_topic).await? == 200);
    let aside = comment_added(&url, 13, "SH-31", GERRIT_TRUSTED, aside_message);
    ensure!(h.gerrit_event(GERRIT_TOKEN, &aside).await? == 200);
    let created = json!({"type": "patchset-created", "change": {"topic": "SH-31"}});
    ensure!(h.gerrit_event(GERRIT_TOKEN, &created).await? == 200);
    ensure!(h.gerrit_event(GERRIT_TOKEN, &event).await? == 200);

    let call = h.prompt_with("rename this").await?;
    let prompt = call["prompt"].as_str().unwrap_or_default();
    let head = format!("Review from Alice on Gerrit change {url}/c/team/app/+/12 (patch set 2)");
    ensure!(prompt.starts_with(&head), "{prompt}");
    for part in [
        "At src/lib.rs:3 (patch set 2); answer with `gerrit-reply 12 2 c1 src/lib.rs 3`:",
        "On the change (patch set 2); answer with `gerrit-reply 12 2 c2 /PATCHSET_LEVEL`:",
        "Looks close.",
    ] {
        ensure!(prompt.contains(part), "no {part:?} in {prompt}");
    }
    h.activity("s31", "response", 2).await?;
    // The fake agent answers `Done: <prompt>`, so the change URL is in its response.
    let link = json!({"label": "team/app/+/12", "url": format!("{url}/c/team/app/+/12")});
    let update = eventually("agentSessionUpdate", || {
        h.mock.read(|r| r.session_updates.first().cloned())
    })
    .await?;
    ensure!(
        update == json!({"id": "s31", "input": {"addedExternalUrls": [link]}}),
        "{update}"
    );
    ensure!(
        h.prompts_with("rename this").len() == 1,
        "outsider or another topic heard"
    );
    ensure!(
        h.prompts_with("aside to a reviewer").is_empty(),
        "review without a mention heard"
    );
    Ok(())
}

/// When the newest message the seeded last poll saw was written: 2026-11-07 10:00:00 UTC.
const POLLED: u64 = 1_794_045_600;

/// A message on a change: its id, its time on 2026-11-07, its author's email, whose local part
/// is the username, its text, and the comments written with it (id, path, line, text).
type Message<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    &'a [(&'a str, &'a str, Option<u64>, &'a str)],
);

/// Gerrit polled every second, carrying on from a poll at [`POLLED`], with or without the
/// webhook.
fn polling(webhook: bool) -> Setup {
    let mut env = vec![("GERRIT_POLL_SECONDS", "1".to_string())];
    if !webhook {
        env.push(("GERRIT_WEBHOOK_TOKEN", String::new()));
    }
    Setup {
        repos: vec![("app", ORIGIN)],
        gerrit: true,
        env,
        state: Some(json!({"gerrit_reviews": {"polled": POLLED}})),
        ..Setup::default()
    }
}

/// Puts `messages` on change 12 of `team/app`, topic `topic`, for the review's REST calls, and
/// returns the change as the poll lists it.
fn post(gerrit: &GerritMock, topic: &str, messages: &[Message]) -> Value {
    let mut listed = Vec::new();
    let mut by_path = serde_json::Map::new();
    for (id, time, email, text, comments) in messages {
        let username = email.split('@').next();
        let author =
            json!({"_account_id": 1, "name": "Alice", "email": email, "username": username});
        let date = format!("2026-11-07 {time}.000000000");
        listed.push(json!({"id": id, "author": author, "date": date, "message": text, "_revision_number": 2}));
        for (cid, path, line, comment) in *comments {
            let list = by_path.entry(*path).or_insert_with(|| json!([]));
            list.as_array_mut().expect("a list").push(json!({
                "id": cid, "author": author, "updated": date, "line": line, "patch_set": 2,
                "message": comment, "unresolved": true,
            }));
        }
    }
    gerrit.set_review(12, Value::from(listed.clone()), Value::Object(by_path));
    json!({"project": "team/app", "topic": topic, "_number": 12, "messages": listed})
}

/// Waits until the poll has listed the changes `n` more times.
async fn polls(gerrit: &GerritMock, n: usize) -> Result<()> {
    let target = gerrit.read(|r| r.polls) + n;
    eventually("Gerrit polls", || {
        (gerrit.read(|r| r.polls) >= target).then_some(())
    })
    .await
}

/// Without the webhook, the poll hears a trusted reviewer's new comment that mentions the agent
/// on a change whose topic is the session's issue, once however often it polls. A message from
/// before the last poll and the agent's own are not heard, and a review posted while mothership
/// is down is heard once it starts again.
async fn gerrit_reviews_are_polled_once_across_a_restart(ctx: Ctx) -> Result<()> {
    let mut h = Harness::start(&ctx, polling(false)).await?;
    h.logged("gerrit: polling reviews every 1s").await?;
    let issue = issue(36, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s36", &issue, "context of SH-36")).await? == 200);
    h.activity("s36", "response", 1).await?;
    let old: Message = (
        "m0",
        "09:58:00",
        GERRIT_TRUSTED,
        "@acme-bot before the poll",
        &[],
    );
    let own: Message = (
        "m1",
        "10:04:00",
        "acme-bot@example.com",
        "@acme-bot mine",
        &[],
    );
    let rename = [("c1", "src/lib.rs", Some(3), "@acme-bot rename this")];
    let first: Message = ("m2", "10:05:00", GERRIT_TRUSTED, "(1 comment)", &rename);
    let gerrit = h.gerrit.as_ref().context("gerrit is on")?;
    gerrit.set_changes(vec![post(gerrit, "SH-36", &[old, own, first])]);
    let call = h.prompt_with("rename this").await?;
    let prompt = call["prompt"].as_str().unwrap_or_default();
    ensure!(
        prompt.contains("answer with `gerrit-reply 12 2 c1 src/lib.rs 3`"),
        "{prompt}"
    );
    polls(gerrit, 3).await?;
    ensure!(h.prompts_with("rename this").len() == 1, "heard twice");
    for unheard in ["before the poll", "mine"] {
        ensure!(h.prompts_with(unheard).is_empty(), "{unheard:?} heard");
    }

    h.terminate().await?;
    let more = [("c2", "src/lib.rs", Some(5), "@acme-bot and this")];
    let second: Message = ("m3", "10:07:00", GERRIT_TRUSTED, "(1 comment)", &more);
    let gerrit = h.gerrit.as_ref().context("gerrit is on")?;
    gerrit.set_changes(vec![post(gerrit, "SH-36", &[old, own, first, second])]);
    h.start_again().await?;
    h.prompt_with("and this").await?;
    let gerrit = h.gerrit.as_ref().context("gerrit is on")?;
    polls(gerrit, 3).await?;
    ensure!(
        h.prompts_with("rename this").len() == 1,
        "heard again after the restart"
    );
    ensure!(h.prompts_with("and this").len() == 1, "heard twice");
    Ok(())
}

/// With both the webhook and the poll on, a review starts one turn, whichever hears it first.
async fn gerrit_webhook_and_poll_hear_a_review_once(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, polling(true)).await?;
    let gerrit = h.gerrit.as_ref().context("gerrit is on")?;
    let url = gerrit.url.clone();
    let issue = issue(37, "Ship it.");
    h.mock.add_issue(&issue);
    ensure!(h.linear(created("s37", &issue, "context of SH-37")).await? == 200);
    h.activity("s37", "response", 1).await?;

    let rename = [("c1", "src/lib.rs", Some(3), "@acme-bot rename this")];
    let first: Message = ("m1", "10:05:00", GERRIT_TRUSTED, "(1 comment)", &rename);
    let change = post(gerrit, "SH-37", &[first]);
    let event = comment_added(&url, 12, "SH-37", GERRIT_TRUSTED, first.3);
    ensure!(h.gerrit_event(GERRIT_TOKEN, &event).await? == 200);
    h.prompt_with("rename this").await?;
    gerrit.set_changes(vec![change]);
    polls(gerrit, 3).await?;
    ensure!(
        h.prompts_with("rename this").len() == 1,
        "the poll heard it again"
    );

    let more = [("c2", "src/lib.rs", Some(5), "@acme-bot and this")];
    let second: Message = ("m2", "10:07:00", GERRIT_TRUSTED, "(2 comments)", &more);
    gerrit.set_changes(vec![post(gerrit, "SH-37", &[first, second])]);
    h.prompt_with("and this").await?;
    let event = comment_added(&url, 12, "SH-37", GERRIT_TRUSTED, second.3);
    ensure!(h.gerrit_event(GERRIT_TOKEN, &event).await? == 200);
    // Time for the webhook's review, read in the background, to be dropped.
    polls(gerrit, 2).await?;
    ensure!(
        h.prompts_with("and this").len() == 1,
        "the webhook heard it again"
    );
    Ok(())
}
