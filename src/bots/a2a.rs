use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure};
use serde_json::{Value, json};
use url::Url;

use crate::bots::api;
use crate::bots::asks::{self, Ask, AskStatus, MAX_ANSWER_BYTES};
use crate::bots::deliver::{read_capped, webhook_client};
use crate::bots::link;
use crate::bots::presets;
use crate::bots::questions::{self, Next};
use crate::bots::service;
use crate::bots::store::{BotRecord, load_config};

pub const YOU: &str = "you";
const RECAP: usize = 4;
pub const OFFLINE: &str = "It is offline.";
pub const REJECTED: &str = "It turned this down.";
const LOOK_LIMIT: Duration = Duration::from_secs(2);
const REPLY_LIMIT: Duration = Duration::from_secs(30 * 60);
const MAX_REPLY_BYTES: usize = 1024 * 1024;

pub async fn online(bot: &BotRecord) -> Option<bool> {
    let url = bot.a2a_url.as_deref()?;
    Some(endpoint(url).await.is_ok())
}

pub async fn endpoint(base: &str) -> anyhow::Result<Url> {
    let base = base.trim_end_matches('/');
    let (url, client) = webhook_client(&format!("{base}/.well-known/agent-card.json")).await?;
    let resp = client.get(url.clone()).timeout(LOOK_LIMIT).send().await?.error_for_status()?;
    let card: Value = serde_json::from_slice(&read_capped(resp, MAX_REPLY_BYTES).await?)?;
    let path = card["supportedInterfaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["protocolBinding"] == "JSONRPC")
        .filter(|i| i["protocolVersion"].as_str().is_some_and(|v| v.starts_with("1.")))
        .find_map(|i| Url::parse(i["url"].as_str()?).ok())
        .ok_or_else(|| anyhow!("it does not speak A2A 1.0 over JSON-RPC"))?;
    let mut found = url;
    found.set_path(path.path());
    Ok(found)
}

pub fn start(ask: &Ask) -> anyhow::Result<()> {
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command.args(["bots", "deliver", &ask.id]).env("GRAY_HOME", crate::gray_home()?);
    command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    command.spawn()?;
    Ok(())
}

pub async fn deliver(home: &Path, id: &str) -> anyhow::Result<()> {
    let all = asks::load(home);
    let ask = all
        .iter()
        .find(|a| a.id == id && a.status == AskStatus::Waiting)
        .ok_or_else(|| anyhow!("There is no waiting question with that id."))?;
    let mut cfg = load_config(home)?;
    let port = cfg.port;
    let bot = cfg.bots.remove(&ask.bot).ok_or_else(|| anyhow!("no bot named '{}'", ask.bot))?;
    let mut context = ask.context.clone();
    let mut text = match questions::next(home, id)? {
        Next::Go(said) => said,
        _ => letter(home, &bot, ask),
    };
    let mut round = ask.rounds;
    let mut out = loop {
        let letter_id = if round == 0 { ask.id.clone() } else { format!("{id}-q{round}") };
        let out = reach(home, &bot, &letter_id, &text, context.as_deref()).await;
        let Ok(reply) = &out else { break out };
        if reply.context.is_some() {
            context = reply.context.clone();
        }
        round += 1;
        asks::pause(home, id, context.clone(), round)?;
        match questions::next(home, id)? {
            Next::Finish => break out,
            Next::Park => return Ok(()),
            Next::Go(said) => text = said,
        }
    };
    let closed = out.as_ref().is_ok_and(|r| r.error.as_deref() == Some(REJECTED));
    if closed && ask.context.is_some() && ask.by.as_deref() == Some(YOU) {
        out = reach(home, &bot, &format!("{id}-2"), &recap(&all, ask), None).await;
    }
    let away = out.as_ref().is_err_and(|e| e.to_string().starts_with(OFFLINE));
    let can_wait = ask.test.is_none() && ask.by.as_deref() != Some(YOU) && service::listening(port);
    if away && can_wait {
        return asks::hold(home, id, true);
    }
    asks::finish(home, id, out.unwrap_or_else(|e| Reply { error: Some(e.to_string()), ..Reply::default() }))?;
    let done = asks::load(home).into_iter().find(|a| a.id == id && a.status == AskStatus::Answered);
    match done {
        Some(ask) if ask.test.is_some() => link::passed(home, &ask.bot),
        Some(ask) => {
            link::answered(home, &ask).await;
            Ok(())
        }
        None => Ok(()),
    }
}

fn letter(home: &Path, bot: &BotRecord, ask: &Ask) -> String {
    let Some(from) = &ask.from else { return link::worded(home, ask) };
    let back = match bot.last_seen_at {
        Some(_) => format!(" To write to it later, use bot_send_message with to: \"{from}\"."),
        None => String::new(),
    };
    format!("[From {from}, a bot of the same person, in Gray.{back}]\n\n{}", ask.text)
}

fn recap(all: &[Ask], ask: &Ask) -> String {
    let said = all.iter().rev().filter(|a| a.bot == ask.bot && a.by == ask.by && a.answer.is_some());
    let mut said: Vec<String> =
        said.take(RECAP).map(|a| format!("Me: {}\nYou: {}", a.text, a.answer.as_deref().unwrap_or_default())).collect();
    said.reverse();
    format!("Our conversation so far:\n\n{}\n\nMe: {}", said.join("\n\n"), ask.text)
}

#[derive(Default)]
pub struct Reply {
    pub text: String,
    pub context: Option<String>,
    pub error: Option<String>,
}

async fn reach(home: &Path, bot: &BotRecord, id: &str, text: &str, context: Option<&str>) -> anyhow::Result<Reply> {
    if bot.a2a_url.is_some() {
        return talk(bot, id, text, context).await;
    }
    let preset = presets::of(home, bot).and_then(|p| p.service);
    let service = preset.ok_or_else(|| anyhow!("Gray has no address for it."))?;
    api::talk(bot, &service, text, context).await
}

pub fn patience(bot: &BotRecord) -> Duration {
    if bot.a2a_url.is_some() { REPLY_LIMIT } else { api::PATIENCE }
}

async fn talk(bot: &BotRecord, id: &str, text: &str, context: Option<&str>) -> anyhow::Result<Reply> {
    let until = Instant::now() + REPLY_LIMIT;
    let base = bot.a2a_url.as_deref().ok_or_else(|| anyhow!("Gray has no address for it."))?;
    let url = endpoint(base).await.map_err(|_| anyhow!("{OFFLINE} Nothing answers at {base}."))?;
    let mut message = json!({"messageId": id, "role": "ROLE_USER", "parts": [{"text": text}]});
    if let Some(context) = context {
        message["contextId"] = json!(context);
    }
    let params = json!({"message": message, "configuration": {"returnImmediately": true}});
    let mut task = call(bot, &url, "SendMessage", params, until).await?;
    let mut pause = 1;
    while matches!(state(&task), "TASK_STATE_SUBMITTED" | "TASK_STATE_WORKING") {
        ensure!(Instant::now() < until, "It was still working after {} minutes.", REPLY_LIMIT.as_secs() / 60);
        tokio::time::sleep(Duration::from_secs(pause)).await;
        pause = (pause + 1).min(5);
        task = call(bot, &url, "GetTask", json!({"id": task["id"]}), until).await?;
    }
    let from = |parts: &Value| -> String {
        let parts = parts.as_array().into_iter().flatten();
        parts.filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n")
    };
    let made: Vec<String> = task["artifacts"].as_array().into_iter().flatten().map(|a| from(&a["parts"])).collect();
    let said = [made.join("\n\n"), from(&task["status"]["message"]["parts"]), from(&task["parts"])];
    let mut text = said.into_iter().find(|t| !t.trim().is_empty()).unwrap_or_default();
    text.truncate(text.floor_char_boundary(MAX_ANSWER_BYTES));
    let error = match state(&task) {
        "" | "TASK_STATE_COMPLETED" | "TASK_STATE_INPUT_REQUIRED" if !text.is_empty() => None,
        "TASK_STATE_REJECTED" => Some(REJECTED.into()),
        "TASK_STATE_AUTH_REQUIRED" => Some("It needs you to sign in somewhere first.".into()),
        "" | "TASK_STATE_COMPLETED" => Some("It finished without an answer.".into()),
        _ => Some("It could not finish this.".into()),
    };
    Ok(Reply { text, context: task["contextId"].as_str().filter(|_| error.is_none()).map(str::to_string), error })
}

fn state(task: &Value) -> &str {
    task["status"]["state"].as_str().unwrap_or("")
}

async fn call(bot: &BotRecord, url: &Url, method: &str, params: Value, until: Instant) -> anyhow::Result<Value> {
    let (url, client) = webhook_client(url.as_str()).await?;
    let mut req = client
        .post(url)
        .timeout(until.saturating_duration_since(Instant::now()))
        .header("A2A-Version", "1.0")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
    if let Some(token) = &bot.a2a_token {
        req = req.bearer_auth(token);
    }
    let resp = req.send().await.map_err(|_| anyhow!("The connection to it broke before it answered."))?;
    if matches!(resp.status().as_u16(), 401 | 403) {
        bail!("It did not accept Gray's key. Press Connect again on its page, or save the key with `gray bots reach`.");
    }
    let mut body: Value = serde_json::from_slice(&read_capped(resp, MAX_REPLY_BYTES).await?)?;
    if let Some(why) = body["error"]["message"].as_str() {
        bail!("It answered with an error: {}", why.chars().take(200).collect::<String>());
    }
    let mut result = body["result"].take();
    for inner in ["task", "message"] {
        if result[inner].is_object() {
            return Ok(result[inner].take());
        }
    }
    Ok(result)
}
