//! Rebuilding a workspace's `.claude` in place while the session may be changing what is around
//! it: every call is relative to a directory handle opened without following a link, and a link
//! anywhere is removed as itself, so nothing the session swaps in leads mothership, which runs
//! unconfined, to change anything outside `.claude`. Nothing is moved, and nothing is made
//! outside `.claude`, where the session could reach it.

use rustix::{
    fs::{AtFlags, Dir, Mode, OFlags},
    io::Errno,
};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::{self, Write},
    os::{
        fd::OwnedFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path, PathBuf},
};

/// The files a tree must have, with their contents: path, then bytes and kind, as git keeps
/// them: a link's bytes are its target.
pub(super) type Files = BTreeMap<PathBuf, (Vec<u8>, Kind)>;

/// What a tree's entry is, as git's mode tells it.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Kind {
    File,
    Exec,
    Link,
}

/// Empties `workspace/.claude` but for the entries named in `kept` that are still the file or
/// directory (device, inode) given there, then writes `files` into it.
pub(super) fn rebuild(
    workspace: &Path,
    kept: &[(&OsStr, (u64, u64))],
    files: &Files,
) -> io::Result<()> {
    let ws = rustix::fs::open(
        workspace,
        OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let claude = match open_dir(&ws, ".claude") {
        Ok(fd) => fd,
        // A directory a run made unreadable: opened up, so what Claude Code keeps in it stays.
        Err(e) if e.raw_os_error() == Some(Errno::ACCESS.raw_os_error()) => {
            open_up(&ws, OsStr::new(".claude"))?;
            open_dir(&ws, ".claude")?
        }
        // Missing, or a link or a file: nothing of Claude Code's is in it to keep.
        Err(_) => {
            remove_at(&ws, OsStr::new(".claude"))?;
            rustix::fs::mkdirat(&ws, ".claude", Mode::from_raw_mode(0o755))?;
            open_dir(&ws, ".claude")?
        }
    };
    for name in names(&claude)? {
        let keep = kept.iter().find(|(k, _)| *k == name.as_os_str());
        if keep.is_none_or(|(_, id)| identity(&claude, &name).ok() != Some(*id)) {
            remove_at(&claude, &name)?;
        }
    }
    for (rel, (bytes, kind)) in files {
        write_at(&claude, rel, bytes, *kind)?;
    }
    Ok(())
}

fn open_dir(dir: &OwnedFd, name: impl rustix::path::Arg) -> io::Result<OwnedFd> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY | OFlags::CLOEXEC;
    Ok(rustix::fs::openat(dir, name, flags, Mode::empty())?)
}

/// What is in `dir`, but `.` and `..`.
fn names(dir: &OwnedFd) -> io::Result<Vec<std::ffi::OsString>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push(OsStr::from_bytes(name).to_os_string());
        }
    }
    Ok(names)
}

/// Which file or directory `name` in `dir` is, opened without following a link.
fn identity(dir: &OwnedFd, name: &OsStr) -> io::Result<(u64, u64)> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let meta =
        std::fs::File::from(rustix::fs::openat(dir, name, flags, Mode::empty())?).metadata()?;
    Ok((meta.dev(), meta.ino()))
}

/// Removes `name` in `dir` and all it holds; a link is removed as itself. A directory a run
/// made unreadable is opened up first.
fn remove_at(dir: &OwnedFd, name: &OsStr) -> io::Result<()> {
    let sub = match open_dir(dir, name) {
        Err(e) if e.raw_os_error() == Some(Errno::ACCESS.raw_os_error()) => {
            open_up(dir, name)?;
            open_dir(dir, name)
        }
        other => other,
    };
    match sub {
        Ok(sub) => {
            rustix::fs::fchmod(&sub, Mode::from_raw_mode(0o700))?;
            for child in names(&sub)? {
                remove_at(&sub, &child)?;
            }
            Ok(rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?)
        }
        Err(e) if e.raw_os_error() == Some(Errno::NOENT.raw_os_error()) => Ok(()),
        // Not a directory, or a link to anything.
        Err(_) => Ok(rustix::fs::unlinkat(dir, name, AtFlags::empty())?),
    }
}

/// Makes the directory `name` in `dir` searchable by its owner without following a link:
/// through the handle of exactly that directory, as Linux has no `fchmodat` that leaves links
/// alone before 6.6.
#[cfg(target_os = "linux")]
fn open_up(dir: &OwnedFd, name: &OsStr) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(dir, name, flags, Mode::empty())?;
    let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    Ok(rustix::fs::chmod(
        path.as_str(),
        Mode::from_raw_mode(0o700),
    )?)
}

#[cfg(not(target_os = "linux"))]
fn open_up(dir: &OwnedFd, name: &OsStr) -> io::Result<()> {
    let mode = Mode::from_raw_mode(0o700);
    Ok(rustix::fs::chmodat(
        dir,
        name,
        mode,
        AtFlags::SYMLINK_NOFOLLOW,
    )?)
}

