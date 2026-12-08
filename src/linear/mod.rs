//! Linear agent sessions: each issue the agent is delegated or mentioned on gets a worktree,
//! and the agent's work shows up as agent activities in the session.

mod activity;
mod api;
mod cleanup;
mod control;
mod create;
mod issue;
mod mcp;
mod oauth;
mod pin;
mod pr;
mod prerouting;
mod review_sessions;
mod routing;
mod start;
mod thread;
mod webhook;
mod worktree;

pub use create::Opening;
pub use mcp::config as mcp_config;
pub use review_sessions::ReviewSessions;
pub use start::release;

use crate::{
    agent::Launch,
    app::{App, Place},
    modes,
    session::{Outcome, Surface, Update, choice},
};
use activity::{prefixed, thought, tool_activity};
use anyhow::{Context, Result, bail};
use axum::{
    Router,
    routing::{any, get, post},
};
use pin::Workspace;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub struct Linear {
    refresh_lock: tokio::sync::Mutex<()>,
    /// Held while mothership opens a session itself, until the session is recorded.
    opening: tokio::sync::Mutex<()>,
    oauth_state: Mutex<Option<String>>,
    /// The one workspace this instance serves; `None` until a token has been checked.
    workspace: Mutex<Option<Workspace>>,
    /// Comments `mothership session reply` posted, until Linear's webhook for them comes.
    posted_replies: tokio::sync::Mutex<HashSet<String>>,
    /// Pull requests each session's running turn has mentioned so far.
    turn_prs: Mutex<HashMap<String, Vec<pr::PullRequest>>>,
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/linear-webhook", post(webhook::webhook))
        .route("/webhook", post(webhook::webhook)) // legacy path some Linear apps are configured with
        .route("/oauth/authorize", get(oauth::authorize))
        .route("/callback", get(oauth::callback))
        .route(mcp::PATH, any(mcp::proxy))
}

impl Surface for Linear {
    type Ticket = ();

    fn hold(&self, app: &Arc<App>, key: &str, text: &str) -> bool {
        app.store.update(|s| {
            let rec = s.sessions.entry(key.to_string()).or_default();
            start::hold(&mut rec.held, text.to_string());
        });
        true
    }

    async fn launch(&self, app: &Arc<App>, key: &str) -> Result<Launch> {
        let rec = app
            .store
            .read(|s| s.sessions.get(key).cloned())
            .context("unknown agent session")?;
        let repo = rec
            .repo
            .as_deref()
            .and_then(|name| app.repo(name))
            .context("the session's repository is not configured")?;
        if rec.mode_pending {
            bail!("the session's mode is not settled yet");
        }
        // Read every turn, so an edit applies to the next one; a broken file fails the turn
        // rather than running it without the mode.
        let mode = rec
            .mode
            .as_deref()
            .map(|name| {
                modes::load(&modes::dir(&app.cfg.home), name)
                    .with_context(|| format!("mode `{name}`"))
            })
            .transpose()?;
        let (workspace, place) = if repo.git {
            let (workspace, branch) = self.worktree(app, key, &rec, &repo).await?;
            let place = format!("in a git worktree of `{}` on branch `{branch}`", repo.name);
            (workspace, place)
        } else {
            // No worktrees: sessions take turns in the directory itself (the workspace lock).
            let place = format!(
                "directly in `{}` ({}), which is not a git repository",
                repo.name,
                repo.path.display()
            );
            (repo.path.clone(), place)
        };

        let mut system_prompt = format!(
            "You are {}, a Linear agent, working on issue {} \"{}\" ({}) {place}. Everything \
             you write is relayed to the Linear agent session. Images in the issue or its \
             comments (uploads.linear.app links) need auth, so open them with the Linear MCP \
             `extract_images` tool. If you start working on the issue while it is still in \
             triage, backlog or an unstarted status, move it to its team's first started status \
             with the Linear MCP; a delegated issue is moved for you. The worktree, ignored \
             files included, is deleted once the issue is closed, so never keep anything that \
             matters only in paths git ignores.\n\n",
            app.cfg.agent_name, rec.identifier, rec.title, rec.url
        );
        let delivery = repo.instructions(
            app.cfg
                .extra_prompt
                .as_deref()
                .unwrap_or(repo.review_backend(app.cfg.review).instructions()),
        );
        system_prompt.push_str(&work_instructions(mode.as_ref(), &delivery));
        if app.cfg.agent.host_sandbox.is_some() {
            system_prompt.extend(crate::host::commands_prompt(
                &repo.commands,
                &repo.command_whens,
            ));
            if repo.git {
                system_prompt.push_str(&crate::host::git_prompt(&repo.base_branch));
            }
            if repo.sandbox_image.is_some()
                && let Ok(limits) = &repo.sandbox_limits
            {
                system_prompt.push_str(&crate::host::sandbox_prompt(limits));
            }
        }

        let mut readable = vec![repo.path.clone()];
        readable.extend(app.bin_dirs());
        let place = Place {
            surface: "linear",
            cwd: workspace,
            system_prompt,
            readable,
            deny: mode.as_ref().map_or(&[], |m| &m.deny),
            mcp_configs: repo.mcp_configs.clone(),
            commands: repo.commands.clone(),
            sandbox_image: repo.sandbox_image.clone(),
            sandbox_limits: repo.sandbox_limits.clone(),
            git: repo.git.then(|| crate::shared::GitRepo {
                clone: repo.path.clone(),
                base: repo.base_branch.clone(),
            }),
            permission_mode: mode
                .as_ref()
                .and_then(|m| m.permission_mode.clone())
                .unwrap_or_else(|| "bypassPermissions".into()),
            scopes: choice::Scopes {
                mode: mode.as_ref().map(|m| (m.name.as_str(), &m.models)),
                repo: Some((repo.name.as_str(), &repo.models)),
            },
        };
        app.launch(key, &rec, place)
    }

