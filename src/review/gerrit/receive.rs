//! Verify every receive-pack command before sending any of the push to Gerrit.

use axum::{
    body::Body,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};

// Bound only the command list. The following pack can be arbitrarily large.
const MAX_COMMANDS: usize = 1024 * 1024;

pub(super) async fn checked(body: Body) -> Result<reqwest::Body, Box<Response>> {
    let mut stream = body.into_data_stream();
    let mut prefix = Vec::new();
    let mut offset = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
        let n = chunk.len().min(MAX_COMMANDS - prefix.len());
        prefix.extend_from_slice(&chunk[..n]);
        if complete(&prefix, &mut offset).map_err(|e| e.response(&prefix))? {
            let rest = chunk.slice(n..);
            let head = stream::iter([Ok(prefix.into()), Ok(rest)]);
            return Ok(reqwest::Body::wrap_stream(head.chain(stream)));
        }
        if prefix.len() == MAX_COMMANDS {
            return Err(Box::new(StatusCode::PAYLOAD_TOO_LARGE.into_response()));
        }
    }
    Err(Box::new(StatusCode::BAD_REQUEST.into_response()))
}

#[derive(Debug, PartialEq)]
enum Refusal {
    Http(StatusCode),
    Options(&'static str),
}

impl Refusal {
    fn response(self, prefix: &[u8]) -> Response {
        let reason = match self {
            Self::Http(status) => return status.into_response(),
            Self::Options(reason) => reason,
        };
        // Git hides HTTP error bodies. Send a fatal packet on the negotiated channel.
        let first = packet_len(&prefix[..4]).expect("validated packet length");
        let sideband = prefix[..first]
            .split(|&b| b == 0)
            .nth(1)
            .is_some_and(|caps| {
                caps.split(u8::is_ascii_whitespace)
                    .any(|c| c == b"side-band-64k")
            });
        let channel = if sideband { "\x03" } else { "ERR " };
        let line = format!("{channel}mothership: {reason}\n");
        let packet = format!("{:04x}{line}0000", line.len() + 4);
        (
            [(
                header::CONTENT_TYPE,
                "application/x-git-receive-pack-result",
            )],
            packet,
        )
            .into_response()
    }
}

fn packet_len(header: &[u8]) -> Result<usize, Refusal> {
    if !header.iter().all(u8::is_ascii_hexdigit) {
        return Err(Refusal::Http(StatusCode::BAD_REQUEST));
    }
    Ok(
        usize::from_str_radix(std::str::from_utf8(header).expect("ASCII hex"), 16)
            .expect("four hex digits fit in usize"),
    )
}

/// A pkt-line includes its four hex length bytes. A flush ends the command list. Git also
/// sends a lone flush to probe authentication before streaming a large push.
fn complete(bytes: &[u8], offset: &mut usize) -> Result<bool, Refusal> {
    while let Some(header) = bytes.get(*offset..*offset + 4) {
        let len = packet_len(header)?;
        match len {
            0 => return Ok(true),
            5..=65520 => {}
            _ => return Err(Refusal::Http(StatusCode::BAD_REQUEST)),
        }
        let Some(line) = bytes.get(*offset + 4..*offset + len) else {
            return Ok(false);
        };
        review_update(line, *offset == 0)?;
        *offset += len;
    }
    Ok(false)
}

fn review_update(line: &[u8], first: bool) -> Result<(), Refusal> {
    const FORBIDDEN: Refusal = Refusal::Http(StatusCode::FORBIDDEN);
    let Ok(line) = std::str::from_utf8(line) else {
        return Err(FORBIDDEN);
    };
    let line = line.strip_suffix('\n').unwrap_or(line);
    if line.contains(['\r', '\n']) {
        return Err(FORBIDDEN);
    }
    let command = match line.split_once('\0') {
        Some((command, caps)) if first && !caps.contains('\0') => {
            // Without this capability Gerrit treats everything after the flush as pack data.
            if caps.contains("push-options") {
                return Err(Refusal::Options(
                    "git push -o is disabled. Use refs/for/<branch>%topic=...",
                ));
            }
            command
        }
        Some(_) => return Err(FORBIDDEN),
        None => line,
    };
    let mut fields = command.split(' ');
    let (Some(old), Some(new), Some(name), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(FORBIDDEN);
    };
    let Some(branch) = name.strip_prefix("refs/for/") else {
        return Err(FORBIDDEN);
    };
    let branch = if let Some((branch, options)) = branch.split_once('%') {
        if !options.split(',').all(allowed_option) {
            return Err(Refusal::Options(
                "only topic, wip, ready, private, hashtag and m are allowed after %",
            ));
        }
        branch
    } else {
        branch
    };
    if matches!(old.len(), 40 | 64)
        && old.len() == new.len()
        && old
            .bytes()
            .chain(new.bytes())
            .all(|b| b.is_ascii_hexdigit())
        && new.bytes().any(|b| b != b'0')
        && !branch.contains("..")
        && !branch.split('/').any(str::is_empty)
        && !name.chars().any(char::is_control)
    {
        Ok(())
    } else {
        Err(FORBIDDEN)
    }
}

fn allowed_option(option: &str) -> bool {
    match option.split_once('=') {
        None => matches!(option, "wip" | "ready" | "private"),
        Some(("topic" | "hashtag" | "m", value)) => {
            // A message can contain percent-encoded punctuation.
            !value.is_empty()
                && value.split('%').skip(1).all(|part| {
                    part.as_bytes()
                        .get(..2)
                        .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
                })
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(name: &str, id: char) -> String {
        let line = format!("{} {} {name}", "0".repeat(40), id.to_string().repeat(40));
        format!("{:04x}{line}", line.len() + 4)
    }

    #[test]
    fn restricts_magic_on_every_command() {
        let first = packet(
            "refs/for/main%topic=A-1,wip,private,hashtag=fix,m=fix%21",
            'a',
        );
        for option in ["ready", "topic=release/x", "m=hello%2Cworld"] {
            let next = packet(&format!("refs/for/dev%{option}"), 'b');
            assert_eq!(
                complete(format!("{first}{next}0000").as_bytes(), &mut 0),
                Ok(true)
            );
        }
        for option in [
            "l=Code-Review+2,submit",
            "merged",
            "base=abc",
            "r=user",
            "notify",
            "topic=x,submit",
            "wip=true",
            "topic=",
            "m=x%submit",
            "ready,",
            "",
        ] {
            let next = packet(&format!("refs/for/dev%{option}"), 'b');
            assert!(
                matches!(
                    complete(format!("{first}{next}0000").as_bytes(), &mut 0),
                    Err(Refusal::Options(_))
                ),
                "{option}"
            );
        }
    }

    #[test]
    fn refuses_push_options_before_the_first_flush() {
        let first = packet(
            "refs/for/main\0report-status push-options side-band-64k",
            'a',
        );
        for tail in ["", "0000000asubmit0000PACK"] {
            assert!(matches!(
                complete(format!("{first}{tail}").as_bytes(), &mut 0),
                Err(Refusal::Options(_))
            ));
        }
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
                Err(Refusal::Http(StatusCode::FORBIDDEN))
            );
        }
        for id in ['0', 'g'] {
            assert_eq!(
                complete(packet("refs/for/main", id).as_bytes(), &mut 0),
                Err(Refusal::Http(StatusCode::FORBIDDEN))
            );
        }
        for bad in [b"0001", b"0004", b"ffff", b"+000"] {
            assert_eq!(
                complete(bad, &mut 0),
                Err(Refusal::Http(StatusCode::BAD_REQUEST))
            );
        }
    }
}
