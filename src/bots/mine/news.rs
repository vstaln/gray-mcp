use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::keep::{self, Bot};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Calm,
    Works,
    Needs,
    Stuck,
    Failed,
}

const STATES: [(State, &str); 3] = [(State::Works, "works"), (State::Needs, "needs"), (State::Stuck, "stuck")];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heard {
    pub text: String,
    pub at: i64,
    pub from: i64,
    pub state: State,
}

fn item(line: &str) -> Option<&str> {
    let rest = line.strip_prefix(['-', '*', '•']).or_else(|| {
        let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
        (digits.len() < line.len()).then(|| digits.strip_prefix(['.', ')'])).flatten()
    })?;
    rest.starts_with(char::is_whitespace).then(|| rest.trim_start())
}

pub fn waits(text: &str) -> bool {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty()).rev();
    lines.find(|l| item(l).is_none()).is_some_and(|l| l.trim_end_matches(['*', '_', ' ']).ends_with('?'))
}

pub fn plain(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if waits(text) {
        while lines.last().is_some_and(|l| item(l).is_some()) {
            lines.pop();
        }
    }
    let lines = lines.into_iter().map(|l| l.strip_prefix(['-', '•']).unwrap_or(l));
    let text: String = lines.collect::<Vec<_>>().join(" ").chars().filter(|c| !matches!(c, '*' | '`' | '#')).collect();
    keep::tidy(&text, 300)
}

fn told(items: &[Value]) -> Heard {
    let (mut said, mut state, mut from, mut over) = (None, State::Calm, 0, true);
    for one in items {
        let text = one["text"].as_str().unwrap_or_default();
        let kind = one["kind"].as_str();
        if std::mem::replace(&mut over, kind == Some("turn_end")) || kind == Some("user") {
            from = one["at"].as_i64().unwrap_or_default();
        }
        match kind {
            Some("text") if !text.trim().is_empty() => {
                (said, state) = (Some(one), if waits(text) { State::Needs } else { State::Calm });
            }
            Some("user") => state = State::Calm,
            _ => {}
        }
    }
    let last = items.last();
    let at = |one: Option<&Value>| one.and_then(|o| o["at"].as_i64()).unwrap_or_default();
    if last.is_some_and(|l| l["kind"] != "turn_end") {
        let fresh = chrono::Utc::now().timestamp_millis() - at(last) < 600_000;
        state = if fresh { State::Works } else { State::Stuck };
    }
    let text = said.and_then(|s| s["text"].as_str()).map(plain).unwrap_or_default();
    Heard { text, at: at(said.or(last)), from, state }
}

fn read(said: &Value) -> Heard {
    Heard {
        text: said["text"].as_str().unwrap_or_default().into(),
        at: said["at"].as_i64().unwrap_or_default(),
        from: said["from"].as_i64().unwrap_or_default(),
        state: STATES.iter().find(|s| said["state"] == s.1).map_or(State::Calm, |s| s.0),
    }
}

pub fn known(home: &Path) -> HashMap<String, Heard> {
    let kept = keep::read(&keep::folder(home).join(".news.json")).unwrap_or_default();
    kept.iter().map(|(id, said)| (id.clone(), read(said))).collect()
}

pub fn news(home: &Path, bots: &[Bot]) -> anyhow::Result<HashMap<String, Heard>> {
    let kept = keep::folder(home).join(".news.json");
    let mut chats = HashMap::new();
    for bot in bots.iter().filter(|b| b.has_chat(home)) {
        let Ok(about) = std::fs::metadata(bot.chat_file(home)) else { continue };
        let moved = about.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok());
        let stamp = json!([4, bot.session, moved.unwrap_or_default().as_micros() as u64, about.len()]);
        chats.insert(bot.id.clone(), (bot.session.clone(), stamp));
    }
    let mut known = keep::read(&kept).unwrap_or_default();
    let fresh =
        |id: &String, stamp: &Value| known.get(id).is_some_and(|k| k["stamp"] == *stamp && k["state"] != "works");
    let moved: Vec<String> = chats.iter().filter(|(id, c)| !fresh(id, &c.1)).map(|(id, _)| id.clone()).collect();
    if !moved.is_empty() {
        let ask = |(i, id): (usize, &String)| json!({"type": "history", "id": i, "session": chats[id].0}).to_string();
        let asks = moved.iter().enumerate().map(ask).collect::<Vec<_>>().join("\n") + "\n";
        let mut command = keep::quiet(keep::program());
        command.args(["--stdio", "--bare"]).current_dir(keep::user());
        let ran = keep::run(command, Some(&asks), Duration::from_secs(10))?;
        for row in ran.out.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
            let (Some(items), Some(id)) = (row["items"].as_array(), row["id"].as_u64()) else { continue };
            let Some(name) = moved.get(id as usize).filter(|_| row["type"] == "result") else { continue };
            let heard = told(items);
            let state = STATES.iter().find(|s| s.0 == heard.state).map_or("", |s| s.1);
            let row =
                json!({"stamp": chats[name].1, "text": heard.text, "at": heard.at, "from": heard.from, "state": state});
            known.insert(name.clone(), row);
        }
        known.retain(|id, _| chats.contains_key(id));
        keep::write(&kept, &Value::Object(known.clone()))?;
    }
    Ok(known.iter().map(|(id, said)| (id.clone(), read(said))).collect())
}
