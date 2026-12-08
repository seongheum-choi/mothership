//! Zulip mentions: acknowledged, answered in their topic, and refused with a wrong token.

use crate::{
    harness::{Ctx, Harness, Setup, ZULIP_TOKEN, eventually},
    scenarios::{Scenario, scenarios},
};
use anyhow::{Result, ensure};
use serde_json::json;

pub const ALL: &[(&str, Scenario)] = scenarios![zulip_mention_gets_a_reply];

/// A mention is acknowledged with :eyes:, answered in its topic, then marked :check:. A wrong
/// token is refused.
async fn zulip_mention_gets_a_reply(ctx: Ctx) -> Result<()> {
    let setup = Setup {
        zulip: true,
        ..Setup::default()
    };
    let h = Harness::start(&ctx, setup).await?;
    let mention = |token: &str| {
        json!({
            "token": token, "trigger": "mention", "data": "@**Bot** how are we doing?",
            "message": {
                "id": 501, "type": "stream", "stream_id": 7, "subject": "deploy",
                "display_recipient": "ops", "sender_full_name": "Ann",
                "sender_email": "ann@zulip.test", "content": "@**Bot** how are we doing?",
            },
        })
    };
    ensure!(h.zulip(&mention("wrong")).await? == 401);
    ensure!(h.zulip(&mention(ZULIP_TOKEN)).await? == 200);

    let reply = eventually("a Zulip reply", || {
        h.mock.read(|r| r.zulip_messages.first().cloned())
    })
    .await?;
    let expected = "Done: From Ann (ann@zulip.test):\nhow are we doing?";
    ensure!(
        reply["type"] == "stream"
            && reply["to"] == "7"
            && reply["topic"] == "deploy"
            && reply["content"] == expected,
        "{reply:?}"
    );
    let reactions = eventually("the reaction swap", || {
        let reactions = h.mock.read(|r| r.reactions.clone());
        (reactions.len() >= 3).then_some(reactions)
    })
    .await?;
    let want = [("add", "eyes"), ("remove", "eyes"), ("add", "check")]
        .map(|(how, emoji)| (how.to_string(), 501, emoji.to_string()));
    ensure!(reactions == want, "{reactions:?}");
    let call = h.prompt_with("how are we doing?").await?;
    ensure!(call["surface"] == "zulip");
    Ok(())
}
