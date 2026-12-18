//! A macOS Seatbelt profile (for `sandbox-exec -p`) carrying the same file rules as a
//! session's Claude Code settings, for what mothership runs outside Claude Code's sandbox.

use crate::config::sandbox::{EDIT, READ};
use serde_json::Value;
use std::{
    fmt::Write,
    path::{Path, PathBuf},
};

/// The profile for `settings` (see [`crate::config::sandbox::settings`]):
/// - its `Read(…)` deny rules deny reading those paths;
/// - writing is denied everywhere but `workspace` (dropped when the bare `Edit` rule makes
///   the session read-only), its `allowWrite` paths and the `always` filters;
/// - its `Edit(…)` deny rules deny writing again inside those (a clone's `config` and
///   `hooks`, other sessions' worktrees), and so do the names Claude Code's sandbox never lets
///   Bash write ([`PROTECTED_FILES`], [`PROTECTED_DIRS`]), but for `.idea`;
/// - `own` (the run's own directory) is readable and writable whatever the rules say;
/// - `workspace`, `own` and `session` (the session's directory, where it asks for runs) cannot
///   themselves be removed, renamed or replaced, nor any `.git` moved away, since mothership
///   reads and writes those paths again after the run, and a `.git` moved aside and back would
///   carry hooks past the `.git/hooks` rule; the other `allowWrite` paths can, as under Claude
///   Code's sandbox, so a tool may make and remove one as its lock (Playwright's `__dirlock`);
/// - signals reach only processes in the same sandbox, as under Claude Code's;
/// - [`ESCAPES`]: nothing outside the sandbox can be asked to run something for it, but a Unix
///   socket under `own`, where a host run's `TMPDIR` is, can be connected to: those are the
///   run's own, as `OpenTofu`'s providers serve it theirs;
///
/// Paths are matched as written and as resolved, since Seatbelt sees resolved paths. The
/// network stays open, as under Claude Code's sandbox with `bypassPermissions`, unless
/// `allowed-domains` limits it (see [`super::Egress::confine`]).
pub(super) fn profile(
    settings: &Value,
    workspace: &[PathBuf],
    always: &[String],
    own: &Path,
    session: &Path,
) -> String {
    let deny = denied(settings);
    let roots = writable_roots(settings, workspace);
    let mut writable: Vec<String> = roots.iter().flat_map(|p| subpath(p)).collect();
    writable.extend(always.iter().cloned());
    let mut fixed: Vec<String> = (roots.iter())
        .filter(|p| workspace.contains(p))
        .flat_map(|p| literal(p))
        .collect();
    fixed.extend([own, session].into_iter().flat_map(literal));

    let mut sb = String::from("(version 1)\n(allow default)\n");
    sb.push_str("(deny signal)\n(allow signal (target same-sandbox))\n");
    sb.push_str(ESCAPES);
    rule(&mut sb, "allow network-outbound", &subpath(own));
    let rules = |tool| {
        deny.iter()
            .flat_map(move |r| filters(r, tool))
            .collect::<Vec<_>>()
    };
    rule(&mut sb, "deny file-read*", &rules(READ));
    // Node's `realpath`, which pnpm runs on its `TMPDIR`, lstats every directory above it,
    // and the run's directory sits in one every session's rules deny.
    let above: Vec<String> = own.ancestors().skip(1).flat_map(literal).collect();
    rule(&mut sb, "allow file-read-metadata", &above);
    sb.push_str("(deny file-write*)\n");
    rule(&mut sb, "allow file-write*", &writable);
    let mut protected = rules(EDIT);
    protected.extend(protected_filters());
    rule(&mut sb, "deny file-write*", &protected);
    rule(&mut sb, "allow file-read* file-write*", &subpath(own));
    rule(&mut sb, "deny file-write*", &fixed);
    sb.push_str("(deny file-write-unlink (regex #\"/\\.git$\"))\n");
    sb
}

