//! Per-surface settings: Linear (always on), Zulip, GitHub and Gerrit (each on when its key is
//! set).

use super::vars::Vars;
use crate::shared::Tokens;
use anyhow::{Result, bail};
use std::time::Duration;

#[derive(Clone)]
pub struct LinearConfig {
    pub client_id: String,
    pub client_secret: String,
    pub webhook_secret: String,
    /// `LINEAR_WORKSPACE`: the workspace (URL key or ID) this instance must serve.
    pub workspace: Option<String>,
    /// Seeds the token store on first start (tokens carried over from an earlier install).
    pub seed_tokens: Option<Tokens>,
    /// `LINEAR_API_URL`, the GraphQL and OAuth token host. Left unset except by the integration
    /// tests, which point it at a local mock.
    pub api_url: String,
    /// `LINEAR_MCP_URL`, Linear's hosted MCP that mothership proxies for agents. Left unset
    /// except by the integration tests.
    pub mcp_url: String,
    /// `LINEAR_TRUSTED_USERS`: Linear user ids or emails who may call the agent; empty, anyone.
    pub trusted_users: Vec<String>,
}

impl LinearConfig {
    pub(super) fn from_vars(vars: &Vars, seed_tokens: Option<Tokens>) -> Result<Self> {
        Ok(Self {
            client_id: vars.require("LINEAR_CLIENT_ID")?,
            client_secret: vars.require("LINEAR_CLIENT_SECRET")?,
            webhook_secret: vars.require("LINEAR_WEBHOOK_SECRET")?,
            workspace: vars.get("LINEAR_WORKSPACE"),
            seed_tokens,
            api_url: linear_api_url(vars.get("LINEAR_API_URL")),
            mcp_url: vars
                .get("LINEAR_MCP_URL")
                .unwrap_or_else(|| "https://mcp.linear.app/mcp".into()),
            trusted_users: vars.list("LINEAR_TRUSTED_USERS"),
        })
    }
}

#[derive(Clone)]
pub struct ZulipConfig {
    pub site: String,
    pub bot_email: String,
    pub api_key: String,
    pub webhook_token: String,
    /// `ZULIP_TRUSTED_EMAILS`: sender emails the bot answers; empty, anyone.
    pub trusted_emails: Vec<String>,
}

impl ZulipConfig {
    /// On when `ZULIP_SITE` is set, which then needs the bot's credentials and webhook token.
    pub(super) fn from_vars(vars: &Vars) -> Result<Option<Self>> {
        let Some(site) = vars.get("ZULIP_SITE") else {
            return Ok(None);
        };
        Ok(Some(Self {
            site: site.trim_end_matches('/').to_string(),
            bot_email: vars.require("ZULIP_BOT_EMAIL")?,
            api_key: vars.require("ZULIP_API_KEY")?,
            webhook_token: vars.require("ZULIP_WEBHOOK_TOKEN")?,
            trusted_emails: vars.list("ZULIP_TRUSTED_EMAILS"),
        }))
    }
}

#[derive(Clone)]
pub struct GitHubConfig {
    pub webhook_secret: String,
    /// Logins heard besides the repository owner, such as the owner's own account on an
    /// organisation repository, where GitHub reports it as `MEMBER`.
    pub trusted_logins: Vec<String>,
    /// The agent's own GitHub account; only feedback that mentions it is heard.
    pub mention_login: String,
}

impl GitHubConfig {
    /// On when `GITHUB_WEBHOOK_SECRET` is set, which then needs `GITHUB_MENTION_LOGIN`.
    pub(super) fn from_vars(vars: &Vars) -> Result<Option<Self>> {
        let Some(webhook_secret) = vars.get("GITHUB_WEBHOOK_SECRET") else {
            return Ok(None);
        };
        let mention_login = vars.require("GITHUB_MENTION_LOGIN")?;
        let mention_login = mention(&mention_login);
        if mention_login.is_empty() {
            bail!("GITHUB_MENTION_LOGIN is empty");
        }
        Ok(Some(Self {
            webhook_secret,
            trusted_logins: vars.list("GITHUB_TRUSTED_LOGINS"),
            mention_login,
        }))
    }
}

