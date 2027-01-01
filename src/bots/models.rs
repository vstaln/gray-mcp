use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, ensure};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::bots::a2a::YOU;
use crate::bots::asks::{self, Ask, AskStatus};
use crate::bots::link;
use crate::bots::store::{load_config, now_secs, random_hex, visible_text};

const NONE_READY: &str = "No bot has passed its test yet. Connect one on the Bots page first.";
const PROVIDER: &str = "bots";
const AUTH: &str = "linked-bots";
const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_QUESTION: usize = 32 * 1024;
const ANSWER_WAIT: Duration = Duration::from_secs(30 * 60);
const BEAT: Duration = Duration::from_secs(10);
const NOTE_TAGS: [&str; 7] =
    ["kit", "kit-update", "toolbox", "toolbox-update", "command-prompt", "system-reminder", "monitor-event"];

const NOTE_HEADS: [&str; 10] = [
    "[Context update]",
    "[Background task notification]",
    "[Background jobs still running]",
    "[Cron delivery: ",
    "[Harness note]",
    "[Wake] ",
    "Subagent finished",
    "The conversation history before this point was compacted",
    "The user's own messages from the part of the conversation that the summary below replaces",
    "<message>\n",
];

struct Relay {
    home: PathBuf,
    turns: Mutex<HashMap<String, String>>,
}

static RELAY: OnceCell<(u16, Arc<Relay>)> = OnceCell::const_new();

pub fn declared() -> Value {
    json!({
        "id": PROVIDER,
        "name": "Your bots",
        "transport": {
            "kind": "openai-responses",
            "base_url": "https://127.0.0.1:1/",
            "authorization": {"kind": "bearer", "secret_name": "relay_token"},
            "request": {
                "prompt_cache_key": false,
                "store": false,
                "include_reasoning_encrypted": false,
                "previous_response_id": false,
                "tool_choice": "auto",
                "parallel_tool_calls": false,
                "text_verbosity": "low",
                "cache_ttl_secs": 0,
                "warm_replay": false,
            },
            "headers": [{"name": "session-id", "required": true, "source": {"kind": "session_id"}}],
        },
        "auth_methods": [{
            "id": AUTH,
            "name": "Use the bots on your Bots page",
            "kind": "api_key",
            "operations": ["models", "chat"],
        }],
    })
}

pub async fn handle(method: &str, params: &Value) -> anyhow::Result<Value> {
    let home = crate::gray_home()?;
    match method {
        "provider/auth/start" => {
            ensure!(!ready(&home)?.is_empty(), NONE_READY);
            Ok(json!({"status": "authenticated"}))
        }
        "provider/auth/cancel" => Ok(json!({})),
        "provider/auth/revoke" | "provider/auth/refresh" => Ok(json!({"status": "unsupported"})),
        "provider/models" => Ok(json!({"models": ready(&home)?
            .into_iter()
            .map(|(id, name)| json!({"id": id, "name": name}))
            .collect::<Vec<_>>()})),
        "provider/chat" => {
            let model = params.get("model").and_then(Value::as_str).unwrap_or("");
            let bots = ready(&home)?;
            ensure!(!bots.is_empty(), NONE_READY);
            ensure!(
                model.is_empty() || bots.iter().any(|(id, _)| id == model),
                "The bot '{model}' is not connected. Open the Bots page to connect it."
            );
            let (port, relay) = RELAY.get_or_try_init(|| open(home)).await?;
            let token = random_hex(24)?;
            relay.turns.lock().unwrap_or_else(|p| p.into_inner()).insert(token.clone(), model.to_string());
            Ok(json!({"relay_url": format!("http://127.0.0.1:{port}/relay/{token}/responses"), "relay_token": token}))
        }
        _ => Err(anyhow!("unknown method {method}")),
    }
}

fn ready(home: &std::path::Path) -> anyhow::Result<Vec<(String, String)>> {
    let cfg = load_config(home)?;
    Ok(cfg.bots.values().filter(|b| b.tested_at.is_some()).map(|b| (b.name.clone(), b.display_name.clone())).collect())
}

