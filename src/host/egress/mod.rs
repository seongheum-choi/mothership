//! The egress proxy, which holds Codex turns and host runs to `<home>/allowed-domains` the way
//! Claude Code's sandbox proxy holds Bash: a run whose settings are limited to the list (see
//! [`crate::config::sandbox::network_restricted`]) can reach no host directly, only this proxy,
//! which mothership runs in-process and which refuses every host not on the list.
//!
//! On macOS the run's Seatbelt profile lets it connect only to localhost, where the proxy's TCP
//! port is, and so to every local service, mothership's `BIND` port among them.
//! On Linux the run gets a network namespace of its own with nothing but its loopback; the
//! [`bridge`] in that namespace hands each connection to its loopback port on to the proxy's
//! Unix socket.

mod allow;
mod bridge;
mod proxy;
mod relay;
mod request;

pub use bridge::{COMMAND, run as bridge};

use crate::config::{Config, sandbox::network_restricted};
use serde_json::Value;
use std::path::PathBuf;

/// The port the [`bridge`] listens on in a Linux run's own network namespace, where no other
/// process listens.
const BRIDGE_PORT: u16 = 3128;

/// What a restricted run's Seatbelt profile adds: no connection but to localhost. It cannot
/// leave out `BIND`'s port: on macOS 27, a deny of one localhost port after these denies them
/// all, and every other form tried either denies them all or none.
const SEATBELT: &str = "(deny network-outbound (remote ip \"*:*\"))\n\
                        (allow network-outbound (remote ip \"localhost:*\"))\n";

/// The running proxy, and where restricted runs reach it.
pub struct Egress {
    /// Where `allowed-domains` is, read again for each connection.
    state: PathBuf,
    /// `None` when it could not start or no run can be confined.
    at: Option<At>,
}

enum At {
    /// Seatbelt: a TCP port on localhost.
    Tcp(u16),
    /// bubblewrap: the proxy's Unix socket, and the binary whose [`bridge`] reaches it.
    Unix { socket: PathBuf, exe: PathBuf },
}

impl Egress {
    /// Starts the proxy for `HOST_SANDBOX`: on a Unix socket in the run root for bubblewrap, on
    /// a localhost port for Seatbelt; none without the sandbox, where no run starts. A proxy that
    /// cannot start is logged, and restricted runs then fail rather than run unrestricted.
    pub fn start(cfg: &Config) -> Self {
        let state = cfg.home.clone();
        let at = cfg.agent.host_sandbox.as_deref().and_then(|sandbox| {
            let started = if super::is_bwrap(sandbox) {
                let socket = super::run_root(&cfg.home).join("egress.sock");
                std::env::current_exe().and_then(|exe| {
                    proxy::listen_unix(&socket, state.clone(), proxy::MAX_CONNECTIONS)?;
                    Ok(At::Unix { socket, exe })
                })
            } else {
                proxy::listen_tcp(state.clone(), proxy::MAX_CONNECTIONS).map(At::Tcp)
            };
            started
                .inspect_err(|e| tracing::error!("the egress proxy did not start: {e}"))
                .ok()
        });
        let missing = allow::missing_for_codex(&state);
        if at.is_some() && !missing.is_empty() {
            tracing::warn!(
                "{} leaves out {}, which Codex needs: Codex turns, and turns moved to Codex at \
                 Claude's usage limit, will fail",
                crate::config::sandbox::allowed_domains(&state).display(),
                missing.join(", ")
            );
        }
        Self { state, at }
    }

    /// A local gateway must not give a turn access to a host absent from its allowlist.
    pub fn permits_url(&self, url: &str) -> bool {
        reqwest::Url::parse(url).is_ok_and(|url| {
            url.host_str()
                .is_some_and(|host| allow::allowed(&self.state, host).is_some())
        })
    }

    /// No proxy: restricted runs fail.
    #[cfg(test)]
    pub fn off() -> Self {
        Self {
            state: PathBuf::new(),
            at: None,
        }
    }

