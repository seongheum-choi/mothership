//! The `git` request: the operations that move `.claude/` between versions the
//! default branch vouches for, which the agent's sandbox and every other run refuse to write.
//!
//! What lands in `.claude/` runs unconfined in the next Claude Code turn (its settings and
//! hooks), so it may come only from the default branch as `origin` serves it now:
//! - `origin` is read into a repository of mothership's own ([`Upstream`]), never through the
//!   clone, whose refs and objects the session can write;
//! - a target is refused unless the pushed branch's `.claude` is the default branch's, or the
//!   workspace's as it is, so it can neither bring changes in nor roll a guard back; a rebase is
//!   refused when any commit it replays touches `.claude`;
//! - only a second, purely local run may write `.claude` (see [`run`]);
//! - afterwards, and again when the turn ends, `.claude/` must be as it was or as the target
//!   has it, or mothership rebuilds it from what it read from `origin`; when it cannot, the
//!   turn is stopped.

mod claude_dir;
mod clone;
mod link;
mod mise;
mod op;
mod rebuild;
mod run;
mod state;
mod upstream;

pub use link::check_new_worktree;
pub use mise::MiseInstall;
pub use op::{Op, parse, prompt};
pub use state::{GitRuns, broken_marker, refuse_broken};

use super::{Host, process};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::ExitStatus,
};
use upstream::Upstream;

/// What a request acts on, read from `origin` before anything runs.
struct Plan {
    clone_git: PathBuf,
    branch: String,
    target: String,
    /// The `.claude` the target has.
    files: rebuild::Files,
}

impl Host {
    pub(super) async fn git(&self, dir: &Path, op: &Op, log: &Path) -> Result<Value, String> {
        self.git.begin();
        refuse_broken(&self.git.marker).inspect_err(|_| self.git.broken.notify_one())?;
        let plan = self.plan(op).await?;
        let args = [
            "-c".into(),
            run::prepare(op),
            "git".into(),
            plan.clone_git.display().to_string(),
            plan.branch.clone(),
            plan.target.clone(),
        ];
        let profile = self.profile(&self.settings, dir, None)?;
        let first = (self.confined(profile, dir, "/bin/sh", &args, None)).await?;
        let mut output = first.stdout;
        let (status, updated) = if first.status.success() {
            self.local(op, plan, &mut output).await?
        } else {
            (first.status, None)
        };
        let log_note = match super::files::write_new(log, &output) {
            Ok(()) => format!("Whole output: {}", log.display()),
            Err(e) => format!("Whole output not kept: {e}"),
        };
        // Move the entire report ahead of the line limit, leaving the log in Git's order.
        let report = updated.map_or_else(String::new, |range| {
            let report = String::from_utf8_lossy(&output[range.clone()]).into_owned();
            output.drain(range);
            format!("{report}\n")
        });
        let tail = process::tail(&output, 20);
        if status.success() {
            let note = run::success_note(op, &tail);
            Ok(Value::String(format!("{report}{note}{tail}\n\n{log_note}")))
        } else {
            Err(format!(
                "{report}`git {}` exited ({status}):\n{tail}\n\n{log_note}",
                op.name()
            ))
        }
    }

    async fn plan(&self, op: &Op) -> Result<Plan, String> {
        let repo = (self.git.repo.as_ref())
            .ok_or("this session's workspace is not a worktree of a git repository")?;
        let clone_git = repo.clone.join(".git");
        let url = clone::origin(&clone_git, &self.env).await?;
        let up = Upstream::open(&self.run_root, &url, &repo.base, &self.env).await?;
        let base = up.commit(&format!("refs/heads/{}", repo.base)).await?;
        if let Some(mise) = &self.mise {
            mise.start();
        }
        let (base_id, base_files) = up.claude(&base).await?;
        let branch = match op {
            Op::Rebase { base, .. } => base.as_ref().unwrap_or(&repo.base).clone(),
            Op::Reset {} => clone::current_branch(&self.cwd)?,
            Op::Switch { branch } => branch.clone(),
        };
        let (target, files, same) = if branch == repo.base {
            (base, base_files, true)
        } else {
            let target = up.fetch(&branch).await?;
            let (id, files) = up.claude(&target).await?;
            (target, files, id == base_id)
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
                 worktree's; a person must do this",
                repo.base
            ));
        }
        Ok(Plan {
            clone_git,
            branch,
            target,
            files,
        })
    }

    /// The second run, the only one that may write `.claude`; its output goes on `output`.
    async fn local(
        &self,
        op: &Op,
        plan: Plan,
        output: &mut Vec<u8>,
    ) -> Result<(ExitStatus, Option<std::ops::Range<usize>>), String> {
        let git = clone::real_git(&self.env).await?;
        let committer = clone::committer(&self.env, &plan.clone_git).await;
        let claude = self.cwd.join(".claude");
        if !claude.exists() {
            std::fs::create_dir(&claude).map_err(|e| format!("cannot make `.claude`: {e}"))?;
        }
        let dir = process::RunDir::create(&self.run_root).map_err(|e| e.to_string())?;
        let target = plan.target.as_str();
        let op_args: &[&str] = match op {
            Op::Rebase {
                update_refs: true, ..
            } => &["rebase", "--update-refs", target],
            Op::Rebase { .. } => &["rebase", target],
            Op::Switch { branch } => &["switch", "--no-guess", "--", branch],
            Op::Reset {} => &["reset", "--hard", target],
        };
        let tmp = dir.0.join("tmp");
        let args = run::local(&git, &plan.clone_git, &self.cwd, &tmp, &committer, op_args);
        let mut sandbox = self.profile(&self.settings, &dir.0, None)?;
        run::reopen(&self.sandbox, &mut sandbox, &self.cwd);
        // Settled whatever the run did: when it ends, when its turn stops it midway, and again
        // before the next run and when the turn ends. Read only now: Claude Code may have rewritten its own files during the first run.
        let before = claude_dir::snapshot(&claude);
        let marker = self.git.marker.clone();
        let pending = claude_dir::Pending::new(claude, before, plan.files, marker);
        let out = self
            .confined(sandbox, &dir.0, "/usr/bin/env", &args, None)
            .await;
        let settled = pending.settle();
        self.git.finish(pending);
        let differences = settled.inspect_err(|_| self.git.broken.notify_one())?;
        let out = out?;
        output.extend(out.stdout);
        let updated = match op {
            Op::Rebase {
                update_refs: true, ..
            } => run::updated_refs(&out.stderr)
                .map(|range| output.len() + range.start..output.len() + range.end),
            _ => None,
        };
        output.extend(out.stderr);
        if !differences.is_empty() {
            return Err(format!(
                "`.claude/` was neither as before nor as `origin/{}` has it, so mothership rebuilt \
                 it: {}.\n{}",
                plan.branch,
                differences.join(", "),
                super::process::tail(output, 20)
            ));
        }
        Ok((out.status, updated))
    }
}
