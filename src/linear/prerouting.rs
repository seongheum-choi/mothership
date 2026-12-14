//! Where a session from before repository routing works: the repository its worktree was cut
//! from, or once that worktree is gone, the one that has its branch.

use crate::{config::repos::Repo, sessions};
use std::path::Path;

/// The repository of a session that recorded a worktree or a branch but no repository, and
/// why it is that one. `Ok(None)` when neither names one, so the issue routes it; `Err` says
/// why the session is stuck.
pub(super) async fn pre_routing_repo<'a>(
    repos: &'a [Repo],
    workspace: Option<&Path>,
    branch: Option<&str>,
) -> Result<Option<(&'a Repo, String)>, String> {
    if let Some(workspace) = workspace.filter(|w| w.exists()) {
        let Some(repo) = sessions::workspace_repo(repos, workspace).await else {
            return Err(format!(
                "This session's worktree {} belongs to no repository in repos.json. Add its \
                 repository and reply to continue.",
                workspace.display()
            ));
        };
        return Ok(Some((
            repo,
            "the repository of this session's worktree".into(),
        )));
    }
    // A gone worktree (removed by hand, or by closed-issue cleanup, which also clears the
    // record) says nothing about its repository, but its branch outlives it. Issue routing
    // could pick another clone and start a new branch there, away from the work.
    let Some(branch) = branch.filter(|b| !b.is_empty()) else {
        return Ok(None);
    };
    let Some(repo) = sessions::branch_repo(repos, branch).await else {
        return Ok(None);
    };
    let reason = format!("the repository with this session's branch `{branch}`");
    Ok(Some((repo, reason)))
}