    async fn update(&self, app: &Arc<App>, key: &str, update: Update) {
        let (content, ephemeral) = match update {
            Update::Waiting(wait) => return self.show_wait(app, key, &wait).await,
            Update::Working => {
                self.start_turn(key);
                (thought("Working on it…"), true)
            }
            Update::Noted => (thought("Got it, adding that to the current work."), true),
            Update::Thought { text, nested } => {
                self.note_pull_requests(app, key, &text);
                (thought(&prefixed(&text, nested)), false)
            }
            Update::Progress(line) => (thought(&line), false),
            Update::Tool {
                name,
                input,
                nested,
            } => tool_activity(&prefixed(&name, nested), &input),
        };
        self.activity(app, key, content, ephemeral).await;
    }

    async fn finish(&self, app: &Arc<App>, key: &str, _tickets: Vec<()>, outcome: Outcome) {
        choice::settle(&app.store, key, &outcome);
        self.activity(app, key, activity::outcome(&outcome), false)
            .await;
        self.register_pull_requests(app, key, &outcome).await;
    }
}

/// The mode's instructions, then the repository's delivery instructions. Delivery comes last so
/// a mode cannot bring commits or pull requests back into a non-git repository.
fn work_instructions(mode: Option<&modes::Mode>, delivery: &str) -> String {
    match mode {
        Some(mode) => format!(
            "This session is in the `{}` mode:\n\n{}\n\n{delivery}",
            mode.name, mode.instructions
        ),
        None => delivery.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repos::Repo;

    #[test]
    fn delivery_instructions_come_after_the_mode() {
        let mut repo = Repo::single("/notes".into(), "main".into());
        repo.git = false;
        let mode = modes::Mode {
            name: "implement".into(),
            instructions: "Open a pull request.".into(),
            ..modes::Mode::default()
        };
        let prompt = work_instructions(Some(&mode), &repo.instructions("Use gh pr create."));
        assert!(prompt.starts_with("This session is in the `implement` mode:\n\nOpen a pull"));
        assert!(prompt.ends_with("say what you changed in your final reply."));
        assert!(!prompt.contains("gh pr create"));
        assert_eq!(work_instructions(None, "Deliver."), "Deliver.");
    }
}
