//! What a git repository that reviews in Gerrit needs of its main clone: an `origin` that is a
//! project under `GERRIT_URL`, and a `commit-msg` hook that gives commits their `Change-Id`.

use super::{Repo, disk};
use crate::config::gerrit_project::project_of;
use crate::shared::ReviewBackend;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// Fails when a git repository reviewing in Gerrit has an `origin` that is no project under
/// `gerrit_url`, since its sessions would push to that origin; warns about each such clone
/// without an executable `commit-msg` hook. Without `GERRIT_URL` there is nothing to compare
/// with, and `review::warn_without_gerrit` warns instead.
pub fn check(repos: &[Repo], instance: ReviewBackend, gerrit_url: Option<&str>) -> Result<()> {
    let Some(gerrit_url) = gerrit_url else {
        return Ok(());
    };
    let gerrit = repos
        .iter()
        .filter(|r| r.git && r.review_backend(instance) == ReviewBackend::Gerrit);
    for repo in gerrit {
        let name = &repo.name;
        let origin = disk::origin_url(&repo.path)
            .with_context(|| format!("repo {name:?} reviews in Gerrit"))?;
        // The URL itself stays out of the message: it may carry a token.
        if project_of(&origin, gerrit_url).is_none() {
            bail!(
                "repo {name:?} reviews in Gerrit, but the origin of {} is no project under \
                 {gerrit_url}; run `git -C {} remote set-url origin {gerrit_url}/a/<project>` \
                 first",
                repo.path.display(),
                repo.path.display()
            );
        }
        match commit_msg_hook(&repo.path) {
            Ok(hook) if is_executable(&hook) => {}
            Ok(hook) => tracing::warn!(
                "settings: repo {name:?} reviews in Gerrit, but {} is missing or not \
                 executable: its commits get no Change-Id; install Gerrit's commit-msg hook \
                 there",
                hook.display()
            ),
            Err(e) => tracing::warn!("settings: repo {name:?}: {e:#}"),
        }
    }
    Ok(())
}

/// The `commit-msg` hook git runs for the clone at `path`, `core.hooksPath` included.
fn commit_msg_hook(path: &Path) -> Result<PathBuf> {
    let out = disk::git(path)
        .args(["rev-parse", "--git-path", "hooks/commit-msg"])
        .output()
        .context("running git rev-parse --git-path")?;
    if !out.status.success() {
        bail!(
            "git rev-parse --git-path hooks/commit-msg in {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    // Relative to `path` unless `core.hooksPath` is absolute.
    Ok(path.join(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n')))
}

fn is_executable(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn git(dir: &Path, args: &[&str]) {
        assert!(
            disk::git(dir).args(args).status().unwrap().success(),
            "{args:?}"
        );
    }

    #[test]
    fn gerrit_repositories_need_an_origin_under_gerrit_url() {
        let dir = std::env::temp_dir().join(format!("mothership-gerrit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        git(
            &dir,
            &["remote", "add", "origin", "https://github.com/team/app.git"],
        );
        let mut repo = Repo::single(dir.clone(), "main".into());
        let url = Some("https://gerrit.example.com");
        let checked = |repo: &Repo, instance| {
            check(std::slice::from_ref(repo), instance, url).map_err(|e| format!("{e:#}"))
        };

        let github_origin = checked(&repo, ReviewBackend::Gerrit);
        let github_backend = checked(&repo, ReviewBackend::GitHub);
        repo.review = Some(ReviewBackend::Gerrit);
        let repo_backend = checked(&repo, ReviewBackend::GitHub);
        let no_url = check(std::slice::from_ref(&repo), ReviewBackend::Gerrit, None);
        let mut plain = repo.clone();
        plain.git = false;
        let not_git = checked(&plain, ReviewBackend::Gerrit);
        git(
            &dir,
            &[
                "remote",
                "set-url",
                "origin",
                "https://gerrit.example.com/a/team/app",
            ],
        );
        let gerrit_origin = checked(&repo, ReviewBackend::GitHub);

        let hook = commit_msg_hook(&dir).unwrap();
        let missing = is_executable(&hook);
        std::fs::write(&hook, "#!/bin/sh\n").unwrap();
        let not_executable = is_executable(&hook);
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let installed = is_executable(&hook);
        git(&dir, &["config", "core.hooksPath", "/nonexistent/hooks"]);
        let hooks_path = commit_msg_hook(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        for refused in [github_origin, repo_backend] {
            let refused = refused.unwrap_err();
            assert!(
                refused.contains("is no project under https://gerrit.example.com")
                    && !refused.contains("github.com"),
                "{refused}"
            );
        }
        assert!(
            github_backend.is_ok(),
            "a GitHub repository keeps its origin"
        );
        assert!(no_url.is_ok() && not_git.is_ok());
        assert!(gerrit_origin.is_ok(), "{gerrit_origin:?}");
        assert!(
            hook.ends_with(".git/hooks/commit-msg"),
            "{}",
            hook.display()
        );
        assert!(!missing && !not_executable && installed);
        assert_eq!(hooks_path, PathBuf::from("/nonexistent/hooks/commit-msg"));
    }
}
