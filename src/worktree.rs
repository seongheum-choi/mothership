//! Git worktrees, one per Linear issue, cut from the main clone.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// Returns the issue's worktree, creating it under `dir` with `branch` if needed.
///
/// An existing checkout of the branch (an earlier session, another tool's worktree) is reused,
/// because git refuses a second one. A branch that exists locally or on origin is continued.
/// A new branch starts from `origin/<base>` with no upstream, so a bare `git push` can never
/// target the base branch. The fetch from origin runs with `fetch_env` added, such as the
/// proxy settings of [`crate::config::git_credentials::Proxy::git_env`].
pub async fn ensure(
    repo: &Path,
    dir: &Path,
    branch: &str,
    base: &str,
    fetch_env: &[(String, String)],
) -> Result<PathBuf> {
    if let Err(e) = git_with(repo, &["fetch", "origin"], fetch_env).await {
        tracing::warn!(
            "git fetch in {} failed, using local refs: {e:#}",
            repo.display()
        );
    }
    let porcelain = git(repo, &["worktree", "list", "--porcelain"]).await?;
    if let Some(existing) = checked_out_at(&porcelain, branch) {
        return Ok(existing);
    }
    if dir.exists() {
        // The issue's own worktree. Reuse it on whatever branch it is now: skills move it
        // across stacked branches, and it may belong to another clone of the same repository.
        // The caller keeps another repository's worktree out with `of_another_repository`.
        if git(dir, &["rev-parse", "--is-inside-work-tree"])
            .await
            .is_ok()
        {
            return Ok(dir.to_path_buf());
        }
        bail!("{} exists but is not a git worktree", dir.display());
    }
    let path = dir.to_str().context("worktree path is not UTF-8")?;
    if has_branch(repo, branch).await {
        git(repo, &["worktree", "add", path, branch]).await?;
    } else {
        let remote = format!("origin/{branch}");
        let (track, start) = if has_ref(repo, &format!("refs/remotes/{remote}")).await {
            (None, remote)
        } else {
            (Some("--no-track"), format!("origin/{base}"))
        };
        let mut args = vec!["worktree", "add"];
        args.extend(track);
        args.extend(["-b", branch, path, &start]);
        git(repo, &args).await?;
    }
    Ok(dir.to_path_buf())
}

/// The branch checked out in `worktree`, if it is on one.
pub async fn current_branch(worktree: &Path) -> Option<String> {
    let head = git(worktree, &["symbolic-ref", "--short", "HEAD"])
        .await
        .ok()?;
    Some(head.trim().to_string()).filter(|b| !b.is_empty())
}

