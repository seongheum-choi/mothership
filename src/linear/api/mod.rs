//! Linear GraphQL with the stored OAuth token, refreshed when it expires, the agent session
//! mutations sessions make, and the token requests installing the app makes.

mod issue;
pub(super) mod mcp;
pub(super) mod oauth;
pub(super) mod pin;
pub(super) mod thread;

use crate::{config::LinearConfig, shared::Tokens, store::Store};
use anyhow::{Context, Result, bail};
use pin::{Pin, VIEWER_ORGANIZATION, Workspace};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Linear's API as this instance's app: its settings, the stored token and the one workspace
/// it serves.
pub struct Api {
    /// Read at startup only: no `LINEAR_*` key is in the reload's `HOT_KEYS`, so a changed
    /// `.env` never reaches the webhook, trust and MCP paths that read this.
    pub(super) cfg: LinearConfig,
    /// `<BASE_URL>/callback`, where Linear sends the installer back with a code.
    pub(super) redirect_uri: String,
    pub(super) http: reqwest::Client,
    /// Where the OAuth tokens are kept.
    pub(super) store: Arc<Store>,
    refresh_lock: tokio::sync::Mutex<()>,
    /// The one workspace this instance serves.
    pub(super) workspace: Pin,
    /// The `state` of the install in progress, which its callback must bring back.
    pub(super) oauth_state: Mutex<Option<String>>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
}

/// One GraphQL request with `token`; `None` when Linear rejects the token.
async fn request(api: &Api, token: &str, query: &str, variables: Value) -> Result<Option<Value>> {
    let payload = json!({ "query": query, "variables": variables });
    let send = || {
        api.http
            .post(format!("{}/graphql", api.cfg.api_url))
            .bearer_auth(token)
            .json(&payload)
            .send()
    };
    // A pooled connection Linear has already closed fails with a reset before the request is
    // read; the retry gets a fresh connection.
    let res = match send().await {
        Err(e) if e.is_request() => send().await?,
        res => res?,
    };
    let status = res.status();
    let text = res.text().await?;
    let body: Value = serde_json::from_str(&text).unwrap_or_default();
    if status == reqwest::StatusCode::UNAUTHORIZED
        || body["errors"].to_string().contains("AUTHENTICATION_ERROR")
    {
        return Ok(None);
    }
    if let Some(errors) = body.get("errors") {
        bail!("Linear GraphQL: {errors}");
    }
    if !status.is_success() {
        let snippet: String = text.chars().take(200).collect();
        bail!("Linear GraphQL: HTTP {status}: {snippet}");
    }
    Ok(Some(body["data"].clone()))
}

/// The workspace `token` belongs to, without refreshing it.
impl Api {
    /// The client for the app `cfg` describes, served at `base_url`, keeping its tokens in
    /// `store`; no workspace is pinned until a token has been checked.
    pub fn new(
        cfg: LinearConfig,
        base_url: &str,
        http: reqwest::Client,
        store: Arc<Store>,
    ) -> Self {
        Self {
            workspace: Pin::new(cfg.workspace.clone()),
            cfg,
            redirect_uri: format!("{base_url}/callback"),
            http,
            store,
            refresh_lock: tokio::sync::Mutex::default(),
            oauth_state: Mutex::default(),
        }
    }

    /// `LINEAR_WORKSPACE`: the workspace this instance must serve, when it is set.
    pub fn required_workspace(&self) -> Option<&str> {
        self.cfg.workspace.as_deref()
    }

    /// The workspace `token` belongs to, without refreshing it.
    pub(super) async fn workspace_of(&self, token: &str) -> Result<Workspace> {
        let data = request(self, token, VIEWER_ORGANIZATION, json!({}))
            .await?
            .context("Linear rejected the token")?;
        Workspace::from_viewer(&data)
    }

