use std::path::Path;

use serde_json::{Value, json};

use crate::bots::a2a;
use crate::bots::asks::{self, AskStatus};
use crate::bots::link;
use crate::bots::own;
use crate::bots::presets;
use crate::bots::questions::{self, State};
use crate::bots::service;
use crate::bots::store::{BotRecord, RequestStatus, load_config, load_queue, visible_text};
use crate::bots::wake;

const RECENT: usize = 50;

pub async fn all(home: &Path, only: Option<&str>) -> anyhow::Result<Value> {
    let cfg = load_config(home)?;
    let mut looks = tokio::task::JoinSet::new();
    for bot in cfg.bots.values().filter(|b| only.is_none_or(|n| n == b.name)).cloned() {
        looks.spawn(async move { (a2a::online(&bot).await, bot) });
    }
    let mut bots = Vec::new();
    while let Some(Ok((online, bot))) = looks.join_next().await {
        bots.push(one(home, &bot, online, only.is_some())?);
    }
    bots.sort_by_key(|b| b["name"].as_str().unwrap_or_default().to_string());
    Ok(json!({"version": 1, "on": service::listening(cfg.port), "bots": bots}))
}

pub fn known(home: &Path) -> anyhow::Result<Value> {
    let cfg = load_config(home)?;
    let bots = cfg.bots.values().map(|bot| one(home, bot, None, false)).collect::<anyhow::Result<Vec<_>>>()?;
    Ok(json!({"version": 1, "on": service::listening(cfg.port), "bots": bots}))
}

fn one(home: &Path, bot: &BotRecord, online: Option<bool>, full: bool) -> anyhow::Result<Value> {
    let chat = chat(home, bot)?;
    let status = match online {
        Some(true) => "online",
        Some(false) => "offline",
        None if bot.met() => "connected",
        None => "not_connected",
    };
    let count = |key: &str| chat.iter().filter(|m| m["state"] == key).count();
    let mut out = json!({
        "name": bot.name,
        "title": bot.display_name,
        "kind": bot.kind,
        "lives_in": presets::label(home, bot),
        "logo": presets::of(home, bot).and_then(|p| p.logo),
        "status": status,
        "seen_at": bot.last_seen_at,
        "asleep": wake::asleep(home, bot),
        "needs_you": count("needs_you"),
        "working": count("working"),
        "last": chat.last(),
        "test": link::outcome(home, bot).map(|t| json!({"state": t.state, "text": t.text})),
    });
    if full {
        out["chat"] = json!(chat);
    }
    Ok(out)
}

fn chat(home: &Path, bot: &BotRecord) -> anyhow::Result<Vec<Value>> {
    let mut found = Vec::new();
    let questions = questions::load(home);
    for a in asks::load(home).iter().filter(|a| a.bot == bot.name && (a.by.is_some() || a.friend.is_some())) {
        let state = match a.status {
            AskStatus::Waiting if questions.iter().any(|q| q.ask.as_ref() == Some(&a.id) && q.state == State::Open) => {
                "stopped"
            }
            AskStatus::Waiting if !bot.direct() => "waiting",
            AskStatus::Waiting => "working",
            AskStatus::Answered => "done",
            AskStatus::Cancelled | AskStatus::Failed => "failed",
        };
        let stopped = questions.iter().any(|q| q.ask.as_ref() == Some(&a.id) && q.state != State::Dropped);
        let answer = a.answer.as_deref().map(visible_text);
        if let Some(answer) = answer.as_ref().filter(|_| stopped) {
            found.push(json!({
                "id": format!("{}-end", a.id), "from": bot.display_name, "to": a.asker(), "state": "done",
                "at": a.updated_at, "text": answer, "says": true,
            }));
        }
        let answer = answer.filter(|_| !stopped);
        found.push(json!({
            "id": a.id, "from": a.asker(), "to": bot.display_name, "state": state, "at": a.created_at,
            "text": visible_text(&a.text), "answered_at": answer.as_ref().map(|_| a.updated_at), "answer": answer, "error": a.error,
        }));
    }
    for r in load_queue(home)?.requests.iter().filter(|r| r.bot == bot.name) {
        let to = r.to.as_deref().map(|id| own::find(home, id).map_or_else(|| id.to_string(), |o| o.name));
        let state = match r.status {
            RequestStatus::Pending => "needs_you",
            RequestStatus::Running => "working",
            RequestStatus::Done => "done",
            RequestStatus::Denied => "denied",
            RequestStatus::Failed => "failed",
        };
        found.push(json!({
            "id": r.id, "from": bot.display_name, "to": to.unwrap_or_else(|| "Gray".into()), "state": state,
            "at": r.created_at, "text": visible_text(&r.text), "answer": r.reply.as_deref().map(visible_text),
            "answered_at": r.reply.as_ref().map(|_| r.updated_at), "error": r.error,
        }));
    }
    for q in questions.iter().filter(|q| q.bot == bot.name && q.state != State::Dropped) {
        found.push(json!({
            "id": q.id, "from": bot.display_name, "to": "you", "at": q.created_at, "text": q.text, "choices": q.choices,
            "state": if q.state == State::Open { "needs_you" } else { "done" }, "asks_you": true,
            "answer": q.answer, "answered_at": q.answer.as_ref().map(|_| q.updated_at),
        }));
    }
    found.sort_by_key(|m| m["at"].as_u64());
    Ok(found.split_off(found.len().saturating_sub(RECENT)))
}
