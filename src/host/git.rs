//! The `git` request: the rebase and the reset that move `.claude/` between versions the
//! default branch vouches for, which the agent's sandbox and every other run refuse to write.
//!
//! What lands in `.claude/` runs unconfined in the next Claude Code turn (its settings and
//! hooks), so it may come only from the default branch's history as `origin` serves it:
//! - `origin` is read into a repository of mothership's own ([`Upstream`]), never through the
//!   clone, whose refs and objects the session can write;
//! - a reset is refused when the pushed branch changes `.claude/` from where it left the
//!   default branch, and a rebase when the commits it replays do;
//! - git runs confined, with `.claude` the one protected name it may write, no hooks, and the
//!   clone's own config rather than one the session's `.git` file could point it at;
//! - afterwards `.claude/` must be as it was or as the target has it, or mothership puts it
//!   back from what it read from `origin`.

use super::{Host, bwrap, claude_dir, process, seatbelt, upstream::Upstream};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Op {
    /// Rebase the current branch onto `origin`'s default branch.
    Rebase,
    /// `git reset --hard` to `origin`'s copy of the current branch.
    Reset,
}

impl Op {
    pub fn name(self) -> &'static str {
        match self {
            Op::Rebase => "rebase",
            Op::Reset => "reset",
        }
    }
}

/// The repository a session's worktree was cut from: its main clone and default branch.
#[derive(Debug, Clone)]
pub struct GitRepo {
    pub clone: PathBuf,
    pub base: String,
}

/// `{"kind": "git", "op": "rebase" | "reset"}`.
pub fn parse(value: &Value) -> Result<Op, String> {
    match value["op"].as_str() {
        Some("rebase") => Ok(Op::Rebase),
        Some("reset") => Ok(Op::Reset),
        _ => Err("`op` must be \"rebase\" or \"reset\"".into()),
    }
}

/// What the session's system prompt says about `git` requests.
pub fn prompt(base: &str) -> String {
    format!(
        "Your Bash sandbox cannot write `.claude/`, so `git rebase` and `git reset --hard` stop \
         halfway when the two sides differ there. Ask mothership for them instead: write \
         `{{\"kind\": \"git\", \"op\": \"rebase\"}}` (rebase the current branch onto \
         `origin/{base}`, fetched first) or `{{\"kind\": \"git\", \"op\": \"reset\"}}` (`git \
         reset --hard` to `origin/<current branch>`, fetched first) to a file in \
         `$MOTHERSHIP_RUNS` under a temporary name, rename it to `<id>.json`, and wait for \
         `<id>.out.json` there. Either is refused when the branch itself changes `.claude/`; a \
         person must do that one. A rebase that stops on a conflict answers with an error: \
         resolve it in Bash and `git rebase --continue` as usual.\n\n"
    )
}

/// What every run's shell starts with: git confined to the clone's own config (`$1`), without
/// hooks, as `g`.
const PREFIX: &str = "exec 2>&1\n\
    export GIT_DIR=\"$PWD/.git\" GIT_WORK_TREE=\"$PWD\" GIT_COMMON_DIR=\"$1\"\n\
    g() { git -c core.hooksPath=/dev/null \"$@\"; }\n\
    g fetch --no-tags origin \"refs/heads/$2\" || exit\n";
const REBASE: &str = "fork=$(g merge-base \"$3\" HEAD) || exit\n\
    g diff-tree --quiet \"$fork\" HEAD -- .claude\n\
    case $? in 0) ;; 1) echo 'Refused: commits on this branch change .claude/; a person must \
    rebase it.'; exit 3 ;; *) exit 1 ;; esac\n\
    g rebase \"$3\"\n";
const RESET: &str = "g reset --hard \"$3\"\n";

impl Host {
    pub(super) async fn git(&self, dir: &Path, op: Op, log: &Path) -> Result<Value, String> {
        let repo = (self.git.as_ref())
            .ok_or("this session's workspace is not a worktree of a git repository")?;
        let claude = self.cwd.join(".claude");
        if std::fs::symlink_metadata(&claude).is_ok_and(|m| !m.is_dir()) {
            return Err("`.claude` in the workspace is not a directory".into());
        }
        let clone_git = repo.clone.join(".git");
        let url = Upstream::origin(&clone_git, &self.env).await?;
        // Its own directory, which the run below cannot write.
        let own = process::RunDir::create(&self.run_root).map_err(|e| e.to_string())?;
        let up = Upstream::clone(&own.0, &url, &repo.base, &self.env).await?;
        let base = up.commit(&format!("refs/heads/{}", repo.base)).await?;
        let (branch, target, script) = match op {
            Op::Rebase => (repo.base.clone(), base.clone(), REBASE),
            Op::Reset => {
                let branch = current_branch(&self.cwd)?;
                let target = up.fetch(&branch).await?;
                if !up.unchanged(&base, &target).await? {
                    return Err(format!(
                        "refused: `origin/{branch}` changes `.claude/` from `{}`; a person \
                         must reset this worktree",
                        repo.base
                    ));
                }
                (branch, target, RESET)
            }
        };
        let expected = up.claude(&target).await?;
        let before = claude_dir::snapshot(&claude);
        let mut sandbox = self.profile(&self.settings, dir, None)?;
        reopen(&self.sandbox, &mut sandbox, &self.cwd);
        let args = [
            "-c".to_string(),
            format!("{PREFIX}{script}"),
            "git".into(),
            clone_git.display().to_string(),
            branch.clone(),
            target,
        ];
        // shortcut: on macOS a process that left the run's group (`setsid`) keeps writing `.claude`
        // after this check; nothing the session configures starts one, as git reads only the
        // clone's config and no hooks. Check again at the turn's end if a mode needs more.
        // Whatever the run did, even when it timed out or its turn stopped.
        let settle = claude_dir::Settle::new(&claude, &before, &expected);
        let out = self.confined(sandbox, dir, "/bin/sh", &args, None).await;
        let differences = (settle.now()).map_err(|e| format!("cannot put `.claude` back: {e}"))?;
        let out = out?;
        let output = super::process::tail(&out.stdout, 20);
        let output = match super::request::write_new(log, &out.stdout) {
            Ok(()) => format!("{output}\n\nWhole output: {}", log.display()),
            Err(e) => format!("{output}\n\nWhole output not kept: {e}"),
        };
        if !differences.is_empty() {
            return Err(format!(
                "`.claude/` was neither as before nor as `origin/{branch}` has it, so mothership \
                 put it back: {}.\n{output}",
                differences.join(", ")
            ));
        }
        if out.status.success() {
            Ok(Value::String(output))
        } else {
            Err(format!(
                "`git {}` exited ({}):\n{output}",
                op.name(),
                out.status
            ))
        }
    }
}

