use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use crate::bots::a2a::{REJECTED, Reply};
use crate::bots::asks::MAX_ANSWER_BYTES;
use crate::bots::deliver::{read_capped, webhook_client};
use crate::bots::link;
use crate::bots::presets::{self, Service};
use crate::bots::store::{BotRecord, update_config};

pub const PATIENCE: Duration = Duration::from_secs(3 * 60 * 60);
const CALL_LIMIT: Duration = Duration::from_secs(60);
const QUIET_LIMIT: Duration = Duration::from_secs(60);
const MAX_PAUSE: u64 = 10;
const MAX_MISSES: usize = 6;
const MAX_PAGES: usize = 40;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const NEEDS_OK: &str = "It waits for your OK there before it goes on.";
const DEVIN_UNITS: u8 = 5;

const ASKS: [&str; 2] = ["messageAskUser", "cascadeAskUser"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Devin,
    Manus,
    Jules,
    Cursor,
}

enum State {
    Working,
    Settled,
    Stopped(String),
}

#[derive(Debug)]
struct Refused {
    status: StatusCode,
    why: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { status, why } = self;
        match status.as_u16() {
            401 | 403 => write!(f, "It did not accept the key. Save a new key on its page.")?,
            402 => write!(f, "Your account there has nothing left to spend.")?,
            429 => write!(f, "It is getting too many requests, or your plan there is used up.")?,
            code => write!(f, "It answered with an error ({code}).")?,
        }
        if why.is_empty() { Ok(()) } else { write!(f, " It says: {why}") }
    }
}

impl std::error::Error for Refused {}

struct Line<'a> {
    kind: Kind,
    base: &'a str,
    key: &'a str,
    account: &'a str,
}

