use std::path::Path;

use anyhow::{anyhow, ensure};
use serde::{Deserialize, Serialize};

use crate::bots::a2a::{Reply, YOU};
use crate::bots::own;
use crate::bots::store::{bots_dir, lock, now_secs, random_token, write_private};

pub const MAX_ANSWER_BYTES: usize = 32 * 1024;
const MAX_ASKS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskStatus {
    Waiting,
    Answered,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ask {
    pub id: String,
    pub bot: String,
    pub text: String,
    pub status: AskStatus,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_at: Option<u64>,
    #[serde(default)]
    pub nudged: bool,
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub rounds: u32,
}

impl Ask {
    pub fn asker(&self) -> &str {
        match (&self.from, &self.friend, self.by.as_deref()) {
            (Some(name), ..) | (None, Some(name), _) => name,
            (None, None, Some(YOU)) => "You",
            _ => "Gray",
        }
    }
}

fn read(home: &Path) -> anyhow::Result<Vec<Ask>> {
    match std::fs::read_to_string(bots_dir(home).join("asks.json")) {
        Ok(raw) => Ok(serde_json::from_str(&raw)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn load(home: &Path) -> Vec<Ask> {
    read(home).unwrap_or_default()
}

fn update<T>(home: &Path, change: impl FnOnce(&mut Vec<Ask>) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let _lock = lock(home, "asks.json")?;
    let mut asks = read(home)?;
    let out = change(&mut asks)?;
    while asks.len() > MAX_ASKS {
        let at = asks.iter().position(|a| a.status != AskStatus::Waiting).unwrap_or(0);
        asks.remove(at);
    }
    write_private(&bots_dir(home).join("asks.json"), &serde_json::to_vec_pretty(&asks)?)?;
    Ok(out)
}

pub fn create(home: &Path, bot: &str, text: &str, by: Option<&str>, context: Option<String>) -> anyhow::Result<Ask> {
    let from = by.and_then(|session| own::of_session(home, session)).map(|o| o.name);
    add(home, bot, text, |ask| (ask.by, ask.from, ask.context) = (by.map(str::to_string), from, context))
}

pub fn create_test(home: &Path, bot: &str, text: &str, word: String) -> anyhow::Result<Ask> {
    add(home, bot, text, |ask| ask.test = Some(word))
}

pub fn create_for(home: &Path, bot: &str, text: &str, friend: &str) -> anyhow::Result<Ask> {
    add(home, bot, text, |ask| ask.friend = Some(friend.to_string()))
}

fn add(home: &Path, bot: &str, text: &str, fill: impl FnOnce(&mut Ask)) -> anyhow::Result<Ask> {
    let now = now_secs();
    let mut ask = Ask {
        id: random_token("ask_", 8)?,
        bot: bot.to_string(),
        text: text.to_string(),
        status: AskStatus::Waiting,
        created_at: now,
        updated_at: now,
        answer: None,
        by: None,
        from: None,
        friend: None,
        context: None,
        error: None,
        test: None,
        told_at: None,
        nudged: false,
        held: false,
        rounds: 0,
    };
    fill(&mut ask);
    update(home, |asks| {
        asks.push(ask.clone());
        Ok(ask.clone())
    })
}

pub fn answer(home: &Path, bot: &str, id: &str, answer: &str) -> anyhow::Result<Ask> {
    ensure!(!answer.trim().is_empty(), "The answer is empty.");
    ensure!(answer.len() <= MAX_ANSWER_BYTES, "The answer is longer than 32 KiB.");
    update(home, |asks| {
        let ask = asks
            .iter_mut()
            .find(|a| a.id == id && a.bot == bot && a.status == AskStatus::Waiting)
            .ok_or_else(|| anyhow!("You have no waiting question with that id."))?;
        ensure!(
            ask.test.as_deref().is_none_or(|word| answer.contains(word)),
            "That is not the word the test asked for."
        );
        ask.status = AskStatus::Answered;
        ask.answer = Some(answer.to_string());
        ask.updated_at = now_secs();
        Ok(ask.clone())
    })
}

pub fn conversation(home: &Path, bot: &str, by: Option<&str>) -> Option<String> {
    let all = load(home);
    all.into_iter().rev().filter(|a| a.bot == bot && a.by.as_deref() == by).find_map(|a| a.context)
}

pub fn finish(home: &Path, id: &str, reply: Reply) -> anyhow::Result<()> {
    update(home, |asks| {
        if let Some(ask) = asks.iter_mut().find(|a| a.id == id && a.status == AskStatus::Waiting) {
            let missed = ask.test.as_deref().is_some_and(|word| !reply.text.contains(word));
            let wrong = missed.then(|| "It did not give the word that Gray asked for.".to_string());
            let error = reply.error.or(wrong);
            ask.status = if error.is_some() { AskStatus::Failed } else { AskStatus::Answered };
            ask.answer = Some(reply.text).filter(|t| !t.is_empty());
            ask.context = reply.context;
            ask.error = error;
            ask.updated_at = now_secs();
        }
        Ok(())
    })
}

pub fn cancel(home: &Path, id: &str) -> anyhow::Result<Ask> {
    update(home, |asks| {
        let ask = asks
            .iter_mut()
            .find(|a| a.id == id && a.status == AskStatus::Waiting)
            .ok_or_else(|| anyhow!("There is no waiting question with that id."))?;
        ask.status = AskStatus::Cancelled;
        ask.updated_at = now_secs();
        Ok(ask.clone())
    })
}

pub fn cancel_where(home: &Path, which: impl Fn(&Ask) -> bool) -> anyhow::Result<()> {
    update(home, |asks| {
        for ask in asks.iter_mut().filter(|a| a.status == AskStatus::Waiting && which(a)) {
            ask.status = AskStatus::Cancelled;
            ask.updated_at = now_secs();
        }
        Ok(())
    })
}

pub fn told(home: &Path, which: impl Fn(&Ask) -> bool) -> anyhow::Result<()> {
    update(home, |asks| {
        for ask in asks.iter_mut().filter(|a| a.status == AskStatus::Waiting && a.told_at.is_none() && which(a)) {
            ask.told_at = Some(now_secs());
        }
        Ok(())
    })
}

pub fn nudged(home: &Path, which: impl Fn(&Ask) -> bool) -> anyhow::Result<()> {
    update(home, |asks| {
        asks.iter_mut().filter(|a| which(a)).for_each(|a| a.nudged = true);
        Ok(())
    })
}

pub fn hold(home: &Path, id: &str, held: bool) -> anyhow::Result<()> {
    update(home, |asks| {
        if let Some(ask) = asks.iter_mut().find(|a| a.id == id && a.status == AskStatus::Waiting) {
            (ask.held, ask.updated_at) = (held, now_secs());
        }
        Ok(())
    })
}

pub fn pause(home: &Path, id: &str, context: Option<String>, rounds: u32) -> anyhow::Result<()> {
    update(home, |asks| {
        if let Some(ask) = asks.iter_mut().find(|a| a.id == id && a.status == AskStatus::Waiting) {
            (ask.context, ask.rounds, ask.updated_at) = (context, rounds, now_secs());
        }
        Ok(())
    })
}

pub fn end(home: &Path, id: &str, why: &str) -> anyhow::Result<()> {
    finish(home, id, Reply { error: Some(why.into()), ..Reply::default() })
}

pub fn forget(home: &Path, bot: &str) -> anyhow::Result<()> {
    update(home, |asks| {
        asks.retain(|a| a.bot != bot && a.friend.as_deref() != Some(bot));
        Ok(())
    })
}
