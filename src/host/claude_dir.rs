//! The `.claude` directory a `git` run leaves in the workspace, held to the tree it must match:
//! read without following links, compared, and put back with plain file writes, never a git
//! command, which could run filters the repository configures.

use std::{
    collections::BTreeMap,
    io::{self, Read},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// What is at one path under `.claude`.
#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) enum Entry {
    File {
        bytes: Vec<u8>,
        exec: bool,
    },
    /// A link, a FIFO or anything else that is not a plain file: never what a tree wants.
    Other,
}

/// What `.claude` holds, by path relative to it; directories are implied by their files.
pub(super) type Tree = BTreeMap<PathBuf, Entry>;

/// What is under `root` now: nothing when it is missing, one [`Entry::Other`] at `""` when it
/// is not a directory.
pub(super) fn snapshot(root: &Path) -> Tree {
    let mut tree = Tree::new();
    match std::fs::symlink_metadata(root) {
        Ok(m) if m.is_dir() => walk(root, Path::new(""), &mut tree),
        Ok(_) => {
            tree.insert(PathBuf::new(), Entry::Other);
        }
        Err(_) => {}
    }
    tree
}

fn walk(root: &Path, rel: &Path, tree: &mut Tree) {
    let Ok(entries) = std::fs::read_dir(root.join(rel)) else {
        tree.insert(rel.to_path_buf(), Entry::Other);
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let rel = rel.join(entry.file_name());
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => walk(root, &rel, tree),
            Ok(kind) if kind.is_file() => {
                let file = read(&root.join(&rel)).unwrap_or(Entry::Other);
                tree.insert(rel, file);
            }
            _ => {
                tree.insert(rel, Entry::Other);
            }
        }
    }
}

/// A plain file's bytes and whether its owner may run it, opened without following a link.
fn read(path: &Path) -> io::Result<Entry> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(Entry::Other);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Entry::File {
        bytes,
        exec: meta.permissions().mode() & 0o100 != 0,
    })
}

/// Holds `root` to what a run may leave there: `before`, untouched, or `expected`, with the files
/// `before` had beyond it (ones Claude Code keeps there, such as `settings.local.json`) unchanged
/// or gone. Anything else is put back that way and named in what this returns.
pub(super) fn settle(root: &Path, before: &Tree, expected: &Tree) -> io::Result<Vec<String>> {
    let after = snapshot(root);
    if after == *before {
        return Ok(Vec::new());
    }
    let kept = |rel: &Path| before.get(rel).filter(|e| matches!(e, Entry::File { .. }));
    let mut differences = Vec::new();
    let name = |rel: &Path| match rel.to_str() {
        Some("") => "`.claude`".to_string(),
        _ => format!("`.claude/{}`", rel.display()),
    };
    for (rel, entry) in &after {
        let wanted = expected.get(rel).or_else(|| kept(rel));
        if wanted != Some(entry) {
            let what = if wanted.is_some() {
                "differed"
            } else {
                "was not expected"
            };
            differences.push(format!("{} {what}", name(rel)));
            // Not `root.join("")`: its trailing `/` would follow a link at `root`.
            let path = if rel.as_os_str().is_empty() {
                root.to_path_buf()
            } else {
                root.join(rel)
            };
            remove(&path)?;
        }
    }
    for (rel, entry) in expected {
        if after.get(rel) != Some(entry) {
            if !after.contains_key(rel) {
                differences.push(format!("{} was missing", name(rel)));
            }
            write(root, rel, entry)?;
        }
    }
    for (rel, entry) in before
        .iter()
        .filter(|(rel, _)| !expected.contains_key(*rel))
    {
        if kept(rel).is_some() && after.get(rel).is_some_and(|a| a != entry) {
            write(root, rel, entry)?;
        }
    }
    Ok(differences)
}

/// [`settle`], once: when asked, or when dropped unasked, as a run is when its turn stops.
pub(super) struct Settle<'a>(Option<(&'a Path, &'a Tree, &'a Tree)>);

impl<'a> Settle<'a> {
    pub fn new(root: &'a Path, before: &'a Tree, expected: &'a Tree) -> Self {
        Self(Some((root, before, expected)))
    }

    pub fn now(mut self) -> io::Result<Vec<String>> {
        let (root, before, expected) = self.0.take().expect("a Settle is settled once");
        settle(root, before, expected)
    }
}