    /// GraphQL call that refreshes the OAuth token once on an auth failure (tokens expire after 24h).
    pub(super) async fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let token = self.store.linear_tokens().access_token;
        if let Some(data) = request(self, &token, query, variables.clone()).await? {
            return Ok(data);
        }
        self.refresh(&token).await?;
        let token = self.store.linear_tokens().access_token;
        request(self, &token, query, variables)
            .await?
            .context("Linear GraphQL: token rejected right after a refresh")
    }

    /// Looks up the stored token's workspace and pins it. Errors when it is not the
    /// configured `LINEAR_WORKSPACE`.
    pub async fn pin_current(&self) -> Result<()> {
        let ws = self.current_workspace().await?;
        self.workspace.pin(ws)
    }

    /// The workspace of the stored token, refreshing the token if it has expired.
    async fn current_workspace(&self) -> Result<Workspace> {
        let data = self.graphql(VIEWER_ORGANIZATION, json!({})).await?;
        Workspace::from_viewer(&data)
    }

    /// Refreshes unless another task already replaced `stale`. Linear rotates refresh
    /// tokens, so two concurrent refreshes would invalidate each other.
    pub(super) async fn refresh(&self, stale: &str) -> Result<()> {
        let _guard = self.refresh_lock.lock().await;
        let current = self.store.linear_tokens();
        if current.access_token != stale {
            return Ok(());
        }
        let mut tokens = self
            .token_request(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &current.refresh_token),
            ])
            .await?;
        if tokens.refresh_token.is_empty() {
            tokens.refresh_token = current.refresh_token; // not rotated this time
        }
        // A token from another workspace never reaches the store. When the lookup itself fails,
        // store the pair anyway: Linear has already rotated the refresh token, so dropping the
        // new pair would leave none that works, and a refresh grant cannot change workspace.
        match self.workspace_of(&tokens.access_token).await {
            Ok(ws) => (self.workspace)
                .pin(ws)
                .context("refreshed Linear token kept out of the store")?,
            Err(e) => tracing::warn!("workspace lookup after token refresh failed: {e:#}"),
        }
        self.store.set_linear_tokens(tokens);
        tracing::info!("Linear token refreshed");
        Ok(())
    }

    pub(super) async fn token_request(&self, params: &[(&str, &str)]) -> Result<Tokens> {
        let mut form = vec![
            ("client_id", self.cfg.client_id.as_str()),
            ("client_secret", self.cfg.client_secret.as_str()),
        ];
        form.extend_from_slice(params);
        let res = self
            .http
            .post(format!("{}/oauth/token", self.cfg.api_url))
            .form(&form)
            .send()
            .await?;
        if !res.status().is_success() {
            bail!(
                "Linear token endpoint: {} {}",
                res.status(),
                res.text().await?
            );
        }
        let t: TokenResponse = res.json().await?;
        Ok(Tokens {
            access_token: t.access_token,
            refresh_token: t.refresh_token.unwrap_or_default(),
        })
    }

    /// Posts an agent activity. Failures are logged, never fatal to the session.
    pub async fn activity(&self, session_id: &str, content: Value, ephemeral: bool) {
        if let Err(e) = self.post_activity(session_id, content, ephemeral).await {
            tracing::warn!("[{session_id}] activity failed: {e:#}");
        }
    }

    /// A CLI reply needs confirmation from Linear before its turn can start.
    pub(super) async fn post_activity(
        &self,
        session_id: &str,
        content: Value,
        ephemeral: bool,
    ) -> Result<()> {
        let query = "mutation($input: AgentActivityCreateInput!) { agentActivityCreate(input: $input) { success } }";
        let input =
            json!({ "agentSessionId": session_id, "content": content, "ephemeral": ephemeral });
        let data = self.graphql(query, json!({ "input": input })).await?;
        if data["agentActivityCreate"]["success"] != true {
            bail!("agentActivityCreate did not succeed");
        }
        Ok(())
    }

    /// Updates agent session `id` with `input`, an `AgentSessionUpdateInput`.
    pub(super) async fn update_session(&self, id: &str, input: Value) -> Result<()> {
        let data = self
            .graphql(
                "mutation($id: String!, $input: AgentSessionUpdateInput!) { \
                 agentSessionUpdate(id: $id, input: $input) { success } }",
                json!({ "id": id, "input": input }),
            )
            .await?;
        if data["agentSessionUpdate"]["success"] != true {
            bail!("agentSessionUpdate did not succeed");
        }
        Ok(())
    }
}
