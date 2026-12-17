//! Local Gerrit access for Git and review tools. Only mothership knows the HTTP password.

use std::sync::{Arc, Mutex};

pub const PASSWORD: &str = "GERRIT_HTTP_PASSWORD";

pub struct Proxy {
    upstream: String,
    with_user: String,
    local: String,
    service: String,
    turns: Mutex<Vec<String>>,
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
            .retain(|t| t != &self.token);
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
            local: format!("http://127.0.0.1:{port}"),
            service: crate::store::random_hex(32),
            turns: Mutex::default(),
        })
    }

    pub fn admits(&self, given: &str, fetch: bool) -> bool {
        let matches =
            |t: &String| crate::shared::signature::constant_time_eq(given.as_bytes(), t.as_bytes());
        (fetch && matches(&self.service))
            || self
                .turns
                .lock()
                .expect("Gerrit tokens poisoned")
                .iter()
                .any(matches)
    }

    /// Keep the grant alive through retries and host runs, then revoke it with the turn.
    pub fn grant(self: &Arc<Self>, env: &mut Vec<(String, String)>) -> Access {
        let token = crate::store::random_hex(32);
        self.turns
            .lock()
            .expect("Gerrit tokens poisoned")
            .push(token.clone());
        self.configure(env, &token);
        env.extend([
            ("GERRIT_URL".into(), self.upstream.clone()),
            ("MOTHERSHIP_GERRIT_PROXY".into(), self.local.clone()),
            ("MOTHERSHIP_GERRIT_TOKEN".into(), token.clone()),
        ]);
        Access {
            proxy: self.clone(),
            token,
        }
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
        let settings = [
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
        let grant = proxy.grant(&mut env);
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
        assert!(proxy.admits(token, false));
        assert!(!proxy.admits("", true));
        drop(grant);
        assert!(!proxy.admits(token, true));
        assert!(proxy.admits(&proxy.service, true));
        assert!(!proxy.admits(&proxy.service, false));
    }
}