impl Drop for Settle<'_> {
    fn drop(&mut self) {
        if let Some((root, before, expected)) = self.0.take()
            && let Err(e) = settle(root, before, expected)
        {
            tracing::warn!("cannot put {} back: {e}", root.display());
        }
    }
}

/// Removes whatever is at `path`, a directory with all it holds, without following a link.
fn remove(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Writes `entry` at `root/rel` as a new file, making each directory above it a real one first.
fn write(root: &Path, rel: &Path, entry: &Entry) -> io::Result<()> {
    let Entry::File { bytes, exec } = entry else {
        return Ok(());
    };
    let mut dir = root.to_path_buf();
    let parents = rel.parent().into_iter().flat_map(Path::components);
    for part in std::iter::once(None).chain(parents.map(Some)) {
        if let Some(part) = part {
            dir.push(part);
        }
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            remove(&dir)?;
            std::fs::create_dir(&dir)?;
        }
    }
    let path = root.join(rel);
    remove(&path)?;
    super::request::write_new(&path, bytes)?;
    let mode = if *exec { 0o755 } else { 0o644 };
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str, exec: bool) -> Entry {
        Entry::File {
            bytes: text.into(),
            exec,
        }
    }

    #[test]
    fn puts_back_what_a_run_left_wrong_and_keeps_claude_codes_own_files() {
        let base = std::env::temp_dir().join(format!("mothership-cd-{}", std::process::id()));
        let root = base.join(".claude");
        std::fs::create_dir_all(root.join("hooks")).unwrap();
        std::fs::write(root.join("settings.json"), "old").unwrap();
        std::fs::write(root.join("settings.local.json"), "mine").unwrap();
        std::fs::write(base.join("secret"), "s").unwrap();
        let before = snapshot(&root);
        let expected: Tree = [
            ("settings.json", file("new", false)),
            ("hooks/check.sh", file("#!/bin/sh", true)),
        ]
        .map(|(p, e)| (PathBuf::from(p), e))
        .into_iter()
        .collect();
        assert_eq!(
            settle(&root, &before, &expected).unwrap(),
            Vec::<String>::new()
        );

        // What a run may leave: the expected tree, Claude Code's own file as it was.
        std::fs::write(root.join("settings.json"), "new").unwrap();
        std::fs::write(root.join("hooks/check.sh"), "#!/bin/sh").unwrap();
        std::fs::set_permissions(
            root.join("hooks/check.sh"),
            PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        assert_eq!(
            settle(&root, &before, &expected).unwrap(),
            Vec::<String>::new()
        );

        // And what it may not: a hook not executable, a planted file and link, a changed local file.
        std::fs::set_permissions(
            root.join("hooks/check.sh"),
            PermissionsExt::from_mode(0o644),
        )
        .unwrap();
        std::fs::write(root.join("settings.local.json"), "hooks").unwrap();
        std::os::unix::fs::symlink(base.join("secret"), root.join("link")).unwrap();
        std::fs::create_dir(root.join("skills")).unwrap();
        std::fs::write(root.join("skills/x.md"), "x").unwrap();
        std::fs::remove_file(root.join("settings.json")).unwrap();
        let mut found = settle(&root, &before, &expected).unwrap();
        found.sort();
        assert_eq!(
            found,
            [
                "`.claude/hooks/check.sh` differed",
                "`.claude/link` was not expected",
                "`.claude/settings.json` was missing",
                "`.claude/settings.local.json` differed",
                "`.claude/skills/x.md` was not expected",
            ]
        );
        let mut want = expected.clone();
        want.insert("settings.local.json".into(), file("mine", false));
        assert_eq!(snapshot(&root), want);
        assert_eq!(std::fs::read_to_string(base.join("secret")).unwrap(), "s");

        // `.claude` itself swapped for a link to elsewhere.
        std::fs::remove_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(base.join("secret"), &root).unwrap();
        let found = settle(&root, &before, &expected).unwrap();
        assert!(
            found.contains(&"`.claude` was not expected".to_string()),
            "{found:?}"
        );
        assert_eq!(snapshot(&root), expected);
        assert_eq!(std::fs::read_to_string(base.join("secret")).unwrap(), "s");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
