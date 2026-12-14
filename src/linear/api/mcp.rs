//! The Linear MCP server agents get: mothership itself, proxying Linear's hosted MCP with the
//! token current at each request, so a turn outlives a token refresh. Agents get its config
//! from `instance::mcp`.

use super::Api;
use anyhow::{Context, Result};
use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, StatusCode, header::AUTHORIZATION},
    response::{IntoResponse, Response},
};
use std::sync::Arc;

/// Request headers MCP's streamable HTTP transport needs upstream; the rest stay local.
const FORWARDED: [&str; 5] = [
    "accept",
    "content-type",
    "mcp-session-id",
    "mcp-protocol-version",
    "last-event-id",
];
/// Response headers the agent's MCP client reads.
const RETURNED: [&str; 2] = ["content-type", "mcp-session-id"];

pub async fn proxy(
    State(api): State<Arc<Api>>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let given = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !crate::instance::mcp::admits(given) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match api.forward_mcp(&method, &headers, &body).await {
        Ok(upstream) => relay(upstream),
        Err(e) => {
            tracing::warn!("Linear MCP proxy: {e:#}");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

impl Api {
    /// Sends the request to Linear's MCP with the stored token, refreshing it once if Linear
    /// rejects it.
    async fn forward_mcp(
        &self,
        method: &Method,
        headers: &HeaderMap,
        body: &Bytes,
    ) -> Result<reqwest::Response> {
        let token = self.store.linear_tokens().access_token;
        let upstream = self.send_mcp(method, headers, body, &token).await?;
        if upstream.status() != StatusCode::UNAUTHORIZED {
            return Ok(upstream);
        }
        self.refresh(&token).await?;
        let token = self.store.linear_tokens().access_token;
        self.send_mcp(method, headers, body, &token).await
    }

    async fn send_mcp(
        &self,
        method: &Method,
        headers: &HeaderMap,
        body: &Bytes,
        token: &str,
    ) -> Result<reqwest::Response> {
        let mut req = self
            .http
            .request(method.clone(), &self.cfg.mcp_url)
            .bearer_auth(token)
            .body(body.clone());
        for name in FORWARDED {
            if let Some(value) = headers.get(name) {
                req = req.header(name, value);
            }
        }
        req.send().await.context("reaching Linear MCP")
    }
}

/// Streams the answer back as it comes, since MCP answers in server-sent events.
fn relay(upstream: reqwest::Response) -> Response {
    let status = upstream.status();
    let mut headers = HeaderMap::new();
    for name in RETURNED {
        if let Some(value) = upstream.headers().get(name) {
            headers.insert(name, value.clone());
        }
    }
    let chunks = futures_util::stream::unfold(upstream, |mut r| async move {
        r.chunk().await.transpose().map(|chunk| (chunk, r))
    });
    (status, headers, Body::from_stream(chunks)).into_response()
}
