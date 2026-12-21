//! A session's `git` runs across its turn: the `.claude` the last one must leave, settled again
//! before the next and at the turn's end, the signal that stops the turn when `.claude` cannot
//! be rebuilt, and the marker that refuses the workspace's later turns until a person clears it.

use super::claude_dir;
use crate::shared::GitRepo;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

/// A session's `git` runs: the repository they act on (`None` refuses them), what the last one
/// must leave in `.claude`, checked again before the next one and when it is dropped with the
/// turn's watch, the signal that stops the turn when `.claude` could not be rebuilt, and the
/// workspace's [`broken_marker`], which refuses its later turns.
pub struct GitRuns {
    pub(super) repo: Option<GitRepo>,
    last: Mutex<Option<claude_dir::Pending>>,
    pub(in crate::host) broken: Arc<Notify>,
    pub(super) marker: PathBuf,
}

impl GitRuns {
    pub fn new(repo: Option<GitRepo>, marker: PathBuf) -> Self {
        Self {
            repo,
            last: Mutex::default(),
            broken: Arc::default(),
            marker,
        }
    }

    /// Before a run: settles the last one's `.claude` now, so this one starts from a `.claude`
    /// that is what it must be.
    pub(super) fn begin(&self) {
        drop(self.lock().take());
    }

    /// After a run settled: its tree is what `.claude` must hold from now on, so the one before
    /// is dropped unsettled; settling it would roll `.claude` back.
    pub(super) fn finish(&self, pending: claude_dir::Pending) {
        if let Some(old) = self.lock().replace(pending) {
            old.retire();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<claude_dir::Pending>> {
        self.last
            .lock()
            .expect("no run panics holding the last git run")
    }
}

/// Where a workspace is marked broken, under `home` where no session may write: a `git` run
/// left its `.claude` as nobody wanted and it could not be rebuilt. Keyed by the workspace's
/// resolved path, so every spelling of it is refused alike.
pub fn broken_marker(home: &Path, workspace: &Path) -> PathBuf {
    let workspace = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let digest = Sha256::digest(workspace.as_os_str().as_encoded_bytes());
    let head: [u8; 8] = digest[..8].try_into().expect("SHA-256 is 32 bytes");
    home.join("broken")
        .join(format!("{:016x}", u64::from_be_bytes(head)))
}

/// Refuses a turn in a workspace marked broken, saying what to check and how to clear it.
pub fn refuse_broken(marker: &Path) -> Result<(), String> {
    match std::fs::read_to_string(marker) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        why => Err(format!(
            "refused: a `git` run left `.claude/` in this workspace as nobody wanted, and \
             mothership could not rebuild it ({}). Check `.claude/` there, then remove {} to let \
             turns run in it again.",
            why.unwrap_or_else(|e| e.to_string()).trim(),
            marker.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two `git` runs in one turn: the second's `.claude` stays, whether or not the first was
    /// settled before it, and the turn's end leaves it too.
    #[test]
    fn a_second_run_in_a_turn_is_not_rolled_back() {
        let d = std::env::temp_dir().join(format!("mothership-gr2-{}", std::process::id()));
        let root = d.join("ws/.claude");
        std::fs::create_dir_all(&root).unwrap();
        let marker = d.join("broken/ws");
        let files = |text: &str| {
            let file = (text.into(), super::super::rebuild::Kind::File);
            super::super::rebuild::Files::from([("settings.json".into(), file)])
        };
        let ran = |text: &str| std::fs::write(root.join("settings.json"), text).unwrap();
        let read = || std::fs::read_to_string(root.join("settings.json")).unwrap();
        for settle_first in [true, false] {
            let runs = GitRuns::new(None, marker.clone());
            ran("v0");
            let before = claude_dir::snapshot(&root);
            ran("v1");
            let first = claude_dir::Pending::new(root.clone(), before, files("v1"), marker.clone());
            assert_eq!(first.settle(), Ok(Vec::new()));
            runs.finish(first);
            if settle_first {
                runs.begin();
            }
            let before = claude_dir::snapshot(&root);
            ran("v2");
            let second =
                claude_dir::Pending::new(root.clone(), before, files("v2"), marker.clone());
            assert_eq!(second.settle(), Ok(Vec::new()));
            runs.finish(second);
            assert_eq!(read(), "v2", "settled first: {settle_first}");
            drop(runs);
            assert_eq!(
                read(),
                "v2",
                "at the turn's end, settled first: {settle_first}"
            );
        }
        assert!(!marker.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_broken_workspace_refuses_until_its_marker_goes() {
        let d = std::env::temp_dir().join(format!("mothership-brk-{}", std::process::id()));
        let marker = broken_marker(&d, Path::new("/w/ws"));
        assert_eq!(marker.parent(), Some(d.join("broken").as_path()));
        // Another spelling of a workspace that exists is the same workspace.
        std::fs::create_dir_all(d.join("real/ws")).unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("link")).unwrap();
        let real = broken_marker(&d, &d.join("real/ws"));
        assert_eq!(broken_marker(&d, &d.join("link/ws")), real);
        assert_eq!(broken_marker(&d, &d.join("real/./ws/")), real);
        assert_ne!(marker, broken_marker(&d, Path::new("/w/other")));
        assert_eq!(refuse_broken(&marker), Ok(()));
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, "/w/ws/.claude: cannot rebuild `.claude`: EACCES\n").unwrap();
        let refused = refuse_broken(&marker).unwrap_err();
        assert!(
            refused.contains("EACCES") && refused.contains(&marker.display().to_string()),
            "{refused}"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }
}
