//! What each agent process gets from the instance: the [`Launch`] a surface's [`Place`] becomes,
//! its environment, its settings, and its session's directories (its temporary one is
//! `tmp.rs`'s).

use super::App;
use crate::{
    agent::Launch,
    gerrit::Gerrit,
    github::GitHub,
    sandbox,
    session::{Place, choice},
};
use anyhow::Result;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// An agent's `--settings`, and the same rules for what mothership runs on its behalf.
#[derive(Clone)]
pub struct Settings {
    pub agent: Value,
    pub host: Value,
}

impl App {
    /// The turn session `key` runs next from `place`.
    pub fn launch(&self, key: &str, place: Place) -> Result<Launch> {
        // First: it records what the turn launched, which `settle` needs even when a later step
        // fails the turn.
        let chosen = choice::for_turn(self, key, &place.rec, &place.scopes());
        let plugin_dirs = self.cfg.plugin_dirs();
        let mut readable = place.readable;
        readable.extend(plugin_dirs.iter().cloned());
        let mut mcp_configs = vec![crate::linear::mcp_config(&self.cfg, key)?];
        mcp_configs.extend(self.cfg.mcp_configs.iter().cloned());
        mcp_configs.extend(place.mcp_configs);
        let settings = self.agent_settings(key, &place.cwd, &readable, &place.deny);
        Ok(Launch {
            runner: chosen.runner,
            pinned: chosen.pinned,
            settings: settings.agent,
            host_settings: settings.host,
            commands: place.commands,
            sandbox_image: place.sandbox_image,
            sandbox_limits: place.sandbox_limits,
            git: place.git,
            cwd: place.cwd,
            system_prompt: place.system_prompt,
            resume: place.rec.resume(chosen.runner),
            permission_mode: place.permission_mode,
            models: chosen.models,
            note: chosen.note,
            mcp_configs,
            plugin_dirs,
            env: self.agent_env(place.surface),
        })
    }

    /// Environment every agent process gets: the `MOTHERSHIP_*` markers so hooks and skills know
    /// where they run, plus the `AGENT_ENV` keys resolved from the environment or `<home>/.env`.
    /// With GitHub feedback or Gerrit on, `gh-reply` and `gerrit-reply` come first on `PATH`;
    /// with Gerrit on, its URL and credentials are added (see [`crate::config::git_credentials::agent_env`]).
    pub fn agent_env(&self, surface: &str) -> Vec<(String, String)> {
        let mut env = vec![
            ("MOTHERSHIP_AGENT".into(), self.cfg.agent_name.clone()),
            ("MOTHERSHIP_SURFACE".into(), surface.into()),
        ];
        env.extend(self.cfg.agent_env.iter().cloned());
        if let Some(cfg) = &self.cfg.gerrit {
            crate::config::git_credentials::agent_env(
                cfg,
                &mut env,
                std::env::var("GIT_CONFIG_COUNT").ok(),
            );
        }
        if let Some(path) = self.agent_path() {
            env.push(("PATH".into(), path));
        }
        env
    }

    /// The directories of mothership's reply wrappers, which agents must be able to read.
    pub fn bin_dirs(&self) -> Vec<PathBuf> {
        bin_dirs(self.github.as_deref(), self.gerrit.as_deref())
    }

    /// The `--settings` for session `key`'s agent working in `workspace`: see
    /// [`sandbox::settings`]. `host` adds what a run mothership starts for the session needs:
    /// Codex's home and binary (see [`crate::host`]).
    pub fn agent_settings(
        &self,
        key: &str,
        workspace: &Path,
        readable: &[PathBuf],
        deny: &[String],
    ) -> Settings {
        let mut paths = self.cfg.sandbox.clone();
        paths.write.push(self.cfg.session_dir(key));
        paths.write.extend(self.tmp.writable(key));
        let mut deny = deny.to_vec();
        deny.extend(self.tmp.deny_rules(key));
        let settings = |readable: &[PathBuf]| {
            let mut settings = sandbox::settings(
                &self.cfg.user_home,
                &self.cfg.home,
                workspace,
                readable,
                &deny,
                &paths,
            );
            sandbox::restrict_network(&mut settings, &self.cfg.home);
            settings
        };
        let mut host_readable = readable.to_vec();
        host_readable.extend(crate::host::codex_paths(
            &self.cfg,
            self.codex_bin().as_deref(),
        ));
        Settings {
            agent: settings(readable),
            host: settings(&host_readable),
        }
    }
}

/// The directories of the reply wrappers of GitHub feedback and Gerrit, those that are on.
pub(super) fn bin_dirs(github: Option<&GitHub>, gerrit: Option<&Gerrit>) -> Vec<PathBuf> {
    let github = github.map(|g| g.bin_dir.clone());
    let gerrit = gerrit.map(|g| g.bin_dir.clone());
    github.into_iter().chain(gerrit).collect()
}
