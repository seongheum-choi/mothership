//! What `origin` serves, fetched into a repository of mothership's own that no session or run
//! can write: the default branch, the session's branch as pushed, and the `.claude` tree a `git`
//! run must leave. The workspace's clone cannot vouch for any of it: the session writes its
//! refs, its objects, its commit graph and its `shallow` file.

use super::{
    TIMEOUT,
    claude_dir::{Entry, Tree},
};
use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Output, Stdio},
};
use tokio::process::Command;

pub(super) struct Upstream {
    repo: PathBuf,
    env: Vec<(String, String)>,
}

impl Upstream {
    /// `origin`'s URL as the clone's own config names it, which the session cannot edit; refused
    /// when that config lets each worktree have a config of its own, which the session can.
    pub async fn origin(clone_git: &Path, env: &[(String, String)]) -> Result<String, String> {
        let up = Self {
            repo: clone_git.to_path_buf(),
            env: env.to_vec(),
        };
        let file = clone_git.join("config");
        let get = |key| {
            let mut cmd = Command::new("git");
            cmd.args(["config", "--includes", "--file"])
                .arg(&file)
                .args(["--get", key]);
            up.output(cmd)
        };
        let per_worktree = get("extensions.worktreeConfig").await?.stdout;
        let per_worktree = String::from_utf8_lossy(&per_worktree).trim().to_lowercase();
        if ["true", "yes", "on", "1"].contains(&per_worktree.as_str()) {
            return Err(
                "the clone sets `extensions.worktreeConfig`, which would let this \
                        session configure git for the run; a person must do this"
                    .into(),
            );
        }
        let out = get("remote.origin.url").await?;
        let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if url.is_empty() {
            return Err(format!("no `origin` in {}", file.display()));
        }
        Ok(url)
    }

    /// Clones `url`'s `base` branch into `dir`, commits and trees only: blobs come as needed.
    pub async fn clone(
        dir: &Path,
        url: &str,
        base: &str,
        env: &[(String, String)],
    ) -> Result<Self, String> {
        let up = Self {
            repo: dir.join("origin.git"),
            env: env.to_vec(),
        };
        let mut cmd = Command::new("git");
        cmd.current_dir(dir).args([
            "clone",
            "--quiet",
            "--bare",
            "--filter=blob:none",
            "--no-tags",
            "--single-branch",
            "--branch",
            base,
            "--",
            url,
            "origin.git",
        ]);
        checked(up.output(cmd).await?, "clone")?;
        Ok(up)
    }

    /// The commit `name` (a ref or a SHA) is.
    pub async fn commit(&self, name: &str) -> Result<String, String> {
        let out = self
            .run(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{name}^{{commit}}"),
            ])
            .await?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// Fetches `branch` from `origin`; the commit it is there.
    pub async fn fetch(&self, branch: &str) -> Result<String, String> {
        let spec = format!("+refs/heads/{branch}:refs/mothership/target");
        self.run(&["fetch", "--quiet", "--no-tags", "origin", &spec])
            .await?;
        self.commit("refs/mothership/target").await
    }

    /// Whether `target` has the `.claude` its fork point from `base` has.
    pub async fn unchanged(&self, base: &str, target: &str) -> Result<bool, String> {
        let fork = self.run(&["merge-base", base, target]).await?;
        let fork = String::from_utf8_lossy(&fork).trim().to_string();
        let out = self
            .output(self.git(&["diff-tree", "--quiet", &fork, target, "--", ".claude"]))
            .await?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => checked(out, "diff-tree").map(|_| false),
        }
    }

    /// `commit`'s `.claude`, whole.
    pub async fn claude(&self, commit: &str) -> Result<Tree, String> {
        let listed = self
            .run(&["ls-tree", "-r", "-z", commit, "--", ".claude"])
            .await?;
        let files = listing(&listed)?;
        // One fetch for every blob, rather than one each as `cat-file` would ask; what it
        // misses, `cat-file` still fetches.
        let mut fetch = vec!["fetch", "--quiet", "--no-tags", "origin"];
        fetch.extend(files.iter().map(|(_, _, oid)| oid.as_str()));
        if files.is_empty() || self.run(&fetch).await.is_err() {
            tracing::debug!("fetched no blobs ahead for {commit}");
        }
        let mut tree = Tree::new();
        for (rel, exec, oid) in files {
            let bytes = self.run(&["cat-file", "blob", &oid]).await?;
            tree.insert(rel, Entry::File { bytes, exec });
        }
        Ok(tree)
    }

    fn git(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg("--git-dir").arg(&self.repo).args(args);
        cmd
    }

    async fn run(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        checked(self.output(self.git(args)).await?, args[0])
    }

    async fn output(&self, mut cmd: Command) -> Result<Output, String> {
        let run = cmd
            .env_clear()
            .envs(self.env.iter().cloned())
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        tokio::time::timeout(TIMEOUT, run)
            .await
            .map_err(|_| "git took over an hour".to_string())?
            .map_err(|e| format!("cannot run git: {e}"))
    }
}