/// Whether `dir` is a git worktree of a repository other than the one whose main clone is
/// `repo`. A worktree cut from `repo`, or from another clone with the same `origin`, is of the
/// same repository; a missing directory or one that is not a git worktree is of none.
pub async fn of_another_repository(dir: &Path, repo: &Path) -> bool {
    if !dir.exists() {
        return false;
    }
    let Ok(clone) = main_clone(dir).await else {
        return false;
    };
    if same_path(&clone, repo) {
        return false;
    }
    match (origin_url(&clone).await, origin_url(repo).await) {
        (Some(a), Some(b)) => !same_origin(&a, &b),
        _ => true,
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

async fn origin_url(repo: &Path) -> Option<String> {
    let url = git(repo, &["remote", "get-url", "origin"]).await.ok()?;
    Some(url.trim().to_string()).filter(|u| !u.is_empty())
}

/// Two `origin` URLs name the same repository when they differ only by a trailing `/` or `.git`.
fn same_origin(a: &str, b: &str) -> bool {
    let bare = |u: &str| {
        let u = u.trim_end_matches('/');
        u.trim_suffix(".git").to_string()
    };
    bare(a) == bare(b)
}

/// The main clone `worktree` was cut from, from its shared git directory.
pub async fn main_clone(worktree: &Path) -> Result<PathBuf> {
    let common = git(
        worktree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    Ok(clone_of(Path::new(common.trim())))
}

/// `<clone>/.git` belongs to `<clone>`; a bare repository is its own git directory.
fn clone_of(common_dir: &Path) -> PathBuf {
    match (common_dir.file_name(), common_dir.parent()) {
        (Some(name), Some(parent)) if name == ".git" => parent.to_path_buf(),
        _ => common_dir.to_path_buf(),
    }
}

/// Removes the worktree at `dir` from the main clone `repo` and keeps its branch. Returns
/// `false`, removing nothing, when it has uncommitted changes or untracked files.
pub async fn remove(repo: &Path, dir: &Path) -> Result<bool> {
    if !git(dir, &["status", "--porcelain"])
        .await?
        .trim()
        .is_empty()
    {
        return Ok(false);
    }
    let path = dir.to_str().context("worktree path is not UTF-8")?;
    git(repo, &["worktree", "remove", path]).await?;
    Ok(true)
}

/// Deletes `branch` from the main clone `repo`: one [`ensure`] made for a worktree refused at
/// once, before anything was committed on it.
pub async fn delete_branch(repo: &Path, branch: &str) -> Result<()> {
    git(repo, &["branch", "-D", "--", branch]).await.map(drop)
}

pub async fn has_branch(repo: &Path, branch: &str) -> bool {
    has_ref(repo, &format!("refs/heads/{branch}")).await
}

async fn has_ref(repo: &Path, name: &str) -> bool {
    git(repo, &["rev-parse", "--verify", "--quiet", name])
        .await
        .is_ok()
}

/// The worktree of the clone at `repo` that has `branch` checked out.
pub async fn checkout_of(repo: &Path, branch: &str) -> Option<PathBuf> {
    let porcelain = git(repo, &["worktree", "list", "--porcelain"]).await.ok()?;
    checked_out_at(&porcelain, branch)
}

/// Path of the worktree that has `branch` checked out, from `git worktree list --porcelain`.
fn checked_out_at(porcelain: &str, branch: &str) -> Option<PathBuf> {
    let want = format!("branch refs/heads/{branch}");
    porcelain.split("\n\n").find_map(|block| {
        let path = block.lines().find_map(|l| l.strip_prefix("worktree "))?;
        block
            .lines()
            .any(|l| l == want)
            .then(|| PathBuf::from(path))
    })
}

async fn git(repo: &Path, args: &[&str]) -> Result<String> {
    git_with(repo, args, &[]).await
}

async fn git_with(repo: &Path, args: &[&str], env: &[(String, String)]) -> Result<String> {
    let out = Command::from(crate::config::accounts::host_command("git"))
        .arg("-C")
        .arg(repo)
        .args(args)
        .envs(env.iter().cloned())
        .output()
        .await?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_existing_checkout() {
        let porcelain = "worktree /repo\nHEAD abc\nbranch refs/heads/main\n\n\
                         worktree /wt/A-1\nHEAD def\nbranch refs/heads/dev/a-1\n";
        assert_eq!(
            checked_out_at(porcelain, "dev/a-1"),
            Some(PathBuf::from("/wt/A-1"))
        );
        assert_eq!(checked_out_at(porcelain, "dev/a-10"), None);
    }

    #[test]
    fn origins_match_up_to_a_trailing_git_or_slash() {
        assert!(same_origin(
            "git@github.com:acme/app.git",
            "git@github.com:acme/app"
        ));
        assert!(same_origin(
            "https://example.com/a/app/",
            "https://example.com/a/app"
        ));
        assert!(!same_origin(
            "https://example.com/a/app",
            "https://example.com/a/app-test"
        ));
    }

    #[test]
    fn clone_of_common_dir() {
        assert_eq!(
            clone_of(Path::new("/src/app/.git")),
            PathBuf::from("/src/app")
        );
        assert_eq!(
            clone_of(Path::new("/src/app.git")),
            PathBuf::from("/src/app.git")
        );
    }

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn continues_a_branch_on_origin_and_cuts_a_new_one_untracked() {
        let tmp = std::env::temp_dir().join(format!("mothership-remote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("temp dir");
        let (src, clone) = (tmp.join("src"), tmp.join("clone"));
        run(&tmp, &["init", "-q", "-b", "main", "src"]);
        run(&src, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let main = run(&src, &["rev-parse", "HEAD"]);
        run(&tmp, &["clone", "-q", "src", "clone"]);
        run(&src, &["checkout", "-q", "-b", "a-1"]);
        run(&src, &["commit", "-q", "--allow-empty", "-m", "on a-1"]);
        let on_a1 = run(&src, &["rev-parse", "HEAD"]);

        let continued = ensure(&clone, &tmp.join("A-1"), "a-1", "main", &[])
            .await
            .expect("continue origin/a-1");
        assert_eq!(run(&continued, &["rev-parse", "HEAD"]), on_a1);
        assert_eq!(
            run(&continued, &["rev-parse", "--abbrev-ref", "a-1@{upstream}"]),
            "origin/a-1"
        );

        let cut = ensure(&clone, &tmp.join("A-2"), "a-2", "main", &[])
            .await
            .expect("cut from origin/main");
        assert_eq!(run(&cut, &["rev-parse", "HEAD"]), main);
        assert!(
            git(&cut, &["rev-parse", "--abbrev-ref", "a-2@{upstream}"])
                .await
                .is_err(),
            "a new branch has no upstream"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
