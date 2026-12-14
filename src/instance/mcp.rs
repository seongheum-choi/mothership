//! The Linear MCP config every agent gets, whichever surface it is for: it points at the proxy
//! `linear/` serves at [`PATH`], which lets in only requests whose bearer it [`admits`].

use crate::config::Config;
use anyhow::Result;
use serde_json::json;
use std::{net::SocketAddr, path::PathBuf, sync::LazyLock};

pub const PATH: &str = "/linear/mcp";

/// What agents present to the proxy, which can be reached wherever the webhooks can. New on
/// each start, since a restart waits for running turns first.
static SECRET: LazyLock<String> = LazyLock::new(|| crate::store::random_hex(32));

/// Whether `given` is the secret, compared in constant time; the secret itself stays here.
pub fn admits(given: &str) -> bool {
    crate::shared::signature::constant_time_eq(given.as_bytes(), SECRET.as_bytes())
}

/// The MCP config pointing session `key`'s agent at the proxy.
pub fn config(cfg: &Config, key: &str) -> Result<PathBuf> {
    let config = json!({ "mcpServers": { "linear": {
        "type": "http",
        "url": format!("http://{}{PATH}", local_addr(&cfg.bind)),
        "headers": { "Authorization": format!("Bearer {}", *SECRET) },
    }}});
    let dir = cfg.home.join("mcp");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", crate::store::file_name(key)));
    crate::store::write_private(&path, &serde_json::to_vec(&config)?)?;
    Ok(path)
}

/// Where a local client reaches `bind`: a wildcard address is reached through loopback.
fn local_addr(bind: &str) -> String {
    match bind.parse::<SocketAddr>() {
        Ok(SocketAddr::V4(a)) if a.ip().is_unspecified() => format!("127.0.0.1:{}", a.port()),
        Ok(SocketAddr::V6(a)) if a.ip().is_unspecified() => format!("[::1]:{}", a.port()),
        _ => bind.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::local_addr;

    #[test]
    fn local_addr_reaches_wildcards_through_loopback() {
        assert_eq!(local_addr("0.0.0.0:3456"), "127.0.0.1:3456");
        assert_eq!(local_addr("[::]:3456"), "[::1]:3456");
        assert_eq!(local_addr("127.0.0.1:3456"), "127.0.0.1:3456");
        assert_eq!(local_addr("10.0.0.2:80"), "10.0.0.2:80");
        assert_eq!(local_addr("localhost:3456"), "localhost:3456");
    }
}