async fn open(home: PathBuf) -> anyhow::Result<(u16, Arc<Relay>)> {
    let relay = Arc::new(Relay { home, turns: Mutex::new(HashMap::new()) });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.context("open the bot relay")?;
    let port = listener.local_addr()?.port();
    let app = Router::new()
        .route("/relay/{token}/responses", post(turn))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(relay.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((port, relay))
}

async fn turn(State(relay): State<Arc<Relay>>, Path(token): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let sent = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
    let bot = relay.turns.lock().unwrap_or_else(|p| p.into_inner()).remove(&token);
    let Some(bot) = bot.filter(|_| sent == format!("Bearer {token}")) else {
        return refuse(StatusCode::NOT_FOUND, "This turn is no longer open.");
    };
    if headers.contains_key("x-gray-isolated") {
        return refuse(StatusCode::BAD_REQUEST, "Bots answer only messages from you, so choose a model for this task.");
    }
    match begin(&relay, &bot, &body) {
        Ok(ask) => stream(relay.home.clone(), bot, ask),
        Err(e) => refuse(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": {"message": message, "type": "invalid_request_error"}}))).into_response()
}

fn begin(relay: &Relay, bot: &str, body: &[u8]) -> anyhow::Result<Ask> {
    let request: Value = serde_json::from_slice(body)?;
    let text = question(&request);
    ensure!(!text.is_empty(), "There is no message for the bot to answer.");
    ensure!(text.len() <= MAX_QUESTION, "The message is longer than 32 KiB, which is the most a bot can be sent.");
    let record = link::record(&relay.home, bot)?;
    let open = asks::load(&relay.home)
        .into_iter()
        .find(|a| a.bot == bot && a.status == AskStatus::Waiting && a.by.as_deref() == Some(YOU) && a.text == text);
    if let Some(ask) = open {
        return Ok(ask);
    }
    let ask = asks::create(&relay.home, bot, &text, Some(YOU), asks::conversation(&relay.home, bot, Some(YOU)))?;
    let (home, sent) = (relay.home.clone(), ask.clone());
    tokio::spawn(async move {
        link::deliver(&home, &record, &sent).await;
    });
    Ok(ask)
}

fn question(request: &Value) -> String {
    let empty = Vec::new();
    let items = request["input"].as_array().unwrap_or(&empty);
    let from = items.iter().rposition(|i| i["role"] == "assistant").map_or(0, |at| at + 1);
    let mut parts = Vec::new();
    for item in items[from..].iter().filter(|i| i["role"] == "user") {
        match &item["content"] {
            Value::String(text) => parts.push(text.as_str()),
            Value::Array(blocks) => parts.extend(blocks.iter().filter_map(|b| b["text"].as_str())),
            _ => {}
        }
    }
    let own = parts.iter().map(|t| without_notes(t)).filter(|t| !t.is_empty());
    own.collect::<Vec<_>>().join("\n\n")
}

fn opened_note(line: &str) -> Option<&'static str> {
    let inner = line.trim().strip_prefix('<')?;
    NOTE_TAGS
        .into_iter()
        .find(|tag| inner.strip_prefix(tag).is_some_and(|rest| rest.starts_with('>') || rest.starts_with(' ')))
}

fn without_notes(text: &str) -> String {
    let text = text.trim();
    if NOTE_HEADS.iter().any(|head| text.starts_with(head)) {
        return String::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let end = opened_note(lines[at]).and_then(|tag| {
            let close = format!("</{tag}>");
            lines[at..].iter().position(|line| line.trim_end().ends_with(&close))
        });
        match end {
            Some(length) => at += length + 1,
            None => {
                kept.push(lines[at]);
                at += 1;
            }
        }
    }
    kept.join("\n").trim().to_string()
}

struct Waiting {
    home: PathBuf,
    bot: String,
    id: String,
    until: Instant,
    begun: bool,
    over: bool,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if !self.over {
            let _ = asks::cancel(&self.home, &self.id);
        }
    }
}

fn stream(home: PathBuf, bot: String, ask: Ask) -> Response {
    let waiting = Waiting { home, bot, id: ask.id, until: Instant::now() + ANSWER_WAIT, begun: false, over: false };
    let events = futures::stream::unfold(waiting, |mut w| async move {
        if w.over {
            return None;
        }
        if !w.begun {
            w.begun = true;
            let made = event(&json!({"type": "response.created", "response": response(&w, "in_progress", None)}));
            return Some((Ok::<_, Infallible>(made), w));
        }
        let beat = Instant::now() + BEAT;
        loop {
            let ask = asks::load(&w.home).into_iter().find(|a| a.id == w.id);
            let end = match ask {
                Some(Ask { status: AskStatus::Answered, answer, .. }) => {
                    Some(Ok(visible_text(answer.as_deref().unwrap_or(""))))
                }
                Some(Ask { status: AskStatus::Waiting, .. }) if Instant::now() < w.until => None,
                Some(Ask { status: AskStatus::Waiting, .. }) => Some(Err(
                    "The bot did not answer within 30 minutes. Your message is saved, and any later answer will be on its page under Bots."
                        .to_string(),
                )),
                Some(Ask { status: AskStatus::Failed, error, .. }) => {
                    Some(Err(visible_text(error.as_deref().unwrap_or("The bot gave no answer."))))
                }
                _ => Some(Err("The question was cancelled before the bot answered it.".to_string())),
            };
            if let Some(end) = end {
                w.over = true;
                let last = match end {
                    Ok(text) => answer(&w, &text),
                    Err(why) => event(
                        &json!({"type": "response.failed", "response": {"status": "failed", "error": {"code": "invalid_request_error", "message": why}}}),
                    ),
                };
                return Some((Ok(last), w));
            }
            if Instant::now() >= beat {
                let still =
                    event(&json!({"type": "response.in_progress", "response": response(&w, "in_progress", None)}));
                return Some((Ok(still), w));
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    });
    ([(header::CONTENT_TYPE, "text/event-stream"), (header::CACHE_CONTROL, "no-cache")], Body::from_stream(events))
        .into_response()
}

fn event(value: &Value) -> String {
    format!("data: {value}\n\n")
}

fn response(w: &Waiting, status: &str, item: Option<&Value>) -> Value {
    json!({
        "id": format!("resp_{}", w.id),
        "object": "response",
        "created_at": now_secs(),
        "status": status,
        "model": w.bot,
        "output": item.map_or_else(Vec::new, |i| vec![i.clone()]),
    })
}

fn answer(w: &Waiting, text: &str) -> String {
    let id = format!("msg_{}", w.id);
    let item = json!({"id": id, "type": "message", "role": "assistant", "status": "completed",
        "content": [{"type": "output_text", "text": text, "annotations": []}]});
    let blank = json!({"id": id, "type": "message", "role": "assistant", "status": "in_progress", "content": []});
    let place = |mut v: Value| {
        v["output_index"] = json!(0);
        v["content_index"] = json!(0);
        v["item_id"] = json!(id);
        event(&v)
    };
    [
        place(json!({"type": "response.output_item.added", "item": blank})),
        place(json!({"type": "response.output_text.delta", "delta": text})),
        place(json!({"type": "response.output_text.done", "text": text})),
        place(json!({"type": "response.output_item.done", "item": item})),
        event(&json!({"type": "response.completed", "response": response(w, "completed", Some(&item))})),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat()
}
