//! What `allowed-domains` lets a run reach through the proxy: the hosts it names, and the
//! addresses they resolve to, internal ones only for a host named by its address or `localhost`.

use std::{
    net::{IpAddr, SocketAddr},
    path::Path,
};

/// The hosts Codex itself reaches, which a list for Codex turns must hold.
const CODEX_HOSTS: [&str; 3] = ["api.openai.com", "auth.openai.com", "chatgpt.com"];

/// Whether `allowed-domains` under `state` lets a run reach `host`: `None` when it does not,
/// else whether it may reach `host` at an internal address. Without the file, every host and
/// address, as a run is restricted only while the file is there.
pub(super) fn allowed(state: &Path, host: &str) -> Option<bool> {
    let Some(list) = crate::config::sandbox::allowed_hosts(state) else {
        return Some(true);
    };
    list.iter().any(|pattern| matches(pattern, host)).then(|| {
        list.iter()
            .any(|p| literal(p) && p.eq_ignore_ascii_case(host))
    })
}

/// The hosts Codex needs that `allowed-domains` under `state` leaves out; none without the file.
pub(super) fn missing_for_codex(state: &Path) -> Vec<&'static str> {
    let Some(list) = crate::config::sandbox::allowed_hosts(state) else {
        return Vec::new();
    };
    CODEX_HOSTS
        .into_iter()
        .filter(|host| !list.iter().any(|pattern| matches(pattern, host)))
        .collect()
}

/// `pattern` as Claude Code's sandbox reads it: a host itself, or `*.` and a domain for any host
/// under that domain but not the domain itself.
fn matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(domain) => host
            .strip_suffix(domain)
            .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
        None => host == pattern,
    }
}

/// A pattern that names a machine directly, so the list means to reach it wherever it is.
fn literal(pattern: &str) -> bool {
    pattern.parse::<IpAddr>().is_ok() || pattern.eq_ignore_ascii_case("localhost")
}

/// The addresses of `resolved` a run may connect to: all when `internal` is allowed, else the
/// public ones, so an allowed name cannot lead to mothership's own port, the machine's other
/// services, the local network or a cloud metadata endpoint.
pub(super) fn reachable(
    resolved: impl IntoIterator<Item = SocketAddr>,
    internal: bool,
) -> Vec<SocketAddr> {
    resolved
        .into_iter()
        .filter(|addr| internal || !is_internal(addr.ip()))
        .collect()
}

/// Loopback, unspecified (which reaches the loopback), link-local, private or shared address
/// space, or a multicast or broadcast address; IPv4 mapped into IPv6 counts as itself.
fn is_internal(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_private()
                || v4.is_broadcast()
                || v4.is_multicast()
                || a == 0
                // 100.64.0.0/10, carrier-grade NAT, where Tailscale's addresses are.
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unicast_link_local()
                || v6.is_unique_local()
                || v6.is_multicast()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_hosts_and_subdomains() {
        assert!(matches("github.com", "github.com"));
        assert!(!matches("github.com", "api.github.com"));
        assert!(matches("*.npmjs.org", "registry.npmjs.org"));
        assert!(matches("*.NPMjs.org", "a.b.npmjs.org"));
        assert!(!matches("*.npmjs.org", "npmjs.org"));
        assert!(!matches("*.npmjs.org", "evilnpmjs.org"));
    }

    #[test]
    fn lets_internal_addresses_through_only_for_a_literal_on_the_list() {
        let state = std::env::temp_dir().join(format!("mothership-allow-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        assert_eq!(allowed(&state, "anything.example"), Some(true));
        let list = "github.com\n*.internal.example\nLOCALHOST\n10.0.0.5\n*.0.1\n";
        std::fs::write(state.join("allowed-domains"), list).unwrap();
        assert_eq!(allowed(&state, "github.com"), Some(false));
        assert_eq!(allowed(&state, "db.internal.example"), Some(false));
        assert_eq!(allowed(&state, "localhost"), Some(true));
        assert_eq!(allowed(&state, "10.0.0.5"), Some(true));
        // Allowed by a wildcard, not named as itself.
        assert_eq!(allowed(&state, "127.0.0.1"), Some(false));
        assert_eq!(allowed(&state, "example.com"), None);
        assert_eq!(missing_for_codex(&state), CODEX_HOSTS);
        std::fs::write(state.join("allowed-domains"), "*.openai.com\nchatgpt.com\n").unwrap();
        assert_eq!(missing_for_codex(&state), [] as [&str; 0]);
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn refuses_an_allowed_name_that_resolves_to_an_internal_address() {
        let addrs = |ips: &[&str]| -> Vec<SocketAddr> {
            ips.iter()
                .map(|ip| SocketAddr::new(ip.parse().unwrap(), 443))
                .collect()
        };
        let internal = addrs(&[
            "127.0.0.1",
            "0.0.0.0",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.100.100.100",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
        ]);
        assert_eq!(reachable(internal.clone(), false), []);
        assert_eq!(reachable(internal.clone(), true), internal);
        let public = addrs(&["140.82.112.3", "2606:4700::1111", "100.128.0.1"]);
        let mixed = [internal, public.clone()].concat();
        assert_eq!(reachable(mixed, false), public);
    }
}
