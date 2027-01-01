use std::path::Path;

use anyhow::{anyhow, ensure};

use crate::bots::a2a;
use crate::bots::asks::{self, Ask, AskStatus};
use crate::bots::deliver::push_reply_to_bot;
use crate::bots::service;
use crate::bots::store::{BotRecord, load_config, now_secs, update_config, visible_text};

pub const TEST: &str = "test";
pub const ASK_IT: &str = "Use your Gray connection: call bot_read_replies, then answer the question that waits for you there with bot_answer. Tell me in one line whether it worked.";
const PATIENCE: u64 = 10 * 60;
const QUESTION: &str = "This is a connection test from Gray, and nothing else is needed. Call the bot_read_replies tool of your Gray connection once, then answer this question with one word: connected.";

pub fn prepare(home: &Path, name: &str) -> anyhow::Result<Ask> {
    asks::forget_test(home, name)?;
    update_config(home, |cfg| {
        let bot = cfg.bots.get_mut(name).ok_or_else(|| anyhow!("that bot is no longer here"))?;
        bot.tested_at = Some(now_secs());
        Ok(())
    })?;
    asks::create(home, name, QUESTION, Some(TEST), None)
}

pub async fn start(home: &Path, name: &str) -> anyhow::Result<bool> {
    let cfg = load_config(home)?;
    let bot = cfg.bots.get(name).ok_or_else(|| anyhow!("that bot is no longer here"))?;
    ensure!(service::listening(cfg.port), "connections are off; turn them on first");
    ensure!(bot.met(), "{} is not connected yet", bot.display_name);
    let ask = prepare(home, name)?;
    if bot.a2a_url.is_some() {
        a2a::start(&ask)?;
        return Ok(true);
    }
    let told = format!("{QUESTION}\n\nThe ask_id is {}.", ask.id);
    Ok(push_reply_to_bot(home, bot, &told).await.iter().any(|n| n.starts_with("delivered")))
}

pub struct Outcome {
    pub state: &'static str,
    pub text: String,
}

pub fn outcome(home: &Path, bot: &BotRecord) -> Option<Outcome> {
    let at = bot.tested_at?;
    let ask = asks::load(home).into_iter().rev().find(|a| a.bot == bot.name && a.by.as_deref() == Some(TEST))?;
    let title = &bot.display_name;
    let heard = bot.last_seen_at.is_some_and(|seen| seen >= at);
    let late = now_secs().saturating_sub(at) > PATIENCE;
    let why = || visible_text(ask.error.as_deref().unwrap_or("It gave no reason."));
    let (state, text) = match (ask.status, heard) {
        (AskStatus::Answered, true) => {
            ("both", format!("Both ways work. {title} reached Gray, and Gray got its answer back."))
        }
        (AskStatus::Answered, false) => (
            "to_bot",
            format!(
                "One way works. Gray reaches {title} and gets answers, but {title} did not reach Gray. Restart {title} so that it loads Gray's tools, then test again."
            ),
        ),
        (AskStatus::Waiting, true) if !late => ("testing", format!("{title} reached Gray. Waiting for its answer.")),
        (AskStatus::Waiting, false) if !late => ("testing", format!("Testing. Waiting to hear from {title}.")),
        (AskStatus::Waiting, true) => {
            ("to_gray", format!("One way works. {title} reaches Gray, but it has not answered Gray's test."))
        }
        (AskStatus::Waiting, false) => {
            ("none", format!("Neither way works yet. Gray has heard nothing from {title} since the test began."))
        }
        (_, true) => ("to_gray", format!("One way works. {title} reaches Gray, but Gray got no answer. {}", why())),
        (_, false) => ("none", format!("Neither way works yet. Gray got no answer. {}", why())),
    };
    Some(Outcome { state, text })
}
