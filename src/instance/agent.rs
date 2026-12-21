//! What each agent process gets from the instance: its environment, its settings, and its
//! session's directories (its temporary one is `tmp.rs`'s).

use super::Instance;
use crate::{agent::Confined, config::sandbox};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// An agent's `--settings`, and the same rules for what mothership runs on its behalf.
#[derive(Clone)]
pub struct Settings {
    pub agent: Value,
    pub host: Value,
}

impl Instance {
    /// The confined command session `key`'s Codex turn of `launch` starts with (see
    /// [`crate::host::codex_runner`]).
    pub fn codex_runner(
        &self,
        key: &str,
        launch: &crate::agent::Launch,
    ) -> anyhow::Result<Confined> {
        crate::host::codex_runner(&self.cfg, self.codex_bin(), key, launch, &self.egress)
    }

    /// How long an agent may take to give its first output.
    pub fn start_timeout(&self) -> Duration {
        self.cfg.agent.start_timeout
    }

    /// How long an agent that answered may keep running for its background tasks.
    pub fn background_timeout(&self) -> Duration {
        self.cfg.agent.background_timeout
    }

    /// The plugin directories every agent loads, which it may read.
    pub fn plugin_dirs(&self) -> Vec<PathBuf> {
        self.cfg.plugin_dirs()
    }

    /// The plugin holding the hooks of the settings files session `key`'s agent in `workspace`
    /// reads (see [`super::settings_hooks`]). Not readable to the agent: it repeats the user's
    /// settings, which are not either.
    pub fn settings_hooks(&self, key: &str, workspace: &Path) -> anyhow::Result<PathBuf> {
        super::settings_hooks::plugin(&self.cfg, key, workspace)
    }

    /// The MCP configs session `key`'s agent gets: the Linear proxy's, then `MCP_CONFIGS`.
    pub fn mcp_configs(&self, key: &str) -> anyhow::Result<Vec<PathBuf>> {
        let mut configs = vec![super::mcp::config(&self.cfg, key)?];
        configs.extend(self.cfg.mcp_configs.iter().cloned());
        Ok(configs)
    }

    /// Environment every agent process gets: the `MOTHERSHIP_*` markers so hooks and skills know
    /// where they run, plus the `AGENT_ENV` keys resolved from the environment or `<home>/.env`.
    /// With GitHub feedback or Gerrit on, `gh-reply` and `gerrit-reply` come first on `PATH`.
    pub fn agent_env(&self, surface: &str) -> Vec<(String, String)> {
        let mut env = vec![
            ("MOTHERSHIP_AGENT".into(), self.cfg.agent_name.clone()),
            ("MOTHERSHIP_SURFACE".into(), surface.into()),
        ];
        env.extend(self.cfg.agent_env.iter().cloned());
        if let Some(path) = self.agent_path() {
            env.push(("PATH".into(), path));
        }
        env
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
