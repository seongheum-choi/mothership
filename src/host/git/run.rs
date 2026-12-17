//! What the two runs of a `git` request get. The first, under the session's own rules, fetches
//! and checks. The second is the only one that may write `.claude`, and it is purely local: it
//! gets no network, hooks, maintenance, submodules or LFS, no git configuration but the
//! clone's own, no environment but the few variables named here, and on macOS no way to start a
//! process at all. Whatever git starts would run with `.claude` writable, and on macOS it could
//! leave the run's process group and outlive the check.

use super::{Op, claude_dir::KEEP};
use crate::host::{bwrap, seatbelt};
use std::path::{Path, PathBuf};

/// `-c` settings for every git either run starts, so nothing the session configures starts a
/// process. A filter or merge driver the clone's own config defines, other than LFS, is not
/// known by name and still runs on Linux for a path the branch's attributes give it (on macOS
/// the second run cannot start it); what it writes in `.claude` is held by the rebuild.
const SETTINGS: [&str; 11] = [
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "rebase.updateRefs=false",
    "maintenance.auto=false",
    "gc.auto=0",
    "submodule.recurse=false",
    "fetch.recurseSubmodules=false",
    "filter.lfs.process=",
    "filter.lfs.smudge=",
    "filter.lfs.clean=",
    "filter.lfs.required=false",
];

/// The first run's shell: `$1` the clone's `.git`, `$2` the branch to fetch, `$3` its
/// pinned commit; for a rebase, refused when any commit it replays touches `.claude`, in any
/// letter case. The refusal is only advisory: it runs with the session's environment on objects
/// the session can write, so it spares an honest branch a rebuild, and the rebuild after the
/// second run is what holds `.claude`.
pub(super) fn prepare(op: &Op) -> String {
    let settings: String = SETTINGS
        .iter()
        .map(|s| [" -c '", s, "'"].concat())
        .collect();
    let mut script = format!(
        "exec 2>&1\n\
         export GIT_DIR=\"$PWD/.git\" GIT_WORK_TREE=\"$PWD\" GIT_COMMON_DIR=\"$1\" \
         GIT_NO_REPLACE_OBJECTS=1 GIT_LFS_SKIP_SMUDGE=1\n\
         g() {{ git{settings} \"$@\"; }}\n\
         g fetch --no-tags --no-recurse-submodules origin \"refs/heads/$2\" || exit\n"
    );
    if matches!(op, Op::Switch { .. }) {
        // Keep local work, including unpushed amendments. Never reset an existing branch.
        script.push_str(
            r#"if g show-ref --verify --quiet "refs/heads/$2"; then
    g diff-tree --quiet -r --no-ext-diff "$3" "refs/heads/$2" -- ':(icase).claude' || {
        echo 'Refused: local and pushed branches differ under .claude/.'
        exit 3
    }
else
    g branch --no-track "$2" "$3" || exit
fi
"#,
        );
    }
    if matches!(op, Op::Rebase { .. }) {
        script.push_str(
            "fork=$(g merge-base \"$3\" HEAD) || exit\n\
             touched=$(g rev-list --full-history \"$fork..HEAD\" -- ':(icase).claude') || exit\n\
             if [ -n \"$touched\" ]; then echo 'Refused: commits on this branch change \
             .claude/; a person must rebase it.'; exit 3; fi\n",
        );
    }
    script
}

/// The second run's command line: `git` (the real binary, not a shim that starts it) with
/// `op`, through `env -i` so nothing of the run's environment reaches it but `committer`.
pub(super) fn local(
    git: &Path,
    clone_git: &Path,
    cwd: &Path,
    tmp: &Path,
    committer: &[(String, String)],
    op: &[&str],
) -> Vec<String> {
    let var = |k: &str, v: &Path| format!("{k}={}", v.display());
    let mut args = vec![
        "-i".to_string(),
        "PATH=/usr/bin:/bin".into(),
        var("HOME", tmp),
        var("TMPDIR", tmp),
        var("GIT_DIR", &cwd.join(".git")),
        var("GIT_WORK_TREE", cwd),
        var("GIT_COMMON_DIR", clone_git),
        "GIT_CONFIG_NOSYSTEM=1".into(),
        "GIT_CONFIG_GLOBAL=/dev/null".into(),
        "GIT_NO_REPLACE_OBJECTS=1".into(),
        "GIT_LFS_SKIP_SMUDGE=1".into(),
        "GIT_TERMINAL_PROMPT=0".into(),
    ];
    args.extend(committer.iter().map(|(k, v)| format!("{k}={v}")));
    args.push(git.display().to_string());
    for s in SETTINGS.iter().chain(&["protocol.allow=never"]) {
        args.extend(["-c".to_string(), (*s).to_string()]);
    }
    args.extend(op.iter().map(ToString::to_string));
    args
}

