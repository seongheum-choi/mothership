//! A request's head as the proxy reads it: `CONNECT host:port` for TLS, or an absolute `http://`
//! request, whose head is rewritten for the host it names.

/// Headers for the proxy, for a connection the client would keep open for other hosts' requests,
/// or, for `host`, one the proxy sets itself from the request's authority.
const DROPPED: [&str; 5] = [
    "connection",
    "proxy-connection",
    "proxy-authorization",
    "keep-alive",
    "host",
];

/// Where a request goes, and for plain HTTP the head to send there.
#[derive(Debug, PartialEq)]
pub(super) struct Request {
    pub host: String,
    pub port: u16,
    /// `None` for `CONNECT`, whose client speaks to the host itself once connected.
    pub forward: Option<String>,
}

pub(super) fn parse(head: &str) -> Result<Request, &'static str> {
    let mut lines = head.split("\r\n");
    // A bare CR or LF would end a line for an upstream that accepts it (nginx takes a bare LF),
    // and a folded line would join the one before: either could smuggle a second request, with
    // a `Host` of its own, past the rewrite below.
    let smuggled = |(i, line): (usize, &str)| {
        line.contains(['\r', '\n']) || (i > 0 && line.starts_with([' ', '\t']))
    };
    if lines.clone().enumerate().any(smuggled) {
        return Err("a bare CR or LF, or a folded header line, in the request head");
    }
    let line: Vec<&str> = lines.next().unwrap_or_default().split(' ').collect();
    let [method, target, version] = line[..] else {
        return Err("not an HTTP request");
    };
    if method == "CONNECT" {
        let (host, port) = authority(target, None)?;
        return Ok(Request {
            host,
            port,
            forward: None,
        });
    }
    let rest = target
        .strip_prefix("http://")
        .ok_or("only CONNECT and http:// requests go through this proxy")?;
    let (at, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let (host, port) = authority(at, Some(80))?;
    let slash = if path.starts_with('/') { "" } else { "/" };
    // The checked authority, not the client's `Host`, which could name another site behind the
    // same CDN as the allowed host (domain fronting).
    let mut forward = format!("{method} {slash}{path} {version}\r\nHost: {at}\r\n");
    for line in lines {
        let name = line.split(':').next().unwrap_or_default();
        if !DROPPED.contains(&name.trim().to_ascii_lowercase().as_str()) {
            forward.push_str(line);
            forward.push_str("\r\n");
        }
    }
    // One request per connection, so a client cannot send the next to another host through it.
    forward.push_str("Connection: close\r\n\r\n");
    Ok(Request {
        host,
        port,
        forward: Some(forward),
    })
}

/// `host[:port]` or `[v6]:port`, lowercased, with `default` for a missing port.
fn authority(at: &str, default: Option<u16>) -> Result<(String, u16), &'static str> {
    let (host, port) = match at.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => {
            (host, Some(port.parse().map_err(|_| "not a port")?))
        }
        _ => (at, None),
    };
    let port = port.or(default).ok_or("no port")?;
    let host = (host.strip_prefix('['))
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':');
    if host.is_empty() || !host.chars().all(valid) {
        return Err("not a host name");
    }
    Ok((host.to_ascii_lowercase(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_where_a_request_goes() {
        let connect = parse("CONNECT API.github.com:443 HTTP/1.1\r\nHost: x").unwrap();
        assert_eq!(
            connect,
            Request {
                host: "api.github.com".into(),
                port: 443,
                forward: None
            }
        );
        let v6 = parse("CONNECT [::1]:8443 HTTP/1.1").unwrap();
        assert_eq!((v6.host.as_str(), v6.port), ("::1", 8443));

        let get = parse(
            "GET http://example.com:8080?q=1 HTTP/1.1\r\nHost: example.com:8080\r\n\
             Proxy-Connection: keep-alive\r\nConnection: keep-alive\r\nAccept: */*",
        )
        .unwrap();
        assert_eq!((get.host.as_str(), get.port), ("example.com", 8080));
        assert_eq!(
            get.forward.unwrap(),
            "GET /?q=1 HTTP/1.1\r\nHost: example.com:8080\r\nAccept: */*\r\n\
             Connection: close\r\n\r\n"
        );
        let plain = parse("GET http://example.com/a/b HTTP/1.0").unwrap();
        assert_eq!(plain.port, 80);
        assert!(
            plain
                .forward
                .unwrap()
                .starts_with("GET /a/b HTTP/1.0\r\nHost: example.com\r\n")
        );

        for bad in [
            "CONNECT github.com HTTP/1.1",
            "CONNECT github.com:x HTTP/1.1",
            "CONNECT a\u{7f}b:443 HTTP/1.1",
            "GET https://github.com/ HTTP/1.1",
            "GET http://user@github.com/ HTTP/1.1",
            "GET /",
            "GET http://a.example/ HTTP/1.1\r\nAccept: x\n\nGET / HTTP/1.1\nHost: evil.example",
            "GET http://a.example/ HTTP/1.1\nHost: evil.example",
            "GET http://a.example/ HTTP/1.1\r\nAccept: x\rHost: evil.example",
            "GET http://a.example/ HTTP/1.1\r\nAccept: x\r\n Host: evil.example",
            "GET http://a.example/ HTTP/1.1\r\nAccept: x\r\n\tHost: evil.example",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sends_the_requests_authority_as_its_host() {
        let fronted = parse(
            "GET http://allowed.example/x HTTP/1.1\r\nhost: other.example\r\n\
             HOST : third.example\r\nAccept: */*",
        )
        .unwrap();
        assert_eq!(
            fronted.forward.unwrap(),
            "GET /x HTTP/1.1\r\nHost: allowed.example\r\nAccept: */*\r\nConnection: close\r\n\r\n"
        );
    }
}