    /// `argv` (a run's command line before the program under `sandbox`, from
    /// [`super::confinement`]) with no way out but the proxy when `settings` are restricted:
    /// Seatbelt's profile, `argv[2]`, gets [`SEATBELT`]; bubblewrap runs inside another
    /// bubblewrap that has a network namespace of its own and the [`bridge`] in it, outside the
    /// inner one's seccomp filter and Landlock domain, either of which refuses the bridge the
    /// proxy's Unix socket, and its PID namespace, so the run cannot reach the bridge.
    pub(super) fn confine(
        &self,
        sandbox: &str,
        settings: &Value,
        argv: Vec<String>,
    ) -> Result<Vec<String>, String> {
        if !network_restricted(settings) {
            return Ok(argv);
        }
        match &self.at {
            None => Err(format!(
                "{} limits the network, and the egress proxy that would let this run through \
                 is not running",
                crate::config::sandbox::allowed_domains(&self.state).display()
            )),
            Some(At::Tcp(_)) => {
                let mut argv = argv;
                argv.get_mut(2)
                    .ok_or("no Seatbelt profile")?
                    .push_str(SEATBELT);
                Ok(argv)
            }
            Some(At::Unix { socket, exe }) => {
                let outer = [
                    sandbox,
                    "--die-with-parent",
                    "--unshare-net",
                    "--dev-bind",
                    "/",
                    "/",
                    "--",
                ];
                let mut all: Vec<String> = outer.map(String::from).to_vec();
                all.extend([
                    exe.display().to_string(),
                    bridge::COMMAND.into(),
                    socket.display().to_string(),
                    BRIDGE_PORT.to_string(),
                    "--".into(),
                ]);
                all.extend(argv);
                Ok(all)
            }
        }
    }

    /// What a run under `settings` gets in its environment, after the agent's: the proxy, for
    /// every tool that reads the usual variables, when `settings` are restricted.
    pub(super) fn env(&self, settings: &Value) -> Vec<(String, String)> {
        let port = match self.at {
            _ if !network_restricted(settings) => return Vec::new(),
            Some(At::Tcp(port)) => port,
            Some(At::Unix { .. }) => BRIDGE_PORT,
            None => return Vec::new(),
        };
        let url = format!("http://127.0.0.1:{port}");
        let mut local = "localhost,127.0.0.1,::1".to_string();
        if matches!(self.at, Some(At::Unix { .. })) {
            // Unlike Claude Bash, this namespace has its own bridge to the Gerrit socket.
            local.push(',');
            local.push_str(crate::config::git_credentials::LOOPBACK);
        }
        let mut env: Vec<(String, String)> = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"]
            .into_iter()
            .flat_map(|k| [k.to_string(), k.to_ascii_lowercase()])
            .map(|k| (k, url.clone()))
            .collect();
        env.extend([
            ("NO_PROXY".into(), local.clone()),
            ("no_proxy".into(), local),
            // Node's own `fetch` reads the variables above only when told to.
            ("NODE_USE_ENV_PROXY".into(), "1".into()),
        ]);
        env
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn egress(at: At) -> Egress {
        Egress {
            state: PathBuf::from("/h/.m"),
            at: Some(at),
        }
    }

    #[test]
    fn leaves_an_open_run_alone() {
        let argv = vec!["/usr/bin/bwrap".to_string(), "--".into()];
        let open = json!({});
        let unix = egress(At::Unix {
            socket: "/s".into(),
            exe: "/m".into(),
        });
        assert_eq!(
            unix.confine("/usr/bin/bwrap", &open, argv.clone()).unwrap(),
            argv
        );
        assert_eq!(unix.env(&open), Vec::new());
        assert_eq!(
            Egress::off()
                .confine("/usr/bin/bwrap", &open, argv.clone())
                .unwrap(),
            argv
        );
    }

    #[test]
    fn sends_a_restricted_run_through_the_proxy() {
        let strict = json!({"sandbox": {"network": {"strictAllowlist": true}}});
        assert!(
            Egress::off()
                .confine("/usr/bin/bwrap", &strict, vec![])
                .is_err()
        );

        let tcp = egress(At::Tcp(4000));
        let argv = ["/usr/bin/sandbox-exec", "-p", "(version 1)\n"].map(String::from);
        let made = tcp
            .confine("/usr/bin/sandbox-exec", &strict, argv.to_vec())
            .unwrap();
        assert_eq!(
            made[2],
            "(version 1)\n(deny network-outbound (remote ip \"*:*\"))\n\
             (allow network-outbound (remote ip \"localhost:*\"))\n"
        );
        let env = tcp.env(&strict);
        assert!(env.contains(&("https_proxy".into(), "http://127.0.0.1:4000".into())));
        assert!(env.contains(&("NO_PROXY".into(), "localhost,127.0.0.1,::1".into())));

        let unix = egress(At::Unix {
            socket: "/s".into(),
            exe: "/m".into(),
        });
        let made = unix
            .confine(
                "/usr/bin/bwrap",
                &strict,
                ["/bin/sh", "--"].map(String::from).to_vec(),
            )
            .unwrap();
        let want = [
            "/usr/bin/bwrap",
            "--die-with-parent",
            "--unshare-net",
            "--dev-bind",
            "/",
            "/",
            "--",
            "/m",
            bridge::COMMAND,
            "/s",
            "3128",
            "--",
            "/bin/sh",
            "--",
        ];
        assert_eq!(made, want);
        assert!(
            unix.env(&strict)
                .contains(&("HTTP_PROXY".into(), "http://127.0.0.1:3128".into()))
        );
    }
}
