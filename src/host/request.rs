//! What a session asks mothership to run: a request file in its `runs/` directory, read by
//! `files.rs`, parsed.

use super::files::plain;
use crate::shared::{Runner, efforts, limits::Limits};
use serde_json::Value;

#[derive(Debug, PartialEq)]
pub enum Request {
    Codex(CodexRun),
    /// One of the repository's `commands`, by name.
    Command(String),
    /// A command in a disposable container: see [`super::container`].
    Sandbox(super::sandbox::SandboxRun),
    /// A rebase or reset that may change `.claude/`: see [`super::git`].
    Git(super::git::Op),
}

/// A Codex run: the prompt it gets on stdin, and what shapes its final message.
#[derive(Debug, PartialEq)]
pub struct CodexRun {
    pub prompt: String,
    /// A JSON schema the final message must match (`--output-schema`); its answer is that
    /// JSON rather than the message text.
    pub schema: Option<Value>,
    pub effort: Option<String>,
    pub model: Option<String>,
}

/// `{"kind": "codex", "prompt": …, "schema"?: {…}, "effort"?: …, "model"?: …}` or
/// `{"kind": "command", "name": …}`, a `sandbox` request (see [`super::sandbox::parse`]) or a
/// `git` one (see [`super::git::parse`]).
pub fn parse(text: &str, sandbox: &Result<Limits, String>) -> Result<Request, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    match value["kind"].as_str() {
        Some("codex") => codex(&value).map(Request::Codex),
        Some("command") => match value["name"].as_str() {
            Some(name) if plain(name) => Ok(Request::Command(name.to_string())),
            _ => Err("`name` must name one of the repository's commands".into()),
        },
        Some("sandbox") => {
            let ceiling = sandbox.as_ref().map_err(|e| {
                format!("this repository's `sandbox_limits` in repos.json are invalid: {e}")
            })?;
            super::sandbox::parse(&value, ceiling).map(Request::Sandbox)
        }
        Some("git") => super::git::parse(&value).map(Request::Git),
        _ => Err("`kind` must be \"codex\", \"command\", \"sandbox\" or \"git\"".into()),
    }
}

fn codex(value: &Value) -> Result<CodexRun, String> {
    let prompt = value["prompt"]
        .as_str()
        .filter(|p| !p.trim().is_empty())
        .ok_or("`prompt` must be a non-empty string")?;
    let schema = match &value["schema"] {
        Value::Null => None,
        schema @ Value::Object(_) => Some(schema.clone()),
        _ => return Err("`schema` must be a JSON object".into()),
    };
    let text_field = |name: &str| match &value[name] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(format!("`{name}` must be a string")),
    };
    let effort = text_field("effort")?;
    let efforts = efforts(Runner::Codex);
    if let Some(effort) = effort.as_deref().filter(|e| !efforts.contains(e)) {
        return Err(format!("`effort` {effort:?} is not one of {efforts:?}"));
    }
    let model = text_field("model")?;
    if let Some(model) = model.as_deref().filter(|m| !plain(m) || m.starts_with('-')) {
        return Err(format!("`model` {model:?} is not a model name"));
    }
    Ok(CodexRun {
        prompt: prompt.to_string(),
        schema,
        effort,
        model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(text: &str) -> Result<Request, String> {
        super::parse(text, &Ok(Limits::default()))
    }

    #[test]
    fn a_sandbox_request_is_refused_when_the_repository_limits_are_invalid() {
        let text = r#"{"kind":"sandbox","command":"true"}"#;
        assert!(matches!(parse(text), Ok(Request::Sandbox(_))));
        let refused = super::parse(text, &Err("`sandbox_limits.pids` must be …".into()));
        assert!(
            refused
                .unwrap_err()
                .contains("`sandbox_limits` in repos.json are invalid")
        );
    }

    #[test]
    fn parses_a_codex_request() {
        let Ok(Request::Codex(r)) = parse(
            r#"{"kind":"codex","prompt":"review","schema":{"type":"object"},"effort":"high","model":"gpt-5.5"}"#,
        ) else {
            panic!("a codex request");
        };
        assert_eq!(r.prompt, "review");
        assert_eq!(r.schema, Some(json!({"type": "object"})));
        assert_eq!(
            (r.effort.as_deref(), r.model.as_deref()),
            (Some("high"), Some("gpt-5.5"))
        );
        let Ok(Request::Codex(bare)) = parse(r#"{"kind":"codex","prompt":"p"}"#) else {
            panic!("a codex request");
        };
        assert_eq!((bare.schema, bare.effort, bare.model), (None, None, None));
        for effort in ["max", "ultra"] {
            let text = format!(r#"{{"kind":"codex","prompt":"p","effort":"{effort}"}}"#);
            let Ok(Request::Codex(r)) = parse(&text) else {
                panic!("effort {effort}");
            };
            assert_eq!(r.effort.as_deref(), Some(effort));
        }
        assert_eq!(
            parse(r#"{"kind":"command","name":"pnpm-install"}"#),
            Ok(Request::Command("pnpm-install".into()))
        );
    }

    #[test]
    fn refuses_what_it_cannot_run_safely() {
        for bad in [
            "nope",
            r#"{"kind":"shell","prompt":"ls"}"#,
            r#"{"kind":"codex","prompt":" "}"#,
            r#"{"kind":"codex","prompt":"p","schema":"x"}"#,
            r#"{"kind":"codex","prompt":"p","effort":"minimal"}"#,
            r#"{"kind":"codex","prompt":"p","model":"gpt -c x=1"}"#,
            r#"{"kind":"codex","prompt":"p","model":7}"#,
            r#"{"kind":"codex","prompt":"p","model":"--config"}"#,
            r#"{"kind":"command","name":"rm -rf /"}"#,
            r#"{"kind":"command"}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
