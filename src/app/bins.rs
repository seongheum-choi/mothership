//! Where the CLIs this instance runs are, and which it needs but cannot find: `CLAUDE_BIN` always,
//! `CODEX_BIN` while Codex is the default runner and `MISE_BIN` while a repository has
//! `mise_install`. A missing one is logged and shown on `/status`, so it shows before a turn
//! fails on it.

use super::App;
use crate::{agent::limit, shared::Runner};
use std::path::PathBuf;

impl App {
    /// Whether a turn that hit Claude Code's usage limit can move to Codex: `CODEX_BIN` is there
    /// (see [`Self::codex_bin`]) and `HOST_SANDBOX` to confine it (see
    /// [`crate::host::codex_runner`]).
    pub fn codex_installed(&self) -> bool {
        self.cfg.agent.host_sandbox.is_some() && self.codex_bin().is_some()
    }

    /// Where `CODEX_BIN` is: a path to a file, or a name found on the `PATH` the agent would run
    /// with, not this process's. Every use of the binary, running it or letting a sandbox read
    /// it, takes it from here, so they cannot disagree.
    pub fn codex_bin(&self) -> Option<PathBuf> {
        limit::locate(&self.cfg.agent.codex_bin, self.agent_path().as_deref())
    }

    /// The `PATH` agent processes get: the reply wrappers' directories (see
    /// [`Self::bin_dirs`]) in front of `AGENT_ENV`'s `PATH`, or of this process's without one.
    /// `None` when neither changes it, so agents inherit this process's, which
    /// [`limit::locate`] falls back to. The launch and every lookup take it from here.
    pub fn agent_path(&self) -> Option<String> {
        let path = crate::config::last_value(&self.cfg.agent_env, "PATH").map(str::to_owned);
        let bin_dirs = self.bin_dirs();
        if bin_dirs.is_empty() {
            return path;
        }
        let mut dirs: Vec<String> = bin_dirs.iter().map(|d| d.display().to_string()).collect();
        dirs.push(
            path.or_else(|| std::env::var("PATH").ok())
                .unwrap_or_default(),
        );
        Some(dirs.join(":"))
    }

    /// What a Claude Code turn spawns: `CLAUDE_BIN` found like [`Self::codex_bin`], so the check
    /// below and the launch cannot disagree, or as given when it is not there, so the spawn's
    /// error names it.
    pub fn claude_bin(&self) -> PathBuf {
        self.find_claude()
            .unwrap_or_else(|| self.cfg.agent.claude_bin.clone().into())
    }

    fn find_claude(&self) -> Option<PathBuf> {
        limit::locate(&self.cfg.agent.claude_bin, self.agent_path().as_deref())
    }

    /// Each setting naming a CLI this instance needs and cannot find, with its value.
    pub fn missing_bins(&self) -> Vec<(&'static str, &str)> {
        let agent = &self.cfg.agent;
        let mut missing = Vec::new();
        if self.find_claude().is_none() {
            missing.push(("CLAUDE_BIN", agent.claude_bin.as_str()));
        }
        // Codex is optional: an instance that runs Claude Code by default may have none.
        if self.models().runner == Runner::Codex && self.codex_bin().is_none() {
            missing.push(("CODEX_BIN", agent.codex_bin.as_str()));
        }
        // `mise install` runs with mothership's own environment, so on its `PATH`.
        if self.repos().iter().any(|repo| repo.mise_install)
            && limit::locate(&agent.mise_bin, None).is_none()
        {
            missing.push(("MISE_BIN", agent.mise_bin.as_str()));
        }
        missing
    }

    /// Logs each CLI that went missing since the last look, and each that is back.
    pub(super) fn check_bins(&self) {
        let missing = self.missing_bins();
        let mut last = self.missing_bins.lock().expect("missing CLI list poisoned");
        for (key, value) in missing.iter().filter(|(key, _)| !last.contains(key)) {
            tracing::error!(
                "{key} {value:?} is neither a file nor found on PATH; turns that need it fail \
                 until {key} in {} names it",
                self.cfg.home.join(".env").display()
            );
        }
        for key in last
            .iter()
            .filter(|key| !missing.iter().any(|(k, _)| k == *key))
        {
            tracing::info!("{key} is found again");
        }
        *last = missing.into_iter().map(|(key, _)| key).collect();
    }
}
