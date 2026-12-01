//! The `git` request: the rebase and the reset that move `.claude/` between versions the
//! default branch vouches for, which the agent's sandbox and every other run refuse to write.
//!
//! What lands in `.claude/` runs unconfined in the next Claude Code turn (its settings and
//! hooks), so it may come only from the default branch as `origin` serves it now:
//! - `origin` is read into a repository of mothership's own ([`Upstream`]), never through the
//!   clone, whose refs and objects the session can write;
//! - a reset is refused unless the pushed branch's `.claude` is the default branch's, or the
//!   workspace's as it is, so it can neither bring changes in nor roll a guard back; a rebase is
//!   refused when any commit it replays touches `.claude`;
//! - only a second, purely local run may write `.claude` (see [`super::git_run`]);
//! - afterwards, and again when the turn ends, `.claude/` must be as it was or as the target
//!   has it, or mothership rebuilds it from what it read from `origin`; when it cannot, the
//!   turn is stopped.

use super::{Host, claude_dir, clone, git_run, process, upstream::Upstream};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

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

/// A session's `git` runs: the repository they act on (`None` refuses them), what the last one
/// must leave in `.claude`, checked again when it is dropped with the turn's watch, and the
/// signal that stops the turn when `.claude` could not be rebuilt.
pub struct GitRuns {
    repo: Option<GitRepo>,
    last: Mutex<Option<claude_dir::Pending>>,
    pub(super) broken: Arc<Notify>,
}

impl GitRuns {
    pub fn new(repo: Option<GitRepo>) -> Self {
        Self {
            repo,
            last: Mutex::default(),
            broken: Arc::default(),
        }
    }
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
         `<id>.out.json` there. A rebase is refused when a commit on the branch touches \
         `.claude/`, a reset unless `origin/<current branch>` has the `.claude/` of \
         `origin/{base}` or of the worktree now; a person must do those. A rebase that stops on \
         a conflict answers with an error: resolve it in Bash and `git rebase --continue` as \
         usual.\n\n"
    )
}

/// What a request acts on, read from `origin` before anything runs.
struct Plan {
    clone_git: PathBuf,
    /// The branch the first run fetches: the default one for a rebase, the current for a reset.
    branch: String,
    base: String,
    target: String,
    /// The `.claude` the target has.
    files: claude_dir::Files,
}

impl Host {
    pub(super) async fn git(&self, dir: &Path, op: Op, log: &Path) -> Result<Value, String> {
        let plan = self.plan(op).await?;
        let args = [
            "-c".into(),
            git_run::prepare(op == Op::Rebase),
            "git".into(),
            plan.clone_git.display().to_string(),
            plan.branch.clone(),
            plan.base.clone(),
        ];
        let profile = self.profile(&self.settings, dir, None)?;
        let first = (self.confined(profile, dir, "/bin/sh", &args, None)).await?;
        let mut output = first.stdout;
        let status = if first.status.success() {
            self.local(op, plan, &mut output).await?
        } else {
            first.status
        };
        let tail = super::process::tail(&output, 20);
        let tail = match super::request::write_new(log, &output) {
            Ok(()) => format!("{tail}\n\nWhole output: {}", log.display()),
            Err(e) => format!("{tail}\n\nWhole output not kept: {e}"),
        };
        if status.success() {
            Ok(Value::String(tail))
        } else {
            Err(format!("`git {}` exited ({status}):\n{tail}", op.name()))
        }
    }

    async fn plan(&self, op: Op) -> Result<Plan, String> {
        let repo = (self.git.repo.as_ref())
            .ok_or("this session's workspace is not a worktree of a git repository")?;
        let clone_git = repo.clone.join(".git");
        let url = clone::origin(&clone_git, &self.env).await?;
        let up = Upstream::open(&self.run_root, &url, &repo.base, &self.env).await?;
        let base = up.commit(&format!("refs/heads/{}", repo.base)).await?;
        let (base_id, base_files) = up.claude(&base).await?;
        let (branch, target, files, same) = match op {
            Op::Rebase => (repo.base.clone(), base.clone(), base_files, true),
            Op::Reset => {
                let branch = clone::current_branch(&self.cwd)?;
                let target = up.fetch(&branch).await?;
                let (id, files) = up.claude(&target).await?;
                (branch, target, files, id == base_id)
            }
        };
        let keep = claude_dir::KEEP.iter();
        if let Some(name) = keep
            .into_iter()
            .find(|k| files.keys().any(|f| f.starts_with(k)))
        {
            return Err(format!(
                "`origin/{branch}` tracks `.claude/{name}`, which Claude Code keeps; a person \
                 must do this"
            ));
        }
        let before = claude_dir::snapshot(&self.cwd.join(".claude"));
        if before.contains_key(Path::new("")) {
            return Err(
                "`.claude` in the workspace is not a directory, or too large to check".into(),
            );
        }
        if !same && !claude_dir::holds(&before, &files) {
            return Err(format!(
                "refused: `origin/{branch}` has a `.claude/` other than `origin/{}`'s and the \
                 worktree's; a person must reset this worktree",
                repo.base
            ));
        }
        Ok(Plan {
            clone_git,
            branch,
            base,
            target,
            files,
        })
    }

    /// The second run, the only one that may write `.claude`; its output goes on `output`.
    async fn local(&self, op: Op, plan: Plan, output: &mut Vec<u8>) -> Result<ExitStatus, String> {
        let git = clone::real_git(&self.env).await?;
        let committer = clone::committer(&self.env, &plan.clone_git).await;
        let claude = self.cwd.join(".claude");
        if !claude.exists() {
            std::fs::create_dir(&claude).map_err(|e| format!("cannot make `.claude`: {e}"))?;
        }
        let dir = process::RunDir::create(&self.run_root).map_err(|e| e.to_string())?;
        let target = plan.target.as_str();
        let op_args: &[&str] = match op {
            Op::Rebase => &["rebase", target],
            Op::Reset => &["reset", "--hard", target],
        };
        let tmp = dir.0.join("tmp");
        let args = git_run::local(&git, &plan.clone_git, &self.cwd, &tmp, &committer, op_args);
        let mut sandbox = self.profile(&self.settings, &dir.0, None)?;
        git_run::reopen(&self.sandbox, &mut sandbox, &self.cwd);
        // Settled whatever the run did: when it ends, when its turn stops it midway, and again
        // when the turn ends.
        // Read only now: Claude Code may have rewritten its own files during the first run.
        let before = claude_dir::snapshot(&claude);
        let pending = claude_dir::Pending::new(claude, before, plan.files);
        let out = self
            .confined(sandbox, &dir.0, "/usr/bin/env", &args, None)
            .await;
        let settled = pending.settle();
        *self
            .git
            .last
            .lock()
            .expect("no run panics holding the last git run") = Some(pending);
        let differences = settled.inspect_err(|_| self.git.broken.notify_one())?;
        let out = out?;
        output.extend(out.stdout);
        if !differences.is_empty() {
            return Err(format!(
                "`.claude/` was neither as before nor as `origin/{}` has it, so mothership rebuilt \
                 it: {}.\n{}",
                plan.branch,
                differences.join(", "),
                super::process::tail(output, 20)
            ));
        }
        Ok(out.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_op() {
        let op = |v: Value| parse(&v);
        assert_eq!(op(serde_json::json!({"op": "rebase"})), Ok(Op::Rebase));
        assert_eq!(op(serde_json::json!({"op": "reset"})), Ok(Op::Reset));
        assert!(op(serde_json::json!({"op": "push"})).is_err());
        assert!(op(serde_json::json!({})).is_err());
    }
}