impl<'a> Line<'a> {
    fn open(bot: &'a BotRecord, service: &'a Service) -> anyhow::Result<Self> {
        let kind = match service.speaks.as_str() {
            "devin" => Kind::Devin,
            "manus" => Kind::Manus,
            "jules" => Kind::Jules,
            "cursor" => Kind::Cursor,
            other => bail!("Gray does not know the service '{other}'."),
        };
        let key = bot.api_key.as_deref().ok_or_else(|| anyhow!("Gray has no key for it. Save one on its page."))?;
        let account = bot.api_account.as_deref().unwrap_or("");
        ensure!(!service.account || !account.is_empty(), "Gray also needs your organization ID. Save it on its page.");
        Ok(Self { kind, base: service.url.trim_end_matches('/'), key, account })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> anyhow::Result<Value> {
        let (mut url, client) = webhook_client(&format!("{}{path}", self.base)).await?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut req = client.request(method, url).timeout(CALL_LIMIT);
        req = match self.kind {
            Kind::Devin | Kind::Cursor => req.bearer_auth(self.key),
            Kind::Manus => req.header("x-manus-api-key", self.key),
            Kind::Jules => req.header("x-goog-api-key", self.key),
        };
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.map_err(|_| anyhow!("Gray could not reach it. Check the internet connection."))?;
        let status = resp.status();
        let raw = read_capped(resp, MAX_BODY_BYTES).await?;
        let body: Value = serde_json::from_slice(&raw).unwrap_or_default();
        if !status.is_success() {
            let why = ["/error/message", "/detail", "/message", "/error"]
                .iter()
                .find_map(|at| body.pointer(at)?.as_str())
                .map_or_else(String::new, |w| w.replace(self.key, "the key").chars().take(200).collect());
            return Err(Refused { status, why }.into());
        }
        Ok(body)
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> anyhow::Result<Value> {
        self.call(Method::GET, path, query, None).await
    }

    async fn post(&self, path: &str, body: Value) -> anyhow::Result<Value> {
        self.call(Method::POST, path, &[], Some(body)).await
    }

    fn devin(&self, rest: &str) -> String {
        format!("/v3/organizations/{}/sessions{rest}", self.account)
    }

    async fn check(&self) -> anyhow::Result<()> {
        match self.kind {
            Kind::Devin => self.get(&self.devin(""), &[("first", "1")]).await,
            Kind::Manus => self.get("/v2/task.list", &[("limit", "1")]).await,
            Kind::Jules => self.get("/v1alpha/sessions", &[("pageSize", "1")]).await,
            Kind::Cursor => self.get("/v1/agents", &[("limit", "1")]).await,
        }
        .map(drop)
    }

    async fn begin(&self, text: &str) -> anyhow::Result<(String, String)> {
        let (made, at) = match self.kind {
            Kind::Devin => {
                let body = json!({"prompt": text, "title": "From Gray", "max_acu_limit": DEVIN_UNITS});
                (self.post(&self.devin(""), body).await?, "/session_id")
            }
            Kind::Manus => {
                let body = json!({"message": {"content": text}, "title": "From Gray"});
                (self.post("/v2/task.create", body).await?, "/task_id")
            }
            Kind::Jules => {
                let body = json!({"prompt": text, "title": "From Gray"});
                (self.post("/v1alpha/sessions", body).await?, "/id")
            }
            Kind::Cursor => (self.post("/v1/agents", json!({"prompt": {"text": text}})).await?, "/agent/id"),
        };
        let mut id = safe_id(made.pointer(at))?;
        if self.kind == Kind::Devin && !id.starts_with("devin-") {
            id.insert_str(0, "devin-");
        }
        let run = if self.kind == Kind::Cursor { safe_id(made.pointer("/run/id"))? } else { String::new() };
        Ok((id, run))
    }

    async fn go_on(&self, id: &str, text: &str) -> anyhow::Result<String> {
        match self.kind {
            Kind::Devin => {
                self.post(&self.devin(&format!("/{id}/messages")), json!({"message": text})).await?;
            }
            Kind::Manus => {
                let sent =
                    self.post("/v2/task.sendMessage", json!({"task_id": id, "message": {"content": text}})).await?;
                ensure!(sent["status"] != "pending_owner_review", "It holds the message until you approve it there.");
            }
            Kind::Jules => {
                self.post(&format!("/v1alpha/sessions/{id}:sendMessage"), json!({"prompt": text})).await?;
            }
            Kind::Cursor => {
                let made = self.post(&format!("/v1/agents/{id}/runs"), json!({"prompt": {"text": text}})).await?;
                return safe_id(made.pointer("/run/id").or_else(|| made.pointer("/id")));
            }
        }
        Ok(String::new())
    }

    async fn look(&self, id: &str, run: &str, last: Option<&str>) -> anyhow::Result<(State, Vec<String>)> {
        match self.kind {
            Kind::Devin => self.look_devin(id, last).await,
            Kind::Manus => self.look_manus(id, last).await,
            Kind::Jules => self.look_jules(id, last).await,
            Kind::Cursor => self.look_cursor(id, run).await,
        }
    }

    async fn look_devin(&self, id: &str, last: Option<&str>) -> anyhow::Result<(State, Vec<String>)> {
        let now = self.get(&self.devin(&format!("/{id}")), &[]).await?;
        let detail = now["status_detail"].as_str().unwrap_or("");
        let state = match now["status"].as_str().unwrap_or("") {
            "running" if detail == "waiting_for_approval" => State::Stopped(NEEDS_OK.into()),
            "running" if matches!(detail, "waiting_for_user" | "finished") => State::Settled,
            "exit" => State::Settled,
            "suspended" if matches!(detail, "" | "inactivity" | "user_request") => State::Settled,
            "suspended" => State::Stopped(format!("It was stopped there: {}.", detail.replace('_', " "))),
            "error" => State::Stopped("It could not finish this.".into()),
            _ => State::Working,
        };
        let new = self.since(id, last).await?;
        let said = new.iter().filter(|m| m["source"] == "devin").filter_map(|m| said(m, "/message")).collect();
        Ok((state, said))
    }

    async fn look_manus(&self, id: &str, last: Option<&str>) -> anyhow::Result<(State, Vec<String>)> {
        let new = self.since(id, last).await?;
        let status = new.iter().rev().find(|m| m["type"] == "status_update").map(|m| &m["status_update"]);
        let state = match status.and_then(|s| s["agent_status"].as_str()).unwrap_or("") {
            "stopped" => State::Settled,
            "waiting"
                if status.is_some_and(|s| ASKS.iter().any(|t| s["status_detail"]["waiting_for_event_type"] == *t)) =>
            {
                State::Settled
            }
            "waiting" => State::Stopped(NEEDS_OK.into()),
            "error" => {
                let why = new.iter().rev().find_map(|m| m["error_message"]["content"].as_str()).unwrap_or("");
                let why: String = why.chars().take(200).collect();
                State::Stopped(format!("It could not finish this. {why}").trim_end().to_string())
            }
            _ => State::Working,
        };
        let result = |m: &&Value| m["assistant_message"]["delivery_kind"] == "result";
        let only_results = new.iter().any(|m| result(&m));
        let said = new
            .iter()
            .filter(|m| m["type"] == "assistant_message" && (!only_results || result(m)))
            .filter_map(|m| said(m, "/assistant_message/content"))
            .collect();
        Ok((state, said))
    }

    async fn look_jules(&self, id: &str, last: Option<&str>) -> anyhow::Result<(State, Vec<String>)> {
        let now = self.get(&format!("/v1alpha/sessions/{id}"), &[]).await?;
        let new = self.since(id, last).await?;
        let state = match now["state"].as_str().unwrap_or("") {
            "COMPLETED" | "AWAITING_USER_FEEDBACK" | "PAUSED" => State::Settled,
            "AWAITING_PLAN_APPROVAL" => State::Stopped(NEEDS_OK.into()),
            "FAILED" => {
                let why = new.iter().rev().find_map(|a| a["sessionFailed"]["reason"].as_str()).unwrap_or("");
                let why: String = why.chars().take(200).collect();
                State::Stopped(format!("It could not finish this. {why}").trim_end().to_string())
            }
            _ => State::Working,
        };
        let mut out: Vec<String> = new.iter().filter_map(|a| said(a, "/agentMessaged/agentMessage")).collect();
        if now["state"] == "COMPLETED" {
            for pull in now["outputs"].as_array().into_iter().flatten().map(|o| &o["pullRequest"]) {
                let part = |key: &str| pull[key].as_str().unwrap_or("");
                let text = [part("title"), part("description"), part("url")].join("\n");
                if !text.trim().is_empty() {
                    out.push(text);
                }
            }
        }
        Ok((state, out))
    }

    async fn look_cursor(&self, id: &str, run: &str) -> anyhow::Result<(State, Vec<String>)> {
        let now = self.get(&format!("/v1/agents/{id}/runs/{run}"), &[]).await?;
        let state = match now["status"].as_str().unwrap_or("") {
            "FINISHED" => State::Settled,
            "ERROR" => State::Stopped("It could not finish this.".into()),
            "CANCELLED" => State::Stopped("It was cancelled there.".into()),
            "EXPIRED" => State::Stopped("It ran out of time.".into()),
            _ => State::Working,
        };
        Ok((state, said(&now, "/result").into_iter().collect()))
    }

    async fn pages(
        &self,
        path: &str,
        query: &[(&str, &str)],
        ask: &str,
        next: &str,
        list: &str,
    ) -> anyhow::Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut cursor = String::new();
        for _ in 0..MAX_PAGES {
            let mut query = query.to_vec();
            if !cursor.is_empty() {
                query.push((ask, &cursor));
            }
            let mut page = self.get(path, &query).await?;
            if let Some(items) = page[list].as_array_mut() {
                out.append(items);
            }
            let more = page["has_next_page"] != false && page["has_more"] != false;
            match page[next].as_str().filter(|c| more && !c.is_empty() && *c != cursor) {
                Some(c) => cursor = c.to_string(),
                None => return Ok(out),
            }
        }
        bail!("The conversation is too long for Gray to read.")
    }

    async fn history(&self, id: &str) -> anyhow::Result<Vec<Value>> {
        match self.kind {
            Kind::Devin => {
                let path = self.devin(&format!("/{id}/messages"));
                self.pages(&path, &[("first", "200")], "after", "end_cursor", "items").await
            }
            Kind::Manus => {
                let query = [("task_id", id), ("order", "asc"), ("limit", "200")];
                self.pages("/v2/task.listMessages", &query, "cursor", "next_cursor", "messages").await
            }
            Kind::Jules => {
                let path = format!("/v1alpha/sessions/{id}/activities");
                let query = [("pageSize", "100")];
                let mut all = self.pages(&path, &query, "pageToken", "nextPageToken", "activities").await?;
                all.sort_by(|a, b| a["createTime"].as_str().cmp(&b["createTime"].as_str()));
                Ok(all)
            }
            Kind::Cursor => Ok(Vec::new()),
        }
    }

    async fn since(&self, id: &str, last: Option<&str>) -> anyhow::Result<Vec<Value>> {
        let all = self.history(id).await?;
        let from = last.and_then(|last| all.iter().rposition(|m| mark(m) == Some(last))).map_or(0, |at| at + 1);
        Ok(all.into_iter().skip(from).collect())
    }
}

fn safe_id(found: Option<&Value>) -> anyhow::Result<String> {
    found
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)))
        .map(str::to_string)
        .ok_or_else(|| anyhow!("It took the message, but its answer did not say where to follow it."))
}

