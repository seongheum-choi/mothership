//! What a surface decides about its session's next turn, which becomes the turn's `Launch` with
//! what every agent gets of the instance added.

use super::choice::{self, Scopes};
use crate::{
    agent::Launch,
    instance::Instance,
    shared::SessionRec,
    shared::{GitRepo, ModelFields, limits::Limits},
};
use anyhow::Result;
use std::{collections::BTreeMap, path::PathBuf};

pub struct Place {
    /// The session as the surface read it for this turn.
    pub rec: SessionRec,
    /// `MOTHERSHIP_SURFACE`: `linear` or `zulip`.
    pub surface: &'static str,
    pub cwd: PathBuf,
    pub system_prompt: String,
    /// What the agent may read besides its workspace and the plugin directories.
    pub readable: Vec<PathBuf>,
    /// Permission deny rules beside the sandbox's own.
    pub deny: Vec<String>,
    /// MCP configs after the Linear one and `MCP_CONFIGS`.
    pub mcp_configs: Vec<PathBuf>,
    /// The repository's commands the session may ask mothership to run.
    pub commands: BTreeMap<String, String>,
    /// The repository's `sandbox_image`, for its `sandbox` runs.
    pub sandbox_image: Option<String>,
    /// The repository's `sandbox_limits`, or why its `sandbox` runs are refused.
    pub sandbox_limits: Result<Limits, String>,
    /// The repository the workspace is a worktree of, for its `git` runs.
    pub git: Option<GitRepo>,
    pub permission_mode: String,
    /// The mode's name and the fields its frontmatter sets, when the session has a mode.
    pub mode: Option<(String, ModelFields)>,
    /// The repository's name and the fields `repos.json` sets for it, when it has one.
    pub repo: Option<(String, ModelFields)>,
}

impl Place {
    /// The mode and repository a runner or model may come from.
    pub fn scopes(&self) -> Scopes<'_> {
        Scopes {
            mode: scope(self.mode.as_ref()),
            repo: scope(self.repo.as_ref()),
        }
    }

    /// The turn session `key` runs next from this place, with what every agent gets of `instance`.
    pub fn launch(self, instance: &Instance, key: &str) -> Result<Launch> {
        // First: it records what the turn launched, which `settle` needs even when a later step
        // fails the turn.
        let chosen = choice::for_turn(instance, key, &self.rec, &self.scopes());
        let place = self;
        let mut plugin_dirs = instance.plugin_dirs();
        let mut readable = place.readable;
        readable.extend(plugin_dirs.iter().cloned());
        plugin_dirs.push(instance.settings_hooks(key, &place.cwd)?);
        let mut mcp_configs = instance.mcp_configs(key)?;
        mcp_configs.extend(place.mcp_configs);
        let settings = instance.agent_settings(key, &place.cwd, &readable, &place.deny);
        let mut env = instance.agent_env(place.surface);
        // For the repository's `commands`, such as a push to `refs/for/<base>%topic=<issue>`.
        if !place.rec.identifier.is_empty() {
            env.push(("MOTHERSHIP_ISSUE".into(), place.rec.identifier.clone()));
        }
        if let Some(git) = &place.git {
            env.push(("MOTHERSHIP_BASE".into(), git.base.clone()));
        }
        Ok(Launch {
            runner: chosen.runner,
            pinned: chosen.pinned,
            account: 0,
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
            env,
        })
    }
}

fn scope(scope: Option<&(String, ModelFields)>) -> Option<(&str, &ModelFields)> {
    scope.map(|(name, fields)| (name.as_str(), fields))
}
