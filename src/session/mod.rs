//! Conversation lifecycle shared by every surface (Linear, Zulip, ...): one worker per
//! conversation runs agent turns back to back, feeds prompts that arrive mid-turn into the
//! running agent, and reports progress and results through the surface.

mod background;
pub mod choice;
mod log;
pub mod orphans;
mod place;
mod process;
mod relay;
mod turn;

use crate::instance::Instance;
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};
use tokio::sync::mpsc;

pub use background::Wait;
pub use place::Place;

/// Where requests come from and where progress and results go.
pub trait Surface: Send + Sync + Sized + 'static {
    /// Per-prompt data handed back when the turn that answered the prompt ends
    /// (for example a chat message id to mark as handled).
    type Ticket: Send + 'static;

    /// Prepares the workspace of `key`'s next turn and decides what in it is the surface's own.
    fn place(&self, key: &str) -> impl Future<Output = Result<Place>> + Send;

    /// Progress while a turn runs. Surfaces ignore what they cannot show.
    fn update(&self, key: &str, update: Update) -> impl Future<Output = ()> + Send;

    /// How a turn ended, with the tickets of the prompts it answered.
    fn finish(
        &self,
        key: &str,
        tickets: Vec<Self::Ticket>,
        outcome: Outcome,
    ) -> impl Future<Output = ()> + Send;

    /// Keeps `text` to run once the instance has restarted, while it drains. A surface that
    /// cannot keep prompts returns false, and its turn runs anyway.
    fn hold(&self, _key: &str, _text: &str) -> bool {
        false
    }
}

const HELD: &str =
    "mothership is restarting for an update; this turn starts as soon as it is back.";

/// A running turn as `/status` shows it.
#[derive(Clone)]
pub struct Activity {
    /// The name of the directory the agent works in, once the turn has one.
    pub workspace: Option<String>,
    /// Unix seconds when the turn started and when its agent last sent an event.
    pub started: u64,
    pub last_event: u64,
    /// Background tasks the agent still runs.
    pub background: usize,
    /// The agent answered and keeps running only for those tasks.
    pub waiting: bool,
}

#[derive(Debug, PartialEq)]
pub enum Update {
    /// A turn is starting.
    Working,
    /// The agent's interim text. `nested` marks a subagent.
    Thought { text: String, nested: bool },
    Tool {
        name: String,
        input: Value,
        nested: bool,
    },
    /// A line a tool or skill wrote to `MOTHERSHIP_PROGRESS_FILE`.
    Progress(String),
    /// A prompt that arrived mid-turn was passed to the running agent.
    Noted,
    /// The agent answered and waits for its background tasks, or that wait ended.
    Waiting(Wait),
}

impl Update {
    /// A thought of the main agent or of mothership, not of a subagent.
    pub fn thought(text: impl Into<String>) -> Self {
        Self::Thought {
            text: text.into(),
            nested: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Reply(String),
    Failed(String),
    /// Stopped by request; the note, when there is one, says why.
    Stopped(Option<String>),
}

/// What `/status` shows of each running turn, by session key.
#[derive(Default)]
struct Activities(Mutex<HashMap<String, Activity>>);

impl Activities {
    fn map(&self) -> MutexGuard<'_, HashMap<String, Activity>> {
        self.0.lock().expect("activity lock poisoned")
    }

    /// Starts showing `key`'s new turn.
    fn started(&self, key: &str) {
        let now = crate::store::now_secs();
        let activity = Activity {
            workspace: None,
            started: now,
            last_event: now,
            background: 0,
            waiting: false,
        };
        self.map().insert(key.to_string(), activity);
    }

    /// Changes what is shown about `key`'s running turn.
    fn note(&self, key: &str, change: impl FnOnce(&mut Activity)) {
        if let Some(activity) = self.map().get_mut(key) {
            change(activity);
        }
    }
}

/// One turn of a conversation, and all it reaches: its surface, the instance, and what
/// `/status` shows of it. Its steps are in `turn.rs`, `process.rs`, `background.rs` and
/// `log.rs`.
struct Turn<'a, S: Surface> {
    surface: &'a S,
    instance: &'a Instance,
    activities: &'a Activities,
    key: &'a str,
    started: Instant,
}

