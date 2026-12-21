//! Which links a `.claude` tree from `origin` may have: a relative target that stays inside the
//! worktree once its `..` are taken away, as git would check it out, and that passes through no
//! other link in `.claude`, whose own target would put whatever follows it somewhere else.

use super::rebuild::{Files, Kind};
use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Component, Path},
};

/// The first link in `files` (paths under `.claude`) whose target is absolute, leaves the
/// worktree, or passes through another of its links.
pub(super) fn outside(files: &Files) -> Option<&Path> {
    let links: Vec<&Path> = (files.iter())
        .filter(|(_, (_, kind))| *kind == Kind::Link)
        .map(|(rel, _)| rel.as_path())
        .collect();
    (links.iter().copied()).find(|rel| !inside(rel, &files[*rel].0, &links))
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
        files.insert("settings.json".into(), (b"/etc".to_vec(), Kind::File));
        files
    }

    #[test]
    fn keeps_links_inside_the_worktree() {
        for ok in [
            &[("skills/x", "../../.agents/skills/x")][..],
            &[("skills/x", "./y/../z")],
            &[("x", "../.claude/settings.json")],
            &[("x", "..")],
            // To another link, which is checked on its own.
            &[("a", "b"), ("b", "../src")],
        ] {
            assert_eq!(outside(&files(ok)), None, "{ok:?}");
        }
        for (bad, why) in [
            (&[("x", "/etc/passwd")][..], "absolute"),
            (&[("x", "")], "empty"),
            (&[("x", "../..")], "the worktree's parent"),
            (&[("skills/x", "../../../other/x")], "another worktree"),
            (&[("x", "../a/../../b")], "out and back"),
            (&[("a", "b/../.."), ("b", "../src")], "`..` after a link"),
            (&[("a", "b/x"), ("b", "../src")], "through a link"),
            (
                &[("a", "../.claude/b/x"), ("b", "../src")],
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
}
