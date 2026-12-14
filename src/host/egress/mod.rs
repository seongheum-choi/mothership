//! The egress proxy, which holds Codex turns and host runs to `<home>/allowed-domains` the way
//! Claude Code's sandbox proxy holds Bash: a run whose settings are limited to the list (see
//! [`crate::config::sandbox::network_restricted`]) can reach no host directly, only this proxy,
//! which mothership runs in-process and which refuses every host not on the list.
//!
//! On macOS the run's Seatbelt profile lets it connect only to localhost, which the proxy's TCP
//! port is on, and not to mothership's own `BIND` port there.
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

/// What a restricted run's Seatbelt profile adds: no connection but to localhost, where the
/// proxy and the servers the run starts itself listen, and there not to mothership's `bind`
/// port. Seatbelt's later rule wins, so the deny comes last.
fn seatbelt(bind: u16) -> String {
    format!(
        "(deny network-outbound (remote ip \"*:*\"))\n\
         (allow network-outbound (remote ip \"localhost:*\"))\n\
         (deny network-outbound (remote ip \"localhost:{bind}\"))\n"
    )
}

/// The port of `BIND` (`127.0.0.1:3456`, `[::]:3456`, `localhost:3456`).
fn port_of(bind: &str) -> Option<u16> {
    bind.rsplit_once(':')?.1.parse().ok()
}

/// The running proxy, and where restricted runs reach it.
pub struct Egress {
    /// Where `allowed-domains` is, read again for each connection.
    state: PathBuf,
    /// `None` when it could not start or no run can be confined.
    at: Option<At>,
}

enum At {
    /// Seatbelt: a TCP port on localhost, and mothership's `BIND` port, which runs may not reach.
    Tcp { port: u16, bind: u16 },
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
                port_of(&cfg.bind)
                    .ok_or_else(|| std::io::Error::other(format!("no port in BIND {}", cfg.bind)))
                    .and_then(|bind| {
                        let port = proxy::listen_tcp(state.clone(), proxy::MAX_CONNECTIONS)?;
                        Ok(At::Tcp { port, bind })
                    })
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
    /// Seatbelt's profile, `argv[2]`, gets [`seatbelt`]; bubblewrap runs inside another
    /// bubblewrap that has a network namespace of its own and the [`bridge`] in it, outside the
    /// inner one's seccomp filter, which refuses the bridge's Unix socket, and its PID namespace,
    /// so the run cannot reach the bridge.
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
            Some(At::Tcp { bind, .. }) => {
                let mut argv = argv;
                argv.get_mut(2)
                    .ok_or("no Seatbelt profile")?
                    .push_str(&seatbelt(*bind));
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
            Some(At::Tcp { port, .. }) => port,
            Some(At::Unix { .. }) => BRIDGE_PORT,
            None => return Vec::new(),
        };
        let url = format!("http://127.0.0.1:{port}");
        let local = "localhost,127.0.0.1,::1".to_string();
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
    fn finds_the_port_of_bind() {
        assert_eq!(port_of("127.0.0.1:3456"), Some(3456));
        assert_eq!(port_of("[::]:8080"), Some(8080));
        assert_eq!(port_of("localhost:3456"), Some(3456));
        assert_eq!(port_of("localhost"), None);
    }

    #[test]
    fn sends_a_restricted_run_through_the_proxy() {
        let strict = json!({"sandbox": {"network": {"strictAllowlist": true}}});
        assert!(
            Egress::off()
                .confine("/usr/bin/bwrap", &strict, vec![])
                .is_err()
        );

        let argv = ["/usr/bin/sandbox-exec", "-p", "(version 1)\n"].map(String::from);
        let profile = |bind| {
            egress(At::Tcp { port: 4000, bind })
                .confine("/usr/bin/sandbox-exec", &strict, argv.to_vec())
                .unwrap()
                .remove(2)
        };
        assert_eq!(
            profile(3456),
            "(version 1)\n(deny network-outbound (remote ip \"*:*\"))\n\
             (allow network-outbound (remote ip \"localhost:*\"))\n\
             (deny network-outbound (remote ip \"localhost:3456\"))\n"
        );
        assert!(
            profile(8080).ends_with("(deny network-outbound (remote ip \"localhost:8080\"))\n")
        );
        let tcp = egress(At::Tcp {
            port: 4000,
            bind: 3456,
        });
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