/// The GitHub App agents log in to with the device flow, so their `GH_TOKEN` acts as the user
/// within the app's installations and permissions.
#[derive(Clone)]
pub struct GitHubAppConfig {
    pub client_id: String,
    /// Sent with refresh grants when set; GitHub's documentation lists it as required there.
    pub client_secret: Option<String>,
}

impl GitHubAppConfig {
    pub(super) fn from_vars(vars: &Vars) -> Option<Self> {
        Some(Self {
            client_id: vars.get("GITHUB_APP_CLIENT_ID")?,
            client_secret: vars.get("GITHUB_APP_CLIENT_SECRET"),
        })
    }
}

/// A Gerrit account and its HTTP password.
#[derive(Clone)]
pub struct GerritLogin {
    pub username: String,
    pub http_password: String,
}

#[derive(Clone)]
pub struct GerritConfig {
    /// `GERRIT_URL` without trailing slashes, such as `https://gerrit.example.com`.
    pub url: String,
    /// The agent's Gerrit account and its HTTP password, used only by mothership.
    pub username: String,
    pub http_password: String,
    /// `GERRIT_UPLOAD_USERNAME` and `GERRIT_UPLOAD_PASSWORD`: the account pushes sign in with
    /// instead, so it uploads and owns the agent's changes.
    pub uploader: Option<GerritLogin>,
    /// `GERRIT_WEBHOOK_TOKEN`: the bearer token `POST /gerrit-webhook` takes; unset, the
    /// webhook is off.
    pub webhook_token: Option<String>,
    /// Account emails whose reviews are heard; empty, review feedback is off.
    pub trusted_emails: Vec<String>,
    /// `GERRIT_POLL_SECONDS`: how often reviews are polled over REST while feedback is on.
    pub poll_interval: Duration,
    /// What a review writes after `@` to address the agent: `GERRIT_MENTION`, or the username.
    pub mention: String,
}

impl GerritConfig {
    /// On when `GERRIT_URL` is set, which then needs the account's HTTP credentials. Review
    /// feedback is on when `GERRIT_TRUSTED_EMAILS` lists someone, which `GERRIT_WEBHOOK_TOKEN`
    /// needs.
    pub(super) fn from_vars(
        vars: &Vars,
        inherited_password: Option<String>,
    ) -> Result<Option<Self>> {
        let Some(url) = vars.get("GERRIT_URL") else {
            return Ok(None);
        };
        validate_gerrit_url(&url)?;
        let username = vars.require("GERRIT_USERNAME")?;
        let webhook_token = vars.get("GERRIT_WEBHOOK_TOKEN");
        let trusted_emails = vars.list("GERRIT_TRUSTED_EMAILS");
        if webhook_token.is_some() && trusted_emails.is_empty() {
            bail!("GERRIT_WEBHOOK_TOKEN is set but GERRIT_TRUSTED_EMAILS lists nobody");
        }
        let mention = vars
            .get("GERRIT_MENTION")
            .map(|m| mention(&m))
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| username.clone());
        Ok(Some(Self {
            url: url.trim_end_matches('/').to_string(),
            username,
            http_password: match inherited_password {
                Some(password) => password,
                None => vars.require(super::git_credentials::PASSWORD)?,
            },
            uploader: uploader(
                vars.get("GERRIT_UPLOAD_USERNAME"),
                vars.get(super::git_credentials::UPLOAD_PASSWORD),
                std::env::var_os(super::git_credentials::UPLOAD_PASSWORD).is_some(),
            )?,
            webhook_token,
            trusted_emails,
            poll_interval: super::seconds(vars, "GERRIT_POLL_SECONDS", 60)?,
            mention,
        }))
    }

    /// Whether reviews reach sessions, by polling and, with its token, through the webhook.
    pub fn hears_reviews(&self) -> bool {
        !self.trusted_emails.is_empty()
    }
}