/// Git writes its update report to stderr, one tab-indented ref per line. Keep byte
/// offsets so even non-UTF-8 output elsewhere in the log stays intact.
pub(super) fn updated_refs(stderr: &[u8]) -> Option<std::ops::Range<usize>> {
    let mut lines = stderr.split_inclusive(|b| *b == b'\n');
    let mut start = 0;
    while let Some(line) = lines.next() {
        if line.starts_with(b"Updated the following refs") {
            let refs = lines.take_while(|l| l.starts_with(b"\trefs/"));
            let len: usize = refs.map(<[u8]>::len).sum();
            return (len > 0).then_some(start..start + line.len() + len);
        }
        start += line.len();
    }
    None
}

/// Seatbelt denies the child Git starts to copy notes at the end of a rebase.
/// Progress may precede the diagnostic on the same line after a carriage return.
pub(super) fn success_note(op: &Op, tail: &str) -> &'static str {
    const DENIED: &str = "error: cannot fork() for notes: Operation not permitted";
    if matches!(op, Op::Rebase { .. }) && tail.split(['\r', '\n']).any(|line| line == DENIED) {
        "Rebase succeeded. The sandbox blocked Git from copying notes to the rewritten commits.\n\n"
    } else {
        ""
    }
}

/// `argv` from [`crate::host::confinement`] with the workspace's `.claude` writable as well, but for
/// [`KEEP`]; on macOS, with no process started either.
pub(super) fn reopen(sandbox: &str, argv: &mut Vec<String>, cwd: &Path) {
    if crate::host::is_bwrap(sandbox) {
        bwrap::reopen(argv, cwd, &KEEP);
    } else if let Some(profile) = argv.get_mut(2) {
        // Last, since Seatbelt takes the last rule that matches; under the workspace as written
        // and as resolved, never under `.claude` resolved, since a link there could point anywhere.
        let claude: Vec<PathBuf> = (seatbelt::resolved(cwd).iter())
            .map(|w| w.join(".claude"))
            .collect();
        let filters = |kind: &str, under: &[&str]| -> String {
            let at = |c: &PathBuf, u: &str| if u.is_empty() { c.clone() } else { c.join(u) };
            let paths = claude
                .iter()
                .flat_map(|c| under.iter().map(move |u| at(c, u)));
            let quoted =
                paths.map(|p| format!("({kind} {})", seatbelt::quote(&p.to_string_lossy())));
            quoted.collect::<Vec<_>>().join(" ")
        };
        for rule in [
            format!("(allow file-write* {})\n", filters("subpath", &[""])),
            // `.claude` itself stays, so what Claude Code keeps there cannot be moved away.
            format!(
                "(deny file-write* {} {})\n",
                filters("literal", &[""]),
                filters("subpath", &KEEP)
            ),
            "(deny process-fork)\n".into(),
        ] {
            profile.push_str(&rule);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn explains_only_the_notes_error_on_successful_rebases() {
        let tail = "Rebasing (2/2)\rerror: cannot fork() for notes: Operation not permitted\n";
        for update_refs in [false, true] {
            let op = Op::Rebase {
                base: None,
                update_refs,
            };
            assert!(success_note(&op, tail).starts_with("Rebase succeeded."));
            assert_eq!(
                success_note(
                    &op,
                    "error: cannot fork() for hooks: Operation not permitted"
                ),
                ""
            );
            assert_eq!(success_note(&op, "Successfully rebased."), "");
        }
        assert_eq!(success_note(&Op::Reset {}, tail), "");
    }

    #[test]
    fn finds_the_entire_update_report_before_truncation() {
        let header = "Updated the following refs with --update-refs:\n";
        let report = format!("{header}{}", "\trefs/heads/topic\n".repeat(25));
        let stderr = format!("progress\n{report}warning\n");
        let range = updated_refs(stderr.as_bytes()).unwrap();
        assert_eq!(&stderr[range], report);
        assert_eq!(updated_refs(header.as_bytes()), None);
        assert_eq!(updated_refs(b"no updates\n"), None);
    }

    #[test]
    fn opens_claude_for_this_run_only() {
        let ws = Path::new("/w/ws");
        let profile = seatbelt::profile(
            &Value::Null,
            &[ws.into()],
            &[],
            "/r".as_ref(),
            "/s".as_ref(),
        );
        assert!(!profile.contains("/w/ws/.claude"), "{profile}");
        let mut argv = vec!["/usr/bin/sandbox-exec".into(), "-p".into(), profile.clone()];
        reopen("/usr/bin/sandbox-exec", &mut argv, ws);
        assert_eq!(
            argv[2],
            format!(
                "{profile}(allow file-write* (subpath \"/w/ws/.claude\"))\n\
                 (deny file-write* (literal \"/w/ws/.claude\") (subpath \"/w/ws/.claude/.cc-writes\") \
                 (subpath \"/w/ws/.claude/settings.local.json\") (subpath \"/w/ws/.claude/worktrees\"))\n\
                 (deny process-fork)\n"
            )
        );

        let d = std::env::temp_dir().join(format!("mothership-gr-{}", std::process::id()));
        std::fs::create_dir_all(d.join("ws/.claude/worktrees")).unwrap();
        std::os::unix::fs::symlink("/etc", d.join("ws/.claude/.cc-writes")).unwrap();
        let ws = std::fs::canonicalize(d.join("ws")).unwrap();
        let p = |rel: &str| ws.join(rel).display().to_string();
        let mut argv: Vec<String> =
            vec!["--ro-bind".into(), p(".claude"), p(".claude"), "--".into()];
        reopen("/usr/bin/bwrap", &mut argv, &ws);
        let (c, w) = (p(".claude"), p(".claude/worktrees"));
        assert_eq!(
            argv,
            [
                "--ro-bind",
                &c,
                &c,
                "--bind",
                &c,
                &c,
                "--ro-bind",
                &w,
                &w,
                "--"
            ]
        );
        std::fs::remove_dir_all(&d).unwrap();
        // With no `.claude`, nothing is mounted: a link there would be followed.
        let mut argv = vec!["--".to_string()];
        reopen("/usr/bin/bwrap", &mut argv, &ws);
        assert_eq!(argv, ["--"]);
    }

    /// What a review found a run could start, set up in a repository's own config,
    /// its hooks and its attributes: the second run starts none of it.
    #[tokio::test]
    async fn the_local_run_starts_nothing_the_repository_configures() {
        let d = std::env::temp_dir().join(format!("mothership-gl-{}", std::process::id()));
        let repo = d.join("repo");
        std::fs::create_dir_all(repo.join(".git/hooks")).ok();
        let sh = |cmd: &str| {
            // Only the config this test sets: a runner's own (git-lfs's filter) would run here.
            let ok = std::process::Command::new("sh")
                .args(["-c", cmd])
                .current_dir(&repo)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("HOME", &d)
                .status();
            assert!(ok.unwrap().success(), "{cmd}");
        };
        sh("git init -q -b main . && git config user.name t && git config user.email t@t");
        sh(
            "echo '* filter=lfs' > .gitattributes && echo a > a && git add . && git commit -qm a && \
            echo b > a && git commit -qam b",
        );
        // Set up only now, so the commits above start none of it.
        let mark = |name: &str| format!("touch {}", d.join(name).display());
        for (key, value) in [
            ("core.fsmonitor", mark("fsmonitor")),
            ("core.sshCommand", mark("ssh")),
            ("filter.lfs.smudge", mark("lfs")),
            ("filter.lfs.process", mark("lfs")),
            ("filter.lfs.required", "true".into()),
            ("gc.auto", "1".into()),
            ("maintenance.auto", "true".into()),
        ] {
            sh(&format!("git config '{key}' '{value}'"));
        }
        let hook = repo.join(".git/hooks/post-checkout");
        std::fs::write(&hook, format!("#!/bin/sh\n{}\n", mark("hook"))).unwrap();
        sh("chmod +x .git/hooks/post-checkout");
        let loose = || {
            std::fs::read_dir(repo.join(".git/objects"))
                .unwrap()
                .count()
        };
        let before = loose();

        let env: Vec<(String, String)> = std::env::vars().collect();
        let git = super::super::clone::real_git(&env).await.unwrap();
        let tmp = d.join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let args = local(
            &git,
            &repo.join(".git"),
            &repo,
            &tmp,
            &[],
            &["reset", "--hard", "HEAD~1"],
        );
        let out = std::process::Command::new("/usr/bin/env")
            .args(&args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(std::fs::read_to_string(repo.join("a")).unwrap(), "a\n");
        for name in ["fsmonitor", "ssh", "lfs", "hook"] {
            assert!(!d.join(name).exists(), "{name} ran");
        }
        assert_eq!(
            loose(),
            before,
            "no gc or maintenance packed the loose objects"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }
}