/// Writes `bytes` at `rel` under `root` as a new file, or a new link to them, making each
/// directory on the way; any of them that is a link, or a file already there, fails it.
fn write_at(root: &OwnedFd, rel: &Path, bytes: &[u8], kind: Kind) -> io::Result<()> {
    let parts: Vec<&OsStr> = (rel.components())
        .map(|c| match c {
            Component::Normal(part) => Ok(part),
            _ => Err(io::Error::other(format!(
                "not a plain path: {}",
                rel.display()
            ))),
        })
        .collect::<io::Result<_>>()?;
    let (file, dirs) = parts
        .split_last()
        .ok_or_else(|| io::Error::other("an empty path"))?;
    let mut dir = rustix::fs::openat(
        root,
        ".",
        OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    for part in dirs {
        match rustix::fs::mkdirat(&dir, *part, Mode::from_raw_mode(0o755)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        dir = open_dir(&dir, *part)?;
    }
    if kind == Kind::Link {
        return Ok(rustix::fs::symlinkat(
            OsStr::from_bytes(bytes),
            &dir,
            *file,
        )?);
    }
    let mode = Mode::from_raw_mode(if kind == Kind::Exec { 0o755 } else { 0o644 });
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(&dir, *file, flags, mode)?;
    rustix::fs::fchmod(&fd, mode)?;
    std::fs::File::from(fd).write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, path::PathBuf};

    #[test]
    fn rebuilds_in_place_and_never_follows_a_link_out() {
        let d = std::env::temp_dir().join(format!("mothership-rb-{}", std::process::id()));
        let (ws, outside) = (d.join("ws"), d.join("outside"));
        for dir in [
            "ws/.claude/skills/deep",
            "ws/.claude/worktrees/w",
            "outside/keep",
        ] {
            std::fs::create_dir_all(d.join(dir)).unwrap();
        }
        std::fs::write(outside.join("keep/secret"), "s").unwrap();
        std::fs::write(ws.join(".claude/skills/deep/x"), "x").unwrap();
        std::fs::write(ws.join(".claude/worktrees/w/f"), "f").unwrap();
        // Links to outside, as a directory and inside one; an unreadable directory.
        std::os::unix::fs::symlink(&outside, ws.join(".claude/hooks")).unwrap();
        std::os::unix::fs::symlink(&outside, ws.join(".claude/skills/deep/out")).unwrap();
        std::fs::set_permissions(ws.join(".claude/skills"), PermissionsExt::from_mode(0o000))
            .unwrap();
        let wt = std::fs::metadata(ws.join(".claude/worktrees")).unwrap();
        let kept = [(OsStr::new("worktrees"), (wt.dev(), wt.ino()))];
        let files = Files::from([
            (
                PathBuf::from("hooks/check.sh"),
                (b"#!/bin/sh".to_vec(), Kind::Exec),
            ),
            (
                PathBuf::from("skills/x"),
                (b"../../.agents/skills/x".to_vec(), Kind::Link),
            ),
        ]);

        rebuild(&ws, &kept, &files).unwrap();
        let mut left: Vec<_> = std::fs::read_dir(ws.join(".claude"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["hooks", "skills", "worktrees"]);
        assert_eq!(
            std::fs::read_link(ws.join(".claude/skills/x")).unwrap(),
            Path::new("../../.agents/skills/x")
        );
        let hook = ws.join(".claude/hooks/check.sh");
        assert_eq!(std::fs::read_to_string(&hook).unwrap(), "#!/bin/sh");
        assert_eq!(
            std::fs::metadata(&hook).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            std::fs::read_to_string(ws.join(".claude/worktrees/w/f")).unwrap(),
            "f"
        );
        assert_eq!(
            std::fs::read_to_string(outside.join("keep/secret")).unwrap(),
            "s"
        );

        // `.claude` itself unreadable: opened up, and Claude Code's `worktrees` stays.
        std::fs::set_permissions(ws.join(".claude"), PermissionsExt::from_mode(0o000)).unwrap();
        rebuild(&ws, &kept, &files).unwrap();
        assert_eq!(
            std::fs::read_to_string(ws.join(".claude/worktrees/w/f")).unwrap(),
            "f"
        );

        // `.claude` itself a link out: removed as a link, made anew.
        std::fs::remove_dir_all(ws.join(".claude")).unwrap();
        std::os::unix::fs::symlink(&outside, ws.join(".claude")).unwrap();
        rebuild(&ws, &kept, &files).unwrap();
        assert!(
            std::fs::symlink_metadata(ws.join(".claude"))
                .unwrap()
                .is_dir()
        );
        assert_eq!(
            std::fs::read_to_string(outside.join("keep/secret")).unwrap(),
            "s"
        );
        assert!(!outside.join("hooks").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
