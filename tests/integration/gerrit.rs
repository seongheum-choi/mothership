//! A local stand-in for Gerrit's REST API: it answers the calls mothership and its wrappers make
//! and records what they sent. Like Gerrit, it prefixes JSON with `)]}'` and wants the agent
//! account's HTTP credentials under `/a/`.

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// The agent's Gerrit account.
pub const USERNAME: &str = "acme-bot";
pub const HTTP_PASSWORD: &str = "http-pass";
/// `Basic` + base64(`acme-bot:http-pass`).
const AUTHORIZATION: &str = "Basic YWNtZS1ib3Q6aHR0cC1wYXNz";

#[derive(Default)]
pub struct Recorded {
    /// What `GET /a/changes/{change}/messages` and `.../comments` answer, by change number.
    pub messages: HashMap<String, Value>,
    pub comments: HashMap<String, Value>,
    /// `POST /a/changes/{change}/revisions/{revision}/review`: change, revision and body.
    pub reviews: Vec<(String, String, Value)>,
    /// What the poll's `GET /a/changes/?q=owner:self ...` answers: `ChangeInfo`s with messages.
    pub changes: Vec<Value>,
    /// How many times the poll has listed them.
    pub polls: usize,
}

type Shared = Arc<Mutex<Recorded>>;

pub struct GerritMock {
    pub url: String,
    recorded: Shared,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for GerritMock {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl GerritMock {
    pub async fn start() -> Result<Self> {
        let recorded = Shared::default();
        let router = Router::new()
            .route(
                "/a/changes/{change}/revisions/{revision}/review",
                post(review),
            )
            .route("/a/changes/", get(changes))
            .route("/a/changes/{change}/messages", get(messages))
            .route("/a/changes/{change}/comments", get(comments))
            .with_state(recorded.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("binding the Gerrit mock")?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self {
            url,
            recorded,
            server,
        })
    }

    pub fn read<T>(&self, f: impl FnOnce(&Recorded) -> T) -> T {
        f(&self.recorded.lock().expect("gerrit mock poisoned"))
    }

    pub fn set_review(&self, number: u64, messages: Value, comments: Value) {
        let mut recorded = self.recorded.lock().expect("gerrit mock poisoned");
        recorded.messages.insert(number.to_string(), messages);
        recorded.comments.insert(number.to_string(), comments);
    }

    pub fn set_changes(&self, changes: Vec<Value>) {
        self.recorded.lock().expect("gerrit mock poisoned").changes = changes;
    }
}

/// The unshipped-work hook's lookup of a commit, and the poll's listing of the agent's changes.
async fn changes(
    State(recorded): State<Shared>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> (StatusCode, String) {
    let query = uri.query().unwrap_or_default();
    if !authorized(&headers) {
        return (StatusCode::FORBIDDEN, String::new());
    }
    if query
        == format!(
            "q=project:team%2Fapp+commit:{}+-is:abandoned",
            "a".repeat(40)
        )
    {
        return gerrit_json(&json!([{"_number":12}]));
    }
    if query.starts_with("q=owner%3Aself+-age%3A")
        && query.ends_with("&o=MESSAGES&o=DETAILED_ACCOUNTS")
    {
        let mut recorded = recorded.lock().expect("gerrit mock poisoned");
        recorded.polls += 1;
        return gerrit_json(&Value::from(recorded.changes.clone()));
    }
    (StatusCode::FORBIDDEN, String::new())
}

fn authorized(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(AUTHORIZATION)
}

/// A JSON body the way Gerrit sends it.
fn gerrit_json(value: &Value) -> (StatusCode, String) {
    (StatusCode::OK, format!(")]}}'\n{value}"))
}

async fn review(
    State(recorded): State<Shared>,
    Path((change, revision)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, String) {
    if !authorized(&headers) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized".into());
    }
    if change != "team/app~12" {
        return (StatusCode::NOT_FOUND, "No such change in project".into());
    }
    recorded
        .lock()
        .expect("gerrit mock poisoned")
        .reviews
        .push(("12".into(), revision, body));
    gerrit_json(&json!({}))
}

async fn messages(
    State(recorded): State<Shared>,
    Path(change): Path<String>,
    headers: HeaderMap,
) -> (StatusCode, String) {
    listed(&recorded, &headers, |r| r.messages.get(&change).cloned())
}

async fn comments(
    State(recorded): State<Shared>,
    Path(change): Path<String>,
    headers: HeaderMap,
) -> (StatusCode, String) {
    listed(&recorded, &headers, |r| r.comments.get(&change).cloned())
}

fn listed(
    recorded: &Shared,
    headers: &HeaderMap,
    pick: impl FnOnce(&Recorded) -> Option<Value>,
) -> (StatusCode, String) {
    if !authorized(headers) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized".into());
    }
    match pick(&recorded.lock().expect("gerrit mock poisoned")) {
        Some(value) => gerrit_json(&value),
        None => (StatusCode::NOT_FOUND, "Not found".into()),
    }
}
