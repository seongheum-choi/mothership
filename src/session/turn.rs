//! One conversation's worker: runs agent turns back to back and feeds prompts that arrive
//! mid-turn into the running agent.

use super::{Msg, Outcome, Registry, Surface, Update, process::Ended, relay::ProgressTail};
use crate::{
    agent::{Launch, limit},
    host,
    instance::Instance,
    shared::Runner,
};
use anyhow::Result;
use std::{sync::Arc, time::Instant};
use tokio::sync::mpsc;

pub(super) async fn worker<S: Surface>(
    reg: Arc<Registry<S>>,
    key: String,
    mut rx: mpsc::UnboundedReceiver<Msg<S::Ticket>>,
) {
    let mut queued: Vec<(String, S::Ticket)> = Vec::new();
    loop {
        if queued.is_empty() {
            let msg = {
                let mut live = reg.live();
                if let Ok(msg) = rx.try_recv() {
                    msg
                } else {
                    live.remove(&key);
                    reg.activity_map().remove(&key);
                    return;
                }
            };
            match msg {
                Msg::Prompt { text, ticket } => queued.push((text, ticket)),
                Msg::Stop(note) => {
                    reg.surface
                        .finish(&key, Vec::new(), Outcome::Stopped(note))
                        .await;
                    continue;
                }
            }
        }
        let texts: Vec<&str> = queued.iter().map(|(text, _)| text.as_str()).collect();
        let text = texts.join("\n\n");
        if reg.held(&key, &text) {
            queued.clear();
            continue;
        }
        let mut tickets: Vec<S::Ticket> = std::mem::take(&mut queued)
            .into_iter()
            .map(|(_, ticket)| ticket)
            .collect();
        let turn = Turn {
            instance: &reg.instance,
            reg: &reg,
            key: &key,
            started: Instant::now(),
        };
        if let Err(e) = turn.run(&text, &mut tickets, &mut rx, &mut queued).await {
            turn.finish(tickets, Outcome::Failed(format!("{e:#}")))
                .await;
        }
    }
}

pub(super) struct Turn<'a, S: Surface> {
    pub(super) instance: &'a Instance,
    pub(super) reg: &'a Registry<S>,
    pub(super) key: &'a str,
    pub(super) started: Instant,
}

impl<S: Surface> Turn<'_, S> {
    /// Runs one agent process; `tickets` and `queued` work as in [`Self::drive`].
    async fn run(
        &self,
        prompt: &str,
        tickets: &mut Vec<S::Ticket>,
        rx: &mut mpsc::UnboundedReceiver<Msg<S::Ticket>>,
        queued: &mut Vec<(String, S::Ticket)>,
    ) -> Result<()> {
        let (instance, surface, key) = (self.instance, &self.reg.surface, self.key);
        self.reg.started(key);
        surface.update(key, Update::Working).await;
        let mut launch = self.launch().await?;
        let _workspace = match instance.lock_workspace(&launch.cwd).await {
            guard if launch.cwd.exists() => guard,
            guard => {
                // A closed issue's cleanup removed the worktree while this turn waited for it.
                drop(guard);
                launch = self.launch().await?;
                instance.lock_workspace(&launch.cwd).await
            }
        };
        let workspace = launch
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        self.reg.note(key, |a| a.workspace = workspace);
        self.log_start(&launch);
        if let Some(text) = launch.note.take() {
            surface.update(key, Update::thought(text)).await;
        }
        if let Some(user) = &instance.github_user
            && let Some(token) = crate::github::user_token::for_turn(user).await
        {
            crate::github::user_token::set_gh_token(&mut launch.env, token);
        }
        let (mut progress, mut host) = prepare(instance, key, &mut launch)?;
        let driven = tokio::select! {
            driven = self.drive_all(launch, prompt, tickets, rx, queued, &mut progress) => driven,
            () = host.broken() => Err(anyhow::anyhow!(
                "stopped: a `git` run left `.claude/` as nobody wanted, and it could not be rebuilt"
            )),
        };
        // Before the workspace lock goes: a run still going would overlap the next turn.
        host.stop().await;
        driven
    }

    /// The surface's place for the next turn, with what every agent gets.
    async fn launch(&self) -> Result<Launch> {
        let place = self.reg.surface.place(self.key).await?;
        self.instance.launch(self.key, place)
    }

    /// Runs `launch`, and once more on Codex with every prompt it was given when Claude Code
    /// ended it on its usage limit.
    async fn drive_all(
        &self,
        launch: Launch,
        prompt: &str,
        tickets: &mut Vec<S::Ticket>,
        rx: &mut mpsc::UnboundedReceiver<Msg<S::Ticket>>,
        queued: &mut Vec<(String, S::Ticket)>,
        progress: &mut ProgressTail,
    ) -> Result<()> {
        let (instance, surface, key) = (self.instance, &self.reg.surface, self.key);
        let retry = (launch.runner == Runner::Claude).then(|| launch.clone());
        let mut prompt = prompt.to_string();
        let ended = self
            .drive(launch, &mut prompt, tickets, rx, queued, progress)
            .await?;
        if let (Ended::Limited { resets_at }, Some(mut launch)) = (ended, retry) {
            let text = limit::switched(resets_at);
            tracing::warn!("[{key}] {text}");
            surface.update(key, Update::thought(text)).await;
            launch.runner = Runner::Codex;
            launch.resume = instance.store.read(|s| {
                let rec = s.sessions.get(key);
                rec.and_then(|r| r.resume(Runner::Codex))
            });
            self.drive(launch, &mut prompt, tickets, rx, queued, progress)
                .await?;
        }
        Ok(())
    }
}

