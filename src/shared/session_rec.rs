//! A conversation's record as `state.json` keeps it.

use super::Runner;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

/// One conversation: a Linear agent session or a Zulip thread.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct SessionRec {
    /// Linear issue fields; empty for chat threads.
    pub issue_id: String,
    pub identifier: String,
    pub title: String,
    pub url: String,
    /// Name of the repository a Linear session works in, chosen once at its start.
    pub repo: Option<String>,
    /// Linear: the `<home>/modes` mode its labels picked at its start; `None` runs without one.
    pub mode: Option<String>,
    /// Linear: the mode is not settled yet (labels conflicted, or a mode file did not parse),
    /// so no turn may run. Sessions from before modes have it false and keep the default.
    pub mode_pending: bool,
    #[serde(alias = "worktree")]
    pub workspace: Option<PathBuf>,
    pub branch: Option<String>,
    /// The session the next turn on each runner continues: a Claude session id or a Codex
    /// thread id. Kept per runner, so a session back on Claude Code after its usage limit
    /// resumes where Claude Code left off.
    pub agent_sessions: BTreeMap<Runner, String>,
    /// From before per-runner ids: the one session kept, and the runner it belongs to (`None`,
    /// from before runners, is Claude Code). Moved into `agent_sessions` on load.
    #[serde(alias = "claude_session_id", skip_serializing)]
    pub agent_session_id: Option<String>,
    #[serde(skip_serializing)]
    pub agent_runner: Option<Runner>,
    /// Linear: the first prompt and every reply since, kept while the session waits for its
    /// repository, mode or a corrected directive; run together once it can start.
    pub pending_prompt: Option<String>,
    /// Linear: prompts that arrived while the instance drained for a restart; they run once it
    /// starts again or the drain ends.
    pub held: Option<String>,
    /// Zulip: id of the newest topic message the agent has already seen.
    pub cursor: Option<u64>,
    /// Unix seconds of the newest prompt, so GitHub feedback on a branch that several
    /// sessions of one issue share goes to the latest of them.
    pub prompted_at: u64,
    /// Linear: the issue was closed and the session's worktree cleaned up, so GitHub feedback
    /// no longer starts turns. A new Linear prompt reopens it.
    pub closed: bool,
    /// Linear: pull request and Gerrit change URLs already added to the session's external URLs.
    pub pull_requests: Vec<String>,
    /// Linear: the pull request a GitHub mention opened this session for. GitHub feedback on
    /// that pull request comes here before it goes to a session on its head branch.
    pub pull_request: Option<PullRequestRef>,
    /// `[runner=…]`, `[model=…]` and `[effort=…]` from the session's messages; `None` follows
    /// the labels, the mode, the repository and the instance defaults. A runner set here also
    /// keeps the session off Claude Code's usage limit switch.
    pub runner: Option<Runner>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Linear: the `runner:<name>`, `model:<name>` and `effort:<level>` labels the issue carried
    /// when the session started, as written. Only read when the instance has mode files.
    pub label_runner: Option<String>,
    pub label_model: Option<String>,
    pub label_effort: Option<String>,
    /// Set while the model a message chose has not finished a turn: the `model` it replaced,
    /// which comes back if that turn fails.
    pub replaced_model: Option<Replaced>,
    /// The runner, model and effort the latest turn decided on, before any usage limit switch.
    pub launched: Option<Launched>,
}

impl SessionRec {
    /// The session a turn on `runner` continues. One runner cannot resume another's, so a
    /// session on a runner it has not used yet starts afresh there.
    pub fn resume(&self, runner: Runner) -> Option<String> {
        self.agent_sessions.get(&runner).cloned()
    }

    pub fn set_resume(&mut self, runner: Runner, id: String) {
        self.agent_sessions.insert(runner, id);
    }
}

/// A GitHub pull request: `owner/name`, number and URL.
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct PullRequestRef {
    pub repo: String,
    pub number: u64,
    pub url: String,
}

impl PullRequestRef {
    /// Same repository (in any letter case) and number.
    pub fn is(&self, other: &Self) -> bool {
        self.number == other.number && self.repo.eq_ignore_ascii_case(&other.repo)
    }
}

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct Replaced {
    pub model: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct Launched {
    /// `None` for a turn launched before the runner could come from a narrower scope.
    #[serde(default)]
    pub runner: Option<Runner>,
    pub model: String,
    /// Empty for a turn launched before the fallback model could come from a mode or a
    /// repository, so the first turn after that upgrade says the models once.
    #[serde(default)]
    pub fallback: String,
    pub effort: Option<String>,
}
