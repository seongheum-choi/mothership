//! A repository's `mise_install`: the tools its default branch's mise config pins, installed
//! outside every sandbox whenever mothership fetched that branch, since neither a session nor a
//! host run may write mise's install directory and a `mise exec` command would otherwise fail
//! installing them itself.
//!
//! What gets installed runs unconfined later, so the config comes only from `origin`'s default
//! branch as mothership's own repository has it ([`Upstream`]), never from the clone's refs or
//! working tree or a worktree, which the session writes: there it could point mise's `github:`
//! backend at any binary.

use super::{
    clone,
    process::{self, RunDir},
    upstream::Upstream,
};
use crate::{
    config::GerritConfig,
    repos::Repo,
    store::{Store, remove_if_present, write_private},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::process::Command;

/// The default branch's files mise reads at its root; nested configs are not covered.
const CONFIGS: [&str; 4] = ["mise.toml", ".mise.toml", ".tool-versions", "mise.lock"];
/// How long `mise install` may take.
const TIMEOUT: Duration = Duration::from_mins(15);

/// One lock per repository, so its installs never run at once.
static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// A repository with `mise_install`, and what of the instance installs its tools.
#[derive(Clone)]
pub struct MiseInstall {
    /// `MOTHERSHIP_HOME`, where the configs and mise's cache go.
    home: PathBuf,
    /// `MISE_BIN`.
    bin: String,
    /// mothership's own git credentials, for the fetch.
    git_env: Vec<(String, String)>,
    /// Where the config installed last is kept.
    store: Arc<Store>,
    repo: Repo,
}

impl MiseInstall {
    /// `repo`'s, when it sets `mise_install`: installed by `bin` (`MISE_BIN`) under `home`,
    /// fetching with the credentials of `gerrit`, when it is on.
    pub fn of(
        home: &Path,
        bin: &str,
        gerrit: Option<&GerritConfig>,
        store: &Arc<Store>,
        repo: &Repo,
    ) -> Option<Self> {
        (repo.mise_install).then(|| Self {
            home: home.to_path_buf(),
            bin: bin.to_string(),
            git_env: crate::config::git_credentials::git_env(gerrit),
            store: Arc::clone(store),
            repo: repo.clone(),
        })
    }

    /// In the background, fetches the default branch and installs what its mise config pins,
    /// unless that config is the one installed last. A failure is only logged: it never holds
    /// up a worktree or a turn.
    pub fn start(&self) {
        let this = self.clone();
        tokio::spawn(async move { this.run().await });
    }

    async fn run(self) {
        let name = &self.repo.name;
        let lock = {
            let mut locks = LOCKS
                .lock()
                .expect("no install panics holding the mise locks");
            Arc::clone(locks.entry(name.clone()).or_default())
        };
        let _one = lock.lock().await;
        match self.install().await {
            Ok(Some(hash)) => {
                tracing::info!("installed {name}'s mise tools ({hash})");
                (self.store).update(|s| s.mise_installed.insert(name.clone(), hash));
            }
            Ok(None) => tracing::debug!("{name}'s mise tools are installed already"),
            Err(e) => tracing::warn!("installing {name}'s mise tools failed: {e}"),
        }
    }

    /// Installs the default branch's tools; the hash of the config installed, or `None` when
    /// there was nothing new.
    async fn install(&self) -> Result<Option<String>, String> {
        let repo = &self.repo;
        // mothership's own environment, never `AGENT_ENV`: this is the operator's install.
        let env: Vec<_> = (std::env::vars())
            .chain(self.git_env.iter().cloned())
            .collect();
        let root = super::run_root(&self.home);
        let files = configs(&repo.path, &repo.base_branch, &root, &env).await?;
        let last = (self.store).read(|s| s.mise_installed.get(&repo.name).cloned());
        let Some(hash) = due(&files, last.as_deref()) else {
            return Ok(None);
        };
        let dir = self.home.join("mise").join(&repo.name);
        let cache = self.home.join("mise-cache");
        let io = |e: std::io::Error| format!("{}: {e}", dir.display());
        super::private_dir(&dir).map_err(io)?;
        super::private_dir(&cache).map_err(io)?;
        for name in CONFIGS {
            remove_if_present(&dir.join(name)).map_err(io)?;
        }
        for (name, bytes) in &files {
            write_private(&dir.join(name), bytes).map_err(io)?;
        }
        let run = RunDir::create(&root).map_err(|e| format!("cannot make its directory: {e}"))?;
        let mut cmd = Command::new(&self.bin);
        cmd.arg("install")
            .current_dir(&dir)
            .env("MISE_TRUSTED_CONFIG_PATHS", &dir)
            // Not `~/.cache/mise`, which sessions may write: what it caches steers downloads.
            .env("MISE_CACHE_DIR", &cache)
            .env("MISE_YES", "1");
        let out = process::run(cmd, &run.0, None, TIMEOUT).await?;
        if out.status.success() {
            Ok(Some(hash))
        } else {
            let mut output = out.stdout;
            output.extend(out.stderr);
            Err(format!(
                "`mise install` exited ({}):\n{}",
                out.status,
                process::tail(&output, 20)
            ))
        }
    }
}

/// The mise files at the top of `origin`'s `base` as fetched now into mothership's own
/// repository under `root`; the clone only names `origin`, from its own config.
async fn configs(
    clone: &Path,
    base: &str,
    root: &Path,
    env: &[(String, String)],
) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    let url = clone::origin(&clone.join(".git"), env).await?;
    let up = Upstream::open(root, &url, base, env).await?;
    let commit = up.commit(&format!("refs/heads/{base}")).await?;
    let mut files = Vec::new();
    for name in CONFIGS {
        if let Some(bytes) = up.top_file(&commit, name).await? {
            files.push((name, bytes));
        }
    }
    Ok(files)
}

