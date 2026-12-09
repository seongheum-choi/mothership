//! What a Linear session's turn launches with: its repository, mode and workspace, and the
//! system prompt that names them.

use super::Linear;
use crate::{
    config::{Config, git_credentials},
    modes,
    session::Place,
    shared::ReviewBackend,
};
use anyhow::{Context, Result, bail};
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

impl Linear {
    /// The `Place` of session `key`'s next turn: its repository and mode as settled, the
    /// issue's worktree (cut on the first turn) or the plain directory, and the system prompt
    /// naming them and how to deliver.
    pub(super) async fn turn_place(&self, key: &str) -> Result<Place> {
        let cfg = &self.settings;
        let rec = (self.api.store)
            .read(|s| s.sessions.get(key).cloned())
            .context("unknown agent session")?;
        let repo = rec
            .repo
            .as_deref()
            .and_then(|name| crate::repos::by_name(&self.live.repos(), name).cloned())
            .context("the session's repository is not configured")?;
        if rec.mode_pending {
            bail!("the session's mode is not settled yet");
        }
        // Read every turn, so an edit applies to the next one; a broken file fails the turn
        // rather than running it without the mode.
        let mode = rec
            .mode
            .as_deref()
            .map(|name| {
                modes::load(&modes::dir(&cfg.home), name).with_context(|| format!("mode `{name}`"))
            })
            .transpose()?;
        let (workspace, place) = if repo.git {
            let (workspace, branch) = self.worktree(key, &rec, &repo).await?;
            let place = format!("in a git worktree of `{}` on branch `{branch}`", repo.name);
            (workspace, place)
        } else {
            // No worktrees: sessions take turns in the directory itself (the workspace lock).
            let place = format!(
                "directly in `{}` ({}), which is not a git repository",
                repo.name,
                repo.path.display()
            );
            (repo.path.clone(), place)
        };

        let mut system_prompt = format!(
            "You are {}, a Linear agent, working on issue {} \"{}\" ({}) {place}. Everything \
             you write is relayed to the Linear agent session. Images in the issue or its \
             comments (uploads.linear.app links) need auth, so open them with the Linear MCP \
             `extract_images` tool. If you start working on the issue while it is still in \
             triage, backlog or an unstarted status, move it to its team's first started status \
             with the Linear MCP; a delegated issue is moved for you. The worktree, ignored \
             files included, is deleted once the issue is closed, so never keep anything that \
             matters only in paths git ignores.\n\n",
            cfg.agent_name, rec.identifier, rec.title, rec.url
        );
        let delivery = repo.instructions(
            cfg.extra_prompt
                .as_deref()
                .unwrap_or(repo.review_backend(cfg.review).instructions()),
        );
        system_prompt.push_str(&work_instructions(mode.as_ref(), &delivery));
        if cfg.host_runs {
            system_prompt.extend(crate::host::commands_prompt(
                &repo.commands,
                &repo.command_whens,
            ));
            if repo.git {
                system_prompt.push_str(&crate::host::git_prompt(&repo.base_branch));
            }
            if repo.sandbox_image.is_some()
                && let Ok(limits) = &repo.sandbox_limits
            {
                system_prompt.push_str(&crate::host::sandbox_prompt(limits));
            }
        }

        let mut readable = vec![repo.path.clone()];
        readable.extend(cfg.bin_dirs.iter().cloned());
        Ok(Place {
            surface: "linear",
            cwd: workspace,
            system_prompt,
            readable,
            deny: mode.as_ref().map_or_else(Vec::new, |m| m.deny.clone()),
            mcp_configs: repo.mcp_configs.clone(),
            commands: repo.commands.clone(),
            sandbox_image: repo.sandbox_image.clone(),
            sandbox_limits: repo.sandbox_limits.clone(),
            git: repo.git.then(|| crate::shared::GitRepo {
                clone: repo.path.clone(),
                base: repo.base_branch.clone(),
            }),
            permission_mode: mode
                .as_ref()
                .and_then(|m| m.permission_mode.clone())
                .unwrap_or_else(|| "bypassPermissions".into()),
            mode: mode.as_ref().map(|m| (m.name.clone(), m.models.clone())),
            repo: Some((repo.name.clone(), repo.models.clone())),
            rec,
        })
    }
}

/// The mode's instructions, then the repository's delivery instructions. Delivery comes last so
/// a mode cannot bring commits or pull requests back into a non-git repository.
fn work_instructions(mode: Option<&modes::Mode>, delivery: &str) -> String {
    match mode {
        Some(mode) => format!(
            "This session is in the `{}` mode:\n\n{}\n\n{delivery}",
            mode.name, mode.instructions
        ),
        None => delivery.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repos::Repo;

    #[test]
    fn delivery_instructions_come_after_the_mode() {
        let mut repo = Repo::single("/notes".into(), "main".into());
        repo.git = false;
        let mode = modes::Mode {
            name: "implement".into(),
            instructions: "Open a pull request.".into(),
            ..modes::Mode::default()
        };
        let prompt = work_instructions(Some(&mode), &repo.instructions("Use gh pr create."));
        assert!(prompt.starts_with("This session is in the `implement` mode:\n\nOpen a pull"));
        assert!(prompt.ends_with("say what you changed in your final reply."));
        assert!(!prompt.contains("gh pr create"));
        assert_eq!(work_instructions(None, "Deliver."), "Deliver.");
    }
}
