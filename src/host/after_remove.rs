//! A repository's `after_worktree_remove` command: what mothership runs after removing one of
//! its worktrees, to clean up what the worktree kept outside it, such as its databases.

use super::{
    Egress,
    process::{self, RunDir},
};
use crate::config::{Config, repos::Repo};
use std::{path::Path, time::Duration};
use tokio::process::Command;

/// The environment variable that names the removed worktree to the command.
pub const REMOVED: &str = "MOTHERSHIP_REMOVED_WORKTREE";
/// How long the command may take; cleanup of the issue's other worktrees waits for it.
const TIMEOUT: Duration = Duration::from_mins(10);

/// Runs `repo`'s `after_worktree_remove`, if it has one, for the worktree `removed` that just
/// went, with `env` as the agent's environment, and logs how it ended; a failure changes
/// nothing else. With `allowed-domains` there, `egress` is its only way out.
pub async fn after_worktree_remove(
    cfg: &Config,
    egress: &Egress,
    env: &[(String, String)],
    sid: &str,
    repo: &Repo,
    removed: &Path,
) {
    let Some(command) = &repo.after_worktree_remove else {
        return;
    };
    match run(cfg, egress, env, repo, command, removed).await {
        Ok(()) => tracing::info!(
            "[{sid}] ran {}'s after_worktree_remove for {}",
            repo.name,
            removed.display()
        ),
        Err(e) => tracing::warn!(
            "[{sid}] {}'s after_worktree_remove for {} failed: {e}",
            repo.name,
            removed.display()
        ),
    }
}

/// Runs `command` with `/bin/sh -c` in the main clone, never in the removed worktree, whose
/// files the agent wrote. It is repository content, so it runs under `HOST_SANDBOX` like a
/// host command, with the instance's sandbox paths, the agent's environment and the network
/// held to `allowed-domains`; the main clone is its workspace.
async fn run(
    cfg: &Config,
    egress: &Egress,
    env: &[(String, String)],
    repo: &Repo,
    command: &str,
    removed: &Path,
) -> Result<(), String> {
    let sandbox = (cfg.agent.host_sandbox.as_deref())
        .ok_or("HOST_SANDBOX is not a file, so it cannot run confined")?;
    let root = super::run_root(&cfg.home);
    let dir = RunDir::create(&root).map_err(|e| format!("cannot make its directory: {e}"))?;
    let mut settings = crate::config::sandbox::settings(
        &cfg.user_home,
        &cfg.home,
        &repo.path,
        &[],
        &[],
        &cfg.sandbox,
    );
    crate::config::sandbox::restrict_network(&mut settings, &cfg.home);
    let filter = root.join(super::seccomp::FILE);
    let profile = super::confinement(
        sandbox, &filter, &settings, &repo.path, &dir.0, &dir.0, None, egress,
    )?;
    let (program, profile) = profile.split_first().ok_or("no sandbox to run in")?;
    let mut cmd = Command::new(program);
    cmd.args(profile)
        .args(["/bin/sh", "-c", &format!("exec 2>&1\n{command}")])
        .current_dir(&repo.path)
        .env_clear()
        .envs(super::env(&settings, env, egress))
        .env(REMOVED, removed);
    let out = process::run(cmd, &dir.0, None, TIMEOUT).await?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "exited ({}):\n{}",
            out.status,
            process::tail(&out.stdout, 20)
        ))
    }
}
