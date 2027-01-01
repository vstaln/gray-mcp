use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::bots::a2a;
use crate::bots::asks::{self, Ask, AskStatus};
use crate::bots::deliver::push_reply_to_bot;
use crate::bots::link;
use crate::bots::presets::{self, Place};
use crate::bots::questions;
use crate::bots::store::{BotRecord, load_config, load_subscriptions, now_secs, update_config};
use crate::bots::wait;

const LOOK_EVERY: Duration = Duration::from_secs(20);
const PAUSES: [u64; 5] = [60, 5 * 60, 15 * 60, 30 * 60, 60 * 60];
const QUIET: u64 = 10 * 60;
const DAY: u64 = 24 * 3600;
const NEWS: &str = "Gray has something for you. Call the bot_read_replies tool on the Gray server.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Missed {
    pub since: u64,
    pub tried_at: u64,
    pub tries: usize,
    pub why: String,
}

impl Missed {
    fn due(&self) -> bool {
        now_secs().saturating_sub(self.tried_at) >= PAUSES[self.tries.saturating_sub(1).min(PAUSES.len() - 1)]
    }

    fn refused(&self) -> bool {
        ["401", "403", "404", "410"].iter().any(|code| self.why.contains(&format!("HTTP {code}")))
    }
}

pub fn missed(home: &Path, name: &str, why: Option<String>) {
    let _ = update_config(home, |cfg| {
        if let Some(bot) = cfg.bots.get_mut(name) {
            let now = now_secs();
            bot.missed = why.map(|why| {
                let before = bot.missed.take();
                let tries = before.as_ref().map_or(0, |m| m.tries) + 1;
                Missed { since: before.map_or(now, |m| m.since), tried_at: now, tries, why }
            });
        }
        Ok(())
    });
}

pub fn listens(home: &Path, bot: &BotRecord) -> bool {
    bot.direct()
        || bot.webhook_url.is_some()
        || link::checking(bot)
        || link::subscribed(home, bot)
        || wait::in_touch(bot)
}

fn listened(home: &Path, bot: &BotRecord) -> bool {
    bot.check_hash.is_some()
        || bot.wait.is_some()
        || load_subscriptions(home).is_ok_and(|subs| subs.items.values().any(|s| s.bot == bot.name))
}

pub fn asleep(home: &Path, bot: &BotRecord) -> Option<String> {
    let title = &bot.display_name;
    if bot.off || !bot.met() {
        return None;
    }
    if bot.a2a_url.is_some() {
        let gone = bot.reached == Some(false);
        return gone.then(|| format!("It is offline. Start {title}, and Gray sends it what waits."));
    }
    if bot.api_key.is_some() {
        return None;
    }
    if let Some(missed) = &bot.missed
        && !wait::waiting(bot)
    {
        return Some(match (missed.refused(), bot.webhook_url.is_some()) {
            (true, true) => "Its wake address turned Gray away. Save the address and the key again.".into(),
            (true, false) => format!("Gray can't wake it any more. Tell {title}: Set up Gray."),
            _ => "Gray could not wake it and keeps trying.".into(),
        });
    }
    if listens(home, bot) {
        return None;
    }
    if listened(home, bot) {
        return Some(format!("It stopped listening, so Gray can't wake it. Tell {title}: Set up Gray."));
    }
    let wakes = presets::of(home, bot).is_some_and(|p| p.place == Place::Online && !p.wake_tell.is_empty());
    (wakes && !bot.checks_itself).then(|| format!("Gray can't wake it yet. Tell {title}: Set up Gray."))
}

pub async fn keep(home: PathBuf) {
    loop {
        if let Err(e) = look(&home).await {
            eprintln!("waking bots: {e:#}");
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

async fn look(home: &Path) -> anyhow::Result<()> {
    let bots = load_config(home)?.bots;
    for bot in bots.values().filter(|b| !b.off && b.met()) {
        let now = now_secs();
        let open = asks::load(home).into_iter().filter(|a| a.bot == bot.name && a.status == AskStatus::Waiting);
        let open: Vec<Ask> = open.filter(|a| now.saturating_sub(a.created_at) < DAY || a.held).collect();
        if bot.direct() {
            resume(home, bot, &open).await?;
            continue;
        }
        let quiet = |a: &&Ask| {
            let told = a.told_at.filter(|at| now.saturating_sub(*at) >= QUIET);
            a.test.is_none()
                && !a.nudged
                && !questions::stops(home, &a.id)
                && told.is_some_and(|at| bot.last_seen_at.is_none_or(|seen| seen < at))
        };
        let silent = open.iter().find(quiet);
        let late = bot.missed.as_ref().is_some_and(|m| m.due() && now.saturating_sub(m.since) < 7 * DAY);
        if (silent.is_none() && !late) || !(listens(home, bot) || bot.check_hash.is_some() || bot.wait.is_some()) {
            continue;
        }
        let ids: Vec<&str> = open.iter().filter(quiet).map(|a| a.id.as_str()).collect();
        asks::nudged(home, |a| ids.contains(&a.id.as_str()))?;
        let ask = silent.or(open.iter().find(|a| a.told_at.is_none() && a.test.is_none()));
        let text = ask.map_or_else(|| NEWS.to_string(), |a| link::ask_push(home, a));
        let notes = push_reply_to_bot(home, bot, &text).await;
        if notes.iter().any(|n| n.starts_with("delivered")) {
            asks::told(home, |a| a.bot == bot.name)?;
        }
    }
    Ok(())
}

async fn resume(home: &Path, bot: &BotRecord, open: &[Ask]) -> anyhow::Result<()> {
    if let Some(online) = a2a::online(bot).await
        && bot.reached != Some(online)
    {
        update_config(home, |cfg| {
            if let Some(bot) = cfg.bots.get_mut(&bot.name) {
                bot.reached = Some(online);
            }
            Ok(())
        })?;
    }
    for ask in open {
        let old = now_secs().saturating_sub(ask.updated_at);
        if ask.held && now_secs().saturating_sub(ask.created_at) >= DAY {
            asks::end(home, &ask.id, "It stayed offline for a day, so Gray stopped trying.")?;
        } else if ask.held && a2a::online(bot).await == Some(true) {
            asks::hold(home, &ask.id, false)?;
            a2a::start(ask)?;
        } else if !ask.held && !questions::stops(home, &ask.id) && old > a2a::patience(bot).as_secs() + 300 {
            asks::end(home, &ask.id, "Gray was stopped before it answered. Ask it again.")?;
        }
    }
    Ok(())
}