fn checked(out: Output, what: &str) -> Result<Vec<u8>, String> {
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(format!("git {what} from origin failed: {}", stderr.trim()))
    }
}

/// The files of `ls-tree -r -z … -- .claude`: path under `.claude`, whether it is executable,
/// blob. A link or a submodule there is refused, and so is a `.claude` that is not a directory.
fn listing(out: &[u8]) -> Result<Vec<(PathBuf, bool, String)>, String> {
    let mut files = Vec::new();
    for record in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let tab = record.iter().position(|b| *b == b'\t').ok_or("no tab")?;
        let (meta, path) = (String::from_utf8_lossy(&record[..tab]), &record[tab + 1..]);
        let path = Path::new(OsStr::from_bytes(path));
        let fields: Vec<&str> = meta.split(' ').collect();
        let rel = path
            .strip_prefix(".claude")
            .ok()
            .filter(|r| !r.as_os_str().is_empty());
        let (exec, oid) = match fields[..] {
            ["100644", "blob", oid] => (false, oid),
            ["100755", "blob", oid] => (true, oid),
            _ => return Err(unsupported(path)),
        };
        let rel = rel.ok_or_else(|| unsupported(path))?;
        files.push((rel.to_path_buf(), exec, oid.to_string()));
    }
    Ok(files)
}

fn unsupported(path: &Path) -> String {
    format!(
        "`{}` upstream is not a plain file in a `.claude` directory; a person must do this",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn reads_a_listing() {
        let out = b"100644 blob aa\t.claude/settings.json\x00100755 blob bb\t.claude/hooks/x\0";
        assert_eq!(
            listing(out).unwrap(),
            [
                (PathBuf::from("settings.json"), false, "aa".to_string()),
                (PathBuf::from("hooks/x"), true, "bb".to_string()),
            ]
        );
        for bad in [
            &b"120000 blob aa\t.claude/link\0"[..],
            b"160000 commit aa\t.claude/sub\0",
            b"100644 blob aa\t.claude\0",
        ] {
            assert!(listing(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    /// An `origin` whose `main` has a `.claude`, a branch that leaves it as it was and one that
    /// changes it; read the way a `git` request reads them.
    #[tokio::test]
    async fn tells_a_branch_that_changes_claude() {
        let d = std::env::temp_dir().join(format!("mothership-up-{}", std::process::id()));
        let origin = d.join("origin");
        std::fs::create_dir_all(origin.join(".claude/hooks")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join(".claude/settings.json"), "{}").unwrap();
        std::fs::write(origin.join(".claude/hooks/x"), "#!/bin/sh").unwrap();
        let exec = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(origin.join(".claude/hooks/x"), exec).unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-qm", "init"]);
        git(&origin, &["checkout", "-qb", "ok"]);
        std::fs::write(origin.join("a"), "a").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-qm", "a"]);
        git(&origin, &["checkout", "-qb", "bad"]);
        std::fs::write(origin.join(".claude/settings.json"), r#"{"hooks":1}"#).unwrap();
        git(&origin, &["commit", "-qam", "hook"]);
        git(&origin, &["checkout", "-q", "main"]);
        std::fs::write(origin.join("b"), "b").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-qm", "b"]);

        let env: Vec<(String, String)> = std::env::vars().collect();
        let origin_git = origin.join(".git");
        let url = Upstream::origin(&origin_git, &env).await;
        assert!(url.unwrap_err().contains("no `origin`"));
        let url = origin.display().to_string();
        let up = Upstream::clone(&d, &url, "main", &env).await.unwrap();
        let base = up.commit("refs/heads/main").await.unwrap();
        assert_eq!(base, git(&origin, &["rev-parse", "main"]));
        let ok = up.fetch("ok").await.unwrap();
        assert!(up.unchanged(&base, &ok).await.unwrap());
        let bad = up.fetch("bad").await.unwrap();
        assert!(!up.unchanged(&base, &bad).await.unwrap());
        assert!(up.fetch("missing").await.is_err());

        let tree = up.claude(&base).await.unwrap();
        let file = |text: &str, exec| Entry::File {
            bytes: text.into(),
            exec,
        };
        assert_eq!(
            tree,
            Tree::from([
                ("hooks/x".into(), file("#!/bin/sh", true)),
                ("settings.json".into(), file("{}", false)),
            ])
        );
        std::fs::remove_dir_all(&d).unwrap();
    }
}