/// What a run may not ask of services outside its sandbox: launchd to start or restart a job
/// (`launchctl submit`, `bootstrap`, `kickstart`, `setenv`), `LaunchServices` to open an
/// application (`open`), another application to act through Apple Events (`osascript`), or
/// anything listening on a Unix socket (ssh-agent, Docker, tmux), but mDNSResponder, which
/// looks up host names. Apple Events reach another application even with every `mach-lookup`
/// and `appleevent-send` denied, and launchd restarts a loaded job past `job-creation`, so the
/// tools that ask for them may not run at all.
// shortcut: a copy of these binaries, or Apple Events sent from Python or Swift, still get
// through; deny by signature once Seatbelt's `signing-identifier` works for `process-exec`.
const ESCAPES: &str = "(deny job-creation lsopen)\n\
     (deny process-exec (literal \"/usr/bin/osascript\") (literal \"/usr/bin/osacompile\") \
     (literal \"/usr/bin/automator\") (literal \"/usr/bin/open\") (literal \"/bin/launchctl\"))\n\
     (deny network-outbound (regex #\"^/\"))\n\
     (allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n";

pub(super) fn denied(settings: &Value) -> Vec<&str> {
    strings(&settings["permissions"]["deny"]).collect()
}

/// The strings in the array `v`; nothing when it is not one.
fn strings(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str)
}

/// Where `settings` let a run write: `workspace`, unless the bare `Edit` rule makes the
/// session read-only, and the `allowWrite` paths.
pub(super) fn writable_roots(settings: &Value, workspace: &[PathBuf]) -> Vec<PathBuf> {
    let read_only = denied(settings).contains(&EDIT);
    let allow_write = strings(&settings["sandbox"]["filesystem"]["allowWrite"]).map(PathBuf::from);
    (if read_only { &[][..] } else { workspace })
        .iter()
        .cloned()
        .chain(allow_write)
        .collect()
}

/// What Claude Code 2.1's sandbox refuses Bash to write anywhere (its protected files, git
/// hooks and config, editor and agent config directories), as the path's last components.
/// `.idea`, which it also refuses, is left out: dependencies ship it, and refusing it is what
/// fails `pnpm install`.
pub(super) const PROTECTED_FILES: [&str; 38] = [
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".zshrc",
    ".zprofile",
    ".profile",
    ".zshenv",
    ".zlogin",
    ".zlogout",
    ".bash_login",
    ".bash_aliases",
    ".bash_logout",
    ".envrc",
    ".ripgreprc",
    ".mcp.json",
    ".claude.json",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnp.cjs",
    ".pnp.loader.mjs",
    ".pnpmfile.cjs",
    ".bunfig.toml",
    ".bazelrc",
    ".bazelversion",
    ".bazeliskrc",
    ".pre-commit-config.yaml",
    ".lefthook.yml",
    ".lefthook.yaml",
    ".devcontainer.json",
    "bunfig.toml",
    "lefthook.yml",
    "lefthook.yaml",
    "gradle-wrapper.properties",
    "maven-wrapper.properties",
    "pyrightconfig.json",
    ".git/config",
];

/// The same for directories, everything in them included.
pub(super) const PROTECTED_DIRS: [&str; 4] = [".git/hooks", ".claude", ".vscode", ".devcontainer"];

/// [`PROTECTED_FILES`] and [`PROTECTED_DIRS`] as `(regex …)` filters.
fn protected_filters() -> [String; 2] {
    let any = |names: &[&str]| {
        names
            .iter()
            .map(|n| escape(n))
            .collect::<Vec<_>>()
            .join("|")
    };
    [
        regex(&format!("/({})$", any(&PROTECTED_FILES))),
        regex(&format!("/({})(/|$)", any(&PROTECTED_DIRS))),
    ]
}

/// One `(<action> <filter>…)` line; none when there are no filters, since an empty list
/// would apply to everything.
fn rule(sb: &mut String, action: &str, filters: &[String]) {
    if !filters.is_empty() {
        let _ = writeln!(sb, "({action} {})", filters.join(" "));
    }
}

/// The filters of a `<tool>(//abs/path)`, `<tool>(//abs/dir/**)` or `<tool>(//abs/**/glob)`
/// rule; other rules (`Bash(git push:*)`, project-relative patterns) have no path to confine.
fn filters(rule: &str, tool: &str) -> Vec<String> {
    let Some(path) = rule_path(rule, tool) else {
        return Vec::new();
    };
    match path.strip_suffix("/**") {
        Some(dir) if !dir.contains('*') => subpath(Path::new(dir)),
        _ if path.contains('*') => vec![regex(&glob(path))],
        _ => literal(Path::new(path)),
    }
}

