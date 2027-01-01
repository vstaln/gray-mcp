use std::path::Path;

use anyhow::ensure;
use axum::http::HeaderMap;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bots::asks::{self, AskStatus};
use crate::bots::link::{self, Stage};
use crate::bots::presets;
use crate::bots::store::{BotRecord, now_secs, random_token};

pub const TOOL: &str = "bot_wait";
pub const VERSION: &str = "2026-07-28";
const TASKS: &str = "io.modelcontextprotocol/tasks";
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT: &str = "io.modelcontextprotocol/clientCapabilities";
const PREFIX: &str = "wait_";
const POLL_MS: u64 = 10_000;
const ALIVE: u64 = 10 * 60;
const SETTLE: u64 = 45;
const LONGEST: u64 = 6 * 24 * 3600;
const KEPT: u64 = LONGEST + 24 * 3600;
const NEWS: &str = "Gray has something for you. Call bot_read_replies, answer each waiting question with bot_answer, then call bot_wait again and end your turn.";
const QUIET: &str = "Nothing came from Gray. Call bot_wait again and end your turn.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Wait {
    pub id: String,
    pub since: u64,
    pub seen_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
}

impl Wait {
    fn recent(&self) -> bool {
        now_secs().saturating_sub(self.seen_at) < ALIVE
    }

    fn task(&self, kind: &str) -> Value {
        let mut task = json!({
            "resultType": kind,
            "taskId": self.id,
            "status": if self.said.is_some() { "completed" } else { "working" },
            "createdAt": iso(self.since),
            "lastUpdatedAt": iso(self.seen_at),
            "ttlMs": KEPT * 1000,
            "pollIntervalMs": POLL_MS,
        });
        match &self.said {
            Some(said) => task["result"] = json!({"content": [{"type": "text", "text": said}], "isError": false}),
            None => task["statusMessage"] = "Waiting for Gray".into(),
        }
        task
    }
}

fn iso(secs: u64) -> String {
    DateTime::<Utc>::from_timestamp(secs as i64, 0).unwrap_or_default().to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn offered(home: &Path, bot: &BotRecord) -> bool {
    presets::of(home, bot).is_some_and(|p| p.waits)
}

pub fn waiting(bot: &BotRecord) -> bool {
    bot.wait.as_ref().is_some_and(|w| w.said.is_none() && w.recent())
}

pub fn in_touch(bot: &BotRecord) -> bool {
    bot.wait.as_ref().is_some_and(Wait::recent)
}

pub fn can_wait(params: &Value) -> bool {
    params["_meta"][META_CLIENT]["extensions"].get(TASKS).is_some()
}

pub fn start(home: &Path, name: &str) -> anyhow::Result<Value> {
    let now = now_secs();
    let wait = Wait { id: random_token(PREFIX, 16)?, since: now, seen_at: now, said: None };
    let untold = asks::load(home)
        .iter()
        .any(|a| a.bot == name && a.status == AskStatus::Waiting && a.told_at.is_none() && a.test.is_none());
    link::change(home, name, |bot| {
        if bot.wait.is_none() {
            bot.tested_at = None;
        }
        bot.news |= untold;
        bot.checks_itself = false;
        bot.wait = Some(wait.clone());
    })?;
    Ok(wait.task("task"))
}

pub fn get(home: &Path, bot: &BotRecord, id: &str) -> anyhow::Result<Value> {
    let Some(wait) = bot.wait.as_ref().filter(|w| w.id == id) else {
        ensure!(id.starts_with(PREFIX), "There is no such wait.");
        let now = iso(now_secs());
        return Ok(json!({
            "resultType": "complete", "taskId": id, "status": "cancelled",
            "statusMessage": "A newer wait took its place, so there is nothing to do here.",
            "createdAt": now, "lastUpdatedAt": now, "ttlMs": KEPT * 1000, "pollIntervalMs": POLL_MS,
        }));
    };
    if wait.said.is_some() {
        return Ok(wait.task("complete"));
    }
    let now = now_secs();
    let age = now.saturating_sub(wait.since);
    let mut news = bot.news;
    if age >= SETTLE && link::stage(home, bot) == Stage::Untested {
        link::new_test(home, bot)?;
        news = true;
    }
    let mut wait = wait.clone();
    let said = if news {
        Some(NEWS)
    } else if age >= LONGEST {
        Some(QUIET)
    } else {
        None
    };
    if said.is_some() || now.saturating_sub(wait.seen_at) >= 30 {
        (wait.seen_at, wait.said) = (now, said.map(str::to_string));
        link::change(home, &bot.name, |b| {
            if b.wait.as_ref().is_some_and(|w| w.id == id) {
                b.wait = Some(wait.clone());
                b.news &= !news;
            }
        })?;
    }
    if news {
        asks::told(home, |a| a.bot == bot.name)?;
    }
    Ok(wait.task("complete"))
}

pub fn cancel(home: &Path, bot: &BotRecord, id: &str) -> anyhow::Result<Value> {
    ensure!(id.starts_with(PREFIX), "There is no such wait.");
    link::change(home, &bot.name, |b| {
        if b.wait.as_ref().is_some_and(|w| w.id == id && w.said.is_none()) {
            b.wait = None;
        }
    })?;
    Ok(json!({"resultType": "complete"}))
}

pub fn modern(headers: &HeaderMap, method: &str, params: &Value) -> Result<bool, (i64, String, Option<Value>)> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let told = header("mcp-protocol-version");
    let Some(asked) = params["_meta"][META_VERSION].as_str().or(told.filter(|v| *v >= VERSION)) else {
        return Ok(false);
    };
    if asked != VERSION {
        let data = json!({"supported": [VERSION], "requested": asked});
        return Err((-32022, format!("unsupported protocol version: {asked}"), Some(data)));
    }
    let name = params.get("name").or(params.get("taskId")).and_then(Value::as_str);
    let named = header("mcp-name").filter(|n| !n.starts_with("=?base64?"));
    if told != Some(asked) || header("mcp-method") != Some(method) || named.is_some_and(|n| Some(n) != name) {
        return Err((-32020, "the MCP headers do not match the request".into(), None));
    }
    Ok(true)
}
