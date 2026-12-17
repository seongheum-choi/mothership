//! Verify every receive-pack command before sending any of the push to Gerrit.

use axum::{body::Body, http::StatusCode};
use futures_util::{StreamExt, stream};

// Bound only the command list. The following pack can be arbitrarily large.
const MAX_COMMANDS: usize = 1024 * 1024;

pub(super) async fn checked(body: Body) -> Result<reqwest::Body, StatusCode> {
    let mut stream = body.into_data_stream();
    let mut prefix = Vec::new();
    let mut offset = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
        let n = chunk.len().min(MAX_COMMANDS - prefix.len());
        prefix.extend_from_slice(&chunk[..n]);
        if complete(&prefix, &mut offset)? {
            let rest = chunk.slice(n..);
            let head = stream::iter([Ok(prefix.into()), Ok(rest)]);
            return Ok(reqwest::Body::wrap_stream(head.chain(stream)));
        }
        if prefix.len() == MAX_COMMANDS {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
    }
    Err(StatusCode::BAD_REQUEST)
}

/// A pkt-line includes its four hex length bytes. A flush ends the command list. Git also
/// sends a lone flush to probe authentication before streaming a large push.
fn complete(bytes: &[u8], offset: &mut usize) -> Result<bool, StatusCode> {
    while let Some(header) = bytes.get(*offset..*offset + 4) {
        if !header.iter().all(u8::is_ascii_hexdigit) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let len = usize::from_str_radix(std::str::from_utf8(header).expect("ASCII hex"), 16)
            .expect("four hex digits fit in usize");
        match len {
            0 => return Ok(true),
            5..=65520 => {}
            _ => return Err(StatusCode::BAD_REQUEST),
        }
        let Some(line) = bytes.get(*offset + 4..*offset + len) else {
            return Ok(false);
        };
        if !review_update(line, *offset == 0) {
            return Err(StatusCode::FORBIDDEN);
        }
        *offset += len;
    }
    Ok(false)
}

fn review_update(line: &[u8], first: bool) -> bool {
    let Ok(line) = std::str::from_utf8(line) else {
        return false;
    };
    let line = line.strip_suffix('\n').unwrap_or(line);
    if line.contains(['\r', '\n']) {
        return false;
    }
    let command = match line.split_once('\0') {
        Some((command, caps)) if first && !caps.contains('\0') => command,
        Some(_) => return false,
        None => line,
    };
    let mut fields = command.split(' ');
    let (Some(old), Some(new), Some(name), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return false;
    };
    let Some(branch) = name.strip_prefix("refs/for/") else {
        return false;
    };
    matches!(old.len(), 40 | 64)
        && old.len() == new.len()
        && old
            .bytes()
            .chain(new.bytes())
            .all(|b| b.is_ascii_hexdigit())
        && new.bytes().any(|b| b != b'0')
        && !branch.starts_with('%')
        && !branch.contains("..")
        && !branch.split('/').any(str::is_empty)
        && !branch.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(name: &str, id: char) -> String {
        let line = format!("{} {} {name}", "0".repeat(40), id.to_string().repeat(40));
        format!("{:04x}{line}", line.len() + 4)
    }

    #[test]
    fn checks_all_packets_even_across_chunks() {
        let first = packet("refs/for/main%topic=A-1\0report-status side-band-64k", 'a');
        let next = packet("refs/for/feature/x", 'b');
        let push = format!("{first}{next}0000PACK");
        let mut offset = 0;
        for i in 0..push.len() - 4 {
            assert_eq!(complete(&push.as_bytes()[..i], &mut offset), Ok(false));
        }
        assert_eq!(complete(push.as_bytes(), &mut offset), Ok(true));
        assert_eq!(complete(b"0000", &mut 0), Ok(true));
        for name in [
            "refs/heads/main",
            "refs/meta/config",
            "refs/for/",
            "refs/for/../heads/main",
            "refs/for/main\0extra",
        ] {
            let mixed = format!("{first}{}0000", packet(name, 'a'));
            assert_eq!(
                complete(mixed.as_bytes(), &mut 0),
                Err(StatusCode::FORBIDDEN)
            );
        }
        for id in ['0', 'g'] {
            assert_eq!(
                complete(packet("refs/for/main", id).as_bytes(), &mut 0),
                Err(StatusCode::FORBIDDEN)
            );
        }
        for bad in [b"0001", b"0004", b"ffff", b"+000"] {
            assert_eq!(complete(bad, &mut 0), Err(StatusCode::BAD_REQUEST));
        }
    }
}