/// The absolute path or glob of a `<tool>(//…)` rule.
pub(super) fn rule_path<'a>(rule: &'a str, tool: &str) -> Option<&'a str> {
    rule.strip_prefix(tool)
        .and_then(|r| r.strip_prefix("(/"))
        .and_then(|r| r.strip_suffix(')'))
        .filter(|p| p.starts_with('/'))
}

/// `(subpath …)` for `path` and, when it differs, for what it resolves to.
pub(super) fn subpath(path: &Path) -> Vec<String> {
    path_filters("subpath", path)
}

/// `(literal …)` for `path` and, when it differs, for what it resolves to.
pub(super) fn literal(path: &Path) -> Vec<String> {
    path_filters("literal", path)
}

fn path_filters(kind: &str, path: &Path) -> Vec<String> {
    resolved(path)
        .iter()
        .map(|p| format!("({kind} {})", quote(&p.to_string_lossy())))
        .collect()
}

/// `(regex #"…")`: Seatbelt reads the pattern as written, so it is not quoted again; a `"`
/// in it is already escaped by [`glob`].
pub(super) fn regex(pattern: &str) -> String {
    format!("(regex #\"{pattern}\")")
}

pub(super) fn resolved(path: &Path) -> Vec<PathBuf> {
    let mut paths = vec![path.to_path_buf()];
    paths.extend(std::fs::canonicalize(path).ok().filter(|real| real != path));
    paths
}

/// A Claude Code path glob as an anchored regex: `**` crosses directories, `*` does not.
fn glob(pattern: &str) -> String {
    let mut re = String::from("^");
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("/**/") {
            re.push_str("/(.*/)?");
            rest = after;
        } else if rest == "/**" {
            re.push_str("(/.*)?");
            rest = "";
        } else if let Some(after) = rest.strip_prefix("**") {
            re.push_str(".*");
            rest = after;
        } else {
            if c == '*' {
                re.push_str("[^/]*");
            } else {
                re.push_str(&escape(&c.to_string()));
            }
            rest = &rest[c.len_utf8()..];
        }
    }
    re.push('$');
    re
}

/// `s` with every character a regex could read as syntax escaped.
/// A `"` cannot appear in a `#"…"` pattern even escaped, so it matches any character there:
/// a rule a little wider, never narrower.
pub(super) fn escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            '"' => vec!['.'],
            c if c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-') => vec![c],
            c => vec!['\\', c],
        })
        .collect()
}

