//! Installing the app: the OAuth authorization redirect and the callback that stores the
//! tokens once their workspace is the one this instance serves.

use super::Api;
use crate::{shared::Tokens, store::random_hex};
use anyhow::Result;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::Redirect,
};
use std::{collections::HashMap, sync::Arc};

/// Only installs into an empty token store: the endpoint is public, so once installed nobody
/// can swap in their own workspace. To install again, clear `linear` in state.json and restart.
pub(in crate::linear) async fn authorize(
    State(api): State<Arc<Api>>,
) -> Result<Redirect, (StatusCode, &'static str)> {
    if !api.store.linear_tokens().access_token.is_empty() {
        return Err((StatusCode::FORBIDDEN, "already installed"));
    }
    let state = random_hex(16);
    *api.oauth_state.lock().expect("oauth lock poisoned") = Some(state.clone());
    let url = reqwest::Url::parse_with_params(
        "https://linear.app/oauth/authorize",
        [
            ("client_id", api.cfg.client_id.as_str()),
            ("redirect_uri", &api.redirect_uri),
            ("response_type", "code"),
            ("scope", "read,write,app:assignable,app:mentionable"),
            ("actor", "app"),
            ("state", &state),
        ],
    )
    .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "bad authorize URL"))?;
    Ok(Redirect::to(url.as_str()))
}

pub(in crate::linear) async fn callback(
    State(api): State<Arc<Api>>,
    Query(q): Query<HashMap<String, String>>,
) -> (StatusCode, String) {
    let expected = api.oauth_state.lock().expect("oauth lock poisoned").take();
    if expected.is_none() || q.get("state") != expected.as_ref() {
        return (
            StatusCode::BAD_REQUEST,
            "state mismatch; start again at /oauth/authorize".into(),
        );
    }
    let Some(code) = q.get("code") else {
        return (StatusCode::BAD_REQUEST, "missing code".into());
    };
    let tokens = match api.exchange_code(code).await {
        Ok(tokens) => tokens,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("token exchange failed: {e:#}"),
            );
        }
    };
    let ws = match api.workspace_of(&tokens.access_token).await {
        Ok(ws) => ws,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                format!("workspace lookup failed: {e:#}"),
            );
        }
    };
    if let Err(e) = api.workspace.pin(ws) {
        // The details name workspaces, so they stay in the log, not the public response.
        tracing::warn!("refused Linear install: {e:#}");
        return (
            StatusCode::FORBIDDEN,
            "this instance serves another Linear workspace".into(),
        );
    }
    api.store.set_linear_tokens(tokens);
    (
        StatusCode::OK,
        "Linear authorized. You can close this tab.".into(),
    )
}

impl Api {
    async fn exchange_code(&self, code: &str) -> Result<Tokens> {
        self.token_request(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &self.redirect_uri),
        ])
        .await
    }
}
