//! The `.claude` directory a `git` run leaves in the workspace, held to the tree it must match:
//! read without following links, compared by digest, and on any difference rebuilt whole with
//! plain file writes, never a git command, which could run filters the repository configures.

use super::rebuild::{Files, Kind};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

/// What Claude Code itself keeps in a project's `.claude`, untracked: a run may not write it
/// (see [`super::run`]), so a check only asks that each stays the very file or directory
/// it was, and a rebuild carries it over. Nothing new may appear under these names.
pub(super) const KEEP: [&str; 3] = [".cc-writes", "settings.local.json", "worktrees"];

/// How much of `.claude` (bytes, entries) a check reads; past it, it counts as different.
const CAP: (u64, usize) = (64 << 20, 10_000);

/// What is at one path under `.claude`.
#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) enum Entry {
    /// A plain file's contents, or a link's target, as [`Files`] has them.
    File { digest: [u8; 32], kind: Kind },
    /// One of [`KEEP`]: which file or directory it is (device, inode), not what it holds.
    Kept(u64, u64),
    /// A FIFO, something unreadable, or `.claude` past [`CAP`]: never what is wanted.
    Other,
}

/// What `.claude` holds, by path relative to it; directories are implied by their files.
pub(super) type Tree = BTreeMap<PathBuf, Entry>;

/// What is under `root` now: nothing when it is missing, an [`Entry::Other`] at `""` when it is
/// not a directory or holds more than [`CAP`].
pub(super) fn snapshot(root: &Path) -> Tree {
    let mut tree = Tree::new();
    let mut read = 0;
    match std::fs::symlink_metadata(root) {
        Ok(m) if m.is_dir() => walk(root, Path::new(""), &mut tree, &mut read),
        Ok(_) => read = u64::MAX,
        Err(_) => {}
    }
    if read > CAP.0 || tree.len() > CAP.1 {
        return Tree::from([(PathBuf::new(), Entry::Other)]);
    }
    tree
}

fn walk(root: &Path, rel: &Path, tree: &mut Tree, read: &mut u64) {
    let Ok(entries) = std::fs::read_dir(root.join(rel)) else {
        tree.insert(rel.to_path_buf(), Entry::Other);
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if *read > CAP.0 || tree.len() > CAP.1 {
            return;
        }
        let rel = rel.join(entry.file_name());
        let (Ok(kind), Ok(meta)) = (entry.file_type(), entry.metadata()) else {
            tree.insert(rel, Entry::Other);
            continue;
        };
        let entry =
            if rel.parent() == Some(Path::new("")) && KEEP.iter().any(|k| rel.as_os_str() == *k) {
                Entry::Kept(meta.dev(), meta.ino())
            } else if kind.is_dir() {
                walk(root, &rel, tree, read);
                continue;
            } else if kind.is_file() {
                file(&root.join(&rel), read).unwrap_or(Entry::Other)
            } else if kind.is_symlink() {
                link(&root.join(&rel), read).unwrap_or(Entry::Other)
            } else {
                Entry::Other
            };
        tree.insert(rel, entry);
    }
}

/// A plain file's digest and whether its owner may run it, opened without following a link
/// and read in pieces.
fn file(path: &Path, read: &mut u64) -> io::Result<Entry> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(Entry::Other);
    }
    let mut hash = Sha256::new();
    let mut chunk = vec![0; 64 * 1024];
    while let n @ 1.. = file.read(&mut chunk)? {
        hash.update(&chunk[..n]);
        *read += n as u64;
    }
    let exec = meta.permissions().mode() & 0o100 != 0;
    Ok(Entry::File {
        digest: hash.finalize().into(),
        kind: if exec { Kind::Exec } else { Kind::File },
    })
}

/// A link's target, never followed.
fn link(path: &Path, read: &mut u64) -> io::Result<Entry> {
    let target = std::fs::read_link(path)?;
    let bytes = target.as_os_str().as_bytes();
    *read += bytes.len() as u64;
    Ok(Entry::File {
        digest: Sha256::digest(bytes).into(),
        kind: Kind::Link,
    })
}

/// What a check wants: `files`, and the [`KEEP`] entries `before` had, as they were.
fn wanted(files: &Files, before: &Tree) -> Tree {
    let kept = before.iter().filter(|(_, e)| matches!(e, Entry::Kept(..)));
    let files = files.iter().map(|(rel, (bytes, kind))| {
        let digest = Sha256::digest(bytes).into();
        (
            rel.clone(),
            Entry::File {
                digest,
                kind: *kind,
            },
        )
    });
    kept.map(|(r, e)| (r.clone(), e.clone()))
        .chain(files)
        .collect()
}

