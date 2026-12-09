//! What a surface decides about its session's next turn, which the instance turns into the
//! turn's `Launch` by adding what every agent gets.

use super::choice::Scopes;
use crate::{
    shared::SessionRec,
    shared::{GitRepo, ModelFields, limits::Limits},
};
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
}

fn scope(scope: Option<&(String, ModelFields)>) -> Option<(&str, &ModelFields)> {
    scope.map(|(name, fields)| (name.as_str(), fields))
}
