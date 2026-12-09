//! What the Linear surface reads of the instance's settings.

use crate::{
    config::{Config, git_credentials},
    shared::ReviewBackend,
};
use std::path::PathBuf;

/// What the Linear surface reads of the instance's settings, and nothing else of them.
pub struct Settings {
    /// `MOTHERSHIP_HOME`, where the modes are.
    pub home: PathBuf,
    pub agent_name: String,
    pub extra_prompt: Option<String>,
    pub review: ReviewBackend,
    /// `HOST_SANDBOX` is set, so the repository's commands and its `git` and `sandbox` runs
    /// are in the system prompt.
    pub host_runs: bool,
    pub worktrees_dir: PathBuf,
    /// `MISE_BIN`, for the `mise_install` a new worktree starts.
    pub mise_bin: String,
    /// `GERRIT_URL`, when Gerrit is on, for change links.
    pub gerrit_url: Option<String>,
    /// The environment a worktree's fetch runs with: Gerrit's credentials, when it is on.
    pub git_env: Vec<(String, String)>,
    /// The reply wrappers' directories, which the agent must be able to read.
    pub bin_dirs: Vec<PathBuf>,
}

impl Settings {
    /// The Linear surface's part of `cfg`, with the reply wrappers' `bin_dirs`.
    pub fn of(cfg: &Config, bin_dirs: Vec<PathBuf>) -> Self {
        Self {
            home: cfg.home.clone(),
            agent_name: cfg.agent_name.clone(),
            extra_prompt: cfg.extra_prompt.clone(),
            review: cfg.review,
            host_runs: cfg.agent.host_sandbox.is_some(),
            worktrees_dir: cfg.worktrees_dir.clone(),
            mise_bin: cfg.agent.mise_bin.clone(),
            gerrit_url: cfg.gerrit.as_ref().map(|g| g.url.clone()),
            git_env: git_credentials::git_env(cfg.gerrit.as_ref()),
            bin_dirs,
        }
    }
}
