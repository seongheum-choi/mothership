//! bubblewrap (`bwrap`) arguments carrying the same file rules as a session's Claude Code
//! settings, for what mothership runs outside Claude Code's sandbox on Linux: the Seatbelt
//! profile's counterpart (`seatbelt.rs`), made of mounts instead of rules.

use super::seatbelt::{self, PROTECTED_DIRS, PROTECTED_FILES};
use crate::config::sandbox::{EDIT, READ};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// How deep under a writable directory [`guards`] looks for protected names and `.git`s.
const DEPTH: usize = 3;

/// Hidden from every run besides what the rules hide: users' runtime directories (their
/// session buses, `systemd --user`, agents' sockets) and Docker's socket. [`super::landlock`]
/// already keeps a run to its own Unix sockets, or [`super::seccomp`] refuses it them; this
/// keeps them out of reach should neither load.
const SERVICES: [&str; 3] = ["/run/user", "/run/docker.sock", "/var/run/docker.sock"];

/// What a run may do at a path and everything below it, until a deeper mount says otherwise.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Access {
    Hidden,
    ReadOnly,
    Writable,
}

/// The arguments before the program for `settings` (see [`crate::config::sandbox::settings`]), with
/// [`seatbelt::profile`]'s rules:
/// - the filesystem is read-only, and what its `Read(…)` deny rules name is hidden: a directory
///   behind an empty read-only one, a file behind `/dev/null`;
/// - `workspace` (dropped when the bare `Edit` rule makes the session read-only), its
///   `allowWrite` paths and a fresh `/dev` are writable;
/// - its `Edit(…)` deny rules, and the names Claude Code's sandbox never lets Bash write
///   ([`PROTECTED_FILES`], [`PROTECTED_DIRS`]), are read-only again inside those;
/// - `own` (the run's own directory) is readable and writable whatever the rules say;
/// - a workspace without `.claude` gets an empty read-only one;
/// - every directory it may write in, and every `.git` in them, is a mount point, which
///   cannot be removed, renamed or replaced;
/// - in a PID namespace of its own, signals reach only processes in the same sandbox, and
///   nothing it started outlives it;
/// - `codex`, Codex's home for a Codex run, is laid out by [`super::codex::home_mounts`];
/// - [`SERVICES`] are hidden too.
///
/// Mounts follow links, so each path counts as resolved, and a rule naming nothing that
/// exists has nothing to mount. The network stays open, as under Claude Code's sandbox with
/// `bypassPermissions`, unless `allowed-domains` limits it (see [`super::Egress::confine`]).
// shortcut: rules with globs are skipped, and protected names and `.git`s are found only
// `DEPTH` levels deep and only when they exist, so a run may create a missing `.envrc`; expand
// globs and watch for new names (fanotify) once a mode or a repository needs them.
pub fn args(
    settings: &Value,
    workspace: &[PathBuf],
    own: &Path,
    codex: Option<&super::CodexHome>,
) -> Vec<String> {
    let deny = seatbelt::denied(settings);
    let paths = |tool| -> Vec<PathBuf> {
        deny.iter()
            .filter_map(|rule| target(rule, tool))
            .filter_map(resolve)
            .collect()
    };
    let roots: Vec<PathBuf> = seatbelt::writable_roots(settings, workspace)
        .iter()
        .filter_map(resolve)
        .collect();
    let own = resolve(own).unwrap_or_else(|| own.to_path_buf());
    let mut fixed = paths(EDIT);
    let mut pinned: BTreeSet<PathBuf> = roots.iter().cloned().collect();
    pinned.insert(own.clone());
    for root in &roots {
        guards(root, DEPTH, &mut fixed, &mut pinned);
    }
    let mut hidden = paths(READ);
    hidden.extend(SERVICES.iter().filter_map(resolve));
    let rules = Rules {
        hidden,
        writable: roots,
        fixed,
        own,
    };

    let mut args: Vec<String> = [
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
    ]
    .map(String::from)
    .to_vec();
    // Parents sort before what is inside them, so a deeper mount lands on top.
    let edges: BTreeSet<&PathBuf> = (rules.hidden.iter())
        .chain(&rules.writable)
        .chain(&rules.fixed)
        .chain(&pinned)
        .collect();
    let mut emptied = Vec::new();
    for path in edges {
        let access = rules.access(path);
        let above = path.parent().map_or(Access::ReadOnly, |p| rules.access(p));
        if access != above || pinned.contains(path) {
            mount(&mut args, path, access, &mut emptied);
        }
    }
    // `guards` only finds what exists, so a missing `.claude` gets an empty read-only one in its
    // place: no run makes one for Claude Code to load, or for a `git` run to take as Claude
    // Code's own. bubblewrap leaves the empty directory behind, and it stays: git shows no empty
    // directory, and removing it after a run would race a Codex turn that still has it mounted.
    let claude = workspace
        .first()
        .and_then(resolve)
        .filter(|w| rules.writable.contains(w));
    if let Some(claude) = claude.map(|w| w.join(".claude"))
        && std::fs::symlink_metadata(&claude).is_err()
    {
        let p = claude.display().to_string();
        args.extend(["--tmpfs".to_string(), p.clone()]);
        emptied.push(p);
    }
    args.extend(codex.map_or_default(super::codex::home_mounts));
    // Last, once the mounts inside them have their mount points.
    for dir in emptied {
        args.extend(["--remount-ro".to_string(), dir]);
    }
    args.push("--".into());
    args
}