fn mark(message: &Value) -> Option<&str> {
    ["event_id", "id", "name"].iter().find_map(|key| message[key].as_str())
}

fn said(from: &Value, at: &str) -> Option<String> {
    from.pointer(at)?.as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
}

fn is_account(text: &str) -> bool {
    text.len() <= 128 && text.starts_with("org-") && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

pub async fn save(home: &Path, name: &str, given: &str) -> anyhow::Result<String> {
    let mut bot = link::record(home, name)?;
    let title = bot.display_name.clone();
    let service = presets::of(home, &bot).and_then(|p| p.service);
    let service = service.ok_or_else(|| anyhow!("{title} is not reached with a key."))?;
    let given = given.trim();
    if service.account && is_account(given) {
        bot.api_account = Some(given.to_string());
    } else {
        ensure!(
            (8..=4096).contains(&given.len()) && given.chars().all(|c| c.is_ascii_graphic()) && !given.contains("://"),
            "what you copied does not look like a key; copy the key and try again"
        );
        ensure!(
            !service.account || bot.api_account.is_some(),
            "{title} also needs your organization ID; copy that first, and save it before the key"
        );
        bot.api_key = Some(given.to_string());
    }
    let ready = bot.api_key.is_some();
    if ready {
        Line::open(&bot, &service)?.check().await?;
    }
    update_config(home, |cfg| {
        let saved = cfg.bots.get_mut(name).ok_or_else(|| anyhow!("that bot is no longer here"))?;
        (saved.api_key, saved.api_account) = (bot.api_key.clone(), bot.api_account.clone());
        saved.off = false;
        Ok(())
    })?;
    Ok(match ready {
        true => format!("{title} accepted your key. You can send it a message now."),
        false => "Saved the organization ID. Now copy the key and save it the same way.".into(),
    })
}

pub fn forget(home: &Path, name: &str) -> anyhow::Result<()> {
    update_config(home, |cfg| {
        let bot = cfg.bots.get_mut(name).ok_or_else(|| anyhow!("that bot is no longer here"))?;
        (bot.api_key, bot.api_account) = (None, None);
        Ok(())
    })
}

pub async fn talk(bot: &BotRecord, service: &Service, text: &str, context: Option<&str>) -> anyhow::Result<Reply> {
    let line = Line::open(bot, service)?;
    let until = Instant::now() + PATIENCE;
    let (id, run, last) = match context {
        None => {
            let (id, run) = line.begin(text).await?;
            (id, run, None)
        }
        Some(id) => {
            let sent = async {
                let last = line.history(id).await?.last().and_then(mark).map(str::to_string);
                anyhow::Ok((line.go_on(id, text).await?, last))
            };
            match sent.await {
                Ok((run, last)) => (id.to_string(), run, last),
                Err(e) if gone(&e) => return Ok(Reply { error: Some(REJECTED.into()), ..Reply::default() }),
                Err(e) => return Err(e),
            }
        }
    };
    let (mut pause, mut misses) = (2, 0);
    let mut quiet: Option<Instant> = None;
    let (state, said) = loop {
        ensure!(Instant::now() < until, "It was still working after {} hours.", PATIENCE.as_secs() / 3600);
        tokio::time::sleep(Duration::from_secs(pause)).await;
        pause = (pause + 1).min(MAX_PAUSE);
        match line.look(&id, &run, last.as_deref()).await {
            Ok((State::Working, _)) => (misses, quiet) = (0, None),
            Ok((State::Settled, said)) if said.is_empty() => {
                misses = 0;
                if quiet.get_or_insert_with(Instant::now).elapsed() > QUIET_LIMIT {
                    break (State::Stopped("It finished without an answer.".into()), said);
                }
            }
            Ok(done) => break done,
            Err(e) if misses >= MAX_MISSES || refused(&e) => return Err(e),
            Err(_) => misses += 1,
        }
    };
    let mut text = said.join("\n\n");
    text.truncate(text.floor_char_boundary(MAX_ANSWER_BYTES));
    let error = match state {
        State::Stopped(why) => Some(why),
        _ => None,
    };
    Ok(Reply { text, context: error.is_none().then_some(id), error })
}

fn refused(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Refused>().is_some_and(|r| matches!(r.status.as_u16(), 401..=403))
}

fn gone(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Refused>().is_some_and(|r| matches!(r.status.as_u16(), 400 | 404 | 409 | 410 | 422))
}
