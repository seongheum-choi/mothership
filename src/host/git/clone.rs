//! What mothership reads from a session's clone and worktree for a `git` request, outside any
//! run: each from a file the session cannot edit (the clone's own config, git's own binary), or
//! taken as an untrusted name only (the worktree's branch).

use std::path::{Path, PathBuf};
use tokio::process::Command;

/// `origin`'s URL as the clone's own config names it, which the session cannot edit; refused
/// when that config lets each worktree have a config of its own, which the session can.
pub(super) async fn origin(clone_git: &Path, env: &[(String, String)]) -> Result<String, String> {
    let file = clone_git.join("config");
    let file = file.to_string_lossy();
    let get = async |key| {
        let args = ["config", "--includes", "--file", &file, "--get", key];
        git(env, &args).await.unwrap_or_default()
    };
    let per_worktree = get("extensions.worktreeConfig").await;
    if ["true", "yes", "on", "1"].contains(&per_worktree.trim().to_lowercase().as_str()) {
        return Err(
            "the clone sets `extensions.worktreeConfig`, which would let this session \
                    configure git for the run; a person must do this"
                .into(),
        );
    }
    let url = get("remote.origin.url").await;
    match url.trim() {
        "" => Err(format!("no `origin` in {file}")),
        url => Ok(url.to_string()),
    }
}

/// git's own binary, from `git --exec-path` on the run's `PATH`: on macOS `/usr/bin/git` is a
/// shim that starts it, which the second run may not do.
pub(super) async fn real_git(env: &[(String, String)]) -> Result<PathBuf, String> {
    let out = git(env, &["--exec-path"]).await?;
    let git = Path::new(out.trim()).join("git");
    if git.is_file() {
        Ok(git)
    } else {
        Err(format!("no git at {}", git.display()))
    }
}

/// `GIT_COMMITTER_NAME` and `_EMAIL` as git would take them for the clone outside a run, since
/// the second run reads no user configuration; a rebase commits.
pub(super) async fn committer(env: &[(String, String)], clone_git: &Path) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    for (key, var) in [
        ("user.name", "GIT_COMMITTER_NAME"),
        ("user.email", "GIT_COMMITTER_EMAIL"),
    ] {
        let dir = format!("--git-dir={}", clone_git.display());
        if let Ok(value) = git(env, &[&dir, "config", "--get", key]).await {
            vars.push((var.to_string(), value.trim().to_string()));
        }
    }
    vars
}

async fn git(env: &[(String, String)], args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .env_clear()
        .envs(env.iter().cloned())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The branch the worktree is on, from its `HEAD`: the session can write both files, so the name
/// only picks what to fetch from `origin`, and must be a plain branch name.
pub(super) fn current_branch(cwd: &Path) -> Result<String, String> {
    let read =
        |p: &Path| crate::host::files::read_plain(p).map_err(|e| format!("{}: {e}", p.display()));
    let gitfile = read(&cwd.join(".git"))?;
    let git_dir = gitfile
        .strip_prefix("gitdir:")
        .ok_or("`.git` is not a git file")?;
    let head = read(&cwd.join(git_dir.trim()).join("HEAD"))?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .filter(|b| branch_name(b))
        .map(String::from)
        .ok_or_else(|| "the worktree is not on a branch".into())
}

/// Letters, digits and `-_./`, as git allows them in a branch, and nothing a refspec reads.
pub(super) fn branch_name(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 200
        && !b.starts_with(['-', '.', '/'])
        && !b.ends_with(['.', '/'])
        && !b.starts_with("refs/")
        && b != "HEAD"
        && !b.split('/').any(|part| part.as_bytes().ends_with(b".lock"))
        && !b.contains("..")
        && !b.contains("//")
        && !b.contains("/.")
        && (b.chars()).all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_plain_branch_names() {
        for good in ["main", "sh-415", "alice/sh-415.2", "a_b"] {
            assert!(branch_name(good), "{good}");
        }
        for bad in [
            "",
            "-x",
            ".x",
            "/x",
            "x/",
            "x.",
            "a..b",
            "a//b",
            "a/.b",
            "a:b",
            "+a",
            "a b",
            "a*",
            "a^",
            "a~1",
            "a@{0}",
            "HEAD",
            "x.lock/y",
            "refs/heads/main",
            "refs/tags/v1",
        ] {
            assert!(!branch_name(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn reads_origin_from_the_clones_own_config() {
        let d = std::env::temp_dir().join(format!("mothership-cl-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let env: Vec<(String, String)> = std::env::vars().collect();
        let sh = |cmd: &str| {
            let ok = std::process::Command::new("sh")
                .args(["-c", cmd])
                .current_dir(&d)
                .status();
            assert!(ok.unwrap().success(), "{cmd}");
        };
        sh("git init -q");
        let err = origin(&d.join(".git"), &env).await.unwrap_err();
        assert!(err.contains("no `origin`"), "{err}");
        sh("git remote add origin https://example.com/r.git");
        assert_eq!(
            origin(&d.join(".git"), &env).await.unwrap(),
            "https://example.com/r.git"
        );
        sh("git config extensions.worktreeConfig true");
        let err = origin(&d.join(".git"), &env).await.unwrap_err();
        assert!(err.contains("worktreeConfig"), "{err}");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