pub(super) fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(deny: &[&str]) -> Value {
        json!({
            "permissions": {"deny": deny},
            "sandbox": {"filesystem": {"allowWrite": ["/h/.cargo/registry", "/h/.m/progress/s1"]}},
        })
    }

    #[test]
    fn carries_the_sessions_rules_over() {
        let made = profile(
            &settings(&[
                "Read(//h/.ssh/**)",
                "Read(//h/.netrc)",
                "Edit(//h/.m/worktrees/B/**)",
                "Edit(//h/.m/repos/r/.git/config)",
                "Bash(git push:*)",
                "Read(src/**)",
            ]),
            &[PathBuf::from("/h/.m/worktrees/A")],
            &["(subpath \"/h/.codex/sessions\")".into()],
            Path::new("/h/.m/host-runs/r1"),
            Path::new("/h/.m/progress/s1"),
        );
        let protected = protected_filters();
        assert_eq!(
            made,
            format!(
                "(version 1)\n(allow default)\n\
                 (deny signal)\n(allow signal (target same-sandbox))\n{}\
                 (allow network-outbound (subpath \"/h/.m/host-runs/r1\"))\n\
                 (deny file-read* (subpath \"/h/.ssh\") (literal \"/h/.netrc\"))\n\
                 (allow file-read-metadata (literal \"/h/.m/host-runs\") (literal \"/h/.m\") \
                 (literal \"/h\") (literal \"/\"))\n\
                 (deny file-write*)\n\
                 (allow file-write* (subpath \"/h/.m/worktrees/A\") (subpath \"/h/.cargo/registry\") \
                 (subpath \"/h/.m/progress/s1\") (subpath \"/h/.codex/sessions\"))\n\
                 (deny file-write* (subpath \"/h/.m/worktrees/B\") (literal \"/h/.m/repos/r/.git/config\") {})\n\
                 (allow file-read* file-write* (subpath \"/h/.m/host-runs/r1\"))\n\
                 (deny file-write* (literal \"/h/.m/worktrees/A\") (literal \"/h/.m/host-runs/r1\") \
                 (literal \"/h/.m/progress/s1\"))\n\
                 (deny file-write-unlink (regex #\"/\\.git$\"))\n",
                ESCAPES,
                protected.join(" ")
            )
        );
    }

    #[test]
    fn a_read_only_session_writes_no_workspace() {
        let made = profile(
            &settings(&["Edit"]),
            &[PathBuf::from("/h/w")],
            &[],
            Path::new("/r"),
            Path::new("/s"),
        );
        assert!(!made.contains("/h/w"), "{made}");
        assert!(
            made.contains("(allow file-write* (subpath \"/h/.cargo/registry\")"),
            "{made}"
        );
        assert!(!made.contains("deny file-read*"), "{made}");
    }

    #[test]
    fn quotes_globs_and_resolves_paths() {
        assert_eq!(
            filters(r#"Read(//h/a "b"\c/**)"#, "Read"),
            [r#"(subpath "/h/a \"b\"\\c")"#]
        );
        assert_eq!(filters("Read(/rel/**)", "Read"), Vec::<String>::new());
        assert_eq!(filters("Edit(//h/x)", "Read"), Vec::<String>::new());
        assert_eq!(
            filters("Read(//**/.env)", "Read"),
            [r#"(regex #"^/(.*/)?\.env$")"#]
        );
        assert_eq!(glob("/h/*.pem"), r"^/h/[^/]*\.pem$");
        assert_eq!(glob("/h/s/**/k*/**"), r"^/h/s/(.*/)?k[^/]*(/.*)?$");

        let dir = std::env::temp_dir().join(format!("mothership-sb-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
        let real = std::fs::canonicalize(dir.join("real")).unwrap();
        assert_eq!(
            subpath(&dir.join("link")),
            [
                format!("(subpath \"{}\")", dir.join("link").display()),
                format!("(subpath \"{}\")", real.display()),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The profile as Seatbelt enforces it, on this Mac.
    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_enforces_the_profile() {
        // Seatbelt refuses to apply a profile inside another one, so under an agent's own
        // sandbox nothing here could pass. Only that refusal skips; any other failure fails.
        let nested = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .output()
            .unwrap();
        if String::from_utf8_lossy(&nested.stderr)
            .contains("sandbox_apply: Operation not permitted")
        {
            eprintln!("skipped: sandbox-exec cannot apply a profile inside this sandbox");
            return;
        }
        let base = std::env::temp_dir().join(format!("mothership-sbx-{}", std::process::id()));
        for dir in [
            "ws/sub/.git/hooks",
            "secret/own",
            "sess",
            "outside",
            "cache",
        ] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        let d = std::fs::canonicalize(&base).unwrap();
        std::fs::write(d.join("secret/s"), "s").unwrap();
        let settings = json!({
            "permissions": {"deny": [format!("Read(/{}/secret/**)", d.display())]},
            "sandbox": {"filesystem": {"allowWrite": [d.join("sess"), d.join("cache/lock")]}},
        });
        let made = profile(
            &settings,
            &[d.join("ws")],
            &[],
            &d.join("secret/own"),
            &d.join("sess"),
        );
        let runs = |cmd: &str| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", &made, "/bin/sh", "-c", cmd])
                .current_dir(&d)
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        for allowed in [
            "echo > ws/a",
            "echo > secret/own/x",
            "test -d secret",
            "echo > sess/r.json",
            "echo > ws/sub/.git/x",
            "mkdir cache/lock && echo > cache/lock/x && rm cache/lock/x && rmdir cache/lock",
        ] {
            assert!(runs(allowed), "{allowed}");
        }
        // Outside the sandbox the same socket connects, so a refusal inside is the profile's:
        // `sock` stands for ssh-agent's, `secret/own/sock` for one the run serves in its TMPDIR.
        let _listener = std::os::unix::net::UnixListener::bind(d.join("sock")).unwrap();
        let _own = std::os::unix::net::UnixListener::bind(d.join("secret/own/sock")).unwrap();
        // A bareword handle: perl 5.34, macOS's, refuses `socket(my $s, …)`.
        let connect_to = |path: &str| {
            format!(
                "perl -MSocket -e 'socket(S, AF_UNIX, SOCK_STREAM, 0) \
                 && connect(S, pack_sockaddr_un(\"{path}\")) or exit 1'"
            )
        };
        let connect = connect_to("sock");
        let connect = connect.as_str();
        assert!(runs(&connect_to("secret/own/sock")));
        let free = |cmd: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", cmd])
                .current_dir(&d)
                .status()
                .unwrap()
                .success()
        };
        assert!(free(connect));
        let escaped = launchd_escapes(&d, &runs, &free);
        for denied in [
            connect,
            // Hidden, should it open after all.
            "open -g -j -a Calculator",
            // By what it prints: refused, osascript may still exit 0.
            "osascript -e 'tell application \"Finder\" to get name' | grep -qx Finder",
            "cat secret/s",
            "ls secret",
            "echo > outside/x",
            "echo > ws/.envrc",
            "echo > ws/.ENVRC",
            "echo > ws/sub/.git/hooks/pre-commit",
            "mv ws/sub/.git ws/sub/.gitx",
            "rm -f sess/r.json && rmdir sess",
            "mv secret/own secret/own2",
            "mv ws ws2",
        ] {
            assert!(!runs(denied), "{denied}");
        }
        assert_eq!(escaped, Vec::<&str>::new());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Which of launchd's ways to run something outside the sandbox `runs` reached, told by
    /// their effect as `free` sees it; everything they left in launchd is removed first.
    #[cfg(target_os = "macos")]
    fn launchd_escapes(
        d: &Path,
        runs: &dyn Fn(&str) -> bool,
        free: &dyn Fn(&str) -> bool,
    ) -> Vec<&'static str> {
        let label = format!("mothership-test-{}", std::process::id());
        let uid = std::process::Command::new("id").arg("-u").output().unwrap();
        let domain = format!("gui/{}", String::from_utf8_lossy(&uid.stdout).trim());
        // A job that only leaves a mark in `d`, for `kickstart` and `bootstrap`.
        let job = |name: &str, at_load: bool| {
            let plist = d.join(format!("{name}.plist"));
            std::fs::write(
                &plist,
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                     <key>Label</key><string>{label}.{name}</string>\
                     <key>ProgramArguments</key><array><string>/usr/bin/touch</string>\
                     <string>{}</string></array><key>RunAtLoad</key><{at_load}/></dict></plist>\n",
                    d.join(name).display()
                ),
            )
            .unwrap();
            plist.display().to_string()
        };
        let pause = || std::thread::sleep(std::time::Duration::from_secs(2));
        let mut escaped = Vec::new();

        runs(&format!(
            "launchctl submit -l {label}.submit -- /usr/bin/true"
        ));
        if free(&format!("launchctl list {label}.submit")) {
            escaped.push("launchctl submit");
        }
        assert!(free(&format!(
            "launchctl bootstrap {domain} {}",
            job("kick", false)
        )));
        runs(&format!("launchctl kickstart {domain}/{label}.kick"));
        pause();
        if d.join("kick").exists() {
            escaped.push("launchctl kickstart");
        }
        runs(&format!(
            "launchctl bootstrap {domain} {}",
            job("boot", true)
        ));
        pause();
        if free(&format!("launchctl print {domain}/{label}.boot >/dev/null")) {
            escaped.push("launchctl bootstrap");
        }
        let var = label.replace('-', "_");
        runs(&format!("launchctl setenv {var} escaped"));
        if free(&format!("test -n \"$(launchctl getenv {var})\"")) {
            escaped.push("launchctl setenv");
        }

        free(&format!("launchctl remove {label}.submit"));
        free(&format!("launchctl kickstart {domain}/{label}.kick"));
        pause();
        let kick_works = d.join("kick").exists();
        for name in ["kick", "boot"] {
            free(&format!("launchctl bootout {domain}/{label}.{name}"));
        }
        free(&format!("launchctl unsetenv {var}"));
        // Without it, a refused kickstart would say nothing.
        assert!(kick_works, "kickstart outside the sandbox left no mark");
        escaped
    }
}