/// `argv` from [`super::confinement`] with the workspace's `.claude` writable as well.
fn reopen(sandbox: &str, argv: &mut Vec<String>, cwd: &Path) {
    if Path::new(sandbox).file_name() == Some("bwrap".as_ref()) {
        bwrap::reopen(argv, cwd);
    } else if let Some(profile) = argv.get_mut(2) {
        // Last, since Seatbelt takes the last rule that matches; under the workspace as written
        // and as resolved, never under `.claude` resolved, since a link there could point anywhere.
        let filters: Vec<String> = (seatbelt::resolved(cwd).iter())
            .map(|w| {
                format!(
                    "(subpath {})",
                    seatbelt::quote(&w.join(".claude").to_string_lossy())
                )
            })
            .collect();
        profile.push_str(&["(allow file-write* ", &filters.join(" "), ")\n"].concat());
    }
}

/// The branch the worktree is on, from its `HEAD`: the session can write both files, so the name
/// only picks what to fetch from `origin`, and must be a plain branch name.
fn current_branch(cwd: &Path) -> Result<String, String> {
    let read =
        |p: &Path| super::request::read_plain(p).map_err(|e| format!("{}: {e}", p.display()));
    let gitfile = read(&cwd.join(".git"))?;
    let git_dir = gitfile
        .strip_prefix("gitdir:")
        .ok_or("`.git` is not a git file")?;
    let head = read(&cwd.join(git_dir.trim()).join("HEAD"))?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .filter(|b| branch_name(b))
        .map(String::from)
        .ok_or_else(|| "the worktree is not on a branch".into())
}

/// Letters, digits and `-_./`, as git allows them in a branch, and nothing a refspec reads.
fn branch_name(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 200
        && !b.starts_with(['-', '.', '/'])
        && !b.ends_with(['.', '/'])
        && !b.contains("..")
        && !b.contains("//")
        && !b.contains("/.")
        && (b.chars()).all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_plain_branch_names() {
        for good in ["main", "sh-415", "nate/sh-415.2", "a_b"] {
            assert!(branch_name(good), "{good}");
        }
        for bad in [
            "", "-x", ".x", "/x", "x/", "x.", "a..b", "a//b", "a/.b", "a:b", "+a", "a b", "a*",
            "a^", "a~1", "a@{0}",
        ] {
            assert!(!branch_name(bad), "{bad}");
        }
    }

    #[test]
    fn opens_claude_for_this_request_only() {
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
            format!("{profile}(allow file-write* (subpath \"/w/ws/.claude\"))\n")
        );

        let d = std::env::temp_dir().join(format!("mothership-git-{}", std::process::id()));
        std::fs::create_dir_all(d.join("ws/.claude")).unwrap();
        let ws = std::fs::canonicalize(d.join("ws")).unwrap();
        let claude = ws.join(".claude").display().to_string();
        let mut argv: Vec<String> = ["--ro-bind", &claude, &claude, "--"]
            .map(String::from)
            .to_vec();
        reopen("/usr/bin/bwrap", &mut argv, &ws);
        assert_eq!(
            argv,
            [
                "--ro-bind",
                &claude,
                &claude,
                "--bind",
                &claude,
                &claude,
                "--"
            ]
        );
        std::fs::remove_dir_all(&d).unwrap();
        // With no `.claude`, nothing is mounted: a link there would be followed.
        let mut argv = vec!["--".to_string()];
        reopen("/usr/bin/bwrap", &mut argv, &ws);
        assert_eq!(argv, ["--"]);
    }

    #[test]
    fn parses_an_op() {
        let op = |v: Value| parse(&v);
        assert_eq!(op(serde_json::json!({"op": "rebase"})), Ok(Op::Rebase));
        assert_eq!(op(serde_json::json!({"op": "reset"})), Ok(Op::Reset));
        assert!(op(serde_json::json!({"op": "push"})).is_err());
        assert!(op(serde_json::json!({})).is_err());
    }
}
