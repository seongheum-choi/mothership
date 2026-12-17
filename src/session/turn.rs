//! One conversation's worker: runs agent turns back to back and feeds prompts that arrive
//! mid-turn into the running agent.

use super::{Msg, Outcome, Registry, Surface, Turn, Update, process::Ended, relay::ProgressTail};
use crate::{
    agent::{
        Launch,
        limit::{self, Next},
    },
    host,
    instance::Instance,
    shared::Runner,
};
use anyhow::Result;
use std::{sync::Arc, time::Instant};
use tokio::sync::mpsc;

impl<S: Surface> Registry<S> {
    /// Runs `key`'s turns, one after another, until no prompt is left.
    pub(super) async fn work(
        self: Arc<Self>,
        key: String,
        mut rx: mpsc::UnboundedReceiver<Msg<S::Ticket>>,
    ) {
        let reg = self;
        let mut queued: Vec<(String, S::Ticket)> = Vec::new();
        loop {
            if queued.is_empty() {
                let msg = {
                    let mut live = reg.live();
                    if let Ok(msg) = rx.try_recv() {
                        msg
                    } else {
                        live.remove(&key);
                        reg.activity.map().remove(&key);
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
                surface: &*reg.surface,
                instance: &reg.instance,
                activities: &reg.activity,
                key: &key,
                started: Instant::now(),
            };
            if let Err(e) = turn.run(&text, &mut tickets, &mut rx, &mut queued).await {
                turn.finish(tickets, Outcome::Failed(format!("{e:#}")))
                    .await;
            }
        }
    }
}

impl<S: Surface> Turn<'_, S> {
    /// Runs one turn; `tickets` and `queued` work as in [`Self::drive`].
    async fn run(
        &self,
        prompt: &str,
        tickets: &mut Vec<S::Ticket>,
        rx: &mut mpsc::UnboundedReceiver<Msg<S::Ticket>>,
        queued: &mut Vec<(String, S::Ticket)>,
    ) -> Result<()> {
        let (instance, surface, key) = (self.instance, &self.surface, self.key);
        self.activities.started(key);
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
        self.activities.note(key, |a| a.workspace = workspace);
        self.select_account(&mut launch);
        self.log_start(&launch);
        if let Some(text) = launch.note.take() {
            surface.update(key, Update::thought(text)).await;
        }
        let _gerrit = instance.set_turn_env(key, &mut launch).await;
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
        let place = self.surface.place(self.key).await?;
        place.launch(self.instance, self.key)
    }

    /// Check after taking the workspace lock. Another turn may have hit a limit while we waited.
    fn select_account(&self, launch: &mut Launch) {
        if launch.runner != Runner::Claude {
            return;
        }
        let limits = self.instance.claude_limits();
        let text = match limits.select(&[], launch.pinned, self.instance.codex_installed()) {
            Next::Claude(index) => {
                self.instance.use_account(launch, index);
                if index == 0 {
                    return;
                }
                limit::running_on_account(index)
            }
            Next::Codex => {
                self.move_to_codex(launch);
                limits.still_limited()
            }
            Next::Pinned | Next::Failed => unreachable!("only retries can fail account selection"),
        };
        launch.note = Some(match launch.note.take() {
            Some(note) => format!("{text}\n\n{note}"),
            None => text,
        });
    }

    fn move_to_codex(&self, launch: &mut Launch) {
        launch.runner = Runner::Codex;
        launch.resume = self
            .instance
            .session(self.key)
            .and_then(|r| r.resume(Runner::Codex));
    }

    /// Retry every prompt the turn took, including those added while an agent worked.
    async fn drive_all(
        &self,
        mut launch: Launch,
        prompt: &str,
        tickets: &mut Vec<S::Ticket>,
        rx: &mut mpsc::UnboundedReceiver<Msg<S::Ticket>>,
        queued: &mut Vec<(String, S::Ticket)>,
        progress: &mut ProgressTail,
    ) -> Result<()> {
        let (instance, surface, key) = (self.instance, &self.surface, self.key);
        let mut tried = Vec::new();
        let mut prompt = prompt.to_string();
        while let Ended::Limited(error) = self
            .drive(&launch, &mut prompt, tickets, rx, queued, progress)
            .await?
        {
            tried.push(launch.account);
            let limits = instance.claude_limits();
            let text = match limits.select(&tried, launch.pinned, instance.codex_installed()) {
                Next::Claude(index) => {
                    instance.use_account(&mut launch, index);
                    launch.resume = instance.session(key).and_then(|r| r.resume(Runner::Claude));
                    limit::switching_account(index)
                }
                Next::Codex => {
                    self.move_to_codex(&mut launch);
                    limit::switched(limits.until())
                }
                Next::Pinned => anyhow::bail!("{error}\n\n{}", limit::PINNED),
                Next::Failed => anyhow::bail!("{error}"),
            };
            tracing::warn!("[{key}] {text}");
            surface.update(key, Update::thought(text)).await;
        }
        Ok(())
    }
}

/// The session's directory for this turn: its progress file and temporary directory, named to
/// the agent in `launch`'s environment, with a [`host::Watch`] serving the runs it asks for.
fn prepare(
    instance: &Instance,
    key: &str,
    launch: &mut Launch,
) -> Result<(ProgressTail, host::Watch)> {
    let progress_file = instance.turn_dir(key, launch)?.join("progress.log");
    let progress = ProgressTail::create(&progress_file)?;
    launch.env.push((
        "MOTHERSHIP_PROGRESS_FILE".into(),
        progress_file.display().to_string(),
    ));
    let host = instance.host_runs(key, launch, progress.handle()?);
    Ok((progress, host))
}
