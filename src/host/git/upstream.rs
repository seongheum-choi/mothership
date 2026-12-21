//! What `origin` serves, fetched into a repository of mothership's own that no session or run
//! can write: the default branch, the session's branch as pushed, and the `.claude` tree a `git`
//! run must leave. The workspace's clone cannot vouch for any of it: the session writes its
//! refs, its objects, its commit graph and its `shallow` file.

use super::link::unsupported;
use super::rebuild::{Files, Kind};
use crate::host::TIMEOUT;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::{Arc, LazyLock, Mutex},
};
use tokio::{process::Command, sync::OwnedMutexGuard};

/// One lock per kept repository, so requests of two sessions never fetch into it at once.
static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

pub(super) struct Upstream {
    repo: PathBuf,
    env: Vec<(String, String)>,
    _lock: OwnedMutexGuard<()>,
}

impl Upstream {
    /// The repository `url` is kept in under `root`, its `base` branch fetched now: one per
    /// `origin`, taken by one request at a time. Made with commits and trees only: blobs come as
    /// needed.
    pub async fn open(
        root: &Path,
        url: &str,
        base: &str,
        env: &[(String, String)],
    ) -> Result<Self, String> {
        let digest = Sha256::digest(url.as_bytes());
        let head: [u8; 8] = digest[..8].try_into().expect("SHA-256 is 32 bytes");
        let hash = format!("{:016x}", u64::from_be_bytes(head));
        let dir = root.join("upstream").join(hash);
        let lock = {
            let mut locks = LOCKS
                .lock()
                .expect("no request panics holding the upstream locks");
            Arc::clone(locks.entry(dir.clone()).or_default())
        };
        let lock = lock.lock_owned().await;
        let up = Self {
            repo: dir.join("origin.git"),
            env: env.to_vec(),
            _lock: lock,
        };
        if up.repo.is_dir() {
            let spec = format!("+refs/heads/{base}:refs/heads/{base}");
            up.run(&["fetch", "--quiet", "--no-tags", "origin", &spec])
                .await?;
            return Ok(up);
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let _ = std::fs::remove_dir_all(dir.join("new.git"));
        let mut cmd = Command::new("git");
        cmd.current_dir(&dir).args([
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
            "new.git",
        ]);
        checked(up.output(cmd).await?, "clone")?;
        // Only a whole clone takes the name, so a later request never fetches into half of one.
        std::fs::rename(dir.join("new.git"), &up.repo).map_err(|e| e.to_string())?;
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

    /// `commit`'s `.claude`: its tree's id (none when it has none) and its files. Refused when
    /// `commit` also has a `.claude` in other letter case, which a case-insensitive file system
    /// would check out into the same directory, or a link there that [`super::link`] refuses.
    pub async fn claude(&self, commit: &str) -> Result<(Option<String>, Files), String> {
        let top = self.run(&["ls-tree", "-z", commit]).await?;
        let mut id = None;
        for (mode, oid, path) in records(&top)? {
            match path.to_str() {
                Some(".claude") if mode == "040000" => id = Some(oid.to_string()),
                _ if path.as_os_str().as_bytes().eq_ignore_ascii_case(b".claude") => {
                    return Err(unsupported(path));
                }
                _ => {}
            }
        }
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
        let mut tree = Files::new();
        for (rel, kind, oid) in files {
            let bytes = self.run(&["cat-file", "blob", &oid]).await?;
            tree.insert(rel, (bytes, kind));
        }
        if let Some(rel) = super::link::outside(&tree) {
            return Err(unsupported(&Path::new(".claude").join(rel)));
        }
        Ok((id, tree))
    }

    /// The file `name` at the top of `commit`: `None` when there is none or it is not a plain
    /// file, such as a link.
    pub async fn top_file(&self, commit: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
        let listed = self.run(&["ls-tree", "-z", commit, "--", name]).await?;
        let Some((mode, oid, _)) = records(&listed)?.into_iter().next() else {
            return Ok(None);
        };
        if !matches!(mode, "100644" | "100755") {
            return Ok(None);
        }
        self.run(&["cat-file", "blob", oid]).await.map(Some)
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
            .env("GIT_NO_REPLACE_OBJECTS", "1")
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

/// The records of `ls-tree -z`: mode, object, path.
fn records(out: &[u8]) -> Result<Vec<(&str, &str, &Path)>, String> {
    (out.split(|b| *b == 0).filter(|r| !r.is_empty()))
        .map(record)
        .collect()
}

fn record(record: &[u8]) -> Result<(&str, &str, &Path), String> {
    let tab = (record.iter().position(|b| *b == b'\t')).ok_or("no tab in ls-tree")?;
    let meta = std::str::from_utf8(&record[..tab]).map_err(|e| e.to_string())?;
    let path = Path::new(OsStr::from_bytes(&record[tab + 1..]));
    match meta.split(' ').collect::<Vec<_>>()[..] {
        [mode, _, oid] => Ok((mode, oid, path)),
        _ => Err(format!("not an ls-tree record: {meta}")),
    }
}

/// The files of `ls-tree -r -z … -- .claude`: path under `.claude`, kind, blob. A submodule
/// there is refused, and so is a `.claude` that is not a directory.
fn listing(out: &[u8]) -> Result<Vec<(PathBuf, Kind, String)>, String> {
    let file = |(mode, oid, path): (&str, &str, &Path)| {
        let rel = (path.strip_prefix(".claude").ok())
            .filter(|r| !r.as_os_str().is_empty())
            .ok_or_else(|| unsupported(path))?;
        let kind = match mode {
            "100644" => Kind::File,
            "100755" => Kind::Exec,
            "120000" => Kind::Link,
            _ => return Err(unsupported(path)),
        };
        Ok((rel.to_path_buf(), kind, oid.to_string()))
    };
    records(out)?.into_iter().map(file).collect()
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
        let out = b"100644 blob aa\t.claude/settings.json\x00100755 blob bb\t.claude/hooks/x\0\
            120000 blob cc\t.claude/link\0";
        assert_eq!(
            listing(out).unwrap(),
            [
                (PathBuf::from("settings.json"), Kind::File, "aa".to_string()),
                (PathBuf::from("hooks/x"), Kind::Exec, "bb".to_string()),
                (PathBuf::from("link"), Kind::Link, "cc".to_string()),
            ]
        );
        for bad in [
            &b"160000 commit aa\t.claude/sub\0"[..],
            b"100644 blob aa\t.claude\0",
        ] {
            assert!(listing(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    /// An `origin` whose `main` changed its `.claude` (a guard added) after `old` forked from it,
    /// with `ok` forked after, `bad` changing it, `case` adding a `.Claude`, `out` a link out
    /// of the worktree beside the one into it that `main` has, `hook` a hook that is a link and
    /// `top` a `.claude` that is one.
    #[tokio::test]
    async fn tells_which_branches_keep_the_default_branchs_claude() {
        let d = std::env::temp_dir().join(format!("mothership-up-{}", std::process::id()));
        let origin = d.join("origin");
        let commit = |files: &[(&str, &str)], message: &str| {
            for (path, text) in files {
                let path = origin.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            git(&origin, &["add", "."]);
            git(&origin, &["commit", "-qm", message]);
        };
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(origin.join(".claude/hooks")).unwrap();
        std::fs::write(origin.join(".claude/hooks/x"), "#!/bin/sh").unwrap();
        let exec = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(origin.join(".claude/hooks/x"), exec).unwrap();
        std::fs::create_dir_all(origin.join(".claude/skills")).unwrap();
        let link = |target: &str, name: &str| {
            std::os::unix::fs::symlink(target, origin.join(".claude/skills").join(name)).unwrap();
        };
        link("../../.agents/skills/x", "x");
        commit(&[(".agents/skills/x/SKILL.md", "x")], "skill");
        commit(&[(".claude/settings.json", "{}")], "init");
        git(&origin, &["checkout", "-qb", "old"]);
        commit(&[("a", "a")], "a");
        git(&origin, &["checkout", "-q", "main"]);
        commit(&[(".claude/settings.json", r#"{"deny":1}"#)], "guard");
        git(&origin, &["checkout", "-qb", "ok"]);
        commit(&[("b", "b")], "b");
        git(&origin, &["checkout", "-qb", "bad"]);
        commit(&[(".claude/settings.json", r#"{"hooks":1}"#)], "hook");
        git(&origin, &["checkout", "-qb", "case", "main"]);
        commit(&[(".Claude/settings.json", r#"{"hooks":1}"#)], "case");
        git(&origin, &["checkout", "-qb", "out", "main"]);
        link("../../../y", "y");
        commit(&[], "out");
        git(&origin, &["checkout", "-qb", "hook", "main"]);
        let hook = origin.join(".claude/hooks/y");
        std::os::unix::fs::symlink("../../.agents/skills/x/SKILL.md", hook).unwrap();
        commit(&[], "hook");
        git(&origin, &["checkout", "-qb", "top", "main"]);
        git(&origin, &["rm", "-rq", ".claude"]);
        std::os::unix::fs::symlink(".agents", origin.join(".claude")).unwrap();
        commit(&[], "top");
        git(&origin, &["checkout", "-q", "main"]);

        let env: Vec<(String, String)> = std::env::vars().collect();
        let url = origin.display().to_string();
        let up = Upstream::open(&d, &url, "main", &env).await.unwrap();
        let base = up.commit("refs/heads/main").await.unwrap();
        assert_eq!(base, git(&origin, &["rev-parse", "main"]));
        let (main_id, files) = up.claude(&base).await.unwrap();
        let id = async |branch| up.claude(&up.fetch(branch).await.unwrap()).await.unwrap().0;
        assert_eq!(id("ok").await, main_id);
        assert_ne!(
            id("old").await,
            main_id,
            "a reset to `old` would drop the guard"
        );
        assert_ne!(id("bad").await, main_id);
        let case = up.claude(&up.fetch("case").await.unwrap()).await;
        assert!(case.unwrap_err().contains(".Claude"));
        let out = up.claude(&up.fetch("out").await.unwrap()).await;
        assert_eq!(out.unwrap_err(), unsupported(Path::new(".claude/skills/y")));
        let hook = up.claude(&up.fetch("hook").await.unwrap()).await;
        assert_eq!(hook.unwrap_err(), unsupported(Path::new(".claude/hooks/y")));
        let top = up.claude(&up.fetch("top").await.unwrap()).await;
        assert_eq!(top.unwrap_err(), unsupported(Path::new(".claude")));
        assert!(up.fetch("missing").await.is_err());
        let file = |text: &str, kind| (text.as_bytes().to_vec(), kind);
        assert_eq!(
            files,
            Files::from([
                ("hooks/x".into(), file("#!/bin/sh", Kind::Exec)),
                ("settings.json".into(), file(r#"{"deny":1}"#, Kind::File)),
                (
                    "skills/x".into(),
                    file("../../.agents/skills/x", Kind::Link)
                ),
            ])
        );
        drop(up);

        // The kept repository is fetched into the next time.
        commit(&[("c", "c")], "c");
        let up = Upstream::open(&d, &url, "main", &env).await.unwrap();
        let base = up.commit("refs/heads/main").await.unwrap();
        assert_eq!(base, git(&origin, &["rev-parse", "main"]));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
