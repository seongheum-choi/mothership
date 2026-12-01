//! The `.claude` directory a `git` run leaves in the workspace, held to the tree it must match:
//! read without following links, compared by digest, and on any difference rebuilt whole with
//! plain file writes, never a git command, which could run filters the repository configures.

use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// What Claude Code itself keeps in a project's `.claude`, untracked: a run may not write it
/// (see [`super::git_run`]), so a check only asks that each stays the very file or directory
/// it was, and a rebuild carries it over. Nothing new may appear under these names.
pub(super) const KEEP: [&str; 3] = [".cc-writes", "settings.local.json", "worktrees"];

/// How much of `.claude` (bytes, entries) a check reads; past it, it counts as different.
const CAP: (u64, usize) = (64 << 20, 10_000);

/// What is at one path under `.claude`.
#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) enum Entry {
    File {
        digest: [u8; 32],
        exec: bool,
    },
    /// One of [`KEEP`]: which file or directory it is (device, inode), not what it holds.
    Kept(u64, u64),
    /// A link, a FIFO, something unreadable, or `.claude` past [`CAP`]: never what is wanted.
    Other,
}

/// What `.claude` holds, by path relative to it; directories are implied by their files.
pub(super) type Tree = BTreeMap<PathBuf, Entry>;

/// The files a tree must have, with their contents: path, bytes, executable.
pub(super) type Files = BTreeMap<PathBuf, (Vec<u8>, bool)>;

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
    Ok(Entry::File {
        digest: hash.finalize().into(),
        exec: meta.permissions().mode() & 0o100 != 0,
    })
}

/// What a check wants: `files`, and the [`KEEP`] entries `before` had, as they were.
fn wanted(files: &Files, before: &Tree) -> Tree {
    let kept = before.iter().filter(|(_, e)| matches!(e, Entry::Kept(..)));
    let files = files.iter().map(|(rel, (bytes, exec))| {
        let digest = Sha256::digest(bytes).into();
        (
            rel.clone(),
            Entry::File {
                digest,
                exec: *exec,
            },
        )
    });
    kept.map(|(r, e)| (r.clone(), e.clone()))
        .chain(files)
        .collect()
}

/// Holds `root` to what a run may leave there: as it was (`before`), or `files` beside the
/// [`KEEP`] entries it had. Anything else is set aside and `root` rebuilt from `files`; what
/// this returns names each difference. An error means `root` may hold neither.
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
    rebuild(root, before, files).map_err(|e| format!("cannot rebuild `.claude`: {e}"))?;
    Ok(differences)
}

/// Whether `before` holds `files` and nothing else but what Claude Code keeps.
pub(super) fn holds(before: &Tree, files: &Files) -> bool {
    wanted(files, before) == *before
}

/// A `git` run's `.claude`, settled when asked and again when dropped: when the run's turn
/// stops it midway, or the next run or the turn's end replaces it. By then Claude Code may have
/// rewritten what it keeps, so that is taken as it is.
pub(super) struct Pending {
    root: PathBuf,
    before: Tree,
    files: Files,
}

impl Pending {
    pub fn new(root: PathBuf, before: Tree, files: Files) -> Self {
        Self {
            root,
            before,
            files,
        }
    }

    pub fn settle(&self) -> Result<Vec<String>, String> {
        settle(&self.root, &self.before, &self.files)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let kept = |e: &Entry| matches!(e, Entry::Kept(..));
        let mut before: Tree = (self.before.iter())
            .filter(|(_, e)| !kept(e))
            .map(|(r, e)| (r.clone(), e.clone()))
            .collect();
        before.extend(snapshot(&self.root).into_iter().filter(|(_, e)| kept(e)));
        match settle(&self.root, &before, &self.files) {
            Ok(found) if found.is_empty() => {}
            Ok(found) => tracing::warn!("rebuilt {}: {}", self.root.display(), found.join(", ")),
            Err(e) => tracing::warn!(
                "{} may hold what no `git` run wanted: {e}",
                self.root.display()
            ),
        }
    }
}

/// Moves `root` aside, makes it anew from `files` and the [`KEEP`] entries `before` had, then
/// removes what was set aside.
fn rebuild(root: &Path, before: &Tree, files: &Files) -> io::Result<()> {
    let name = format!(".claude.{}.old", super::request::unique());
    let aside = root.with_file_name(name);
    match std::fs::rename(root, &aside) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::create_dir(root)?;
    if std::fs::symlink_metadata(&aside).is_ok_and(|m| m.is_dir()) {
        for (rel, kept) in before.iter().filter(|(_, e)| matches!(e, Entry::Kept(..))) {
            let at = std::fs::symlink_metadata(aside.join(rel));
            if at.is_ok_and(|m| Entry::Kept(m.dev(), m.ino()) == *kept) {
                std::fs::rename(aside.join(rel), root.join(rel))?;
            }
        }
    }
    for (rel, (bytes, exec)) in files {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        super::request::write_new(&path, bytes)?;
        let mode = if *exec { 0o755 } else { 0o644 };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
    }
    remove(&aside)
}

/// Removes `path` and all it holds, opening up any directory a run made unreadable first;
/// links are removed, never followed.
fn remove(path: &Path) -> io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        meta => meta?,
    };
    if !meta.is_dir() {
        return std::fs::remove_file(path);
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    for entry in std::fs::read_dir(path)? {
        remove(&entry?.path())?;
    }
    std::fs::remove_dir(path)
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
            ("settings.json", ("new", false)),
            ("hooks/check.sh", ("#!/bin/sh", true)),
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
        assert_eq!(settle(&root, &before, &files), Ok(Vec::new()));
        let good = snapshot(&root);

        // And what it may not: a hook not executable, a planted link, a directory nobody may
        // read, Claude Code's own file replaced, `settings.json` gone.
        std::fs::set_permissions(
            root.join("hooks/check.sh"),
            PermissionsExt::from_mode(0o644),
        )
        .unwrap();
        std::os::unix::fs::symlink(base.join("secret"), root.join("link")).unwrap();
        std::fs::create_dir(root.join("skills")).unwrap();
        std::fs::write(root.join("skills/x.md"), "x").unwrap();
        std::fs::set_permissions(root.join("skills"), PermissionsExt::from_mode(0o000)).unwrap();
        std::fs::remove_file(root.join("settings.local.json")).unwrap();
        std::fs::write(root.join("settings.local.json"), "hooks").unwrap();
        std::fs::remove_file(root.join("settings.json")).unwrap();
        let mut found = settle(&root, &before, &files).unwrap();
        found.sort();
        assert_eq!(
            found,
            [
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
        assert_eq!(left.len(), 2, "nothing set aside is left: {left:?}");

        // `.claude` itself swapped for a link to elsewhere.
        remove(&root).unwrap();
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
