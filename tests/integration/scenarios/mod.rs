//! The scenarios, one file per topic, and what they share: the `Scenario` type and the Linear
//! webhooks, fake agent calls and session reads most scenarios build on.

pub(crate) mod cli;
pub(crate) mod codex;
pub(crate) mod gerrit;
pub(crate) mod github;
pub(crate) mod host_run;
pub(crate) mod linear;
pub(crate) mod linear_background;
pub(crate) mod linear_review;
pub(crate) mod linear_sandbox;
pub(crate) mod linear_worktree;
pub(crate) mod model;
pub(crate) mod reload;
pub(crate) mod trust;
pub(crate) mod zulip;

use crate::{
    fake::HOLD,
    harness::{Ctx, Harness, git},
    mock::ORG,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{future::Future, path::Path, pin::Pin};

pub type Scenario = fn(Ctx) -> Pin<Box<dyn Future<Output = Result<()>> + Send>>;

/// The `(name, Scenario)` list a scenario file exports as `ALL`.
macro_rules! scenarios {
    ($($name:ident),* $(,)?) => {
        &[$((stringify!($name), (|ctx| Box::pin($name(ctx))) as $crate::scenarios::Scenario)),*]
    };
}
pub(crate) use scenarios;

/// An issue as Linear's API returns it; the webhook carries a subset.
pub(crate) fn issue(n: u32, description: &str) -> Value {
    json!({
        "id": format!("issue-{n}"),
        "identifier": format!("SH-{n}"),
        "title": format!("Issue {n}"),
        "url": format!("https://linear.app/acme/issue/SH-{n}"),
        "description": description,
        "branchName": format!("alice/sh-{n}"),
        "state": {"type": "unstarted"},
        "team": {
            "id": "team-1", "key": "SH", "name": "Shop",
            "states": {"nodes": [{"id": "state-started", "type": "started", "position": 1.0}]},
        },
        "labels": {"nodes": []},
        "project": null,
    })
}

/// `issue(n, …)` with Linear labels of these names.
pub(crate) fn labelled(n: u32, description: &str, labels: &[&str]) -> Value {
    let mut issue = issue(n, description);
    let nodes: Vec<Value> = labels
        .iter()
        .map(|name| json!({"id": format!("label-{name}"), "name": name}))
        .collect();
    issue["labels"] = json!({ "nodes": nodes });
    issue
}

/// Linear's thread marker on a delegated session's comment, which is not a request.
const DELEGATION_MARKER: &str = "This thread is for an agent session with mothership.";

fn session(sid: &str, issue: &Value, comment: &str) -> Value {
    let field = |k: &str| issue[k].clone();
    json!({
        "id": sid,
        "issue": {
            "id": field("id"), "identifier": field("identifier"), "title": field("title"),
            "url": field("url"), "description": field("description"),
        },
        "comment": {"body": comment},
    })
}

/// A delegation: Linear's `created` event with `context` as its prompt context.
pub(crate) fn created(sid: &str, issue: &Value, context: &str) -> Value {
    json!({
        "type": "AgentSessionEvent", "action": "created", "organizationId": ORG,
        "agentSession": session(sid, issue, DELEGATION_MARKER), "promptContext": context,
    })
}

/// An @mention: Linear's `created` event whose comment is the mention itself.
pub(crate) fn mentioned(sid: &str, issue: &Value, comment: &str, context: &str) -> Value {
    json!({
        "type": "AgentSessionEvent", "action": "created", "organizationId": ORG,
        "agentSession": session(sid, issue, comment), "promptContext": context,
    })
}

/// The data-change webhook for an issue moved to a completed state.
pub(crate) fn completed(issue: &Value) -> Value {
    json!({
        "type": "Issue", "action": "update", "organizationId": ORG,
        "data": {"id": issue["id"], "state": {"type": "completed"}},
        "updatedFrom": {"stateId": "state-started"},
    })
}

pub(crate) fn prompted(sid: &str, issue: &Value, body: &str) -> Value {
    json!({
        "type": "AgentSessionEvent", "action": "prompted", "organizationId": ORG,
        "agentSession": session(sid, issue, DELEGATION_MARKER), "agentActivity": {"content": {"body": body}},
    })
}

pub(crate) fn stop(sid: &str, issue: &Value) -> Value {
    json!({
        "type": "AgentSessionEvent", "action": "prompted", "organizationId": ORG,
        "agentSession": session(sid, issue, DELEGATION_MARKER), "agentActivity": {"signal": "stop"},
    })
}

/// Starts a session on a fresh issue and waits until the fake agent holds its first prompt.
/// Returns the issue and the pids of the agent and of the tool it is running.
pub(crate) async fn held_session(h: &Harness, sid: &str, n: u32) -> Result<(Value, u64, u64)> {
    let issue = issue(n, "Hold on.");
    h.mock.add_issue(&issue);
    let context = format!("context of SH-{n} {HOLD}");
    ensure!(h.linear(created(sid, &issue, &context)).await? == 200);
    let call = h.prompt_with(&context).await?;
    let pid = call["pid"].as_u64().context("fake agent pid")?;
    let tool = call["tool_pid"].as_u64().context("fake tool pid")?;
    Ok((issue, pid, tool))
}

pub(crate) fn body(content: &Value) -> &str {
    content["body"].as_str().unwrap_or_default()
}

/// The main clone the worktree at `path` was cut from.
pub(crate) fn main_clone(path: &Path) -> Result<String> {
    let common = git(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(common.trim_end_matches("/.git").to_string())
}

/// The fake agent's command line for the call `call`.
pub(crate) fn argv(call: &Value) -> Vec<String> {
    call["args"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| a.as_str().unwrap_or_default().to_string())
        .collect()
}

pub(crate) fn flag<'a>(args: &'a [String], name: &str) -> Result<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
        .with_context(|| format!("no {name} in {args:#?}"))
}

pub(crate) fn thoughts(h: &Harness, sid: &str) -> Vec<String> {
    h.activities(sid)
        .iter()
        .filter(|a| a["type"] == "thought")
        .map(|a| body(a).to_string())
        .collect()
}
