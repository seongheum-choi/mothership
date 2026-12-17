//! Ordered Claude credentials. Only the selected token goes into a Claude process.

use super::{git_credentials::PASSWORD, vars::Vars};
use sha2::{Digest, Sha256};

const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const LIST: &str = "CLAUDE_CODE_OAUTH_TOKENS";

/// Only Claude may inherit the service's OAuth credentials.
pub fn host_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    cmd.env_remove(TOKEN).env_remove(LIST).env_remove(PASSWORD);
    cmd
}

/// For git invocations that rebuild the environment after clearing it.
pub fn host_env() -> impl Iterator<Item = (String, String)> {
    std::env::vars().filter(|(key, _)| key != TOKEN && key != LIST && key != PASSWORD)
}

pub struct Accounts {
    tokens: Vec<String>,
}

impl Accounts {
    pub(super) fn load(vars: &Vars, keys: &mut Vec<String>) -> Self {
        let mut tokens = vars.list(LIST);
        // The original token reaches Claude by inheritance or through AGENT_ENV.
        if tokens.is_empty() {
            let token = if keys.iter().any(|k| k == TOKEN) {
                vars.resolve_keys(&[TOKEN.into()]).pop().map(|(_, v)| v)
            } else {
                std::env::var(TOKEN).ok()
            };
            tokens.extend(token);
        }
        keys.retain(|k| k != TOKEN && k != LIST);
        Self { tokens }
    }

    pub fn limit_keys(&self) -> Vec<String> {
        // A reorder must not transfer a limit to another token. With no token Claude
        // uses its own login, which still has a single usage limit.
        if self.tokens.is_empty() {
            vec!["default".into()]
        } else {
            self.tokens
                .iter()
                .map(|t| {
                    let digest = Sha256::digest(t);
                    let head = digest[..16].try_into().expect("SHA-256 is 32 bytes");
                    format!("{:032x}", u128::from_be_bytes(head))
                })
                .collect()
        }
    }

    pub fn apply(&self, index: usize, env: &mut Vec<(String, String)>) {
        env.retain(|(k, _)| k != TOKEN);
        if let Some(token) = self.tokens.get(index) {
            env.push((TOKEN.into(), token.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_commands_remove_inherited_credentials() {
        let cmd = host_command("mise");
        for name in [TOKEN, LIST, PASSWORD] {
            assert!(cmd.get_envs().any(|(k, v)| k == name && v.is_none()));
        }
    }

    #[test]
    fn limits_follow_tokens_and_only_one_token_is_forwarded() {
        let a = Accounts {
            tokens: vec!["one".into(), "two".into()],
        };
        let b = Accounts {
            tokens: vec!["two".into()],
        };
        assert_eq!(a.limit_keys()[1], b.limit_keys()[0]);
        assert_ne!(a.limit_keys()[0], a.limit_keys()[1]);
        let mut env = vec![];
        a.apply(0, &mut env);
        a.apply(1, &mut env);
        assert_eq!(env, [(TOKEN.into(), "two".into())]);
        let login = Accounts { tokens: vec![] };
        login.apply(0, &mut env);
        assert_eq!(env.len(), 0);
        assert_eq!(login.limit_keys(), ["default"]);
    }
}