/// Holds `root` to what a run may leave there: as it was (`before`), or `files` beside the
/// [`KEEP`] entries it had. Anything else is rebuilt in place from `files` (see
/// [`super::rebuild`]); what this returns names each difference. An error means `root` may
/// hold neither.
pub(super) fn settle(root: &Path, before: &Tree, files: &Files) -> Result<Vec<String>, String> {
    let after = snapshot(root);
    let want = wanted(files, before);
    if after == *before || after == want {
        return Ok(Vec::new());
    }
    let name = |rel: &Path| match rel.to_str() {
        Some("") => "`.claude`".to_string(),
        _ => format!("`.claude/{}`", rel.display()),
    };
    let mut differences: Vec<String> = (after.iter())
        .filter(|(rel, e)| want.get(*rel) != Some(e))
        .map(|(rel, _)| format!("{} was not expected", name(rel)))
        .collect();
    differences.extend(
        (want.keys())
            .filter(|r| !after.contains_key(*r))
            .map(|r| format!("{} was missing", name(r))),
    );
    let kept: Vec<(&std::ffi::OsStr, (u64, u64))> = (before.iter())
        .filter_map(|(rel, e)| match e {
            Entry::Kept(dev, ino) => Some((rel.as_os_str(), (*dev, *ino))),
            _ => None,
        })
        .collect();
    let workspace = root.parent().ok_or("`.claude` has no workspace")?;
    super::rebuild::rebuild(workspace, &kept, files)
        .map_err(|e| format!("cannot rebuild `.claude`: {e}"))?;
    Ok(differences)
}

/// Whether `before` holds `files` and nothing else but what Claude Code keeps.
pub(super) fn holds(before: &Tree, files: &Files) -> bool {
    wanted(files, before) == *before
}

/// A `git` run's `.claude`, settled when asked and again when dropped: when its turn stops the
/// run midway, before the next run starts, or when the turn ends. By then Claude Code may have
/// rewritten what it keeps, so that is taken as it is. When `.claude` cannot be rebuilt, the
/// workspace is marked broken in `marker` (see [`super::refuse_broken`]).
pub(super) struct Pending {
    root: PathBuf,
    before: Tree,
    files: Files,
    marker: PathBuf,
    /// A newer run settled `.claude` since; this one's tree is no longer what it must hold.
    retired: bool,
}

impl Pending {
    pub fn new(root: PathBuf, before: Tree, files: Files, marker: PathBuf) -> Self {
        Self {
            root,
            before,
            files,
            marker,
            retired: false,
        }
    }

    /// Settles now; on an error, marks the workspace broken too.
    pub fn settle(&self) -> Result<Vec<String>, String> {
        self.marked(settle(&self.root, &self.before, &self.files))
    }

    /// Drops this one without settling it: a newer run's tree is what `.claude` must hold now.
    pub fn retire(mut self) {
        self.retired = true;
    }