pub enum Msg<T> {
    Prompt { text: String, ticket: T },
    Stop(Option<String>),
}

/// Running conversations of one surface.
pub struct Registry<S: Surface> {
    pub surface: S,
    /// What its turns get of the instance.
    instance: Arc<Instance>,
    live: Mutex<HashMap<String, mpsc::UnboundedSender<Msg<S::Ticket>>>>,
    activity: Activities,
}

impl<S: Surface> Registry<S> {
    pub fn new(surface: S, instance: Arc<Instance>) -> Self {
        Self {
            surface,
            instance,
            live: Mutex::default(),
            activity: Activities::default(),
        }
    }

    /// What its turns get of the instance.
    pub fn instance(&self) -> &Arc<Instance> {
        &self.instance
    }

    /// The conversations with a worker, and the sender to each.
    fn live(&self) -> MutexGuard<'_, HashMap<String, mpsc::UnboundedSender<Msg<S::Ticket>>>> {
        self.live.lock().expect("live lock poisoned")
    }

    /// Hands `text` to the conversation's worker, starting one if it is idle.
    pub fn submit(self: &Arc<Self>, key: &str, text: String, ticket: S::Ticket) {
        // Senders only send while holding `live`, and a worker only exits after finding its
        // queue empty under the same lock, so no prompt lands in a channel nobody reads.
        let mut live = self.live();
        let msg = Msg::Prompt { text, ticket };
        let msg = match live.get(key) {
            Some(tx) => match tx.send(msg) {
                Ok(()) => return,
                Err(mpsc::error::SendError(msg)) => msg,
            },
            None => msg,
        };
        if let Msg::Prompt { text, .. } = &msg
            && self.held(key, text)
        {
            return;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(msg);
        live.insert(key.to_string(), tx);
        tokio::spawn(Arc::clone(self).work(key.to_string(), rx));
    }

    /// Stops the running turn, reporting `Outcome::Stopped(note)`. Returns false when nothing
    /// was running.
    pub fn stop(&self, key: &str, note: Option<String>) -> bool {
        let live = self.live();
        live.get(key)
            .is_some_and(|tx| tx.send(Msg::Stop(note)).is_ok())
    }

    /// Stops every running conversation. Returns how many were told to stop; each reports
    /// `Outcome::Stopped` and its worker leaves `live` once its agent has been killed.
    pub fn stop_all(&self) -> usize {
        let live = self.live();
        live.values()
            .filter(|tx| tx.send(Msg::Stop(None)).is_ok())
            .count()
    }

    pub fn busy(&self) -> bool {
        !self.live().is_empty()
    }

    /// While the instance drains, keeps `text` for after the restart instead of starting a turn,
    /// and says so on the conversation. False when it does not drain or the surface cannot keep
    /// prompts.
    fn held(self: &Arc<Self>, key: &str, text: &str) -> bool {
        if !self.instance.draining() || !self.surface.hold(key, text) {
            return false;
        }
        tracing::info!("[{key}] held for the restart");
        let (reg, key) = (self.clone(), key.to_string());
        tokio::spawn(async move {
            reg.surface.update(&key, Update::thought(HELD)).await;
        });
        true
    }

    /// Whether a worker runs for `key`: a turn, or prompts about to start one.
    pub fn running(&self, key: &str) -> bool {
        self.live().contains_key(key)
    }

    /// `key`'s running turn, as `/status` would show it.
    pub fn activity(&self, key: &str) -> Option<Activity> {
        self.activity.map().get(key).cloned()
    }

    /// The running turns, for `/status`.
    pub fn activities(&self) -> Vec<Activity> {
        self.activity.map().values().cloned().collect()
    }
}