/// Binds the workspace's `.claude` writable over its read-only mount, and what it holds under
/// the names `keep` read-only again, last so they land on top; nothing that is a link, since a
/// mount would follow it. The caller makes a missing `.claude` first.
pub(super) fn reopen(args: &mut Vec<String>, workspace: &Path, keep: &[&str]) {
    let Some(dir) = resolve(workspace).map(|w| w.join(".claude")) else {
        return;
    };
    let real = |p: &Path, dir: bool| {
        std::fs::symlink_metadata(p).is_ok_and(|m| !m.is_symlink() && (!dir || m.is_dir()))
    };
    if !real(&dir, true) {
        return;
    }
    let mut mounts = vec![("--bind", dir.clone())];
    mounts.extend(
        keep.iter()
            .map(|k| dir.join(k))
            .filter(|p| real(p, false))
            .map(|p| ("--ro-bind", p)),
    );
    let at = args.iter().rposition(|a| a == "--").unwrap_or(args.len());
    let words = mounts.into_iter().flat_map(|(kind, p)| {
        let p = p.to_string_lossy().into_owned();
        [kind.to_string(), p.clone(), p]
    });
    args.splice(at..at, words);
}

/// The path rules of one session, resolved.
struct Rules {
    hidden: Vec<PathBuf>,
    writable: Vec<PathBuf>,
    /// The `Edit` deny rules and protected names: read-only even where `writable` says otherwise.
    fixed: Vec<PathBuf>,
    own: PathBuf,
}

impl Rules {
    /// The same precedence as the Seatbelt profile's order of rules.
    fn access(&self, path: &Path) -> Access {
        let under = |paths: &[PathBuf]| paths.iter().any(|p| path.starts_with(p));
        if path.starts_with(&self.own) {
            Access::Writable
        } else if under(&self.hidden) {
            Access::Hidden
        } else if under(&self.writable) && !under(&self.fixed) {
            Access::Writable
        } else {
            Access::ReadOnly
        }
    }
}

fn mount(args: &mut Vec<String>, path: &Path, access: Access, emptied: &mut Vec<String>) {
    let p = path.to_string_lossy().into_owned();
    let (kind, source) = match access {
        Access::Writable => ("--bind", p.clone()),
        Access::ReadOnly => ("--ro-bind", p.clone()),
        Access::Hidden if path.is_dir() => {
            args.extend(["--tmpfs".into(), p.clone()]);
            emptied.push(p);
            return;
        }
        Access::Hidden => ("--ro-bind", "/dev/null".into()),
    };
    args.extend([kind.into(), source, p]);
}

/// The path a `<tool>(//abs/path)` or `<tool>(//abs/dir/**)` rule confines; none for a glob
/// or a rule without an absolute path.
fn target(rule: &str, tool: &str) -> Option<PathBuf> {
    let path = seatbelt::rule_path(rule, tool)?;
    let path = path.trim_suffix("/**");
    (!path.contains('*')).then(|| PathBuf::from(path))
}

fn resolve(path: impl AsRef<Path>) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// Under `dir`, `depth` levels deep and not following links: what is protected (into `fixed`,
/// not looked into further) and every `.git` (into `pinned`), so a `.git` cannot be moved
/// aside and back with hooks of its own.
fn guards(dir: &Path, depth: usize, fixed: &mut Vec<PathBuf>, pinned: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        if protected(&path) {
            fixed.push(path);
            continue;
        }
        if entry.file_name() == ".git" {
            pinned.insert(path.clone());
        }
        if kind.is_dir() && depth > 1 {
            guards(&path, depth - 1, fixed, pinned);
        }
    }
}