/// The hash of `files` when they call for an install: there is a config, and it is not the
/// one installed `last`.
fn due(files: &[(&str, Vec<u8>)], last: Option<&str>) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    let mut digest = Sha256::new();
    for (name, bytes) in files {
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
    }
    let hash = digest.finalize().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    });
    (last != Some(hash.as_str())).then_some(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    #[test]
    fn installs_a_config_once() {
        let files = [(".mise.toml", b"[tools]\nnode = \"22\"\n".to_vec())];
        let hash = due(&files, None).expect("never installed");
        assert_eq!(due(&files, Some(&hash)), None, "installed last");
        let bumped = [(".mise.toml", b"[tools]\nnode = \"24\"\n".to_vec())];
        assert!(due(&bumped, Some(&hash)).is_some());
        let renamed = [("mise.toml", files[0].1.clone())];
        assert!(due(&renamed, Some(&hash)).is_some());
        assert_eq!(due(&[], None), None, "no config");
    }

    /// The config comes from `origin`'s default branch, never the clone's working tree or its
    /// `refs/remotes/origin/main`, which the session can write.
    #[tokio::test]
    async fn reads_the_default_branch_as_origin_serves_it() {
        let d = std::env::temp_dir().join(format!("mothership-mise-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (origin, clone) = (d.join("origin"), d.join("clone"));
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join(".mise.toml"), "a").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", origin.join(".tool-versions")).unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-qm", "a"]);
        git(&d, &["clone", "-q", "origin", "clone"]);
        std::fs::write(clone.join(".mise.toml"), "planted").unwrap();
        std::fs::write(clone.join("mise.toml"), "planted").unwrap();
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "-qm", "planted"]);
        git(&clone, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        std::fs::write(clone.join(".mise.toml"), "uncommitted").unwrap();

        let env: Vec<(String, String)> = std::env::vars().collect();
        let read = async || configs(&clone, "main", &d, &env).await.unwrap();
        assert_eq!(read().await, [(".mise.toml", b"a".to_vec())]);
        std::fs::write(origin.join(".mise.toml"), "b").unwrap();
        git(&origin, &["commit", "-qam", "b"]);
        assert_eq!(read().await, [(".mise.toml", b"b".to_vec())], "fetched");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
