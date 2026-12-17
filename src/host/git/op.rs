//! Git request arguments and the instructions a session gets for them.

use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Op {
    Rebase {
        base: Option<String>,
        #[serde(default)]
        update_refs: bool,
    },
    Reset,
    Switch {
        branch: String,
    },
}

impl Op {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Rebase { .. } => "rebase",
            Self::Reset => "reset",
            Self::Switch { .. } => "switch",
        }
    }
}

pub fn parse(value: &Value) -> Result<Op, String> {
    let op = Op::deserialize(value).map_err(|e| e.to_string())?;
    match &op {
        Op::Switch { branch }
        | Op::Rebase {
            base: Some(branch), ..
        } if !super::clone::branch_name(branch) => Err("expected a plain branch name".into()),
        _ => Ok(op),
    }
}

/// What the session's system prompt says about `git` requests.
pub fn prompt(base: &str) -> String {
    format!(
        "Your Bash sandbox cannot write `.claude/`'s settings, hooks, skills, commands or agents, so switches, rebases and resets can stop \
         halfway when the two sides differ there. Ask mothership for them instead: write \
         `{{\"kind\": \"git\", \"op\": \"rebase\"}}` (rebase the current branch onto \
         `origin/{base}`, fetched first, or add `\"base\": \"lower\"` for `origin/lower`), \
         `{{\"kind\": \"git\", \"op\": \"switch\", \"branch\": \"lower\"}}` (switch to a pushed branch, keeping local commits if its local and pushed `.claude/` trees agree), or `{{\"kind\": \"git\", \"op\": \"reset\"}}` (`git \
         reset --hard` to `origin/<current branch>`, fetched first) to a file in \
         `$MOTHERSHIP_RUNS` under a temporary name, rename it to `<id>.json`, and wait for \
         `<id>.out.json` there. To restack from the top, add `\"update_refs\": true` to rebase only if all local \
         branches pointing into the replayed range should move (Git skips branches checked out \
         elsewhere). Replayed commits may not touch \
         `.claude/`. Every target must have the `.claude/` of \
         `origin/{base}` or of the worktree now. A rebase that stops on \
         a conflict answers with an error: resolve it in Bash and `git rebase --continue` as \
         usual. Use `git commit --amend` in Bash for ordinary edits.\n\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_branch_operations() {
        assert_eq!(parse(&json!({"op":"reset"})), Ok(Op::Reset));
        assert_eq!(
            parse(&json!({"op":"rebase"})),
            Ok(Op::Rebase {
                base: None,
                update_refs: false
            })
        );
        assert_eq!(
            parse(&json!({"op":"rebase","base":"alice/a","update_refs":true})),
            Ok(Op::Rebase {
                base: Some("alice/a".into()),
                update_refs: true
            })
        );
        assert_eq!(
            parse(&json!({"op":"switch","branch":"lower"})),
            Ok(Op::Switch {
                branch: "lower".into()
            })
        );
        for bad in [
            json!({}),
            json!({"op":"push"}),
            json!({"op":"switch"}),
            json!({"op":"switch","branch":"--detach"}),
            json!({"op":"rebase","base":"a:b"}),
            json!({"op":"rebase","update_refs":"true"}),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }
}
