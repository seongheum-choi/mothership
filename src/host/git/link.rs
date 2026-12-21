//! Which links a `.claude` tree may have, from `origin` or in a worktree just cut: only under
//! `skills/`, `agents/` and `commands/`, which Claude Code reads as prompts, never under what it
//! runs or obeys (settings, hooks); with a relative target that stays inside the worktree once
//! its `..` are taken away, as git would check it out, and that passes through no other link in
//! `.claude`, whose own target would put whatever follows it somewhere else.

use super::rebuild::{Files, Kind};
use std::{
    ffi::OsStr,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path},
};

/// The directories of `.claude` whose entries may be links.
const LINKABLE: [&str; 3] = ["skills", "agents", "commands"];

/// The refusal of what `.claude` may not have at `path`, from `origin` or a new worktree.
pub(super) fn unsupported(path: &Path) -> String {
    format!(
        "`{}` upstream is not a plain file in a `.claude` directory; a person must do this",
        path.display()
    )
}

/// The first link in `files` (paths under `.claude`) outside [`LINKABLE`], or whose target is
/// absolute, leaves the worktree, or passes through another of its links.
pub(super) fn outside(files: &Files) -> Option<&Path> {
    let links: Vec<&Path> = (files.iter())
        .filter(|(_, (_, kind))| *kind == Kind::Link)
        .map(|(rel, _)| rel.as_path())
        .collect();
    let linkable = |rel: &Path| {
        LINKABLE
            .iter()
            .any(|d| rel.starts_with(d) && rel != Path::new(d))
    };
    (links.iter().copied()).find(|rel| !linkable(rel) || !inside(rel, &files[*rel].0, &links))
}

/// Refuses a worktree `git worktree add` just cut whose `.claude` is a link or holds one that
/// [`outside`] refuses: git checks the start commit out as it is, with none of a `git` run's
/// checks. Read from disk without following a link.
pub fn check_new_worktree(workspace: &Path) -> Result<(), String> {
    let root = workspace.join(".claude");
    match std::fs::symlink_metadata(&root) {
        Ok(meta) if meta.is_symlink() => return Err(unsupported(Path::new(".claude"))),
        Ok(meta) if meta.is_dir() => {}
        _ => return Ok(()),
    }
    let mut links = Files::new();
    collect(&root, Path::new(""), &mut links).map_err(|e| format!("{}: {e}", root.display()))?;
    match outside(&links) {
        Some(rel) => Err(unsupported(&Path::new(".claude").join(rel))),
        None => Ok(()),
    }
}

/// The links under `root/rel`, by path under `root`, with their targets.
fn collect(root: &Path, rel: &Path, links: &mut Files) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(rel))? {
        let entry = entry?;
        let (rel, kind) = (rel.join(entry.file_name()), entry.file_type()?);
        if kind.is_dir() {
            collect(root, &rel, links)?;
        } else if kind.is_symlink() {
            let target = std::fs::read_link(root.join(&rel))?.into_os_string();
            links.insert(rel, (target.into_vec(), Kind::Link));
        }
    }
    Ok(())
}

/// Whether the link at `.claude/<rel>` to `target` stays inside the worktree without passing
/// through any of `links`.
fn inside(rel: &Path, target: &[u8], links: &[&Path]) -> bool {
    let target = Path::new(OsStr::from_bytes(target));
    if target.as_os_str().is_empty() {
        return false;
    }
    // Where the path has reached, relative to the worktree, from the link's directory.
    let mut at = Path::new(".claude").join(rel);
    at.pop();
    for part in target.components() {
        if at.strip_prefix(".claude").is_ok_and(|r| links.contains(&r)) {
            return false;
        }
        match part {
            Component::CurDir => {}
            Component::Normal(name) => at.push(name),
            Component::ParentDir if at.pop() => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn files(links: &[(&str, &str)]) -> Files {
        let link = |(rel, target): &(&str, &str)| {
            let entry = (target.as_bytes().to_vec(), Kind::Link);
            (PathBuf::from(rel), entry)
        };
        let mut files: Files = links.iter().map(link).collect();
        let plain = (b"/etc".to_vec(), Kind::File);
        files.entry("settings.json".into()).or_insert(plain);
        files
    }

    #[test]
    fn keeps_links_inside_the_worktree_under_prompt_directories() {
        for ok in [
            &[("skills/x", "../../.agents/skills/x")][..],
            &[("agents/x.md", "../../docs/x.md")],
            &[("commands/deep/x.md", "../../../x.md")],
            &[("skills/x", "./y/../z")],
            &[("skills/x", "../settings.json")],
            &[("skills/x", "../..")],
            // To another link, which is checked on its own.
            &[("skills/a", "b"), ("skills/b", "../../src")],
        ] {
            assert_eq!(outside(&files(ok)), None, "{ok:?}");
        }
        for (bad, why) in [
            (&[("settings.json", "../s.json")][..], "settings"),
            (&[("settings.local.json", "../s.json")], "local settings"),
            (&[("hooks/x", "../../x")], "a hook"),
            (&[("hooks", "../x")], "the hooks directory"),
            (
                &[("skills", "../.agents/skills")],
                "a linkable directory itself",
            ),
            (&[("x", "../x")], "the top of `.claude`"),
            (&[("skills/x", "/etc/passwd")], "absolute"),
            (&[("skills/x", "")], "empty"),
            (&[("skills/x", "../../..")], "the worktree's parent"),
            (&[("skills/x", "../../../other/x")], "another worktree"),
            (&[("skills/x", "../a/../../../b")], "out and back"),
            (
                &[("skills/a", "b/../../.."), ("skills/b", "../../src")],
                "`..` after a link",
            ),
            (
                &[("skills/a", "b/x"), ("skills/b", "../../src")],
                "through a link",
            ),
            (
                &[
                    ("skills/a", "../../.claude/skills/b/x"),
                    ("skills/b", "../../src"),
                ],
                "back through a link",
            ),
        ] {
            assert_eq!(
                outside(&files(bad)),
                Some(Path::new(bad[0].0)),
                "{why}: {bad:?}"
            );
        }
    }

    #[test]
    fn checks_a_new_worktrees_claude_on_disk() {
        let d = std::env::temp_dir().join(format!("mothership-ln-{}", std::process::id()));
        let claude = d.join(".claude");
        std::fs::create_dir_all(claude.join("skills")).unwrap();
        std::fs::create_dir_all(claude.join("hooks")).unwrap();
        std::fs::write(claude.join("hooks/ok.sh"), "").unwrap();
        let link = |target: &str, rel: &str| {
            std::os::unix::fs::symlink(target, claude.join(rel)).unwrap();
        };
        link("../../.agents/skills/x", "skills/x");
        assert_eq!(check_new_worktree(&d), Ok(()));
        for rel in ["settings.json", "hooks/x"] {
            link("../x", rel);
            assert_eq!(
                check_new_worktree(&d),
                Err(unsupported(&Path::new(".claude").join(rel)))
            );
            std::fs::remove_file(claude.join(rel)).unwrap();
        }
        std::fs::remove_dir_all(&claude).unwrap();
        std::os::unix::fs::symlink(".agents", &claude).unwrap();
        assert_eq!(
            check_new_worktree(&d),
            Err(unsupported(Path::new(".claude")))
        );
        std::fs::remove_file(&claude).unwrap();
        assert_eq!(check_new_worktree(&d), Ok(()), "no `.claude` at all");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
