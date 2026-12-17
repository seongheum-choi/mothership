//! A turn's session directory: its temporary directory (`TMPDIR` and `CLAUDE_CODE_TMPDIR`, so no
//! session reads another's temporary files), the refusal of a workspace whose `.claude` could not
//! be rebuilt, and the [`host::Host`] serving the runs the session asks for there.

use super::Instance;
use crate::{agent::Launch, host};
use anyhow::Result;
use std::{fs::File, path::PathBuf, sync::Arc};

impl Instance {
    /// Readies session `key`'s directory for a turn of `launch`, naming its temporary directory
    /// in `launch`'s environment; the directory, where the turn's progress file goes. Refused
    /// while a `git` run's `.claude` in `launch`'s workspace could not be rebuilt.
    pub fn turn_dir(&self, key: &str, launch: &mut Launch) -> Result<PathBuf> {
        let dir = self.session_dir(key);
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
            // The progress file of the layout before session directories.
            std::fs::remove_file(&dir)?;
        }
        let marker = host::broken_marker(&self.cfg.home, &launch.cwd);
        host::refuse_broken(&marker).map_err(anyhow::Error::msg)?;
        let tmp = self.tmp.create(key)?;
        // After `AGENT_ENV`, so a shared `TMPDIR` from `.env` is overridden.
        for var in ["TMPDIR", "CLAUDE_CODE_TMPDIR"] {
            launch.env.push((var.into(), tmp.display().to_string()));
        }
        Ok(dir)
    }

    /// What serves the runs session `key`'s turn of `launch` asks for in its directory, which
    /// `launch`'s environment names to the agent; what it reports goes to `progress`.
    pub fn host_runs(&self, key: &str, launch: &mut Launch, progress: File) -> host::Watch {
        let dir = self.session_dir(key);
        let agent = &self.cfg.agent;
        if agent.host_sandbox.is_some() {
            launch
                .env
                .push(("MOTHERSHIP_RUNS".into(), dir.display().to_string()));
        }
        let host = host::Host {
            runs: dir,
            run_root: host::run_root(&self.cfg.home),
            progress,
            cwd: launch.cwd.clone(),
            env: host::env(&launch.settings, &launch.env, &self.egress),
            egress: Arc::clone(&self.egress),
            settings: launch.settings.clone(),
            codex_settings: launch.host_settings.clone(),
            commands: launch.commands.clone(),
            sandbox_image: launch.sandbox_image.clone(),
            sandbox_limits: launch.sandbox_limits.clone(),
            mise: (launch.git.as_ref())
                .and_then(|g| crate::config::repos::owning(&self.repos(), &g.clone).cloned())
                .and_then(|repo| {
                    let git_env = self
                        .cfg
                        .gerrit_proxy
                        .as_ref()
                        .map_or_default(|p| p.git_env());
                    let bin = &agent.mise_bin;
                    host::MiseInstall::of(&self.cfg.home, bin, git_env, &self.store, &repo)
                }),
            git: host::GitRuns::new(
                launch.git.clone(),
                host::broken_marker(&self.cfg.home, &launch.cwd),
            ),
            container_runtime: Arc::clone(&self.container_runtime),
            codex: self
                .codex_bin()
                .unwrap_or_else(|| agent.codex_bin.clone().into()),
            codex_home: host::CodexHome::of(&self.cfg, key),
            // Without one, a request still gets an answer: the error that the sandbox cannot start.
            sandbox: agent.host_sandbox.clone().unwrap_or_default(),
        };
        host::watch(key.to_string(), host)
    }
}