    fn marked(&self, settled: Result<Vec<String>, String>) -> Result<Vec<String>, String> {
        if let Err(e) = &settled {
            let why = format!("{}: {e}\n", self.root.display());
            let made = (self.marker.parent().map_or(Ok(()), std::fs::create_dir_all))
                .and_then(|()| std::fs::write(&self.marker, why));
            if let Err(e) = made {
                tracing::error!("cannot mark {} broken: {e}", self.marker.display());
            }
        }
        settled
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.retired {
            return;
        }
        let kept = |e: &Entry| matches!(e, Entry::Kept(..));
        let mut before: Tree = (self.before.iter())
            .filter(|(_, e)| !kept(e))
            .map(|(r, e)| (r.clone(), e.clone()))
            .collect();
        before.extend(snapshot(&self.root).into_iter().filter(|(_, e)| kept(e)));
        match self.marked(settle(&self.root, &before, &self.files)) {
            Ok(found) if found.is_empty() => {}
            Ok(found) => tracing::warn!("rebuilt {}: {}", self.root.display(), found.join(", ")),
            Err(e) => tracing::error!("{} could not be rebuilt: {e}", self.root.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuilds_what_a_run_left_wrong_and_keeps_claude_codes_own() {
        let base = std::env::temp_dir().join(format!("mothership-cd-{}", std::process::id()));
        let root = base.join(".claude");
        std::fs::create_dir_all(root.join("worktrees/w")).unwrap();
        std::fs::write(root.join("settings.json"), "old").unwrap();
        std::fs::write(root.join("settings.local.json"), "mine").unwrap();
        std::fs::write(root.join("worktrees/w/big"), "x").unwrap();
        std::fs::write(base.join("secret"), "s").unwrap();
        let before = snapshot(&root);
        assert!(
            !before.contains_key(Path::new("worktrees/w/big")),
            "{before:?}"
        );
        let files: Files = [
            ("settings.json", ("new", Kind::File)),
            ("hooks/check.sh", ("#!/bin/sh", Kind::Exec)),
            ("agents/x", ("../../.agents/x", Kind::Link)),
        ]
        .map(|(p, (b, x))| (PathBuf::from(p), (b.as_bytes().to_vec(), x)))
        .into();
        assert_eq!(settle(&root, &before, &files), Ok(Vec::new()));

        // What a run may leave: the files, Claude Code's own as they were.
        std::fs::write(root.join("settings.json"), "new").unwrap();
        std::fs::create_dir(root.join("hooks")).unwrap();
        std::fs::write(root.join("hooks/check.sh"), "#!/bin/sh").unwrap();
        std::fs::set_permissions(
            root.join("hooks/check.sh"),
            PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        std::fs::create_dir(root.join("agents")).unwrap();
        std::os::unix::fs::symlink("../../.agents/x", root.join("agents/x")).unwrap();
        assert_eq!(settle(&root, &before, &files), Ok(Vec::new()));
        let good = snapshot(&root);

        // And what it may not: a hook not executable, a planted link, a directory nobody may
        // read, Claude Code's own file replaced, `settings.json` gone, a link moved elsewhere.
        std::fs::set_permissions(
            root.join("hooks/check.sh"),
            PermissionsExt::from_mode(0o644),
        )
        .unwrap();
        std::os::unix::fs::symlink(base.join("secret"), root.join("link")).unwrap();
        std::fs::create_dir(root.join("skills")).unwrap();
        std::fs::write(root.join("skills/x.md"), "x").unwrap();
        std::fs::set_permissions(root.join("skills"), PermissionsExt::from_mode(0o000)).unwrap();
        // Moved aside rather than removed: a freed inode may be handed straight back to the
        // replacement, which would then pass for the same file.
        std::fs::rename(root.join("settings.local.json"), base.join("old-local")).unwrap();
        std::fs::write(root.join("settings.local.json"), "hooks").unwrap();
        std::fs::remove_file(root.join("settings.json")).unwrap();
        std::fs::remove_file(root.join("agents/x")).unwrap();
        std::os::unix::fs::symlink("../../..", root.join("agents/x")).unwrap();
        let mut found = settle(&root, &before, &files).unwrap();
        found.sort();
        assert_eq!(
            found,
            [
                "`.claude/agents/x` was not expected",
                "`.claude/hooks/check.sh` was not expected",
                "`.claude/link` was not expected",
                "`.claude/settings.json` was missing",
                "`.claude/settings.local.json` was not expected",
                "`.claude/skills` was not expected",
            ]
        );
        let mut want = good.clone();
        want.remove(Path::new("settings.local.json"));
        assert_eq!(
            snapshot(&root),
            want,
            "the replaced local file is not carried over"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("worktrees/w/big")).unwrap(),
            "x"
        );
        assert_eq!(std::fs::read_to_string(base.join("secret")).unwrap(), "s");
        let left: Vec<_> = std::fs::read_dir(&base)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(
            left.len(),
            3,
            "only `.claude`, `secret` and `old-local`: {left:?}"
        );

        // `.claude` itself swapped for a link to elsewhere.
        std::fs::remove_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(base.join("secret"), &root).unwrap();
        let found = settle(&root, &good, &files).unwrap();
        assert!(
            found.contains(&"`.claude` was not expected".to_string()),
            "{found:?}"
        );
        assert_eq!(std::fs::read_to_string(base.join("secret")).unwrap(), "s");
        assert_eq!(
            std::fs::read_to_string(root.join("settings.json")).unwrap(),
            "new"
        );
        std::fs::remove_dir_all(&base).unwrap();
    }
}
