//! Local Gerrit access for Git and review tools. Only mothership knows the HTTP password.

use std::sync::{Arc, Mutex};

pub const PASSWORD: &str = "GERRIT_HTTP_PASSWORD";
pub const UPLOAD_PASSWORD: &str = "GERRIT_UPLOAD_PASSWORD";
pub const PASSWORD_STDIN: &str = "--gerrit-password-stdin";

/// Mutating the process environment is unsafe in Rust 2024. Before starting any threads,
/// exec the service with a clean environment and its inherited password in an anonymous pipe.
/// The service does not otherwise use stdin. The writer closes before exec.
pub fn take_password(from_stdin: bool) -> anyhow::Result<Option<String>> {
    use anyhow::Context;
    use std::{
        io::{Read, Write},
        os::unix::process::CommandExt,
    };

    if let Some(value) = std::env::var_os(PASSWORD) {
        let (reader, mut writer) = std::io::pipe().context("creating the Gerrit password pipe")?;
        // No reader until exec. Fail instead of blocking for an oversized setting.
        rustix::fs::fcntl_setfl(&writer, rustix::fs::OFlags::NONBLOCK)
            .context("setting the Gerrit password pipe nonblocking")?;
        writer
            .write_all(value.as_encoded_bytes())
            .context("writing the Gerrit password pipe")?;
        drop(writer);
        let exe = std::env::current_exe().context("locating mothership")?;
        let error = std::process::Command::new(exe)
            .env_remove(PASSWORD)
            .arg(PASSWORD_STDIN)
            .stdin(reader)
            .exec();
        return Err(error).context("restarting without the inherited Gerrit password");
    }
    if !from_stdin {
        return Ok(None);
    }
    let mut password = String::new();
    std::io::stdin()
        .read_to_string(&mut password)
        .context("reading the Gerrit password pipe")?;
    Ok(Some(password))
}

/// Linux Claude Bash runs in a fresh network namespace. Its HTTP proxy bypasses
/// 127.0.0.1, so use a distinct loopback address reached through that proxy.
pub const LOOPBACK: &str = if cfg!(target_os = "linux") {
    "127.0.0.2"
} else {
    "127.0.0.1"
};

#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    Fetch,
    Project(String),
}

pub struct Proxy {
    upstream: String,
    with_user: String,
    local: String,
    service: String,
    turns: Mutex<Vec<(String, String)>>,
}

pub struct Access {
    proxy: Arc<Proxy>,
    token: String,
}

impl Drop for Access {
    fn drop(&mut self) {
        self.proxy
            .turns
            .lock()
            .expect("Gerrit tokens poisoned")
            .retain(|(t, _)| t != &self.token);
    }
}

impl Proxy {
    pub fn new(upstream: String, username: &str, port: u16) -> Arc<Self> {
        let mut named =
            reqwest::Url::parse(&format!("{upstream}/")).expect("validated Gerrit base URL");
        named
            .set_username(username)
            .expect("HTTP URLs accept a username");
        Arc::new(Self {
            upstream,
            with_user: named.into(),
            local: format!("http://{LOOPBACK}:{port}"),
            service: crate::store::random_hex(32),
            turns: Mutex::default(),
        })
    }

    pub fn scope(&self, given: &str) -> Option<Scope> {
        let matches =
            |t: &String| crate::shared::signature::constant_time_eq(given.as_bytes(), t.as_bytes());
        if matches(&self.service) {
            return Some(Scope::Fetch);
        }
        self.turns
            .lock()
            .expect("Gerrit tokens poisoned")
            .iter()
            .find(|(token, _)| matches(token))
            .map(|(_, project)| Scope::Project(project.clone()))
    }

    /// Keep the grant alive through retries and host runs, then revoke it with the turn.
    pub fn grant(
        self: &Arc<Self>,
        env: &mut Vec<(String, String)>,
        origin: &str,
    ) -> Option<Access> {
        let project = super::gerrit_project::for_grant(origin, &self.upstream)?;
        let token = crate::store::random_hex(32);
        self.turns
            .lock()
            .expect("Gerrit tokens poisoned")
            .push((token.clone(), project));
        self.configure(env, &token);
        env.extend([
            ("GERRIT_URL".into(), self.upstream.clone()),
            ("MOTHERSHIP_GERRIT_PROXY".into(), self.local.clone()),
            ("MOTHERSHIP_GERRIT_TOKEN".into(), token.clone()),
        ]);
        Some(Access {
            proxy: self.clone(),
            token,
        })
    }

    /// The service's own fetches may run outside a turn.
    pub fn git_env(&self) -> Vec<(String, String)> {
        let mut env = Vec::new();
        self.configure(&mut env, &self.service);
        env
    }

    fn configure(&self, env: &mut Vec<(String, String)>, token: &str) {
        let count = super::last_value(env, "GIT_CONFIG_COUNT")
            .map(str::to_owned)
            .or_else(|| std::env::var("GIT_CONFIG_COUNT").ok())
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let git = format!("{}/git/", self.local);
        // Match a whole URL prefix. Keep the grant out of remote URLs and FETCH_HEAD.
        let mut settings = vec![
            (format!("url.{git}.insteadOf"), self.with_user.clone()),
            (
                format!("url.{git}.insteadOf"),
                format!("{}/", self.upstream),
            ),
            (
                format!("http.{git}.extraHeader"),
                format!("Authorization: Bearer {token}"),
            ),
            (format!("http.{git}.followRedirects"), "false".into()),
            (format!("credential.{}.helper", self.local), String::new()),
        ];
        if token == self.service {
            // A service fetch never needs the sandbox HTTP proxy, even on Linux.
            settings.push((format!("http.{git}.proxy"), String::new()));
        }
        env.push((
            "GIT_CONFIG_COUNT".into(),
            (count + settings.len()).to_string(),
        ));
        for (i, (key, value)) in (count..).zip(settings) {
            env.push((format!("GIT_CONFIG_KEY_{i}"), key));
            env.push((format!("GIT_CONFIG_VALUE_{i}"), value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::last_value;

    #[test]
    fn grant_appends_git_settings_and_expires_with_the_turn() {
        let proxy = Proxy::new("https://example.org/gerrit".into(), "bot", 9001);
        let mut env = vec![("GIT_CONFIG_COUNT".into(), "2".into())];
        assert!(proxy.grant(&mut env, "https://other/app").is_none());
        let grant = proxy
            .grant(&mut env, "https://example.org/gerrit/a/team/app")
            .unwrap();
        let token = last_value(&env, "MOTHERSHIP_GERRIT_TOKEN").unwrap();
        assert_eq!(last_value(&env, "GIT_CONFIG_COUNT"), Some("7"));
        assert_eq!(
            last_value(&env, "GIT_CONFIG_VALUE_2"),
            Some("https://bot@example.org/gerrit/")
        );
        assert_eq!(
            last_value(&env, "GIT_CONFIG_VALUE_3"),
            Some("https://example.org/gerrit/")
        );
        assert_eq!(proxy.scope(token), Some(Scope::Project("team/app".into())));
        assert_eq!(proxy.scope(""), None);
        drop(grant);
        assert_eq!(proxy.scope(token), None);
        assert_eq!(proxy.scope(&proxy.service), Some(Scope::Fetch));
    }
}
