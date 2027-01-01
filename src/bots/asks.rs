use std::path::Path;

use anyhow::{anyhow, ensure};
use serde::{Deserialize, Serialize};

use crate::bots::a2a::{Reply, YOU};
use crate::bots::own;
use crate::bots::store::{bots_dir, lock, now_secs, random_token, write_private};
use crate::bots::trial::TEST;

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
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Ask {
    pub fn asker(&self) -> &str {
        match (&self.from, self.by.as_deref()) {
            (Some(name), _) => name,
            (None, Some(YOU)) => "You",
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
    let now = now_secs();
    let ask = Ask {
        id: random_token("ask_", 8)?,
        bot: bot.to_string(),
        text: text.to_string(),
        status: AskStatus::Waiting,
        created_at: now,
        updated_at: now,
        answer: None,
        by: by.map(str::to_string),
        from: by.and_then(|session| own::of_session(home, session)).map(|o| o.name),
        context,
        error: None,
    };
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
            ask.status = if reply.error.is_some() { AskStatus::Failed } else { AskStatus::Answered };
            ask.answer = Some(reply.text).filter(|t| !t.is_empty());
            ask.context = reply.context;
            ask.error = reply.error;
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

pub fn forget_test(home: &Path, bot: &str) -> anyhow::Result<()> {
    update(home, |asks| {
        asks.retain(|a| a.bot != bot || a.by.as_deref() != Some(TEST));
        Ok(())
    })
}

pub fn forget(home: &Path, bot: &str) -> anyhow::Result<()> {
    update(home, |asks| {
        asks.retain(|a| a.bot != bot);
        Ok(())
    })
}