fn protected(path: &Path) -> bool {
    let path = path.to_string_lossy();
    (PROTECTED_FILES.iter())
        .chain(&PROTECTED_DIRS)
        .any(|name| path.ends_with(&format!("/{name}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree(name: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("mothership-bw-{name}-{}", std::process::id()));
        for dir in [
            "ws/sub/.git/hooks",
            "ws/locked",
            "ws/.claude",
            "secret/own",
            "sess",
        ] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        for file in ["ws/.git", "ws/.envrc", "ws/a.rs", "netrc"] {
            std::fs::write(base.join(file), "").unwrap();
        }
        std::fs::canonicalize(&base).unwrap()
    }

    fn settings(d: &Path, extra: &[&str]) -> Value {
        let mut deny = vec![
            format!("Read(/{}/secret/**)", d.display()),
            format!("Read(/{}/netrc)", d.display()),
            format!("Read(/{}/missing/**)", d.display()),
            format!("Edit(/{}/ws/locked/**)", d.display()),
            "Read(//**/.env)".into(),
            "Bash(git push:*)".into(),
        ];
        deny.extend(extra.iter().map(ToString::to_string));
        json!({
            "permissions": {"deny": deny},
            "sandbox": {"filesystem": {"allowWrite": [d.join("sess")]}},
        })
    }

    #[test]
    fn mounts_the_sessions_rules() {
        let d = tree("rules");
        let made = args(
            &settings(&d, &[]),
            &[d.join("ws")],
            &d.join("secret/own"),
            None,
        );
        let mut mounts: Vec<(&str, PathBuf)> = [
            ("--ro-bind /dev/null", "netrc"),
            ("--tmpfs", "secret"),
            ("--bind =", "secret/own"),
            ("--bind =", "sess"),
            ("--bind =", "ws"),
            ("--ro-bind =", "ws/.claude"),
            ("--ro-bind =", "ws/.envrc"),
            ("--bind =", "ws/.git"),
            ("--ro-bind =", "ws/locked"),
            ("--bind =", "ws/sub/.git"),
            ("--ro-bind =", "ws/sub/.git/hooks"),
        ]
        .map(|(kind, rel)| (kind, d.join(rel)))
        .to_vec();
        // Hidden as they exist on the machine running the test.
        for service in SERVICES.iter().filter_map(resolve) {
            let kind = if service.is_dir() {
                "--tmpfs"
            } else {
                "--ro-bind /dev/null"
            };
            mounts.push((kind, service));
        }
        mounts.sort_by(|a, b| a.1.cmp(&b.1));
        // `/var/run` is often a link to `/run`.
        mounts.dedup_by(|a, b| a.1 == b.1);
        let emptied: Vec<_> = (mounts.iter())
            .filter(|(kind, _)| *kind == "--tmpfs")
            .map(|(_, path)| ("--remount-ro", path.clone()))
            .collect();
        let mut want: Vec<String> = [
            "--die-with-parent",
            "--new-session",
            "--unshare-pid",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
        ]
        .map(String::from)
        .to_vec();
        for (kind, path) in mounts.into_iter().chain(emptied) {
            let p = path.display().to_string();
            for word in kind.split(' ') {
                want.push(if word == "=" { p.clone() } else { word.into() });
            }
            want.push(p);
        }
        want.push("--".into());
        assert_eq!(made, want);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_read_only_session_writes_only_its_own() {
        let d = tree("ro");
        let made = args(
            &settings(&d, &["Edit"]),
            &[d.join("ws")],
            &d.join("secret/own"),
            None,
        );
        let ws = d.join("ws").display().to_string();
        assert!(!made.contains(&ws), "{made:?}");
        let bound: Vec<&[String]> = made.windows(2).filter(|w| w[0] == "--bind").collect();
        assert_eq!(bound.len(), 2, "{made:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A host run gets the credentials directory hidden like any other `Read` deny.
    #[test]
    fn hides_the_credentials_directory() {
        let d = tree("creds");
        let creds = d.join("credentials");
        std::fs::create_dir_all(&creds).unwrap();
        let paths = crate::config::sandbox::Paths {
            read: vec![],
            write: vec![],
            skip_deny: vec![],
            hidden: vec![creds.clone()],
        };
        let made = crate::config::sandbox::settings(&d, &d, &d.join("ws"), &[], &[], &paths);
        let made = args(&made, &[d.join("ws")], &d.join("sess"), None);
        let creds = creds.display().to_string();
        assert!(
            made.windows(2).any(|w| w[0] == "--tmpfs" && w[1] == creds),
            "{made:?}"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn reads_rule_targets() {
        assert_eq!(target("Read(//h/.ssh/**)", "Read"), Some("/h/.ssh".into()));
        assert_eq!(target("Edit(//h/x)", "Edit"), Some("/h/x".into()));
        assert_eq!(target("Edit(//h/x)", "Read"), None);
        assert_eq!(target("Read(//h/*.pem)", "Read"), None);
        assert_eq!(target("Read(src/**)", "Read"), None);
        assert!(protected(Path::new("/w/sub/.git/config")));
        assert!(protected(Path::new("/w/lefthook.yaml")));
        assert!(!protected(Path::new("/w/.idea")));
        assert!(!protected(Path::new("/w/x.envrc")));
    }
}