/// The session's directory for this turn: its progress file, its temporary directory (`TMPDIR`
/// and `CLAUDE_CODE_TMPDIR`, so no session reads another's temporary files) and the runs it may
/// ask for, named to the agent in `launch`'s environment, with a [`host::Watch`] serving those
/// runs.
fn prepare(
    instance: &Instance,
    key: &str,
    launch: &mut Launch,
) -> Result<(ProgressTail, host::Watch)> {
    let dir = instance.cfg.session_dir(key);
    if std::fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
        // The progress file of the layout before session directories.
        std::fs::remove_file(&dir)?;
    }
    let marker = host::broken_marker(&instance.cfg.home, &launch.cwd);
    host::refuse_broken(&marker).map_err(anyhow::Error::msg)?;
    let tmp = instance.tmp.create(key)?;
    // After `AGENT_ENV`, so a shared `TMPDIR` from `.env` is overridden.
    for var in ["TMPDIR", "CLAUDE_CODE_TMPDIR"] {
        launch.env.push((var.into(), tmp.display().to_string()));
    }
    let progress = ProgressTail::create(dir.join("progress.log"))?;
    launch.env.push((
        "MOTHERSHIP_PROGRESS_FILE".into(),
        progress.path.display().to_string(),
    ));
    if instance.cfg.agent.host_sandbox.is_some() {
        launch
            .env
            .push(("MOTHERSHIP_RUNS".into(), dir.display().to_string()));
    }
    let host = host::Host {
        runs: dir,
        run_root: host::run_root(&instance.cfg.home),
        progress: progress.handle()?,
        cwd: launch.cwd.clone(),
        env: host::env(&launch.settings, &launch.env),
        settings: launch.settings.clone(),
        codex_settings: launch.host_settings.clone(),
        commands: launch.commands.clone(),
        sandbox_image: launch.sandbox_image.clone(),
        sandbox_limits: launch.sandbox_limits.clone(),
        mise: (launch.git.as_ref())
            .and_then(|g| crate::repos::owning(&instance.repos(), &g.clone).cloned())
            .and_then(|repo| {
                let (cfg, bin) = (&instance.cfg, &instance.cfg.agent.mise_bin);
                let git_env = crate::config::git_credentials::git_env(cfg.gerrit.as_ref());
                host::MiseInstall::of(&cfg.home, bin, git_env, &instance.store, &repo)
            }),
        git: host::GitRuns::new(launch.git.clone(), marker),
        container_runtime: Arc::clone(&instance.container_runtime),
        codex: instance
            .codex_bin()
            .unwrap_or_else(|| instance.cfg.agent.codex_bin.clone().into()),
        codex_home: host::CodexHome::of(&instance.cfg, key),
        // Without one, a request still gets an answer: the error that the sandbox cannot start.
        sandbox: instance.cfg.agent.host_sandbox.clone().unwrap_or_default(),
    };
    Ok((progress, host::watch(key.to_string(), host)))
}
