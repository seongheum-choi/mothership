//! The repositories one mothership works on (`<home>/repos.json`), and which one a Linear
//! issue belongs to.

mod disk;
mod gerrit;
mod load;
mod runs;
mod select;

pub use disk::origin_url;
pub use gerrit::check as check_gerrit;
pub use load::load;
pub use select::{IssueFacts, Ref, select};

use crate::shared::{ModelFields, ReviewBackend, limits::Limits as SandboxLimits};
use select::same;
use std::path::{Path, PathBuf};

/// Told to sessions in a repository that is not under git, instead of the review backend's
/// instructions.
const NO_VCS_INSTRUCTIONS: &str = "This directory is not a git repository; it is synced by \
     other means. Edit files in place. Do not run git, make commits, or open pull requests; \
     say what you changed in your final reply.";

#[derive(Clone, Debug, PartialEq)]
pub struct Repo {
    /// Named by `repo:<name>` labels and `[repo=<name>]` in issue descriptions.
    pub name: String,
    /// Main clone that issue worktrees are cut from, or for a non-git repository the
    /// directory sessions work in directly.
    pub path: PathBuf,
    pub base_branch: String,
    /// Linear label names or ids that route to this repository.
    pub labels: Vec<String>,
    /// Linear team keys, names or ids that route to this repository.
    pub linear_teams: Vec<String>,
    /// Linear project names, ids or slugs that route to this repository.
    pub linear_projects: Vec<String>,
    /// Contents of `prompt_file`, read at startup.
    pub prompt: Option<String>,
    /// Extra MCP config files for sessions in this repository, next to the global ones.
    pub mcp_configs: Vec<PathBuf>,
    /// False for a plain directory: no worktrees, one turn at a time, no commits.
    pub git: bool,
    /// `model`, `fallback_model` and `effort` for sessions in this repository, each beating
    /// the instance default and beaten by the session's mode.
    pub models: ModelFields,
    /// Shell commands by name that mothership runs for a session outside its sandbox: see
    /// [`crate::host`].
    pub commands: std::collections::BTreeMap<String, String>,
    /// When to use each command that says so, for the session's system prompt.
    pub command_whens: std::collections::BTreeMap<String, String>,
    /// `after_worktree_remove`: a shell command run in the main clone after one of the
    /// repository's worktrees is removed: see [`crate::host::after_worktree_remove`].
    pub after_worktree_remove: Option<String>,
    /// `sandbox_image`: the image a `sandbox` host run starts its container from; without it
    /// the repository's `sandbox` requests are refused.
    pub sandbox_image: Option<String>,
    /// `sandbox_limits`: the most its `sandbox` runs may use, or why they are refused.
    pub sandbox_limits: Result<SandboxLimits, String>,
    /// `review_backend`: where finished work goes, in place of `REVIEW_BACKEND`.
    pub review: Option<ReviewBackend>,
    /// `mise_install`: install the tools the default branch's mise config pins whenever
    /// mothership fetches it: see [`crate::host::MiseInstall`].
    pub mise_install: bool,
}

impl Repo {
    /// The repository `REPO_PATH`/`BASE_BRANCH` describe when there is no `repos.json`.
    pub fn single(path: PathBuf, base_branch: String) -> Self {
        let name = path
            .file_name()
            .map_or_else(|| "repo".into(), |n| n.to_string_lossy().into_owned());
        Self {
            name,
            path,
            base_branch,
            labels: Vec::new(),
            linear_teams: Vec::new(),
            linear_projects: Vec::new(),
            prompt: None,
            mcp_configs: Vec::new(),
            git: true,
            models: ModelFields::default(),
            commands: std::collections::BTreeMap::new(),
            command_whens: std::collections::BTreeMap::new(),
            after_worktree_remove: None,
            sandbox_image: None,
            sandbox_limits: Ok(SandboxLimits::default()),
            review: None,
            mise_install: false,
        }
    }

    pub fn review_backend(&self, instance: ReviewBackend) -> ReviewBackend {
        self.review.unwrap_or(instance)
    }

    /// What an issue session is told to do with finished work. A repository's own prompt
    /// replaces `default` (the global prompt file or review backend); a non-git repository
    /// always gets the no-commit instructions, followed by its own prompt.
    pub fn instructions(&self, default: &str) -> String {
        match (self.git, &self.prompt) {
            (true, Some(prompt)) => prompt.clone(),
            (true, None) => default.to_string(),
            (false, Some(prompt)) => format!("{NO_VCS_INSTRUCTIONS}\n\n{prompt}"),
            (false, None) => NO_VCS_INSTRUCTIONS.to_string(),
        }
    }
}

/// The repository whose main clone is `main_clone`, comparing resolved paths so symlinks and
/// `~` spellings agree.
pub fn owning<'a>(repos: &'a [Repo], main_clone: &Path) -> Option<&'a Repo> {
    let resolved = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let main_clone = resolved(main_clone);
    repos
        .iter()
        .find(|r| r.git && resolved(&r.path) == main_clone)
}

pub fn by_name<'a>(repos: &'a [Repo], name: &str) -> Option<&'a Repo> {
    repos.iter().find(|r| same(&r.name, name))
}

/// The repositories' names, comma-separated, for the service log.
pub fn names(repos: &[Repo]) -> String {
    repos
        .iter()
        .map(|r| r.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn two() -> Vec<Repo> {
        load::parse(
            r#"[
              {"name": "app", "path": "/src/app", "labels": ["backend"],
               "linear_teams": ["APP"], "linear_projects": ["launch"]},
              {"name": "notes", "path": "~/notes", "git": false,
               "labels": ["notes", "label-id"],
               "linear_teams": ["Personal"]}
            ]"#,
            Path::new("/Users/me"),
        )
        .unwrap()
        .0
    }

    #[test]
    fn owning_matches_main_clone_of_git_repos() {
        let repos = two();
        assert_eq!(
            owning(&repos, Path::new("/src/app")).map(|r| r.name.as_str()),
            Some("app")
        );
        assert_eq!(
            owning(&repos, Path::new("/Users/me/notes")),
            None,
            "not git"
        );
        assert_eq!(owning(&repos, Path::new("/src/other")), None);
    }

    #[test]
    fn instructions_depend_on_git_and_prompt() {
        let mut repo = Repo::single(PathBuf::from("/a"), "main".into());
        assert_eq!(repo.instructions("open a PR"), "open a PR");
        repo.prompt = Some("custom".into());
        assert_eq!(repo.instructions("open a PR"), "custom");
        repo.git = false;
        assert_eq!(
            repo.instructions("open a PR"),
            format!("{NO_VCS_INSTRUCTIONS}\n\ncustom")
        );
        repo.prompt = None;
        assert_eq!(repo.instructions("open a PR"), NO_VCS_INSTRUCTIONS);
    }
}