/// The upload account, when both its settings are there. Its password must not come from the
/// process environment, which every child would inherit.
fn uploader(
    username: Option<String>,
    password: Option<String>,
    in_environment: bool,
) -> Result<Option<GerritLogin>> {
    if in_environment {
        bail!("set GERRIT_UPLOAD_PASSWORD in <home>/.env, not in the process environment");
    }
    match (username, password) {
        (None, None) => Ok(None),
        (Some(username), Some(http_password)) => Ok(Some(GerritLogin {
            username,
            http_password,
        })),
        _ => bail!("GERRIT_UPLOAD_USERNAME and GERRIT_UPLOAD_PASSWORD are set only together"),
    }
}

/// The base URL goes into every agent environment, so it cannot contain credentials.
fn validate_gerrit_url(url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(url).map_err(|_| anyhow::anyhow!("invalid GERRIT_URL"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        bail!("GERRIT_URL must be an HTTP(S) base URL without credentials, query or fragment");
    }
    Ok(())
}

/// A mention setting as the name it addresses: without spaces around it or a leading `@`.
fn mention(setting: &str) -> String {
    setting.trim().trim_start_matches('@').to_string()
}

/// Whether someone named by any of `names` (an id, an email) may call the agent: anyone when
/// `trusted` is empty, else only a name it lists, in any letter case. Someone the event does
/// not name is refused.
pub fn trusts(trusted: &[String], names: &[Option<&str>]) -> bool {
    trusted.is_empty()
        || names
            .iter()
            .flatten()
            .any(|n| trusted.iter().any(|t| t.eq_ignore_ascii_case(n)))
}

fn linear_api_url(setting: Option<String>) -> String {
    setting.map_or_else(
        || "https://api.linear.app".into(),
        |url| url.trim_end_matches('/').to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::{linear_api_url, trusts, uploader, validate_gerrit_url};

    #[test]
    fn gerrit_url_is_a_public_base_url() {
        assert!(validate_gerrit_url("https://g.example/r/").is_ok());
        for url in [
            "ssh://g.example",
            "https://bot:pw@g.example",
            "https://g.example/?key=x",
            "https://g.example/#secret",
        ] {
            assert!(validate_gerrit_url(url).is_err());
        }
    }

    #[test]
    fn the_upload_account_needs_both_settings_outside_the_environment() {
        let set = |v: &str| Some(v.to_string());
        assert!(uploader(None, None, false).unwrap().is_none());
        let login = uploader(set("alice"), set("pw"), false).unwrap().unwrap();
        assert_eq!(
            (login.username.as_str(), login.http_password.as_str()),
            ("alice", "pw")
        );
        assert!(uploader(set("alice"), None, false).is_err());
        assert!(uploader(None, set("pw"), false).is_err());
        assert!(uploader(set("alice"), set("pw"), true).is_err());
    }

    #[test]
    fn an_empty_list_trusts_anyone_and_a_list_only_its_names() {
        assert!(trusts(&[], &[None]));
        assert!(trusts(&[], &[Some("eve@x")]));
        let list = ["user-1".to_string(), "Alice@Example.com".to_string()];
        assert!(trusts(&list, &[Some("user-1"), None]));
        assert!(trusts(&list, &[Some("user-9"), Some("alice@example.com")]));
        assert!(!trusts(&list, &[Some("user-9"), Some("eve@example.com")]));
        assert!(!trusts(&list, &[None, None]), "unnamed is refused");
        assert!(!trusts(&list, &[Some("")]));
    }

    #[test]
    fn linear_api_url_defaults_to_linear_and_drops_trailing_slashes() {
        assert_eq!(linear_api_url(None), "https://api.linear.app");
        assert_eq!(
            linear_api_url(Some("http://127.0.0.1:9/".into())),
            "http://127.0.0.1:9"
        );
        assert_eq!(linear_api_url(Some("http://mock//".into())), "http://mock");
        assert_eq!(linear_api_url(Some("http://mock".into())), "http://mock");
    }
}
