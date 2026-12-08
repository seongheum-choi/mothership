//! How long a turn lives: background work past its answer, prompts held while the instance
//! drains, and SIGTERM.

use crate::{
    fake::{BACKGROUND, BACKGROUND_DONE, BACKGROUND_HANG},
    harness::{Ctx, Harness, Setup, eventually, exited, tool_exited},
    scenarios::{Scenario, body, created, held_session, issue, scenarios, thoughts},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub const ALL: &[(&str, Scenario)] = scenarios![
    linear_background_work_outlives_the_turn,
    linear_background_work_past_the_limit_is_given_up,
    linear_turns_wait_while_draining,
    sigterm_stops_running_agents,
];

/// A turn that ends while its background task runs keeps the agent until the task finishes, and
/// the answer it wakes up to reaches the thread with nobody prompting it, once though the agent
/// gives it twice. The session's plan shows the wait in progress, then completed.
async fn linear_background_work_outlives_the_turn(ctx: Ctx) -> Result<()> {
    let h = Harness::start(&ctx, Setup::default()).await?;
    let issue = issue(62, "Build it in the background.");
    h.mock.add_issue(&issue);
    let context = format!("context of SH-62 {BACKGROUND}");
    ensure!(h.linear(created("s62", &issue, &context)).await? == 200);

    let first = h.activity("s62", "response", 1).await?;
    ensure!(body(&first) == "Started in the background.", "{first}");
    let second = h.activity("s62", "response", 2).await?;
    ensure!(body(&second) == BACKGROUND_DONE, "{second}");
    h.logged("unasked and the same as the last: not reported again")
        .await?;
    let responses = h.activities("s62");
    let responses: Vec<_> = responses
        .iter()
        .filter(|a| a["type"] == "response")
        .collect();
    ensure!(responses.len() == 2, "{responses:?}");
    let plans = plans(&h, "s62");
    ensure!(
        plans
            == [
                json!([{"content": waiting_note(1), "status": "inProgress"}]),
                json!([{"content": "Background tasks finished.", "status": "completed"}]),
            ],
        "{plans:?}"
    );
    let call = h.prompt_with(&context).await?;
    ensure!(h.calls("claude").len() == 1, "no relaunch was needed");
    exited(call["pid"].as_u64().context("fake agent pid")?).await
}

/// Background work still running after `AGENT_BACKGROUND_TIMEOUT` is given up on: the agent's
/// input closes so it can exit, and the session's plan says so.
async fn linear_background_work_past_the_limit_is_given_up(ctx: Ctx) -> Result<()> {
    let env = vec![("AGENT_BACKGROUND_TIMEOUT", "1".into())];
    let h = Harness::start(
        &ctx,
        Setup {
            env,
            ..Setup::default()
        },
    )
    .await?;
    let issue = issue(63, "Never finishes.");
    h.mock.add_issue(&issue);
    let context = format!("context of SH-63 {BACKGROUND_HANG}");
    ensure!(h.linear(created("s63", &issue, &context)).await? == 200);

    h.activity("s63", "response", 1).await?;
    eventually("the plan step given up", || {
        let plans = plans(&h, "s63");
        let step = &plans.last()?[0];
        let given_up = step["status"] == "canceled"
            && step["content"]
                .as_str()?
                .starts_with("Background work is still running after 1s");
        given_up.then_some(())
    })
    .await?;
    let call = h.prompt_with(&context).await?;
    exited(call["pid"].as_u64().context("fake agent pid")?).await
}

/// A drained instance (SIGUSR1) keeps a new session's prompt in `state.json` and says so instead
/// of starting a turn; SIGUSR2 runs it, and `/status` lists the running turn, but not to a
/// request a tunnel forwarded.
async fn linear_turns_wait_while_draining(ctx: Ctx) -> Result<()> {
    let mut h = Harness::start(&ctx, Setup::default()).await?;
    h.signal("-USR1")?;
    h.logged("draining: new turns wait for the restart").await?;
    ensure!(h.status().await?["draining"] == true);
    let issue = issue(64, "Wait for the restart.");
    h.mock.add_issue(&issue);
    let context = format!("context of SH-64 {BACKGROUND_HANG}");
    ensure!(h.linear(created("s64", &issue, &context)).await? == 200);

    let held = "mothership is restarting for an update; this turn starts as soon as it is back.";
    eventually("held note", || {
        thoughts(&h, "s64").iter().any(|t| t == held).then_some(())
    })
    .await?;
    ensure!(h.calls("claude").is_empty(), "no turn ran while draining");
    let kept = h.sessions()?["s64"]["held"].take();
    ensure!(
        kept.as_str().is_some_and(|p| p.contains(&context)),
        "{kept}"
    );

    h.signal("-USR2")?;
    h.activity("s64", "response", 1).await?;
    let status = h.status().await?;
    let turn = &status["sessions"][0];
    ensure!(status["draining"] == false, "{status}");
    ensure!(
        turn["workspace"] == "SH-64" && turn["background_tasks"] == 1,
        "{status}"
    );
    ensure!(h.status_through_tunnel().await? == 404);
    ensure!(h.sessions()?["s64"]["held"].is_null(), "released once");
    let call = h.prompt_with(&context).await?;
    h.terminate().await?;
    exited(call["pid"].as_u64().context("fake agent pid")?).await
}

/// The plans set on `sid`, oldest first.
fn plans(h: &Harness, sid: &str) -> Vec<Value> {
    h.mock.read(|r| {
        r.session_updates
            .iter()
            .filter(|u| u["id"] == sid && u["input"].get("plan").is_some())
            .map(|u| u["input"]["plan"].clone())
            .collect()
    })
}

fn waiting_note(tasks: usize) -> String {
    format!("Waiting for {tasks} background task(s) to finish before the agent exits.")
}

/// SIGTERM stops running turns, kills their agents and tools, and exits cleanly.
async fn sigterm_stops_running_agents(ctx: Ctx) -> Result<()> {
    let mut h = Harness::start(&ctx, Setup::default()).await?;
    let (_, pid, tool) = held_session(&h, "s9", 9).await?;
    let status = h.terminate().await?;
    ensure!(status.success(), "mothership exited with {status}");
    let response = h.activity("s9", "response", 1).await?;
    ensure!(body(&response) == "Stopped.", "{response}");
    exited(pid).await?;
    tool_exited(tool).await
}
